# Mixed runtime dispatch order

Roadmap item 15, measured 2026-12-13 on a Mac mini (Mac16,10, Apple M4, 16 GiB),
macOS 26.6.2 (25G83), arm64, Rust 1.95.0 (`59807616e`, LLVM 22.1.2). The
baseline is `35cf9a3cc1079abc4fc7228c917f9200d568ca69`. The comparison uses
this implementation on top of that commit and the same Cargo.lock
(SHA-256 `27723d1b1f7763d1d0ef4f025672d8e6c2f451d27a43440bd7a4c7ad3b61bd55`).

## Reproduction

```sh
cargo bench --offline -p tui-dispatch-core --no-default-features --features tasks --bench causal_delivery -- --mixed
cargo bench --offline -p tui-dispatch-core --no-default-features --features tasks,debug --bench causal_delivery -- --mixed
cargo bench --offline -p tui-dispatch-debug --no-default-features --features tasks --bench dispatch_order
cargo bench --offline -p tui-dispatch-debug --no-default-features --features tasks,testing-time --bench dispatch_order
```

For the baseline, archive the commit, copy Cargo.lock and both benchmark
sources, register the `dispatch_order` target from the debug crate's Cargo.toml,
and substitute `tokio::sync::mpsc::UnboundedSender<Msg>` for the stepper's
`RuntimeActionSender<Msg>` parameter. Build each revision with its own target
directory using the commands above with `--no-run` before any `--` separator.
Run the binaries in alternating before/after and after/before order after builds
and tests finish. Pass `--mixed` to the core binary. Raw ranges and binary hashes
are in [results/dispatch-order](results/dispatch-order/).

Both workloads use a current-thread Tokio runtime, a synthetic event source,
a 1×1 test terminal, and wall time. Each managed task sends an external root
and then returns its completion in the same poll. Setup is outside timing.
The benchmark reducer counts both root types so the legacy reordering still
allows the benchmark to finish. The dispatch-order tests check correctness
with a reducer whose state depends on order.

The debugger workload runs 32 and 256 tasks, a 4 KiB state and 128 retained
records. Modes include a disabled observer, an active collector, a connected
client polling incremental updates, and a client that leaves a full snapshot
unread. The reader and server share the benchmark's Tokio thread. Stepped runs
use the production processing gate and a control wakeup from each ready task.
Step timing includes redraw and control handling. Delivery latency measures
from immediately before external send or return of the completion through
dequeue in the quit predicate. Each binary run takes one warmup and nine timed
batches per case, plus three separately instrumented allocation batches. Those
allocations include task bookkeeping and active socket processing.

## Debugger results

Ranges across three production run medians at 256 pairs. Throughput is in
million roots/s, and task p99 is in µs. External and task p95/p99 for both queue
sizes and both feature sets are in the raw reports.

| Mode | Processing | Before throughput | After throughput | Before task p99 | After task p99 |
| --- | --- | ---: | ---: | ---: | ---: |
| Disabled | Run | 1.99–2.19 | 1.98–2.19 | 68.67–72.21 | 68.08–71.50 |
| Disabled | Step | 1.80–2.00 | 1.87–2.05 | 79.25–84.58 | 76.21–80.25 |
| Collector | Run | 1.25–1.36 | 1.30–1.39 | 131.12–135.71 | 129.79–136.42 |
| Collector | Step | 1.22–1.29 | 1.26–1.32 | 142.04–147.04 | 138.96–143.83 |
| Reader | Run | 0.91–0.92 | 0.92–0.94 | 325.54–328.29 | 320.29–326.00 |
| Reader | Step | 0.88–0.88 | 0.89–0.90 | 334.12–340.00 | 332.58–334.46 |
| Slow | Run | 1.35–1.36 | 1.36–1.38 | 133.21–135.50 | 131.50–133.21 |
| Slow | Step | 1.28–1.28 | 1.29–1.31 | 138.62–147.50 | 139.46–145.33 |

The slow client increased run-mode task p95 in two of the three production
pairs, with before medians spanning 113–130 µs and after medians at 126 µs.
Its p99 and throughput stayed within or improved on the baseline ranges.
The 32-task cases have wider timing variation. The separate `testing-time`
build recorded 76–84 µs task p99 in the 256-task disabled-step case and
139–144 µs with a collector. It adds about 1.5 allocations per root for wake
tracking in these workloads.

At 256 pairs, disabled production delivery used 1.05 allocations per root
both before and after. Stepped bytes allocated increased from 215 to 227 per
root. With a collector, stepped delivery stayed at 8.57 allocations per root,
and bytes increased from 4,993 to 4,999 per root. At 32 pairs, the increase was
24 bytes/root with collection disabled and about 37 bytes/root with collection
active. Collection at that size also used about one extra allocation per
batch. These counts reflect whole queue blocks and the changed task bookkeeping.
The shared queue carries optional ancestry inline, accepting the added bytes
to preserve one admission order for all roots.

For same-machine review at 256 pairs, recheck sustained throughput below
1.75 / 1.20 / 0.85 / 1.23 million roots/s for production steps in disabled,
collector, reader and slow modes, respectively. Recheck stepped task p99
above 90 / 155 / 350 / 155 µs for those modes. For `testing-time`, use separate
step triggers of 1.60 / 1.13 / 0.82 / 1.16 million roots/s and
90 / 155 / 355 / 155 µs. For allocations, investigate repeatable disabled-step
use beyond 1.06 allocations or 230 bytes per root in production, and
collector-step use beyond 8.60 allocations or 5,010 bytes per root. These
review thresholds allow for the measured variability and belong to this
workload.

## Minimal runtime results

The core workload runs 32, 256, and 1,024 chains with no collector. A chain
includes starting one task and delivering its external action and completion.
The comparison uses 99 samples per size and nine alternating process pairs.
Ranges below span the run medians in ns/chain. The paired change is the median
of the percentage changes across pairs.

| Core features | Chains | Before | After | Paired change |
| --- | ---: | ---: | ---: | ---: |
| tasks | 32 | 378–400 | 355–409 | +2.7% |
| tasks | 256 | 417–432 | 419–444 | +1.2% |
| tasks | 1,024 | 522–545 | 532–553 | +2.2% |
| tasks,debug | 32 | 432–538 | 392–441 | −8.3% |
| tasks,debug | 256 | 492–538 | 455–482 | −6.9% |
| tasks,debug | 1,024 | 595–621 | 575–590 | −4.5% |

The task-only build adds about 12 ns per chain at 1,024 chains. This build uses
the same runtime sender API as the debug build and has a single Tokio queue
with no ancestry field. Accept the measured cost of sharing that delivery
path with runtime-managed and standalone task senders. Recheck repeatable
1,024-chain medians over 570 ns with tasks alone or 610 ns with debug compiled
in and no observer.
