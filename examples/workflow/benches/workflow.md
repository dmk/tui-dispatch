# Crate Scout performance

See the [item 21 comparison](../../../tui-dispatch-core/benches/buffered_input.md#crate-scout)
for a rerun of this fixture after buffered input ordering changed. The
[item 23 comparison](../../../tui-dispatch-core/benches/routed_harness.md#crate-scout)
measures the switch from the production loop to the hosted harness.

Roadmap item 20, measured 2026-12-13 on a Mac mini (Mac16,10, Apple M4, 16 GB),
Darwin 25.6.0 arm64. Rust 1.95.0 (`59807616e`, LLVM 22.1.2). This is the initial
application baseline for the item 20 working tree on
`de723e5db26a5b11f574c2e43ef8953d7a02aacc`.

```sh
cargo bench --offline -p crate-scout --bench workflow --no-default-features --features scenario
cargo bench --offline -p crate-scout --bench workflow
CRATE_SCOUT_OBSERVE=1 cargo bench --offline -p crate-scout --bench workflow
```

Add `CRATE_SCOUT_IDLE=1` to measure a three-second idle interval after the first
page has settled. For CPU and peak RSS, build with `--no-run`, run the emitted
benchmark executable directly, and collect child statistics with
`os.wait4` on macOS. The results below use three separate processes per
configuration with the configuration order rotated across repeats. Peak RSS
covers the executable, setup, test terminal, scripted request bookkeeping, and
retained debug history. The collection run retains up to 64 dispatch records
and 64 trace events.

The benchmark uses the production EventBus loop and a deterministic local
backend on a current-thread Tokio runtime with an 80×20 test terminal. Setup,
initial loading, and warmups are outside the latency samples. Navigation
alternates Up and Down through 2,000 measured keystrokes on a five-row page,
with one draw per keystroke. Timing ends after the actual draw and the
scenario driver's state capture. Refresh uses nine bursts of 128 F5/Escape
pairs, including two draws and confirmation that the task dropped. Each burst
reports time per pair, and its p95 and p99 are both the worst of nine burst
averages.

| Build and mode | Navigation p50 (µs) | Navigation p95 (µs) | Navigation p99 (µs) | Refresh/cancel p50 (µs/pair) | Worst burst (µs/pair) | Active peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Observation compiled out | 40.1–42.8 | 40.4–76.9 | 40.5–111.4 | 79.3–80.4 | 79.6–82.2 | 3.52–3.55 |
| Observation compiled in, disabled | 40.2–44.0 | 41.3–79.8 | 41.5–111.0 | 93.4–93.9 | 93.7–96.7 | 3.52–3.58 |
| Collecting locally | 44.0–45.6 | 45.8–47.0 | 46.4–49.1 | 99.7–102.8 | 100.1–107.2 | 4.77–4.84 |

The first two configurations showed wider navigation tails in their first
process runs. Their other runs had p99 values between 40.5 and 44.1 µs.
The compiled-in disabled build added about 13–15 µs per refresh/cancel pair.
Collection recorded 4,370 dispatches per active run. The roughly 6–9 µs per
refresh/cancel pair above the compiled-in baseline and the additional 1.2–1.3 MiB
peak RSS are acceptable for local state and causal history. The absolute
latencies leave room for terminal I/O, which the test terminal does not measure.
The socket debugger's client costs are tracked in the
[existing transport baseline](../../../tui-dispatch-debug/benches/transport.md).

Every test-terminal idle run rendered zero additional frames.

| Build and mode | Idle wall time (s) | Process CPU (ms, user + system) | Idle peak RSS (MiB) |
| --- | ---: | ---: | ---: |
| Observation compiled out | 3.005–3.011 | 2.3–7.1 | 3.05–3.08 |
| Observation compiled in, disabled | 3.003–3.004 | 6.5–9.7 | 3.08–3.11 |
| Collecting locally | 3.002–3.003 | 6.4–8.3 | 3.14–3.17 |

The interactive executable from `cargo build --offline --release -p crate-scout`
also wrote no output during three 3-second idle intervals on an 80×20 PTY.
With the terminal poller active, the whole child process used 8.1–12.9 ms of CPU
and 3.06–3.09 MiB peak RSS, including terminal setup and Ctrl+C cleanup.

Review on this machine if repeated warm medians exceed 55 µs for navigation
or 125 µs per refresh/cancel pair, or if the collection workload's peak RSS
exceeds 6 MiB. These budgets apply to this five-row workload and the measured
history capacity.
