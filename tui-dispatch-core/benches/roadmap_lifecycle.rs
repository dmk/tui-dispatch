//! Item 01: completion throughput/latency, pause contention, and owned-work cleanup.
#![allow(unexpected_cfgs)]
mod retrospective_support;
use ratatui::{
    backend::{Backend, CrosstermBackend, TestBackend},
    layout::Rect,
    Terminal, TerminalOptions, Viewport,
};
use retrospective_support::{emit, finish_drops, percentiles, SAMPLES};
use serde_json::json;
use std::{
    future::{poll_fn, Future},
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        Arc,
    },
    task::Poll,
    time::{Duration, Instant},
};
use tui_dispatch_core::{Action, EventOutcome, PollerConfig, ReducerResult, Runtime, TaskManager};

#[derive(Clone, Debug)]
enum Completion {
    Done(Instant),
    Quit,
}
impl Action for Completion {
    fn name(&self) -> &'static str {
        "Completion"
    }
}
fn reduce(_: &mut (), _: Completion) -> ReducerResult {
    ReducerResult::unchanged()
}

async fn delivery(workers: usize, sample: usize) {
    const N: usize = 8192;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut tasks = TaskManager::new(tx);
    let mut latency = Vec::with_capacity(N);
    let start = Instant::now();
    for _ in 0..N / 64 {
        for key in 0..64 {
            tasks.spawn(format!("task-{key}"), async {
                Completion::Done(Instant::now())
            });
        }
        for _ in 0..64 {
            let Completion::Done(then) = rx.recv().await.unwrap() else {
                unreachable!()
            };
            latency.push(then.elapsed().as_nanos());
        }
    }
    let elapsed = start.elapsed().as_nanos();
    while !tasks.is_empty() {
        tokio::task::yield_now().await;
    }
    emit(
        &format!("delivery,workers={workers}"),
        N,
        sample,
        elapsed,
        N,
        percentiles(&mut latency),
    );
}

async fn contention(sample: usize) {
    const N: usize = 1024;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut tasks = TaskManager::new(tx.clone());
    let final_tx = tx.clone();
    let gate = Arc::new(tokio::sync::Barrier::new(N + 1));
    for i in 0..N {
        let gate = gate.clone();
        tasks.spawn(format!("task-{i}"), async move {
            gate.wait().await;
            Completion::Done(Instant::now())
        });
    }
    let stop = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicBool::new(false));
    let pause = tasks.pause_handle();
    let thread = {
        let stop = stop.clone();
        let active = active.clone();
        std::thread::spawn(move || {
            let mut cycles = 0;
            while !active.load(SeqCst) {
                std::thread::yield_now();
            }
            while !stop.load(SeqCst) {
                pause.pause();
                for action in pause.resume() {
                    tx.send(action).unwrap();
                }
                cycles += 1;
                std::thread::yield_now();
            }
            cycles
        })
    };
    let start = Instant::now();
    active.store(true, SeqCst);
    gate.wait().await;
    let controller = async {
        while !tasks.is_empty() {
            tokio::task::yield_now().await;
        }
        stop.store(true, SeqCst);
        let cycles = thread.join().unwrap();
        // Drain after producers finish too: the known pre-fix race can strand a
        // completion behind a resume. Benchmarking it must neither hang nor lose it.
        let stranded = tasks.resume();
        let final_drain = stranded.len();
        for action in stranded {
            final_tx.send(action).unwrap();
        }
        (cycles, final_drain)
    };
    let receiver = async {
        let mut latency = Vec::with_capacity(N);
        for _ in 0..N {
            let Completion::Done(then) = rx.recv().await.unwrap() else {
                unreachable!()
            };
            latency.push(then.elapsed().as_nanos());
        }
        latency
    };
    let ((cycles, final_drain), mut latency) = tokio::join!(controller, receiver);
    let elapsed = start.elapsed().as_nanos();
    let mut extra = percentiles(&mut latency);
    extra["pause_cycles"] = json!(cycles);
    extra["final_drain"] = json!(final_drain);
    emit("pause_contention,workers=4", N, sample, elapsed, N, extra);
    assert!(rx.try_recv().is_err());
}

struct Owner(Arc<AtomicUsize>);
impl Owner {
    fn new(live: &Arc<AtomicUsize>) -> Self {
        live.fetch_add(1, SeqCst);
        Self(live.clone())
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}
struct PendingStream(#[allow(dead_code)] Owner);
impl tokio_stream::Stream for PendingStream {
    type Item = Completion;
    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> Poll<Option<Completion>> {
        Poll::Pending
    }
}
struct BrokenWriter;
impl Write for BrokenWriter {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}
async fn cleanup<B: Backend>(n: usize, sample: usize, exit: &str, mut terminal: Terminal<B>)
where
    B::Error: Send + Sync + 'static,
{
    let live = Arc::new(AtomicUsize::new(0));
    let mut runtime = Runtime::new((), reduce).with_event_poller(PollerConfig {
        poll_timeout: Duration::ZERO,
        loop_sleep: Duration::from_secs(60),
    });
    for i in 0..n {
        let owner = Owner::new(&live);
        runtime.tasks().spawn(format!("task-{i}"), async move {
            let _owner = owner;
            std::future::pending::<Completion>().await
        });
        runtime
            .subscriptions()
            .stream(format!("stream-{i}"), PendingStream(Owner::new(&live)));
    }
    let tx = runtime.action_tx();
    let (elapsed, exit_start) = {
        let mut running = Box::pin(runtime.run(
            &mut terminal,
            |_, _, _, _| {},
            |_, _| EventOutcome::ignored(),
            |a| matches!(a, Completion::Quit),
        ));
        let first = Instant::now();
        let initial = poll_fn(|cx| Poll::Ready(running.as_mut().poll(cx))).await;
        if exit == "render_error" {
            assert!(matches!(initial, Poll::Ready(Err(_))));
            (first.elapsed().as_nanos(), first)
        } else {
            assert!(initial.is_pending());
            let start = Instant::now();
            if exit == "quit" {
                tx.try_send(Completion::Quit).unwrap();
                running.as_mut().await.unwrap();
            }
            // Cancellation starts here, after the initial render has parked.
            drop(running);
            (start.elapsed().as_nanos(), start)
        }
    };
    let destruction_ns = if exit == "quit" || !cfg!(retrospective_legacy_cleanup) {
        finish_drops(&live).await;
        Some(exit_start.elapsed().as_nanos())
    } else {
        None
    };
    let retained = live.load(SeqCst);
    #[cfg(retrospective_legacy_cleanup)]
    assert_eq!(retained, if exit == "quit" { 0 } else { n * 2 });
    #[cfg(not(retrospective_legacy_cleanup))]
    assert_eq!(live.load(SeqCst), 0);
    let reap = Instant::now();
    drop(runtime); // Required fallback on the historical error/cancellation paths.
    finish_drops(&live).await;
    emit(
        &format!("cleanup,{exit}"),
        n,
        sample,
        elapsed,
        1,
        json!({"retained_after_exit":retained,"destruction_ns":destruction_ns,"owner_drop_reap_ns":reap.elapsed().as_nanos()}),
    );
}

fn main() {
    for workers in [1, 4] {
        let rt = if workers == 1 {
            retrospective_support::current_thread()
        } else {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(workers)
                .enable_all()
                .build()
                .unwrap()
        };
        for sample in 0..=SAMPLES {
            rt.block_on(delivery(workers, sample));
        }
        if workers == 4 {
            for sample in 0..=SAMPLES {
                rt.block_on(contention(sample));
            }
        }
    }
    retrospective_support::run(async {
        for n in [0, 64, 512] {
            for sample in 0..=SAMPLES {
                for exit in ["quit", "cancel"] {
                    cleanup(
                        n,
                        sample,
                        exit,
                        Terminal::new(TestBackend::new(20, 5)).unwrap(),
                    )
                    .await;
                }
                cleanup(
                    n,
                    sample,
                    "render_error",
                    Terminal::with_options(
                        CrosstermBackend::new(BrokenWriter),
                        TerminalOptions {
                            viewport: Viewport::Fixed(Rect::new(0, 0, 20, 5)),
                        },
                    )
                    .unwrap(),
                )
                .await;
            }
        }
    });
}
