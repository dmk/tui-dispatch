//! Minimal real-loop task delivery baseline, with debug compiled out or unobserved.
use ratatui::{backend::TestBackend, Terminal};
use std::time::Instant;
use tui_dispatch_core::{Action, ReducerResult, Runtime};

#[derive(Clone, Debug)]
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
fn reduce(state: &mut usize, action: Msg) -> ReducerResult<usize> {
    match action {
        Msg::Fetch(n) => ReducerResult::effect(n),
        Msg::Loaded => {
            *state += 1;
            ReducerResult::changed()
        }
        Msg::Quit => ReducerResult::unchanged(),
    }
}
fn main() {
    println!(
        "debug={} testing-time={}; warmup + nine samples; setup outside timer",
        cfg!(feature = "debug"),
        cfg!(feature = "testing-time")
    );
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    executor.block_on(async {
        for count in [32, 256, 1024] {
            let mut samples = Vec::new();
            for sample in 0..10 {
                let mut runtime = Runtime::new(0, reduce)
                    .with_event_source(|_, _| tokio::spawn(std::future::pending()));
                let tx = runtime.action_tx();
                let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
                for n in 0..count {
                    runtime.enqueue(Msg::Fetch(n));
                }
                let start = Instant::now();
                runtime
                    .run_with_effects(
                        &mut terminal,
                        |_, _, state, _| {
                            if *state == count {
                                tx.send(Msg::Quit).unwrap();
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
                let elapsed = start.elapsed().as_secs_f64() * 1e9 / count as f64;
                assert_eq!(*runtime.state(), count);
                if sample > 0 {
                    samples.push(elapsed);
                }
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "inflight={count}: ns/chain median={:.2} min={:.2} max={:.2}",
                samples[4], samples[0], samples[8]
            );
        }
    });
}
