use serde::{ser, Serialize, Serializer};
use serde_json::{json, Value};
use tui_dispatch_core::{
    runtime::{ProcessingCommand, RestorePolicy},
    ReducerResult, Runtime,
};
use tui_dispatch_debug::{
    debug::DebugInspector,
    observe::{DebugCollector, DebugRuntimeExt},
    records::{DebugSnapshot, RestoreBaseline},
};

#[derive(Clone, Debug, Serialize, tui_dispatch_macros::Action)]
enum Msg {
    Add(i32),
    Noop,
}

enum State {
    Count(i32),
    Null,
    Unserializable,
}

impl Serialize for State {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Count(count) => json!({ "count": count }).serialize(serializer),
            Self::Null => serializer.serialize_unit(),
            Self::Unserializable => Err(ser::Error::custom("state serialization failed")),
        }
    }
}

fn reduce(state: &mut State, action: Msg) -> ReducerResult {
    if let Msg::Add(amount) = action {
        let before = match state {
            State::Count(count) => *count,
            State::Null | State::Unserializable => 0,
        };
        *state = State::Count(before + amount);
        ReducerResult::changed()
    } else {
        ReducerResult::unchanged()
    }
}

fn observed(collector: &DebugCollector) -> Runtime<State, Msg> {
    Runtime::new(State::Count(0), reduce).with_observer(collector.observer())
}

fn restore(runtime: &mut Runtime<State, Msg>, state: State) {
    runtime
        .debug_command(ProcessingCommand::Restore {
            state,
            policy: RestorePolicy::DiscardPendingAndCancelTasks,
        })
        .unwrap();
}

fn snapshot(collector: &DebugCollector) -> DebugSnapshot {
    let history = collector.resume(None).unwrap();
    DebugSnapshot {
        history: history.records,
        state: history.checkpoint.state,
        components: None,
        control: None,
    }
}

#[test]
fn repeated_restores_preserve_history_ids_and_use_only_the_latest_baseline() {
    let collector = DebugCollector::new(json!({"count": 0}), 8);
    let mut runtime = observed(&collector);
    runtime.store_mut().dispatch(Msg::Add(5));
    let first = collector.resume(None).unwrap();
    let trace = collector.trace();
    let cursor = first.cursor();

    for count in [40, 100] {
        restore(&mut runtime, State::Count(count));
        let update = collector.resume(Some(&cursor)).unwrap();
        assert_eq!(update.cursor(), cursor);
        assert!(update.records.is_empty());
        assert_eq!(update.checkpoint.state, json!({"count": count}));
        assert_eq!(collector.trace(), trace);
    }
    runtime.store_mut().dispatch(Msg::Add(1));
    runtime.store_mut().dispatch(Msg::Add(2));
    let update = collector.resume(Some(&cursor)).unwrap();
    assert!(update.gap.is_none());
    assert_eq!(update.checkpoint.state, json!({"count": 103}));
    assert_eq!(collector.resume(None).unwrap().records[0], first.records[0]);
    assert_eq!(
        update.records[0].restore_baseline.as_deref(),
        Some(&RestoreBaseline::Captured(json!({"count": 100})))
    );
    assert!(update.records[1].restore_baseline.is_none());
    assert_eq!(update.records[0].sequence, 2);
    assert_eq!(update.records[0].action_id, first.records[0].action_id + 1);
}

#[test]
fn restore_before_first_dispatch_can_capture_null_and_an_unchanged_state() {
    let collector = DebugCollector::new(json!({"count": 0}), 8);
    let mut runtime = observed(&collector);
    restore(&mut runtime, State::Null);
    runtime.store_mut().dispatch(Msg::Noop);
    let mut view = DebugInspector::new().with_initial_state(json!({"count": 0}));
    view.update_snapshot(snapshot(&collector));
    assert!(view.select_sequence(1));
    assert_eq!(view.selected_state(), Some(&Value::Null));
    assert_eq!(view.selected_diff(), Some(vec![]));
}

#[test]
fn restored_baseline_stays_available_after_predecessor_eviction_and_when_pinned() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tui_dispatch_core::EventKind;

    let collector = DebugCollector::new(json!({"count": 0}), 1);
    let mut runtime = observed(&collector);
    runtime.store_mut().dispatch(Msg::Add(5));
    restore(&mut runtime, State::Count(100));
    runtime.store_mut().dispatch(Msg::Add(1));
    let mut view = DebugInspector::new().fullscreen();
    view.update_snapshot(snapshot(&collector));
    assert_eq!(view.visible_sequences(), [2]);
    assert!(view.select_sequence(2));
    let expected = view.selected_diff().unwrap();
    assert_eq!(expected[0].before, Some(json!(100)));
    assert_eq!(expected[0].after, Some(json!(101)));

    view.handle_event(&EventKind::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    runtime.store_mut().dispatch(Msg::Add(1));
    view.update_snapshot(snapshot(&collector));
    assert_eq!(view.visible_sequences(), [3]);
    assert_eq!(view.selected_diff(), Some(expected));
    view.handle_event(&EventKind::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    assert_eq!(view.selected_record().unwrap().sequence, 3);
    assert_eq!(view.selected_diff(), None);
}

#[test]
fn failed_capture_or_a_missed_dispatch_blocks_predecessor_fallback() {
    for missed in [false, true] {
        let collector = DebugCollector::new(json!({"count": 0}), 8);
        let mut runtime = observed(&collector);
        runtime.store_mut().dispatch(Msg::Add(5));
        if missed {
            collector.set_enabled(false);
            restore(&mut runtime, State::Count(100));
            runtime.store_mut().dispatch(Msg::Add(40));
            collector.set_enabled(true);
        } else {
            restore(&mut runtime, State::Unserializable);
            assert_eq!(
                collector.resume(None).unwrap().checkpoint.state,
                Value::Null
            );
        }
        runtime.store_mut().dispatch(Msg::Add(1));

        let mut view = DebugInspector::new();
        view.update_snapshot(snapshot(&collector));
        assert!(view.select_sequence(2));
        assert_eq!(
            view.selected_record().unwrap().restore_baseline.as_deref(),
            Some(&RestoreBaseline::Unavailable)
        );
        assert_eq!(view.selected_diff(), None);
    }
}

#[test]
fn a_shared_collector_keeps_each_restore_with_its_own_store() {
    let collector = DebugCollector::new(json!({"count": 0}), 8);
    let mut source = observed(&collector);
    let mut other = observed(&collector);
    restore(&mut source, State::Count(100));
    other.store_mut().dispatch(Msg::Add(1));
    source.store_mut().dispatch(Msg::Add(1));
    let records = collector.records();
    assert!(records[0].restore_baseline.is_none());
    assert_eq!(
        records[1].restore_baseline.as_deref(),
        Some(&RestoreBaseline::Captured(json!({"count": 100})))
    );
}
