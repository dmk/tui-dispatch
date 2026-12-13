//! Production runtime processing/step cost; wall clock, no testing-time driver.
use ratatui::{backend::TestBackend, layout::Rect, Frame, Terminal};
use serde::Serialize;
use serde_json::json;
use std::{hint::black_box, time::Instant};
use tui_dispatch_core::{
    runtime::{DebugAdapter, ProcessingCommand, RestorePolicy},
    Action, EventKind, EventOutcome, ReducerResult, RenderContext, Runtime, Store,
};
use tui_dispatch_debug::observe::{DebugCollector, DebugStoreExt};
#[derive(Clone, Debug, Serialize)]
enum Msg {
    Add,
    Quit,
}
impl Action for Msg {
    fn name(&self) -> &'static str {
        "Msg"
    }
}
#[derive(Serialize)]
struct State {
    count: usize,
    data: String,
}
fn reduce(state: &mut State, _: Msg) -> ReducerResult {
    state.count += 1;
    ReducerResult::unchanged()
}
struct Stepper(bool);
impl DebugAdapter<State, Msg> for Stepper {
    fn render(
        &mut self,
        frame: &mut Frame,
        state: &State,
        ctx: RenderContext,
        render: &mut dyn FnMut(&mut Frame, Rect, &State, RenderContext),
    ) {
        render(frame, frame.area(), state, ctx);
    }
    fn handle_event(
        &mut self,
        _: &EventKind,
        _: &State,
        _: &tui_dispatch_core::RuntimeActionSender<Msg>,
    ) -> Option<bool> {
        None
    }
    fn log_action(&mut self, _: &Msg) {}
    fn is_enabled(&self) -> bool {
        false
    }
    fn take_processing_command(&mut self) -> Option<ProcessingCommand<State, Msg>> {
        self.0.then_some(ProcessingCommand::Step)
    }
}
async fn dispatch(bytes: usize, enabled: bool, stepping: bool) {
    const N: usize = 1024;
    let mut samples = Vec::new();
    for sample in 0..10 {
        let collector = DebugCollector::new(json!(null), 64);
        collector.set_enabled(enabled);
        let store = Store::new(
            State {
                count: 0,
                data: "x".repeat(bytes),
            },
            reduce,
        )
        .with_observer(collector.observer());
        let mut runtime = Runtime::from_store(store)
            .with_debug(Stepper(stepping))
            .with_event_source(|_, _| tokio::spawn(std::future::pending()));
        for _ in 0..N {
            runtime.enqueue(Msg::Add).unwrap();
        }
        runtime.enqueue(Msg::Quit).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
        let start = Instant::now();
        runtime
            .run(
                &mut terminal,
                |_, _, _, _| {},
                |_, _| EventOutcome::ignored(),
                |a| matches!(a, Msg::Quit),
            )
            .await
            .unwrap();
        let elapsed = start.elapsed().as_nanos() as f64 / N as f64;
        assert_eq!(black_box(runtime.state().count), N);
        if sample > 0 {
            samples.push(elapsed);
        }
    }
    samples.sort_by(f64::total_cmp);
    println!("runtime state={bytes} enabled={enabled} step={stepping} ns/action median={:.1} min={:.1} max={:.1}",samples[4],samples[0],samples[8]);
}
fn restore(bytes: usize, pending: usize) {
    let mut samples = Vec::new();
    for _ in 0..9 {
        let mut runtime = Runtime::new(
            State {
                count: 0,
                data: "x".repeat(bytes),
            },
            reduce,
        );
        for _ in 0..pending {
            runtime.enqueue(Msg::Add).unwrap();
        }
        #[cfg(feature = "tasks")]
        for i in 0..pending {
            runtime
                .tasks()
                .spawn(format!("task-{i}"), std::future::pending());
        }
        let state = State {
            count: 1,
            data: "y".repeat(bytes),
        };
        let start = Instant::now();
        runtime
            .debug_command(ProcessingCommand::Restore {
                state,
                policy: RestorePolicy::DiscardPendingAndCancelTasks,
            })
            .unwrap();
        samples.push(start.elapsed().as_nanos());
        assert_eq!(runtime.pending_action_count(), 0);
    }
    samples.sort();
    println!(
        "restore state={bytes} pending={pending} tasks={} ns/restore median={} min={} max={}",
        cfg!(feature = "tasks"),
        samples[4],
        samples[0],
        samples[8]
    );
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    for bytes in [0, 4096, 65536] {
        for enabled in [false, true] {
            for stepping in [false, true] {
                dispatch(bytes, enabled, stepping).await;
            }
        }
        for pending in [0, 32, 1024] {
            restore(bytes, pending);
            tokio::task::yield_now().await;
        }
    }
}
