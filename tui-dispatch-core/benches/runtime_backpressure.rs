//! Release-mode throughput and pause costs in the production runtime loops.
use std::{hint::black_box, time::Instant};

use ratatui::{backend::TestBackend, Terminal};
use tokio_stream::StreamExt;
use tui_dispatch_core::{testing::key, Action, ActionSendError, RawEvent, ReducerResult, Runtime};

const SAMPLES: usize = 9;
const STREAM_ITEMS: usize = 8_192;
const TASKS: usize = 1_024;
#[cfg(feature = "debug")]
const PAUSED_ITEMS: usize = 2_048;
const PAYLOAD_BYTES: usize = 1_024;

#[derive(Clone, Debug)]
struct Item(Box<[u8; PAYLOAD_BYTES]>);

impl Item {
    fn new(value: usize) -> Self {
        Self(Box::new([value as u8; PAYLOAD_BYTES]))
    }
}

impl Action for Item {
    fn name(&self) -> &'static str {
        "item"
    }
}

fn reduce(state: &mut usize, item: Item) -> ReducerResult {
    black_box(item.0);
    *state += 1;
    // Exclude drawing from the throughput measurement.
    ReducerResult::unchanged()
}

fn runtime(capacity: Option<usize>) -> Runtime<usize, Item> {
    let runtime =
        Runtime::new(0, reduce).with_event_source(|_, _| tokio::spawn(std::future::pending()));
    match capacity {
        Some(capacity) => runtime.with_action_capacity(capacity),
        None => runtime,
    }
}

async fn throughput(capacity: Option<usize>, stream: bool) -> f64 {
    let mut runtime = runtime(capacity);
    let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
    let count = if stream {
        runtime
            .subscriptions()
            .stream("stream", tokio_stream::iter(0..STREAM_ITEMS).map(Item::new));
        STREAM_ITEMS
    } else {
        for n in 0..TASKS {
            runtime
                .tasks()
                .spawn(format!("task-{n}"), async move { Item::new(n) });
        }
        TASKS
    };
    let mut received = 0;
    let start = Instant::now();
    runtime
        .run(
            &mut terminal,
            |_, _, _, _| {},
            |_, _| None::<Item>,
            |_| {
                received += 1;
                received == count
            },
        )
        .await
        .unwrap();
    assert_eq!(*runtime.state(), count - 1);
    start.elapsed().as_nanos() as f64 / count as f64
}

fn measure(label: &str, capacity: Option<usize>, mut sample: impl FnMut() -> f64) {
    black_box(sample());
    let mut samples: Vec<_> = (0..SAMPLES).map(|_| sample()).collect();
    samples.sort_by(f64::total_cmp);
    println!(
        "{label:20} capacity={capacity:9} min_ns={:9.1} median_ns={:9.1} max_ns={:9.1}",
        samples[0],
        samples[SAMPLES / 2],
        samples[SAMPLES - 1],
        capacity = capacity.map_or_else(|| "unbounded".into(), |n| n.to_string()),
    );
}

#[derive(Clone, Debug)]
struct Delivery(Instant);

impl Action for Delivery {
    fn name(&self) -> &'static str {
        "delivery"
    }
}

fn delivery_runtime(capacity: Option<usize>) -> Runtime<(), Delivery> {
    let runtime = Runtime::new((), |_, _| ReducerResult::unchanged());
    match capacity {
        Some(capacity) => runtime.with_action_capacity(capacity),
        None => runtime,
    }
}

async fn measure_delivery(
    mut runtime: Runtime<(), Delivery>,
    inputs_per_event: usize,
) -> (f64, f64) {
    let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
    let mut latencies = Vec::with_capacity(STREAM_ITEMS);
    let start = Instant::now();
    runtime
        .run(
            &mut terminal,
            |_, _, _, _| {},
            |_, _| vec![Delivery(Instant::now()); inputs_per_event],
            |action| {
                latencies.push(action.0.elapsed().as_nanos());
                latencies.len() == STREAM_ITEMS
            },
        )
        .await
        .unwrap();
    let ns_per_root = start.elapsed().as_nanos() as f64 / STREAM_ITEMS as f64;
    latencies.sort_unstable();
    let p99 = latencies[(STREAM_ITEMS * 99).div_ceil(100) - 1] as f64;
    (ns_per_root, p99)
}

async fn external_delivery(capacity: Option<usize>, try_first: bool) -> (f64, f64) {
    let runtime =
        delivery_runtime(capacity).with_event_source(|_, _| tokio::spawn(std::future::pending()));
    let tx = runtime.action_tx();
    let producer = tokio::spawn(async move {
        for _ in 0..STREAM_ITEMS {
            let action = Delivery(Instant::now());
            let pending = if try_first {
                match tx.try_send(action) {
                    Ok(()) => continue,
                    Err(ActionSendError::Full(action)) => action,
                    Err(error) => panic!("unexpected rejection: {error}"),
                }
            } else {
                action
            };
            tx.send(pending).await.unwrap();
        }
    });
    let sample = measure_delivery(runtime, 0).await;
    producer.await.unwrap();
    sample
}

async fn rejected_input(capacity: Option<usize>) -> (f64, f64) {
    use std::{cell::Cell, rc::Rc};

    let rejected = Rc::new(Cell::new(0));
    let reported = rejected.clone();
    let enter = key("enter");
    let runtime = delivery_runtime(capacity)
        .with_event_send_error_handler(move |error| {
            assert!(matches!(error, ActionSendError::Full(_)));
            reported.set(reported.get() + 1);
        })
        .with_event_source(move |tx, _| {
            for _ in 0..STREAM_ITEMS {
                tx.send(RawEvent::Key(enter)).unwrap();
            }
            tokio::spawn(std::future::pending())
        });
    let sample = measure_delivery(runtime, 2).await;
    assert_eq!(
        rejected.get(),
        if capacity.is_some() { STREAM_ITEMS } else { 0 }
    );
    sample
}

fn measure_delivery_samples(
    label: &str,
    capacity: Option<usize>,
    mut trial: impl FnMut() -> (f64, f64),
) {
    black_box(trial());
    let samples: Vec<_> = (0..SAMPLES).map(|_| trial()).collect();
    let mut throughput = samples.iter().map(|sample| sample.0).collect::<Vec<_>>();
    let mut p99 = samples.iter().map(|sample| sample.1).collect::<Vec<_>>();
    throughput.sort_by(f64::total_cmp);
    p99.sort_by(f64::total_cmp);
    println!(
        "{label:20} capacity={capacity:?} ns/root={:.1}/{:.1}/{:.1} p99_ns={:.0}/{:.0}/{:.0}",
        throughput[0],
        throughput[SAMPLES / 2],
        throughput[SAMPLES - 1],
        p99[0],
        p99[SAMPLES / 2],
        p99[SAMPLES - 1],
    );
}

fn main() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    println!(
        "debug={} testing-time={} samples={SAMPLES} payload_bytes={PAYLOAD_BYTES}",
        cfg!(feature = "debug"),
        cfg!(feature = "testing-time"),
    );
    for capacity in [None, Some(1), Some(16), Some(256)] {
        measure("stream ns/item", capacity, || {
            rt.block_on(throughput(capacity, true))
        });
        measure("task ns/item", capacity, || {
            rt.block_on(throughput(capacity, false))
        });
        for (label, try_first) in [("wait", false), ("try then wait", true)] {
            measure_delivery_samples(label, capacity, || {
                rt.block_on(external_delivery(capacity, try_first))
            });
        }
        #[cfg(feature = "debug")]
        paused::measure_control(&rt, capacity);
    }
    for capacity in [None, Some(1)] {
        measure_delivery_samples("two actions per key", capacity, || {
            rt.block_on(rejected_input(capacity))
        });
    }
}

#[cfg(feature = "debug")]
mod paused {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        future::{poll_fn, Future},
        pin::Pin,
        rc::Rc,
        sync::{
            atomic::{AtomicUsize, Ordering::Relaxed},
            Arc,
        },
        task::{Context, Poll, Wake, Waker},
        time::Duration,
    };
    use tokio::sync::Notify;
    use tui_dispatch_core::{
        runtime::{DebugAdapter, ProcessingCommand, ProcessingCommand::*},
        EventKind, Frame, Rect, RenderContext, RuntimeActionSender,
    };

    type Command = ProcessingCommand<usize, Item>;

    struct Controls {
        command: Rc<RefCell<Option<Command>>>,
        wake: Arc<Notify>,
    }

    impl DebugAdapter<usize, Item> for Controls {
        fn render(
            &mut self,
            frame: &mut Frame,
            state: &usize,
            ctx: RenderContext,
            render: &mut dyn FnMut(&mut Frame, Rect, &usize, RenderContext),
        ) {
            render(frame, frame.area(), state, ctx);
        }
        fn handle_event(
            &mut self,
            _: &EventKind,
            _: &usize,
            _: &RuntimeActionSender<Item>,
        ) -> Option<bool> {
            None
        }
        fn log_action(&mut self, _: &Item) {}
        fn is_enabled(&self) -> bool {
            false
        }
        fn control_notify(&self) -> Option<Arc<Notify>> {
            Some(self.wake.clone())
        }
        fn take_processing_command(&mut self) -> Option<Command> {
            self.command.borrow_mut().take()
        }
    }

    struct CountingWake {
        parent: Waker,
        wakes: Arc<AtomicUsize>,
    }
    impl Wake for CountingWake {
        fn wake(self: Arc<Self>) {
            self.wakes.fetch_add(1, Relaxed);
            self.parent.wake_by_ref();
        }
    }

    async fn poll_once<P: Future>(mut run: Pin<&mut P>, wakes: &Arc<AtomicUsize>) {
        poll_fn(|cx| {
            let waker = Waker::from(Arc::new(CountingWake {
                parent: cx.waker().clone(),
                wakes: wakes.clone(),
            }));
            assert!(run
                .as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending());
            Poll::Ready(())
        })
        .await;
    }

    struct Sample {
        step_ns: f64,
        resume_ns: f64,
        cancel_ns: f64,
        held_payload_bytes: usize,
        idle_wakes: usize,
    }

    async fn run_trial(capacity: Option<usize>, cancel: bool) -> Sample {
        let command = Rc::new(RefCell::new(None));
        let wake = Arc::new(Notify::new());
        let mut runtime = runtime(capacity).with_debug(Controls {
            command: command.clone(),
            wake: wake.clone(),
        });
        runtime.debug_command(PauseProcessing).unwrap();
        let produced = Arc::new(AtomicUsize::new(0));
        let observed = produced.clone();
        runtime.subscriptions().stream(
            "paused",
            tokio_stream::iter(0..PAUSED_ITEMS).map(move |n| {
                observed.fetch_add(1, Relaxed);
                Item::new(n)
            }),
        );
        let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
        let received = Cell::new(0);
        let wakes = Arc::new(AtomicUsize::new(0));
        let mut run = Box::pin(runtime.run(
            &mut terminal,
            |_, _, _, _| {},
            |_, _| None::<Item>,
            |_| {
                let next = received.get() + 1;
                received.set(next);
                next == PAUSED_ITEMS
            },
        ));
        poll_once(run.as_mut(), &wakes).await;

        let expected = capacity.map_or(PAUSED_ITEMS, |n| n + 1);
        while produced.load(Relaxed) < expected {
            tokio::task::yield_now().await;
        }
        let before_idle = wakes.load(Relaxed);
        tokio::time::sleep(Duration::from_millis(1)).await;
        let idle_wakes = wakes.load(Relaxed) - before_idle;
        let held_payload_bytes = produced.load(Relaxed) * PAYLOAD_BYTES;
        assert_eq!(produced.load(Relaxed), expected);
        assert_eq!(received.get(), 0);

        let mut sample = Sample {
            step_ns: 0.0,
            resume_ns: 0.0,
            cancel_ns: 0.0,
            held_payload_bytes,
            idle_wakes,
        };
        if cancel {
            let start = Instant::now();
            drop(run);
            while Arc::strong_count(&produced) != 1 {
                tokio::task::yield_now().await;
            }
            sample.cancel_ns = start.elapsed().as_nanos() as f64;
        } else {
            let start = Instant::now();
            command.replace(Some(Step));
            wake.notify_one();
            poll_once(run.as_mut(), &wakes).await;
            sample.step_ns = start.elapsed().as_nanos() as f64;
            assert_eq!(received.get(), 1);

            let start = Instant::now();
            command.replace(Some(ResumeProcessing));
            wake.notify_one();
            run.await.unwrap();
            sample.resume_ns = start.elapsed().as_nanos() as f64 / (PAUSED_ITEMS - 1) as f64;
            assert_eq!(received.get(), PAUSED_ITEMS);
        }
        sample
    }

    pub(super) fn measure_control(rt: &tokio::runtime::Runtime, capacity: Option<usize>) {
        let run = |cancel| {
            rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(2), run_trial(capacity, cancel))
                    .await
                    .unwrap()
            })
        };
        let first = run(false);
        println!(
            "paused capacity={capacity:?} held_payload_bytes={} idle_runtime_wakes={}",
            first.held_payload_bytes, first.idle_wakes
        );
        let samples: Vec<_> = (0..=SAMPLES).map(|_| run(false)).collect();
        let mut steps = samples.iter().map(|sample| sample.step_ns);
        measure("step ns", capacity, || steps.next().unwrap());
        let mut resumes = samples.iter().map(|sample| sample.resume_ns);
        measure("resume ns/item", capacity, || resumes.next().unwrap());
        measure("cancel ns", capacity, || run(true).cancel_ns);
    }
}
