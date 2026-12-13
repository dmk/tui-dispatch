#![allow(dead_code)]
use serde_json::{json, Value};
use std::{future::Future, time::Instant};

pub const SAMPLES: usize = 7;

pub fn emit(name: &str, size: usize, sample: usize, ns: u128, ops: usize, extra: Value) {
    if sample != 0 {
        println!(
            "{}",
            json!({"workload":name,"size":size,"sample":sample,
            "ns_per_op":ns as f64 / ops as f64,"extra":extra})
        );
    }
}

pub fn measure(name: &str, size: usize, ops: usize, mut work: impl FnMut()) {
    for sample in 0..=SAMPLES {
        let start = Instant::now();
        for _ in 0..ops {
            work();
        }
        emit(
            name,
            size,
            sample,
            start.elapsed().as_nanos(),
            ops,
            json!({}),
        );
    }
}

pub fn percentiles(values: &mut [u128]) -> Value {
    values.sort_unstable();
    json!({"p50_ns":values[values.len()/2], "p95_ns":values[values.len()*95/100],
        "p99_ns":values[values.len()*99/100]})
}

pub async fn finish_drops(live: &std::sync::atomic::AtomicUsize) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while live.load(std::sync::atomic::Ordering::SeqCst) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("owned work must be destroyed");
}

pub fn current_thread() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

pub fn run(future: impl Future<Output = ()>) {
    current_thread().block_on(future);
}

// POSIX specifies CLOCKS_PER_SEC = 1,000,000 on these supported benchmark hosts.
// This is process CPU time, not wall time or per-thread CPU time.
pub fn cpu_ns() -> Option<u128> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        unsafe extern "C" {
            fn clock() -> std::ffi::c_long;
        }
        let ticks = unsafe { clock() };
        (ticks >= 0).then_some(ticks as u128 * 1_000)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    None
}
