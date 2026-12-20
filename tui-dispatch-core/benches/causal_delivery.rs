//! Real-loop mixed external and task delivery, with debug compiled out or unobserved.
use ratatui::{backend::TestBackend, Terminal};
use std::time::Instant;
use tui_dispatch_core::{Action, ReducerResult, Runtime};

#[derive(Clone, Debug)]
enum Msg {
    Fetch(usize),
    External,
    Loaded,
    Quit,
}
impl Action for Msg {
    fn name(&self) -> &'static str {
        match self {
            Self::Fetch(_) => "Fetch",
            Self::External => "External",
            Self::Loaded => "Loaded",
            Self::Quit => "Quit",
        }
    }
}
fn reduce(state: &mut usize, action: Msg) -> ReducerResult<usize> {
    match action {
        Msg::Fetch(n) => ReducerResult::effect(n),
        Msg::External | Msg::Loaded => {
            *state += 1;
            ReducerResult::changed()
        }
        Msg::Quit => ReducerResult::unchanged(),
    }
}
fn main() {
    let mixed = std::env::args().any(|arg| arg == "--mixed");
    let samples_per_size = if mixed { 99 } else { 9 };
    println!(
        "debug={} testing-time={} mixed={mixed}; one warmup + {samples_per_size} samples; setup outside timer",
        cfg!(feature = "debug"),
        cfg!(feature = "testing-time")
    );
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    executor.block_on(async {
        for count in [32, 256, 1024] {
            let total_roots = if mixed { count * 2 } else { count };
            let mut samples = Vec::new();
            for sample in 0..=samples_per_size {
                let mut runtime = Runtime::new(0, reduce)
                    .with_event_source(|_, _| tokio::spawn(std::future::pending()));
                let tx = runtime.action_tx();
                let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
                for n in 0..count {
                    runtime.enqueue(Msg::Fetch(n)).unwrap();
                }
                let start = Instant::now();
                runtime
                    .run_with_effects(
                        &mut terminal,
                        |_, _, state, _| {
                            if *state == total_roots {
                                tx.try_send(Msg::Quit).unwrap();
                            }
                        },
                        |_, _| Vec::<Msg>::new(),
                        |action| matches!(action, Msg::Quit),
                        |n, ctx| {
                            let key = format!("fetch-{n}");
                            if mixed {
                                let tx = tx.clone();
                                ctx.tasks().spawn(key, async move {
                                    tx.try_send(Msg::External).unwrap();
                                    Msg::Loaded
                                });
                            } else {
                                ctx.tasks().spawn(key, async { Msg::Loaded });
                            }
                        },
                    )
                    .await
                    .unwrap();
                let elapsed = start.elapsed().as_secs_f64() * 1e9 / count as f64;
                assert_eq!(*runtime.state(), total_roots);
                if sample > 0 {
                    samples.push(elapsed);
                }
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "inflight={count}: ns/chain median={:.2} min={:.2} max={:.2}",
                samples[samples.len() / 2],
                samples[0],
                samples[samples.len() - 1]
            );
        }
    });
}
