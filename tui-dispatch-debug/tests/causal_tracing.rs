#![cfg(feature = "tasks")]

use ratatui::{backend::TestBackend, Terminal};
use serde::Serialize;
use serde_json::json;
use tui_dispatch_core::{Action, ReducerResult, Runtime};
use tui_dispatch_debug::observe::{DebugCollector, DebugRuntimeExt, TraceEvent};

#[derive(Clone, Debug, Serialize)]
enum Msg {
    Fetch(u64),
    Loaded(u64),
    Fanout,
    Cancel,
    Stop,
}
impl Action for Msg {
    fn name(&self) -> &'static str {
        match self {
            Self::Fetch(_) => "Fetch",
            Self::Loaded(_) => "Loaded",
            Self::Fanout => "Fanout",
            Self::Cancel => "Cancel",
            Self::Stop => "Stop",
        }
    }
}
// Effects deliberately have no Debug, Clone, or Serialize implementation.
struct Fetch(u64);
fn reduce(state: &mut u64, action: Msg) -> ReducerResult<Fetch> {
    match action {
        Msg::Fetch(n) => ReducerResult::effect(Fetch(n)),
        Msg::Fanout => ReducerResult::effects(vec![Fetch(10), Fetch(20)]),
        Msg::Loaded(n) => {
            *state += n;
            ReducerResult::changed()
        }
        _ => ReducerResult::unchanged(),
    }
}
fn action_ids(trace: &[TraceEvent], name: &str) -> Vec<u64> {
    trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::Action {
                id, name: found, ..
            } if found == name => Some(*id),
            _ => None,
        })
        .collect()
}
fn task_for(trace: &[TraceEvent], action: u64, key_name: &str) -> u64 {
    let effect = trace
        .iter()
        .find_map(|event| match event {
            TraceEvent::Effect {
                id, parent_action, ..
            } if *parent_action == action => Some(*id),
            _ => None,
        })
        .expect("effect belongs to the action that emitted it");
    trace
        .iter()
        .find_map(|event| match event {
            TraceEvent::TaskStarted {
                id,
                parent_effect,
                key,
                ..
            } if *parent_effect == effect && key == key_name => Some(*id),
            _ => None,
        })
        .expect("task belongs to the effect handler that spawned it")
}

#[tokio::test]
async fn real_loop_links_out_of_order_completions_and_keeps_external_actions_unparented() {
    let collector = DebugCollector::new(json!(0), 64);
    let mut runtime = Runtime::new(0, reduce)
        .with_observer(collector.observer())
        .with_event_source(|_, _| tokio::spawn(std::future::pending()));
    let (slow_tx, slow_rx) = tokio::sync::oneshot::channel();
    let mut slow_rx = Some(slow_rx);
    let tx = runtime.action_tx();
    runtime.enqueue(Msg::Fetch(1)).unwrap();
    runtime.enqueue(Msg::Fetch(2)).unwrap();
    runtime.enqueue(Msg::Loaded(100)).unwrap();
    let mut release = Some(slow_tx);
    let mut terminal = Terminal::new(TestBackend::new(10, 2)).unwrap();
    runtime
        .run_with_effects(
            &mut terminal,
            |_, _, state, _| {
                if *state == 102 {
                    release.take().unwrap().send(()).unwrap();
                }
                if *state == 103 {
                    tx.try_send(Msg::Stop).unwrap();
                }
            },
            |_, _| vec![],
            |action| matches!(action, Msg::Stop),
            |Fetch(n), ctx| {
                if n == 1 {
                    let rx = slow_rx.take().unwrap();
                    ctx.tasks().spawn("slow", async move {
                        rx.await.unwrap();
                        Msg::Loaded(n)
                    });
                } else {
                    ctx.tasks().spawn("fast", async move { Msg::Loaded(n) });
                }
            },
        )
        .await
        .unwrap();
    assert_eq!(*runtime.state(), 103);
    let trace = collector.trace();
    let roots = action_ids(&trace, "Fetch");
    let slow = task_for(&trace, roots[0], "slow");
    let fast = task_for(&trace, roots[1], "fast");
    let loaded: Vec<_> = trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::Action {
                name,
                parent_task,
                sequence,
                ..
            } if name == "Loaded" => Some((*sequence, *parent_task)),
            _ => None,
        })
        .collect();
    assert_eq!(loaded.iter().filter(|(_, p)| p.is_none()).count(), 1);
    assert!(
        loaded.iter().position(|(_, p)| *p == Some(fast)).unwrap()
            < loaded.iter().position(|(_, p)| *p == Some(slow)).unwrap()
    );
    let ids: std::collections::HashSet<_> = trace.iter().map(TraceEvent::id).collect();
    assert_eq!(ids.len(), trace.len());
    for record in collector.records() {
        assert!(trace.iter().any(
            |event| matches!(event, TraceEvent::Action { id, sequence, .. }
            if *id == record.action_id && *sequence == record.sequence)
        ));
    }
}

#[cfg(feature = "testing-time")]
struct Inject;
#[cfg(feature = "testing-time")]
impl tui_dispatch_core::Middleware<u64, Msg> for Inject {
    fn before(&mut self, action: &Msg, _: &u64) -> bool {
        !matches!(action, Msg::Cancel)
    }
    fn after(&mut self, action: &Msg, _: bool, _: &u64) -> Vec<Msg> {
        if matches!(action, Msg::Fanout) {
            vec![Msg::Cancel, Msg::Fetch(30)]
        } else {
            vec![]
        }
    }
}

// Harness tests exercise exactly the same dispatch and delivery path as the real loop.
#[cfg(feature = "testing-time")]
mod harness {
    use super::*;
    use std::time::Duration;
    use tui_dispatch_core::{testing::RuntimeTestHarness, DispatchLimits, StoreWithMiddleware};

    #[tokio::test(start_paused = true)]
    async fn injected_effects_multiple_tasks_and_debounce_keep_their_own_origins() {
        let collector = DebugCollector::new(json!(0), 64);
        let store = StoreWithMiddleware::new(0, reduce, Inject);
        let runtime = Runtime::from_store(store).with_observer(collector.observer());
        let mut app =
            RuntimeTestHarness::from_runtime(runtime).with_effect_handler(|Fetch(n), ctx| {
                ctx.tasks()
                    .spawn(format!("task-{n}"), async move { Msg::Loaded(n) });
                ctx.tasks()
                    .debounce(format!("delay-{n}"), Duration::from_secs(1), async move {
                        Msg::Loaded(n)
                    });
            });
        app.enqueue(Msg::Fanout);
        app.run_until_idle().await;
        app.advance(Duration::from_secs(1)).await;
        assert_eq!(*app.state(), 120);
        let trace = collector.trace();
        let root = action_ids(&trace, "Fanout")[0];
        let child = action_ids(&trace, "Fetch")[0];
        let cancel = action_ids(&trace, "Cancel")[0];
        assert!(trace.iter().any(|event| matches!(event,
            TraceEvent::Action { id, parent_action: Some(parent), .. } if *id == child && *parent == root)));
        assert!(!trace.iter().any(|event| matches!(event, TraceEvent::Effect { parent_action, .. } if *parent_action == cancel)));
        let effects: Vec<_> = trace
            .iter()
            .filter_map(|event| match event {
                TraceEvent::Effect {
                    id, parent_action, ..
                } => Some((*id, *parent_action)),
                _ => None,
            })
            .collect();
        assert_eq!(
            effects.iter().map(|(_, p)| *p).collect::<Vec<_>>(),
            [root, root, child]
        );
        for (effect, _) in effects {
            let tasks: Vec<_> = trace
                .iter()
                .filter_map(|event| match event {
                    TraceEvent::TaskStarted {
                        id, parent_effect, ..
                    } if *parent_effect == effect => Some(*id),
                    _ => None,
                })
                .collect();
            assert_eq!(tasks.len(), 2);
            for task in tasks {
                assert_eq!(
                    trace
                        .iter()
                        .filter(|event| matches!(event,
                    TraceEvent::Action { parent_task: Some(p), .. } if *p == task))
                        .count(),
                    1
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn replacement_cancels_old_task_and_pause_resume_preserves_metadata() {
        let collector = DebugCollector::new(json!(0), 64);
        let runtime = Runtime::new(0, reduce).with_observer(collector.observer());
        let mut app =
            RuntimeTestHarness::from_runtime(runtime).with_effect_handler(|Fetch(n), ctx| {
                ctx.tasks().debounce(
                    "same",
                    Duration::from_secs(1),
                    async move { Msg::Loaded(n) },
                );
            });
        app.runtime_mut().tasks().pause();
        app.enqueue(Msg::Fetch(1));
        app.enqueue(Msg::Fetch(2));
        app.advance(Duration::from_secs(1)).await;
        assert_eq!(*app.state(), 0);
        assert!(action_ids(&collector.trace(), "Loaded").is_empty());
        let handle = app.runtime_mut().tasks().pause_handle();
        handle.resume_and_send();
        app.run_until_idle().await;
        assert_eq!(*app.state(), 2);
        let trace = collector.trace();
        let roots = action_ids(&trace, "Fetch");
        let old = task_for(&trace, roots[0], "same");
        let new = task_for(&trace, roots[1], "same");
        assert_ne!(old, new);
        assert!(!trace.iter().any(
            |event| matches!(event, TraceEvent::Action { parent_task: Some(p), .. } if *p == old)
        ));
        assert!(trace.iter().any(
            |event| matches!(event, TraceEvent::Action { parent_task: Some(p), .. } if *p == new)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn collection_gaps_never_reuse_old_task_contexts() {
        let collector = DebugCollector::new(json!(0), 64);
        let runtime = Runtime::new(0, reduce).with_observer(collector.observer());
        let mut app =
            RuntimeTestHarness::from_runtime(runtime).with_effect_handler(|Fetch(n), ctx| {
                ctx.tasks()
                    .debounce(format!("task-{n}"), Duration::from_secs(1), async move {
                        Msg::Loaded(n)
                    });
            });
        app.enqueue(Msg::Fetch(1));
        app.run_until_idle().await;
        collector.set_enabled(false);
        app.enqueue(Msg::Fetch(2));
        app.run_until_idle().await;
        collector.set_enabled(true);
        app.advance(Duration::from_secs(1)).await;
        assert_eq!(*app.state(), 3);
        let trace = collector.trace();
        assert_eq!(action_ids(&trace, "Fetch").len(), 1);
        assert_eq!(action_ids(&trace, "Loaded").len(), 2);
        assert!(trace
            .iter()
            .filter(|event| matches!(event, TraceEvent::Action { name, .. } if name == "Loaded"))
            .all(|event| matches!(
                event,
                TraceEvent::Action {
                    parent_task: None,
                    ..
                }
            )));
    }

    #[tokio::test(start_paused = true)]
    async fn evicted_ancestors_still_have_stable_completion_ids() {
        let collector = DebugCollector::new(json!(0), 1);
        let runtime = Runtime::new(0, reduce).with_observer(collector.observer());
        let mut app =
            RuntimeTestHarness::from_runtime(runtime).with_effect_handler(|Fetch(n), ctx| {
                ctx.tasks().debounce(
                    "slow",
                    Duration::from_secs(1),
                    async move { Msg::Loaded(n) },
                );
            });
        app.enqueue(Msg::Fetch(1));
        app.run_until_idle().await;
        let task = match collector.trace()[0] {
            TraceEvent::TaskStarted { id, .. } => id,
            _ => panic!("task start must be the newest event"),
        };
        app.enqueue(Msg::Loaded(100));
        app.run_until_idle().await;
        app.advance(Duration::from_secs(1)).await;
        assert_eq!(collector.trace().len(), 1);
        assert!(
            matches!(collector.trace()[0], TraceEvent::Action { parent_task: Some(p), .. } if p == task)
        );
        assert_eq!(*app.state(), 101);
    }

    #[tokio::test]
    async fn identical_direct_and_unmanaged_actions_never_inherit_the_last_effect() {
        let collector = DebugCollector::new(json!(0), 64);
        let runtime = Runtime::new(0, reduce).with_observer(collector.observer());
        let mut app =
            RuntimeTestHarness::from_runtime(runtime).with_effect_handler(|Fetch(n), ctx| {
                ctx.emit(Msg::Loaded(n)).unwrap();
                ctx.tasks().spawn("inside", async move { Msg::Loaded(n) });
            });
        app.enqueue(Msg::Fetch(1));
        app.run_until_idle().await;
        app.runtime_mut()
            .tasks()
            .spawn("outside", async { Msg::Loaded(1) });
        app.run_until_idle().await;
        assert_eq!(*app.state(), 3);
        let trace = collector.trace();
        assert_eq!(
            trace
                .iter()
                .filter(|event| matches!(event, TraceEvent::TaskStarted { .. }))
                .count(),
            1
        );
        assert_eq!(
            trace
                .iter()
                .filter(|event| matches!(event,
            TraceEvent::Action { name, parent_task: None, .. } if name == "Loaded"))
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn handler_panic_clears_the_effect_scope() {
        use std::{
            future::Future,
            panic::{catch_unwind, AssertUnwindSafe},
            task::{Context, Waker},
        };
        let collector = DebugCollector::new(json!(0), 64);
        let runtime = Runtime::new(0, reduce).with_observer(collector.observer());
        let mut app = RuntimeTestHarness::from_runtime(runtime)
            .with_effect_handler(|_, _| panic!("handler failed"));
        app.enqueue(Msg::Fetch(1));
        assert!(catch_unwind(AssertUnwindSafe(|| {
            // This first poll reaches the queued synchronous effect handler.
            let future = app.run_until_idle();
            std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop()))
        }))
        .is_err());
        app.runtime_mut()
            .tasks()
            .spawn("outside", async { Msg::Loaded(1) });
        app.run_until_idle().await;
        assert_eq!(*app.state(), 1);
        assert!(!collector
            .trace()
            .iter()
            .any(|event| matches!(event, TraceEvent::TaskStarted { .. })));
        assert!(
            matches!(collector.trace().last(), Some(TraceEvent::Action { name, parent_task: None, .. }) if name == "Loaded")
        );
    }

    #[tokio::test]
    async fn rejected_dispatch_never_executes_its_partial_effects() {
        let collector = DebugCollector::new(json!(0), 64);
        let store =
            StoreWithMiddleware::new(0, reduce, Inject).with_dispatch_limits(DispatchLimits {
                max_depth: 1,
                max_actions: 10,
            });
        let runtime = Runtime::from_store(store).with_observer(collector.observer());
        let mut app = RuntimeTestHarness::from_runtime(runtime)
            .with_effect_handler(|_, _| panic!("failed dispatch must discard effects"));
        app.enqueue(Msg::Fanout);
        app.run_until_idle().await;
        assert!(app.is_stopped());
        assert!(!collector
            .trace()
            .iter()
            .any(|event| matches!(event, TraceEvent::TaskStarted { .. })));
    }
}

#[test]
fn histories_are_independently_bounded_and_disabled_collection_is_empty() {
    use tui_dispatch_debug::observe::DebugStoreExt;
    for capacity in [0, 1, 4] {
        let collector = DebugCollector::new(json!(0), capacity);
        let mut store =
            tui_dispatch_core::Store::new(0, reduce).with_observer(collector.observer());
        for _ in 0..100 {
            store.dispatch(Msg::Fanout);
        }
        assert_eq!(collector.records().len(), capacity);
        assert_eq!(collector.trace().len(), capacity);
        let before = collector.trace();
        collector.set_enabled(false);
        store.dispatch(Msg::Fanout);
        assert_eq!(collector.trace(), before);
    }
}
