# Buffered input performance

Roadmap item 21 was measured on 2026-12-14 on a Mac mini (Mac16,10, Apple M4,
16 GB RAM), macOS 26.6.2 (25G83) arm64, with Rust 1.95.0 (`59807616e`,
LLVM 22.1.2). The baseline is commit `d119dc606c3edd99afd250d94c426312a5eb4b79`
with the same benchmark fixture. The comparison uses the item 21 working tree
on that commit. Both use Cargo's optimized bench profile.

```sh
cargo bench --offline -p tui-dispatch-core --bench buffered_input --no-default-features
cargo bench --offline -p tui-dispatch-core --bench buffered_input --no-default-features --features debug
cargo bench --offline -p tui-dispatch-core --bench buffered_input --no-default-features --features debug,testing-time
```

Each workload uses an in-memory terminal and the production receive path on a
current-thread Tokio runtime. It warms up once and measures seven samples of
2,048 keys in each of three processes. The sender waits for a render between
individual keys or queues 256 keys at once. Eight background roots continuously
replenish themselves in the busy workloads. Setup is outside the samples. The
CSV records wall time per key and the p50 and p99 from enqueue start to the
render callback, measured with `Instant`. Each burst shares one enqueue start
time. The debug builds run with the debugger disabled.

The table shows ranges of process medians, with the baseline on the left of
each arrow. Time per key covers each entire workload. The p99 column measures
individual input-to-render times within busy 256-key bursts.

| Core features | Routing | Single key, idle (ns/key) | Burst, idle (ns/key) | Single key, busy (µs/key) | Burst, busy (ns/key) | Busy burst p99 (µs) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Minimal | Direct | 406–1,002 → 407–988 | 115–260 → 121–269 | 8.48–8.57 → 8.74–8.83 | 134–135 → 388–389 | 30.0–30.0 → 93.8–94.0 |
| Minimal | EventBus | 519–525 → 529–541 | 211–213 → 227–228 | 8.48–8.57 → 8.81–8.88 | 230–237 → 491–493 | 54.5–56.2 → 120.0–120.3 |
| `debug` | Direct | 419–1,032 → 433–983 | 127–272 → 136–265 | 10.68–10.99 → 11.31–11.49 | 150–157 → 492–499 | 33.0–34.7 → 119.1–120.5 |
| `debug` | EventBus | 544–556 → 546–563 | 223–229 → 233–241 | 10.77–11.18 → 11.54–11.64 | 248–252 → 589–608 | 58.1–59.2 → 144.7–148.5 |
| `debug,testing-time` | Direct | 437–1,012 → 455–1,059 | 127–247 → 136–267 | 10.62–10.94 → 11.25–11.41 | 150–153 → 493–494 | 33.1–33.8 → 119.5–120.0 |
| `debug,testing-time` | EventBus | 563–566 → 575–592 | 224–228 → 235–258 | 10.81–11.30 → 11.50–11.59 | 250–254 → 602–619 | 58.6–59.4 → 147.2–151.4 |

The busy bursts show a repeatable throughput cost of 2.1–3.3×. Under this
workload, the eight background roots stay ahead of each newly admitted key
action. The old loop could map more keys before those dispatches and amortize
them across a burst. The new loop finishes each key's dispatch in FIFO order
before mapping the next key. This cost preserves state-dependent input and
root ordering, with busy-burst p99 below 152 µs in these runs. Single busy keys
reached the render callback at p99 within 0.71 µs, even though the producer and
driver together averaged 8.74–11.64 µs per key. The direct idle workloads varied
more between processes, and their before and after ranges overlap.

Review repeated process medians above 1.2 µs per idle single key, 320 ns per
idle burst key, 14 µs per busy single key, or 750 ns per busy burst key on this
machine. Review busy-burst p99 above 180 µs separately. These figures are for
the measured queue depth and burst size.

## Crate Scout

The [item 20 fixture](../../examples/workflow/benches/workflow.md) rechecks
navigation, refresh and cancel, and idle rendering through the real EventBus
loop. The scripted fixture injects events directly, and the interactive build
now uses the runtime's terminal poller. The new mounted-widget regression
exercises buffered search and selection across the app's normal routing.

```sh
cargo bench --offline -p crate-scout --bench workflow --no-default-features --features scenario
cargo bench --offline -p crate-scout --bench workflow
CRATE_SCOUT_OBSERVE=1 cargo bench --offline -p crate-scout --bench workflow
```

The idle variant sets `CRATE_SCOUT_IDLE=1`. For CPU and peak RSS, build with
`--no-run` and use `os.wait4` on the emitted executable. The active observation
run collects locally with the existing 64-entry history. The debugger's
[transport measurements](../../tui-dispatch-debug/benches/transport.md)
cover attached and slow clients.

The ranges below compare three processes per build and observation mode. The
2,000-key navigation and nine 128-pair refresh/cancel workloads match item 20.
The wall-time and peak RSS ranges overlap for the application workload.

| Build and mode | Navigation p50 (µs) | Navigation p99 (µs) | Refresh/cancel p50 (µs/pair) | Active peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Observation compiled out | 40.5–43.9 → 40.0–45.2 | 44.4–126.5 → 40.7–110.7 | 77.9–78.3 → 77.3–78.7 | 3.58–3.62 → 3.56–3.64 |
| Observation compiled in, disabled | 42.5–43.7 → 40.9–44.4 | 79.3–109.6 → 75.8–109.8 | 89.5–90.6 → 89.5–92.3 | 3.62–3.66 → 3.61–3.62 |
| Collecting locally | 45.4–45.8 → 44.8–46.3 | 111.2–121.0 → 94.6–118.7 | 95.8–96.4 → 96.2–97.8 | 4.58–4.69 → 4.64–4.64 |

Every idle process drew zero extra frames. Across modes, CPU usage in the
three-second idle run was 2.02–2.72 ms before and 2.39–2.61 ms after, with
peak RSS of 3.00–3.14 MiB before and 3.00–3.17 MiB after. The existing
application review budgets still apply.
