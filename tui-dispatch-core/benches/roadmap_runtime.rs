//! Item 03: real-loop event latency/idle costs and managed-work/harness scaling.
#![allow(unexpected_cfgs)]
mod retrospective_support;
use ratatui::{backend::TestBackend, widgets::Paragraph, Terminal};
use retrospective_support::{cpu_ns, emit, percentiles, SAMPLES};
use serde_json::json;
use std::{
    cell::Cell,
    future::Future,
    pin::Pin,
    rc::Rc,
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc,
    },
    task::{Context, Poll, Wake, Waker},
    time::{Duration, Instant},
};
use tui_dispatch_core::{Action, EventKind, EventOutcome, RawEvent, ReducerResult, Runtime};

#[derive(Clone, Debug)]
enum Message {
    Input(Instant),
    Quit,
}
impl Action for Message {
    fn name(&self) -> &'static str {
        "Message"
    }
}
#[derive(Default)]
struct State {
    count: usize,
    reducer_latency: Vec<u128>,
}
fn reduce(state: &mut State, action: Message) -> ReducerResult {
    if let Message::Input(start) = action {
        state.reducer_latency.push(start.elapsed().as_nanos());
        state.count += 1;
        ReducerResult::changed()
    } else {
        ReducerResult::unchanged()
    }
}
type Probe = tokio::sync::oneshot::Sender<tokio::sync::mpsc::UnboundedSender<RawEvent>>;
fn source(runtime: Runtime<State, Message>, probe: Probe) -> Runtime<State, Message> {
    #[cfg(retrospective_legacy_source)]
    {
        tui_dispatch_core::__retrospective::set(probe);
        runtime
    }
    #[cfg(not(retrospective_legacy_source))]
    {
        let mut probe = Some(probe);
        runtime.with_event_source(move |tx, cancel| {
            probe.take().unwrap().send(tx).unwrap();
            tokio::spawn(async move {
                cancel.cancelled().await;
            })
        })
    }
}
async fn events(sample: usize) {
    const N: usize = 1024;
    let (probe, ready) = tokio::sync::oneshot::channel();
    let mut runtime = source(Runtime::new(State::default(), reduce), probe);
    let quit = runtime.action_tx();
    let start_cell = Rc::new(Cell::new(None));
    let mapped_start = start_cell.clone();
    let (ack, mut rendered) = tokio::sync::mpsc::unbounded_channel();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let mut last = 0;
    let running = runtime.run(
        &mut terminal,
        move |frame, area, state, _| {
            frame.render_widget(Paragraph::new(state.count.to_string()), area);
            if state.count != last {
                last = state.count;
                ack.send(()).unwrap();
            }
        },
        move |event, _| match event {
            EventKind::Key(_) => EventOutcome::action(Message::Input(mapped_start.get().unwrap())),
            _ => EventOutcome::ignored(),
        },
        |a| matches!(a, Message::Quit),
    );
    let driver = async {
        let tx = ready.await.unwrap();
        let key = tui_dispatch_core::testing::key("x");
        let mut latencies = Vec::with_capacity(N);
        let start = Instant::now();
        for _ in 0..N {
            let then = Instant::now();
            start_cell.set(Some(then));
            tx.send(RawEvent::Key(key)).unwrap();
            rendered.recv().await.unwrap();
            // The real loop flushes the backend synchronously before it yields
            // to this receiver. Includes receiver scheduling, excludes setup.
            latencies.push(then.elapsed().as_nanos());
        }
        let elapsed = start.elapsed().as_nanos();
        quit.try_send(Message::Quit).unwrap();
        (elapsed, latencies)
    };
    let (result, (elapsed, mut latency)) = tokio::join!(running, driver);
    result.unwrap();
    assert_eq!(runtime.state().count, N);
    emit(
        "event_to_render",
        N,
        sample,
        elapsed,
        N,
        percentiles(&mut latency),
    );
    let mut reducer_latency = runtime.state().reducer_latency.clone();
    let sum = reducer_latency.iter().sum();
    emit(
        "event_to_reducer",
        N,
        sample,
        sum,
        N,
        percentiles(&mut reducer_latency),
    );
}

struct CounterWake {
    count: Arc<AtomicUsize>,
    parent: Waker,
}
impl Wake for CounterWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.count.fetch_add(1, SeqCst);
        self.parent.wake_by_ref();
    }
}
struct Counted<F> {
    future: Pin<Box<F>>,
    polls: Arc<AtomicUsize>,
    wakes: Arc<AtomicUsize>,
}
impl<F: Future> Future for Counted<F> {
    type Output = F::Output;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.polls.fetch_add(1, SeqCst);
        let waker = Waker::from(Arc::new(CounterWake {
            count: self.wakes.clone(),
            parent: cx.waker().clone(),
        }));
        self.future.as_mut().poll(&mut Context::from_waker(&waker))
    }
}
async fn idle(sample: usize) {
    let (probe, ready) = tokio::sync::oneshot::channel();
    let mut runtime = source(Runtime::new(State::default(), reduce), probe);
    let quit = runtime.action_tx();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let polls = Arc::new(AtomicUsize::new(0));
    let wakes = Arc::new(AtomicUsize::new(0));
    let running = Counted {
        future: Box::pin(runtime.run(
            &mut terminal,
            |_, _, _, _| {},
            |_, _| EventOutcome::ignored(),
            |a| matches!(a, Message::Quit),
        )),
        polls: polls.clone(),
        wakes: wakes.clone(),
    };
    let driver = async {
        let _sender = ready.await.unwrap();
        let initial_polls = polls.load(SeqCst);
        let initial_wakes = wakes.load(SeqCst);
        let cpu = cpu_ns();
        let start = Instant::now();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let wall_ns = start.elapsed().as_nanos();
        let cpu_used = cpu_ns().zip(cpu).map(|(end, begin)| end - begin);
        let extra = json!({"cpu_ns":cpu_used,"wall_ns":wall_ns,"runtime_polls":polls.load(SeqCst)-initial_polls,"runtime_wakes":wakes.load(SeqCst)-initial_wakes});
        quit.try_send(Message::Quit).unwrap();
        (wall_ns, extra)
    };
    let (result, (elapsed, extra)) = tokio::join!(running, driver);
    result.unwrap();
    emit("idle", 100, sample, elapsed, 1, extra);
}

#[cfg(feature = "tasks")]
struct Work {
    remaining: usize,
}
#[cfg(feature = "tasks")]
impl Future for Work {
    type Output = Message;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Message> {
        if self.remaining == 0 {
            Poll::Ready(Message::Input(Instant::now()))
        } else {
            self.remaining -= 1;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}
#[cfg(feature = "tasks")]
async fn spawn_poll(steps: usize, sample: usize) {
    const N: usize = 1024;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut tasks = tui_dispatch_core::TaskManager::new(tx);
    let start = Instant::now();
    for _ in 0..N / 64 {
        for key in 0..64 {
            tasks.spawn(format!("task-{key}"), Work { remaining: steps });
        }
        for _ in 0..64 {
            std::hint::black_box(rx.recv().await.unwrap());
        }
    }
    let ns = start.elapsed().as_nanos();
    emit(
        &format!("spawn_poll,steps={steps}"),
        N,
        sample,
        ns,
        N,
        json!({"ns_per_poll":ns as f64 / (N*(steps+1)) as f64}),
    );
    while !tasks.is_empty() {
        tokio::task::yield_now().await;
    }
}

#[cfg(feature = "subscriptions")]
struct YieldStream {
    remaining: usize,
    yielded: bool,
}
#[cfg(feature = "subscriptions")]
impl tokio_stream::Stream for YieldStream {
    type Item = Message;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Message>> {
        if self.remaining == 0 {
            Poll::Ready(None)
        } else if self.yielded {
            self.yielded = false;
            self.remaining -= 1;
            Poll::Ready(Some(Message::Input(Instant::now())))
        } else {
            self.yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}
#[cfg(feature = "subscriptions")]
async fn streams(sample: usize) {
    const N: usize = 8192;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut streams = tui_dispatch_core::Subscriptions::new(tx);
    let start = Instant::now();
    streams.stream(
        "yielding",
        YieldStream {
            remaining: N,
            yielded: false,
        },
    );
    for _ in 0..N {
        std::hint::black_box(rx.recv().await.unwrap());
    }
    emit(
        "stream_poll",
        N,
        sample,
        start.elapsed().as_nanos(),
        N,
        json!({}),
    );
}

#[cfg(all(
    feature = "tasks",
    feature = "testing-time",
    not(retrospective_legacy_source)
))]
async fn harness(n: usize, sample: usize) {
    use tui_dispatch_core::testing::RuntimeTestHarness;
    let mut app =
        RuntimeTestHarness::from_runtime(Runtime::new(State::default(), reduce)).with_size(1, 1);
    app.run_until_idle().await;
    for i in 0..n {
        app.runtime_mut()
            .tasks()
            .spawn(format!("ready-{i}"), Work { remaining: 8 });
    }
    let start = Instant::now();
    app.run_until_idle().await;
    emit(
        "harness_runnable,steps=8",
        n,
        sample,
        start.elapsed().as_nanos(),
        1,
        json!({}),
    );
    assert_eq!(app.state().count, n);
    assert_eq!(app.active_task_count(), 0);
    for i in 0..n {
        app.runtime_mut()
            .tasks()
            .spawn(format!("sleeping-{i}"), async {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                Message::Input(Instant::now())
            });
    }
    app.run_until_idle().await; // Park timers; timed settling must not wait for them.
    let start = Instant::now();
    for _ in 0..128 {
        app.run_until_idle().await;
    }
    emit(
        "harness_sleeping_idle",
        n,
        sample,
        start.elapsed().as_nanos(),
        128,
        json!({"active_tasks":app.active_task_count()}),
    );
    assert_eq!(app.active_task_count(), n);
}
fn main() {
    retrospective_support::run(async {
        for sample in 0..=SAMPLES {
            events(sample).await;
            idle(sample).await;
        }
        #[cfg(feature = "tasks")]
        for steps in [0, 8, 64] {
            for sample in 0..=SAMPLES {
                spawn_poll(steps, sample).await;
            }
        }
        #[cfg(feature = "subscriptions")]
        for sample in 0..=SAMPLES {
            streams(sample).await;
        }
        #[cfg(all(
            feature = "tasks",
            feature = "testing-time",
            not(retrospective_legacy_source)
        ))]
        for n in [0, 64, 512] {
            for sample in 0..=SAMPLES {
                harness(n, sample).await;
            }
        }
    });
}
