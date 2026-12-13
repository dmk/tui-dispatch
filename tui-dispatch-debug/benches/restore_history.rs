//! Compare the cost of retaining a restored state with the first dispatch.
use serde::Serialize;
use serde_json::json;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    hint::black_box,
    sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed},
    time::Instant,
};
use tui_dispatch_core::{
    runtime::{ProcessingCommand, RestorePolicy},
    Action, ReducerResult, Runtime,
};
use tui_dispatch_debug::{
    debug::DebugInspector,
    observe::{DebugCollector, DebugRuntimeExt},
    records::DebugSnapshot,
};

struct MeasuringAllocator;
static MEASURE: AtomicBool = AtomicBool::new(false);
static LIVE_DELTA: AtomicIsize = AtomicIsize::new(0);
static PEAK_DELTA: AtomicIsize = AtomicIsize::new(0);

fn allocated(delta: isize) {
    if MEASURE.load(Relaxed) {
        let live = LIVE_DELTA.fetch_add(delta, Relaxed) + delta;
        PEAK_DELTA.fetch_max(live, Relaxed);
    }
}

// SAFETY: allocation operations forward unchanged layouts and pointers to System.
unsafe impl GlobalAlloc for MeasuringAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            allocated(layout.size() as isize);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        allocated(-(layout.size() as isize));
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let ptr = unsafe { System.realloc(ptr, layout, size) };
        if !ptr.is_null() {
            allocated(size as isize - layout.size() as isize);
        }
        ptr
    }
}

#[global_allocator]
static ALLOCATOR: MeasuringAllocator = MeasuringAllocator;

#[derive(Clone, Debug, Serialize)]
struct Add;

impl Action for Add {
    fn name(&self) -> &'static str {
        "Add"
    }
}

#[derive(Serialize)]
struct State {
    count: usize,
    data: String,
}

fn reduce(state: &mut State, _: Add) -> ReducerResult {
    state.count += 1;
    ReducerResult::changed()
}

fn restore(runtime: &mut Runtime<State, Add>, count: usize, data: &str) {
    runtime
        .debug_command(ProcessingCommand::Restore {
            state: State {
                count,
                data: data.into(),
            },
            policy: RestorePolicy::DiscardPendingAndCancelTasks,
        })
        .unwrap();
}

const CAPACITY: usize = 64;
const CYCLES: usize = 128;

fn prepared(data: &str, collector: Option<&DebugCollector>) -> Runtime<State, Add> {
    let mut runtime = Runtime::new(
        State {
            count: 0,
            data: data.into(),
        },
        reduce,
    );
    if let Some(collector) = collector {
        runtime = runtime.with_observer(collector.observer());
    }
    for _ in 0..CAPACITY {
        runtime.store_mut().dispatch(Add);
    }
    runtime
}

fn cycle(runtime: &mut Runtime<State, Add>, data: &str, restores: usize) {
    for count in CAPACITY..CAPACITY + CYCLES {
        for earlier in 1..restores {
            restore(runtime, earlier, data);
        }
        restore(runtime, count, data);
        black_box(runtime.store_mut().dispatch(Add));
    }
}

fn summarize(mut samples: Vec<f64>) -> String {
    samples.sort_by(f64::total_cmp);
    format!(
        "{:.2}[{:.2},{:.2}]",
        samples[samples.len() / 2],
        samples[0],
        samples[samples.len() - 1]
    )
}

fn run(bytes: usize, restores: usize, mode: &str) {
    let data = "x".repeat(bytes);
    let collector = DebugCollector::new(json!(null), CAPACITY);
    collector.set_enabled(mode == "collector");
    let observed = (mode != "no-observer").then_some(&collector);
    let mut samples = Vec::new();
    for sample in 0..10 {
        let mut runtime = prepared(&data, observed);
        let start = Instant::now();
        cycle(&mut runtime, &data, restores);
        let elapsed = start.elapsed().as_secs_f64() * 1e9 / CYCLES as f64;
        assert_eq!(runtime.state().count, CAPACITY + CYCLES);
        if sample > 0 {
            samples.push(elapsed);
        }
    }
    print!(
        "state={bytes} restores={restores} mode={mode} ns/cycle={}",
        summarize(samples)
    );
    if mode == "collector" {
        let mut runtime = prepared(&data, observed);
        LIVE_DELTA.store(0, Relaxed);
        PEAK_DELTA.store(0, Relaxed);
        MEASURE.store(true, Relaxed);
        cycle(&mut runtime, &data, restores);
        MEASURE.store(false, Relaxed);
        let retained = LIVE_DELTA.load(Relaxed);
        let peak = PEAK_DELTA.load(Relaxed);

        let last = collector.resume(None).unwrap();
        let record_bytes = serde_json::to_vec(last.records.last().unwrap())
            .unwrap()
            .len();
        let mut view = DebugInspector::new();
        view.update_snapshot(DebugSnapshot {
            state: last.checkpoint.state,
            history: last.records,
            components: None,
            control: None,
        });
        assert!(view.select_sequence(last.checkpoint.sequence));
        let mut diff = Vec::new();
        for sample in 0..10 {
            let start = Instant::now();
            for _ in 0..512 {
                black_box(view.selected_diff().unwrap());
            }
            if sample > 0 {
                diff.push(start.elapsed().as_secs_f64() * 1e9 / 512.0);
            }
        }

        restore(&mut runtime, CAPACITY + CYCLES, &data);
        let checkpoint = collector.resume(None).unwrap().checkpoint;
        let checkpoint_bytes = serde_json::to_vec(&checkpoint).unwrap().len();
        print!(
            " bytes/record={record_bytes} bytes/checkpoint={checkpoint_bytes} retained_delta={retained} peak_delta={peak} ns/diff={}",
            summarize(diff),
        );
    }
    println!();
}

#[cfg(unix)]
async fn stalled_snapshot(path: &std::path::Path) -> tokio::net::UnixStream {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
    };
    let mut stream = UnixStream::connect(path).await.unwrap();
    let hello = br#"{"versions":[1]}"#;
    stream.write_u8(0).await.unwrap();
    stream.write_u32(hello.len() as u32).await.unwrap();
    stream.write_all(hello).await.unwrap();
    let len = stream.read_u32().await.unwrap() as usize;
    stream.read_exact(&mut vec![0; len]).await.unwrap();
    stream.write_u8(1).await.unwrap();
    // Leave the body unread so the connection holds one in-flight snapshot.
    assert!(stream.read_u32().await.unwrap() > 256 * 1024);
    stream
}

#[cfg(unix)]
async fn socket_cases() {
    use tui_dispatch_debug::transport::{DebugClient, DebugServer};

    let data = "x".repeat(4096);
    let path =
        std::path::PathBuf::from(format!("/tmp/td-restore-bench-{}.sock", std::process::id()));
    for mode in ["reader", "slow"] {
        for restores in [1, 8] {
            let collector = DebugCollector::new(json!(null), CAPACITY);
            let mut runtime = prepared(&data, Some(&collector));
            let server = DebugServer::bind(&path, collector.clone()).await.unwrap();
            let (reader, slow) = if mode == "reader" {
                let mut client = DebugClient::connect(&path).await.unwrap();
                let mut cursor = client.updates(None).await.unwrap().history.cursor();
                let reader = tokio::spawn(async move {
                    loop {
                        let next = client.updates(Some(&cursor)).await.unwrap();
                        cursor = next.history.cursor();
                        black_box(next);
                    }
                });
                (Some(reader), None)
            } else {
                (None, Some(stalled_snapshot(&path).await))
            };
            let mut samples = Vec::new();
            for sample in 0..10 {
                let start = Instant::now();
                cycle(&mut runtime, &data, restores);
                let elapsed = start.elapsed().as_secs_f64() * 1e9 / CYCLES as f64;
                if sample > 0 {
                    samples.push(elapsed);
                }
            }
            if let Some(reader) = reader {
                reader.abort();
                let _ = reader.await;
            }
            drop(slow);
            server.shutdown().await.unwrap();
            println!(
                "state=4096 restores={restores} mode={mode} ns/cycle={}",
                summarize(samples),
            );
        }
    }
}

fn main() {
    println!(
        "64 retained records; one warmup + nine samples of 128 cycles; diff measured separately"
    );
    for bytes in [0, 4096, 65536] {
        for restores in [1, 8] {
            for mode in ["no-observer", "disabled", "collector"] {
                run(bytes, restores, mode);
            }
        }
    }
    #[cfg(unix)]
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(socket_cases());
}
