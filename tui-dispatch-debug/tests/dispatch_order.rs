//! Mixed root actions use the same dispatch order with collection off and on.
#![cfg(feature = "tasks")]

use ratatui::{backend::TestBackend, Terminal};
use serde::Serialize;
use serde_json::json;
use std::{
    future::{poll_fn, Future},
    task::Poll,
    time::Duration,
};
use tui_dispatch_core::{
    DefaultBindingContext, EffectContext, EventBus, EventRoutingState, Keybindings,
    NumericComponentId, ReducerResult, Runtime,
};
use tui_dispatch_debug::observe::{DebugCollector, DebugRuntimeExt, TraceEvent};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, tui_dispatch_macros::Action)]
enum Msg {
    Fetch,
    Add(u32),
    Loaded(u32),
    Quit,
}

#[derive(Default, Serialize)]
struct State {
    count: u32,
}

impl EventRoutingState<NumericComponentId, DefaultBindingContext> for State {
    fn focused(&self) -> Option<NumericComponentId> {
        None
    }

    fn modal(&self) -> Option<NumericComponentId> {
        None
    }

    fn binding_context(&self, _: NumericComponentId) -> DefaultBindingContext {
        DefaultBindingContext
    }

    fn default_context(&self) -> DefaultBindingContext {
        DefaultBindingContext
    }
}

fn reduce(state: &mut State, action: Msg) -> ReducerResult<()> {
    match action {
        Msg::Fetch => ReducerResult::effect(()),
        Msg::Add(n) => {
            state.count += n;
            ReducerResult::changed()
        }
        Msg::Loaded(n) => {
            state.count = n;
            ReducerResult::changed()
        }
        Msg::Quit => ReducerResult::unchanged(),
    }
}

fn observed(enabled: bool) -> (Runtime<State, Msg, ()>, DebugCollector) {
    let collector = DebugCollector::new(json!({"count": 0}), 512);
    collector.set_enabled(enabled);
    let runtime = Runtime::new(State::default(), reduce)
        .with_observer(collector.observer())
        .with_event_source(|_, _| tokio::spawn(async {}));
    (runtime, collector)
}

fn check_trace(collector: &DebugCollector, enabled: bool, completions: usize) {
    let trace = collector.trace();
    if !enabled {
        assert!(trace.is_empty());
        return;
    }

    let started: std::collections::HashSet<_> = trace
        .iter()
        .filter_map(|event| match event {
            TraceEvent::TaskStarted { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    let mut completed = Vec::new();
    for event in trace {
        if let TraceEvent::Action {
            name, parent_task, ..
        } = event
        {
            if name == "Loaded" {
                completed.push(parent_task.expect("completion must keep its causal link"));
            } else {
                assert!(parent_task.is_none(), "external action inherited a task");
            }
        }
    }
    assert_eq!(completed.len(), completions);
    assert_eq!(
        completed
            .into_iter()
            .collect::<std::collections::HashSet<_>>(),
        started
    );
}

#[tokio::test(flavor = "current_thread")]
async fn direct_and_routed_loops_preserve_mixed_backlog_through_quit() {
    use Msg::*;

    const PAIRS: usize = 32;
    for (routed, enabled) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut runtime, collector) = observed(enabled);
        let mut terminal = Terminal::new(TestBackend::new(8, 2)).unwrap();
        let sender = runtime.action_tx();
        let (ready, mut completed) = tokio::sync::mpsc::unbounded_channel();
        let mut seen = Vec::new();
        runtime.enqueue(Fetch).unwrap();

        let should_quit = |action: &Msg| {
            seen.push(action.clone());
            *action == Quit
        };
        let handle_effect = |(), ctx: &mut EffectContext<'_, Msg>| {
            for i in 0..PAIRS {
                let sender = sender.clone();
                let ready = ready.clone();
                ctx.tasks().spawn(format!("fetch-{i}"), async move {
                    sender.try_send(Add(1)).unwrap();
                    ready.send(()).unwrap();
                    Loaded(10)
                });
            }
        };

        let mut routed_runtime;
        let run: std::pin::Pin<Box<dyn Future<Output = std::io::Result<()>>>> = if routed {
            routed_runtime = runtime.with_event_bus(EventBus::new(), Keybindings::new());
            Box::pin(routed_runtime.run_with_effects(
                &mut terminal,
                |_, _, _, _, _| {},
                should_quit,
                handle_effect,
            ))
        } else {
            Box::pin(runtime.run_with_effects(
                &mut terminal,
                |_, _, _, _| {},
                |_, _| None::<Msg>,
                should_quit,
                handle_effect,
            ))
        };

        let mut run = run;
        // Poll through Fetch, then hold the consumer still. Each task sends
        // Add and returns Loaded within the same poll on this Tokio thread.
        poll_fn(|cx| {
            assert!(run.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        tokio::time::timeout(Duration::from_secs(3), async {
            for _ in 0..PAIRS {
                completed.recv().await.unwrap();
            }
            sender.try_send(Quit).unwrap();
            sender.try_send(Add(100)).unwrap();
            run.await.unwrap();
        })
        .await
        .expect("runtime must drain through Quit");

        let mut expected = vec![Fetch];
        for _ in 0..PAIRS {
            expected.extend([Add(1), Loaded(10)]);
        }
        expected.push(Quit);
        assert_eq!(seen, expected, "routed = {routed}, collection = {enabled}");
        if enabled {
            assert_eq!(
                collector.records().last().unwrap().state,
                json!({"count": 10})
            );
        }
        check_trace(&collector, enabled, PAIRS);
    }
}

#[cfg(feature = "testing-time")]
#[tokio::test(start_paused = true)]
async fn steps_preserve_order_around_debounced_completions_and_task_resume() {
    use tui_dispatch_core::{runtime::ProcessingCommand::*, testing::RuntimeTestHarness};
    use Msg::*;

    for (pause_tasks, enabled) in [(false, false), (false, true), (true, false), (true, true)] {
        let (runtime, collector) = observed(enabled);
        let delay = Duration::from_secs(1);
        let app = RuntimeTestHarness::from_runtime(runtime).with_effect_handler(move |(), ctx| {
            ctx.tasks().debounce("fetch", delay, async { Loaded(10) });
        });
        let mut app = app.with_quit_predicate(|action| *action == Quit);
        let tasks = app.runtime_mut().tasks().pause_handle();
        if pause_tasks {
            tasks.pause();
        }
        app.enqueue(Fetch);
        app.run_until_idle().await;
        app.debug_command(PauseProcessing).await.unwrap();
        app.enqueue(Add(1));
        app.advance(delay).await;
        if pause_tasks {
            assert_eq!(app.pending_action_count(), 1);
            assert!(tasks.resume_with_actions(vec![Add(2)]).is_empty());
        }
        app.enqueue(Add(4));
        app.enqueue(Quit);
        app.enqueue(Add(100));
        assert_eq!(app.take_actions(), [Fetch]);

        let mut expected = vec![(Add(1), 1)];
        if pause_tasks {
            expected.push((Add(2), 3));
        }
        expected.extend([(Loaded(10), 10), (Add(4), 14), (Quit, 14)]);
        for (action, count) in expected {
            app.debug_command(Step).await.unwrap();
            assert_eq!(app.take_actions(), [action], "collection = {enabled}");
            assert_eq!(app.state().count, count);
        }
        assert!(app.is_stopped());
        check_trace(&collector, enabled, 1);
    }
}

#[cfg(feature = "testing-time")]
#[tokio::test(start_paused = true)]
async fn bounded_step_admits_a_waiting_traced_completion() {
    use tui_dispatch_core::{runtime::ProcessingCommand::*, testing::RuntimeTestHarness};
    use Msg::*;

    for enabled in [false, true] {
        let (runtime, collector) = observed(enabled);
        let runtime = runtime.with_action_capacity(1);
        let delay = Duration::from_secs(1);
        let mut app =
            RuntimeTestHarness::from_runtime(runtime).with_effect_handler(move |(), ctx| {
                ctx.tasks().debounce("fetch", delay, async { Loaded(10) });
            });
        app.enqueue(Fetch);
        app.run_until_idle().await;
        app.debug_command(PauseProcessing).await.unwrap();
        app.enqueue(Add(1));
        app.advance(delay).await;
        assert_eq!(app.pending_action_count(), 1);
        assert_eq!(app.active_task_count(), 1);

        app.debug_command(Step).await.unwrap();
        assert_eq!(app.state().count, 1);
        assert_eq!(app.pending_action_count(), 1);
        assert_eq!(app.active_task_count(), 0);
        app.debug_command(ResumeProcessing).await.unwrap();
        assert_eq!(app.take_actions(), [Fetch, Add(1), Loaded(10)]);
        assert_eq!(app.state().count, 10);
        check_trace(&collector, enabled, 1);
    }
}
