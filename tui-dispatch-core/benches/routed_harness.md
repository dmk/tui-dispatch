# Routed harness performance

Roadmap item 23 was measured on 2026-12-20 on a Mac mini (Mac16,10, Apple M4,
16 GB RAM), macOS 26.6.2 (25G83) arm64, with Rust 1.95.0 (`59807616e`,
LLVM 22.1.2). The baseline is `0405d89320ffe8687ff6ca82ea49a299285cf474`.
Results use the item 23 working tree and Cargo's optimized bench profile.

## Core routing and settling

```sh
cargo bench --offline -p tui-dispatch-core --bench routed_harness --no-default-features --features testing-time
cargo bench --offline -p tui-dispatch-core --bench buffered_input --no-default-features
cargo bench --offline -p tui-dispatch-core --bench buffered_input --no-default-features --features testing-time
```

The harness fixture processes 2,048 keys, either singly or in bursts of 256.
Each key increments a counter and draws it on an 8×1 test terminal. Latency
runs from the start of enqueueing to the draw callback, so the burst p99
includes waiting behind earlier keys. Time per key includes settling and
flushing the terminal. Idle timing averages 2,048 calls to settle with an
empty queue and no pending work. Setup and the first draw are outside timing.
Each process warms up once and measures seven samples. The ranges below are
the three process medians.

| Harness | Keys per settle | Time per key (ns) | Draw p99 (µs) | Empty settle (ns) |
| --- | ---: | ---: | ---: | ---: |
| Direct | 1 | 610–795 | 0.42–0.50 | 120–167 |
| EventBus | 1 | 709–896 | 0.54–0.63 | 120–155 |
| Direct | 256 | 452–557 | 120–141 | 120–156 |
| EventBus | 256 | 544–642 | 142–164 | 120–145 |

The EventBus fixture pays roughly 75–120 ns per key for routing to a registered
handler. The empty-settle range overlaps the 136–142 ns item 03 baseline at
zero sleeping tasks. Review repeated medians above 1 µs per single routed
key, 750 ns per routed burst key, or 250 ns per empty settle on this machine.
See the [item 03 harness and idle measurements](retrospective.md#03-runtime-wake-tracking-and-harness).

The production buffered-input fixture uses a 1×1 test terminal with a draw
callback and no changing widget content. Without a background producer, the
EventBus loop took 521–589 ns per single key and 222–257 ns per burst key with
minimal features, compared with item 21's 529–541 ns and 227–228 ns. With
`testing-time` enabled, it took 543–690 ns and 221–317 ns. Neither production
fixture starts managed tasks, so those measurements exclude task wake tracking.
See the [item 21 methodology and production budgets](buffered_input.md).

## Crate Scout

```sh
cargo bench --offline -p crate-scout --bench workflow --no-default-features --features scenario
cargo bench --offline -p crate-scout --bench workflow
CRATE_SCOUT_OBSERVE=1 cargo bench --offline -p crate-scout --bench workflow
```

The baseline drives the production EventBus loop. Item 23 drives the same app
with the hosted harness. Both use the mounted widgets, an 80×20 test terminal,
and a scripted local backend. The active runs time 2,000 navigation keys and
nine bursts of 128 refresh/cancel pairs. Setup, the first search, and warmups
are outside timing. The ranges use three separate processes per mode and
alternate the before/after order. Collecting runs recorded 4,370 dispatches
in both drivers, with the existing 64-entry history.

| Observation | Navigation p50 (µs) | Navigation p99 (µs) | Refresh/cancel p50 (µs per pair) | Active peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Compiled out | 40.9–46.3 → 40.3–44.8 | 57.1–112.0 → 52.2–110.7 | 79.6–80.5 → 79.0–89.4 | 3.41–3.50 → 3.47–3.53 |
| Compiled in, disabled | 39.6–50.4 → 50.8–55.1 | 41.5–109.7 → 97.7–125.2 | 86.9–119.4 → 101.6–112.5 | 3.67–3.70 → 3.62–3.66 |
| Collecting locally | 42.7–45.5 → 53.5–56.0 | 53.4–116.4 → 62.0–129.7 | 92.9–96.9 → 109.6–111.9 | 4.70–4.75 → 4.61–4.70 |

Five additional alternating active runs confirmed the cost with observation
compiled in. Median-of-run medians rose from 40.1 to 51.8 µs for navigation
with collection disabled and from 42.8 to 54.7 µs while collecting. The
refresh/cancel pairs rose from 90.3 to 105.0 µs and from 95.4 to 111.0 µs,
respectively. The observation-free runs stayed around 40 µs and 80 µs.
The collecting navigation runs straddled the existing 55 µs review trigger
(54.5–56.9 µs). Accept the measured cost for the headless driver, which now
settles tracked work deterministically. Keep the existing review budgets for
the interactive loop. On this fixture, review repeated hosted-harness
medians above 60 µs for navigation or 125 µs per refresh/cancel pair.

With `CRATE_SCOUT_IDLE=1`, the benchmark waited three seconds after the
first page settled. Every run drew zero additional frames. The hosted
harness parks between steps and settles once after the wait. Process CPU
was 1.98–5.28 ms before and 1.63–6.54 ms after across the three modes. CPU and
RSS use `os.wait4` on the benchmark executable built with `--no-run`.
See the [item 20 workload and budgets](../../../examples/workflow/benches/workflow.md).
