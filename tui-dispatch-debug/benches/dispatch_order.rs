//! Real-loop mixed external and managed task delivery, with optional stepping.
#[cfg(unix)]
mod unix {
    use ratatui::{backend::TestBackend, layout::Rect, Frame, Terminal};
    use serde::Serialize;
    use serde_json::json;
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        hint::black_box,
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
            Arc,
        },
        time::{Duration, Instant},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
        sync::Notify,
    };
    use tui_dispatch_core::{
        runtime::{DebugAdapter, ProcessingCommand},
        Action, EventKind, ReducerResult, RenderContext, Runtime, RuntimeActionSender, Store,
    };
    use tui_dispatch_debug::{
        observe::{DebugCollector, DebugStoreExt},
        transport::{DebugClient, DebugServer},
    };

    struct CountingAllocator;
    static TRACK: AtomicBool = AtomicBool::new(false);
    static ALLOCS: AtomicUsize = AtomicUsize::new(0);
    static BYTES: AtomicUsize = AtomicUsize::new(0);

    // SAFETY: each operation forwards the original arguments to System.
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let ptr = unsafe { System.alloc(layout) };
            if TRACK.load(Relaxed) && !ptr.is_null() {
                ALLOCS.fetch_add(1, Relaxed);
                BYTES.fetch_add(layout.size(), Relaxed);
            }
            ptr
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) };
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            let ptr = unsafe { System.realloc(ptr, layout, size) };
            if TRACK.load(Relaxed) && !ptr.is_null() {
                ALLOCS.fetch_add(1, Relaxed);
                BYTES.fetch_add(size, Relaxed);
            }
            ptr
        }
    }

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    #[derive(Clone, Debug, Serialize)]
    enum Msg {
        Fetch,
        External(#[serde(skip)] Instant),
        Loaded(#[serde(skip)] Instant),
        Quit,
    }

    impl Action for Msg {
        fn name(&self) -> &'static str {
            match self {
                Self::Fetch => "Fetch",
                Self::External(_) => "External",
                Self::Loaded(_) => "Loaded",
                Self::Quit => "Quit",
            }
        }
    }

    #[derive(Serialize)]
    struct State {
        count: usize,
        data: String,
    }

    fn reduce(state: &mut State, action: Msg) -> ReducerResult<()> {
        match action {
            Msg::Fetch => ReducerResult::effect(()),
            Msg::External(_) | Msg::Loaded(_) => {
                state.count += 1;
                ReducerResult::unchanged()
            }
            Msg::Quit => ReducerResult::unchanged(),
        }
    }

    struct Stepper(Arc<Notify>);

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
            _: &RuntimeActionSender<Msg>,
        ) -> Option<bool> {
            None
        }

        fn log_action(&mut self, _: &Msg) {}

        fn is_enabled(&self) -> bool {
            false
        }

        fn control_notify(&self) -> Option<Arc<Notify>> {
            Some(self.0.clone())
        }

        fn take_processing_command(&mut self) -> Option<ProcessingCommand<State, Msg>> {
            Some(ProcessingCommand::Step)
        }
    }

    async fn slow_snapshot(path: &str) -> UnixStream {
        let mut stream = UnixStream::connect(path).await.unwrap();
        let hello = br#"{"versions":[1]}"#;
        stream.write_u8(0).await.unwrap();
        stream.write_u32(hello.len() as u32).await.unwrap();
        stream.write_all(hello).await.unwrap();
        let len = stream.read_u32().await.unwrap() as usize;
        stream.read_exact(&mut vec![0; len]).await.unwrap();
        stream.write_u8(1).await.unwrap();
        // Leave the (large) reply body unread.
        assert!(stream.read_u32().await.unwrap() > 256 * 1024);
        stream
    }

    async fn sample(pairs: usize, mode: &str, stepped: bool, track: bool) -> [f64; 7] {
        const HISTORY: usize = 128;
        let collector = DebugCollector::new(json!(null), HISTORY);
        collector.set_enabled(mode != "disabled");
        let state = State {
            count: 0,
            data: "s".repeat(4096),
        };
        let mut store = Store::new(state, reduce).with_observer(collector.observer());
        for _ in 0..HISTORY {
            store.dispatch(Msg::External(Instant::now()));
        }
        store.state_mut().count = 0;

        let mut runtime = Runtime::from_store(store)
            .with_event_source(|_, _| tokio::spawn(std::future::pending()));
        let step_wakeup = stepped.then(|| Arc::new(Notify::new()));
        if let Some(wakeup) = &step_wakeup {
            runtime = runtime.with_debug(Stepper(wakeup.clone()));
        }
        let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
        let sender = runtime.action_tx();
        let path = format!("/tmp/td-fifo-{}.sock", std::process::id());
        let server = if matches!(mode, "reader" | "slow") {
            Some(DebugServer::bind(&path, collector.clone()).await.unwrap())
        } else {
            None
        };
        let slow = if mode == "slow" {
            Some(slow_snapshot(&path).await)
        } else {
            None
        };
        let reader = if mode == "reader" {
            let mut client = DebugClient::connect(&path).await.unwrap();
            let update = client.updates(None).await.unwrap();
            Some(tokio::spawn(async move {
                let mut cursor = update.history.cursor();
                loop {
                    let update = client.updates(Some(&cursor)).await.unwrap();
                    cursor = update.history.cursor();
                    black_box(update);
                }
            }))
        } else {
            None
        };
        let mut external = Vec::with_capacity(pairs);
        let mut loaded = Vec::with_capacity(pairs);
        runtime.enqueue(Msg::Fetch).unwrap();
        ALLOCS.store(0, Relaxed);
        BYTES.store(0, Relaxed);
        TRACK.store(track, Relaxed);
        let start = Instant::now();
        tokio::time::timeout(
            Duration::from_secs(5),
            runtime.run_with_effects(
                &mut terminal,
                |_, _, _, _| {},
                |_, _| None::<Msg>,
                |action| {
                    match action {
                        Msg::External(admitted) => {
                            external.push(admitted.elapsed().as_secs_f64() * 1e6)
                        }
                        Msg::Loaded(admitted) => {
                            loaded.push(admitted.elapsed().as_secs_f64() * 1e6)
                        }
                        Msg::Quit => return true,
                        Msg::Fetch => {}
                    }
                    if external.len() + loaded.len() == pairs * 2 {
                        sender.try_send(Msg::Quit).unwrap();
                    }
                    false
                },
                |(), ctx| {
                    for i in 0..pairs {
                        let sender = sender.clone();
                        let wakeup = step_wakeup.clone();
                        ctx.tasks().spawn(format!("fetch-{i}"), async move {
                            sender.try_send(Msg::External(Instant::now())).unwrap();
                            if let Some(wakeup) = wakeup {
                                wakeup.notify_one();
                            }
                            Msg::Loaded(Instant::now())
                        });
                    }
                },
            ),
        )
        .await
        .unwrap()
        .unwrap();
        let elapsed = start.elapsed().as_secs_f64();
        TRACK.store(false, Relaxed);
        let roots = (pairs * 2) as f64;
        let allocations = ALLOCS.load(Relaxed) as f64 / roots;
        let bytes = BYTES.load(Relaxed) as f64 / roots;

        if let Some(reader) = reader {
            reader.abort();
            let _ = reader.await;
        }
        drop(slow);
        if let Some(server) = server {
            server.shutdown().await.unwrap();
        }
        assert_eq!(runtime.state().count, pairs * 2);
        assert_eq!(external.len(), pairs);
        assert_eq!(loaded.len(), pairs);
        external.sort_by(f64::total_cmp);
        loaded.sort_by(f64::total_cmp);
        let p95 = pairs * 95 / 100;
        let p99 = pairs * 99 / 100;
        [
            roots / elapsed,
            external[p95],
            external[p99],
            loaded[p95],
            loaded[p99],
            allocations,
            bytes,
        ]
    }

    pub fn run() {
        println!(
            "4 KiB state, 128-record history, 1x1 backend, current-thread Tokio, testing-time={}",
            cfg!(feature = "testing-time")
        );
        println!("one warmup, nine timed batches, three separate allocation batches");
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        executor.block_on(async {
            for pairs in [32, 256] {
                for mode in ["disabled", "collector", "reader", "slow"] {
                    for stepped in [false, true] {
                        sample(pairs, mode, stepped, false).await;
                        let mut samples = Vec::new();
                        for i in 0..12 {
                            samples.push(sample(pairs, mode, stepped, i >= 9).await);
                        }
                        let names = [
                            "roots/s",
                            "ext_p95_us",
                            "ext_p99_us",
                            "task_p95_us",
                            "task_p99_us",
                            "allocs/root",
                            "bytes/root",
                        ];
                        print!("pairs={pairs} mode={mode} stepped={stepped}");
                        for (column, name) in names.into_iter().enumerate() {
                            let range = if column < 5 { 0..9 } else { 9..12 };
                            let mut sorted: Vec<_> =
                                samples[range].iter().map(|s| s[column]).collect();
                            sorted.sort_by(f64::total_cmp);
                            print!(
                                " {name}={:.2}[{:.2},{:.2}]",
                                sorted[sorted.len() / 2],
                                sorted[0],
                                sorted[sorted.len() - 1]
                            );
                        }
                        println!();
                    }
                }
            }
        });
    }
}

fn main() {
    #[cfg(unix)]
    unix::run();
}
