//! End-to-end action/effect/task/completion throughput; wall clock, no virtual time.
use ratatui::{backend::TestBackend, Terminal};
use serde::Serialize;
use serde_json::json;
use std::{hint::black_box, time::Instant};
use tui_dispatch_core::{Action, ReducerResult, Runtime, Store};
use tui_dispatch_debug::observe::{DebugCollector, DebugStoreExt};

#[derive(Clone, Debug, Serialize)]
enum Msg {
    Fetch(usize),
    Loaded,
    Quit,
}
impl Action for Msg {
    fn name(&self) -> &'static str {
        match self {
            Self::Fetch(_) => "Fetch",
            Self::Loaded => "Loaded",
            Self::Quit => "Quit",
        }
    }
}
#[derive(Serialize)]
struct State {
    count: usize,
    data: String,
}
fn reduce(state: &mut State, action: Msg) -> ReducerResult<usize> {
    match action {
        Msg::Fetch(n) => ReducerResult::effect(n),
        Msg::Loaded => {
            state.count += 1;
            ReducerResult::changed()
        }
        Msg::Quit => ReducerResult::unchanged(),
    }
}
async fn run(bytes: usize, capacity: usize, mode: &str) {
    const N: usize = 256;
    let mut samples = Vec::new();
    for sample in 0..10 {
        let collector = DebugCollector::new(json!(null), capacity);
        collector.set_enabled(mode == "collecting");
        let mut store = Store::new(
            State {
                count: 0,
                data: "s".repeat(bytes),
            },
            reduce,
        );
        if mode != "unobserved" {
            store = store.with_observer(collector.observer());
        }
        let mut runtime = Runtime::from_store(store)
            .with_event_source(|_, _| tokio::spawn(std::future::pending()));
        let tx = runtime.action_tx();
        let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
        for n in 0..N {
            runtime.enqueue(Msg::Fetch(n)).unwrap();
        }
        let start = Instant::now();
        runtime
            .run_with_effects(
                &mut terminal,
                |_, _, state, _| {
                    if state.count == N {
                        tx.try_send(Msg::Quit).unwrap();
                    }
                },
                |_, _| Vec::<Msg>::new(),
                |action| matches!(action, Msg::Quit),
                |n, ctx| {
                    ctx.tasks()
                        .spawn(format!("fetch-{n}"), async { Msg::Loaded });
                },
            )
            .await
            .unwrap();
        let elapsed = start.elapsed().as_secs_f64() * 1e9 / N as f64;
        assert_eq!(runtime.state().count, N);
        assert!(collector.records().len() <= capacity);
        black_box(runtime.state());
        if sample > 0 {
            samples.push(elapsed);
        }
    }
    samples.sort_by(f64::total_cmp);
    println!(
        "state={bytes} capacity={capacity} mode={mode}: ns/chain median={:.2} min={:.2} max={:.2}",
        samples[4], samples[0], samples[8]
    );
}
fn main() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    println!("one current-thread worker; 256 in-flight chains; warmup + nine samples; setup outside timer");
    runtime.block_on(async {
        for bytes in [0, 4096, 65536] {
            for capacity in [64, 1024] {
                for mode in ["unobserved", "disabled", "collecting"] {
                    run(bytes, capacity, mode).await;
                }
            }
        }
    });
}
