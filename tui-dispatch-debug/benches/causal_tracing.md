# Causal tracing performance

Roadmap item 12, measured 2026-11-12 on a Mac mini Mac16,10, Apple M4
(4 performance + 6 efficiency cores), 16 GB RAM, macOS 26.6.2 (25G83),
aarch64-apple-darwin. Rust 1.95.0 (`59807616e`, LLVM 22.1.2), optimized Cargo
bench profile. Before: `295a14314d42cb452c33be21f82504b89dc5b78d`.
After: uncommitted implementation; exact source hashes are in
[`results/causal-tracing/sources.txt`](results/causal-tracing/sources.txt).

## Reproduction

Use the same Cargo.lock and toolchain. Archive the before revision into a separate
working directory and copy the new `causal_delivery` and `causal_tracing` benchmarks
and their manifest entries into it. Both benchmarks use APIs available before this
change. Build with a separate target directory, then save each executable before
switching feature sets. Run saved binaries sequentially, without compilation or
other checks running. Three before/after pairs alternate execution order. Exact
build commands are in [`builds.txt`](results/causal-tracing/builds.txt).

```sh
cargo bench --offline -p tui-dispatch-core --bench debug_dispatch --no-default-features
cargo bench --offline -p tui-dispatch-core --bench debug_dispatch --no-default-features --features debug
cargo bench --offline -p tui-dispatch-core --bench causal_delivery --no-default-features --features tasks
cargo bench --offline -p tui-dispatch-core --bench causal_delivery --no-default-features --features tasks,debug
cargo bench --offline -p tui-dispatch-debug --bench debug_observation
cargo bench --offline -p tui-dispatch-debug --bench causal_tracing --features tasks
cargo bench --offline -p tui-dispatch-debug --bench causal_tracing --features tasks,subscriptions,json-schema
cargo bench --offline -p tui-dispatch-debug --bench causal_tracing --features tasks,testing-time
TUI_DEBUG_TRANSPORT_CASE=65536,64,delta-reader cargo bench --offline -p tui-dispatch-debug --bench debug_transport
```

The last command's matrix uses state sizes 0 / 4096 / 65536 bytes and modes
`no-server`, `delta-reader`, `delta-slow`. Socket benchmarks need local Unix socket
access. The last mode leaves the response body unread after its header; only large
responses necessarily exercise kernel backpressure. Graphs remain local, so these
clients read existing dispatch records, not a new trace protocol.

`debug_dispatch` and `debug_observation` retain their existing warmup, sample,
allocation, and full-history-copy workloads. The two new async benchmarks use one
current-thread Tokio worker and a real event/action/render loop, immediate keyed
tasks, and a 1×1 TestBackend. Setup and initial enqueueing are outside the timer;
effect handling, task spawning, delivery, serialization, rendering, and loop cleanup
are inside it. Each process has one warmup and nine timed samples per case.
`causal_delivery` covers 32 / 256 / 1024 in-flight tasks, with no collector.
`causal_tracing` covers 256 tasks, state sizes above, capacities 64 / 1024, and
unobserved / observer-disabled / collecting modes. No virtual time is used.
Production feature sets exclude `testing-time`; its wake tracking is measured
separately. Reported timings are batch-average ns/dispatch or ns/chain, not
individual completion latency percentiles.

## Dispatch and memory

Ranges below are the minimum/maximum of three per-process medians. Raw paired
outputs and initial exploratory runs are retained in
[`results/causal-tracing/`](results/causal-tracing/).

| Dispatch path | Before ns | After ns |
| --- | ---: | ---: |
| Core, debug compiled out, plain | 0.92–0.93 | 0.92–1.04 |
| Core, debug compiled out, middleware | 19.70–22.40 | 19.44–20.75 |
| Core, debug compiled in, unobserved plain | 0.99–1.09 | 1.74–1.82 |
| Core, debug compiled in, unobserved middleware | 20.01–21.51 | 20.79–21.95 |
| Disabled scalar collector | 3.42–10.41 | 6.02–12.70 |
| Collecting scalar, capacity 64 | 187–638 | 214–536 |
| Collecting 4 KiB, capacity 64 | 344–413 | 373–430 |
| Collecting 64 KiB, capacity 64 | 1326–1350 | 1360–1389 |

The additional root observation hook costs about 0.8 ns in the unobserved plain
microbenchmark. A disabled observer also receives a root-boundary reset but still
performs no serialization and allocates no trace events. Disabled 64 KiB dispatch
remained 58–59 ns. Warm collecting cases show approximately 10–50 ns additional
cost for retaining an action trace. Scalar first-case timings vary substantially
with process warmup, including in the before binary; overlapping ranges alone do
not establish zero overhead.

The allocator probe deterministically adds one allocation per collected action
(the three-byte `Add` name) and 4,928 retained bytes at capacity 64, independent of
state size. Scalar retained heap changes 95,160 → 100,088 bytes; 64 KiB retained
heap changes 4,621,240 → 4,626,168 bytes. Graph event count is independently bounded
by capacity; pending effect contexts scale with the current dispatch's effects,
and in-flight task metadata scales with managed work. Names, task keys, snapshots,
and payloads remain variable-size allocations, not a byte quota.

## Async chains and clients

Capacity 64; production ranges combine both `tasks` and
`tasks,subscriptions,json-schema` builds:

| State / observer mode | Before ns/chain | After ns/chain |
| --- | ---: | ---: |
| Scalar, disabled | 669–1365 | 737–1440 |
| Scalar, collecting | 970–2023 | 1145–2587 |
| 4 KiB, disabled | 673–1038 | 741–1091 |
| 4 KiB, collecting | 1158–1827 | 1352–1995 |
| 64 KiB, disabled | 697–879 | 743–886 |
| 64 KiB, collecting | 2907–3133 | 3062–3291 |

Warm paired runs show roughly 40–80 ns/chain extra with collection disabled, and
roughly 150–250 ns/chain for collection; the cold scalar pair has larger variation.
These are accepted costs of the extra metadata-aware receive branch, effect/task
identity capture, and bounded graph insertion. No claim of a speedup is made.
Capacity-1024 cases and full sample ranges are in `chains-paired.txt` and
`chains-prod-paired.txt`. Minimal core delivery ranges overlap across all three
in-flight counts (before 374–1056 / after 382–1168 ns/chain, combining debug off/on).
The compiled-out task path introduces no trace fields or callbacks. Separately,
`tasks,testing-time` collecting ranges at capacity 64 are 1206–2126 / 1428–1809 /
3136–3263 ns/chain for the three sizes; do not attribute these differences solely
to wake tracking, since process warmup variation is larger than its isolated cost.

With an incremental reader, dispatch medians are 244–267 / 396–492 / 1402–1699 ns;
with an unread reply, 236–238 / 398–402 / 1374–1421 ns. Warm unread-reply comparisons
add about 30–45 ns at scalar/4 KiB sizes. The largest no-client outlier is 3286 ns,
inside the existing 6 us transport dispatch review budget. Socket framing and
record JSON shape are unchanged. Transport round-trip p50/p95/p99 are retained
in `transport-paired.txt`; this change does not transport the graph itself.

Three `/usr/bin/time -l` runs of each saved `causal_tracing` binary, including all
state/capacity cases in one process, report peak RSS 75.86–77.02 MiB before and
76.09–79.27 MiB after. This includes allocator caches and capacity-1024 full JSON
snapshots; it is not comparable to the earlier capacity-64-only RSS budget.
`chains-rss.txt` retains the complete process measurements.

## Review budgets

Keep the existing 5 ns plain / 30 ns middleware unobserved dispatch gates. Accept
the measured root hook and trace retention costs above. The old disabled scalar
10 ns trigger is exceeded by both a before sample (10.41) and an after sample
(12.70); use 15 ns for this process-level workload, with 40 / 100 ns for disabled
4 / 64 KiB states. No-reader collection gates are 750 / 750 / 2500 ns, including
the observed cold scalar variation. Keep the 6 us transport dispatch gate.

Initial async review triggers are 1.5 us/chain for minimal delivery at 32–1024 tasks,
2 us for disabled collection, and 4 / 3 / 4.5 us for collecting scalar / 4 / 64 KiB
states at capacities 64 and 1024. Review peak process RSS above 90 MiB for the full
async matrix and retained scalar collector heap above 105 KiB at capacity 64.
These are same-machine manual review triggers based on these measured ranges,
not CI assertions or a universal regression percentage. Normal tests enforce
bounded records/traces, disabled serialization, and deterministic causal links.
