# Roadmap 01–03 retrospective performance

Measured 2026-11-07 on Mac mini Mac16,10, Apple M4 (10 cores), 16 GiB RAM,
macOS 26.6.2 / Darwin 25.6.0, aarch64-apple-darwin. Rust 1.95.0
(`59807616e`, LLVM 22.1.2), Cargo 1.95.0, optimized bench profile, no extra
Rust flags. Each implementation is compared with its immediate parent:

| Item | Before | After |
| --- | --- | --- |
| 01 | `62c15bbddb6b51eb3b4569fe7841157f41115f85` | `ad80284fa3b916e49c5e3b4d7c1339523b862e31` |
| 02 | `ad80284fa3b916e49c5e3b4d7c1339523b862e31` | `cd036d1196b9ee4964266c7a0a5de2d3cfb091e9` |
| 03 | `cd036d1196b9ee4964266c7a0a5de2d3cfb091e9` | `61a1a8725ff6c3088ff3871d164955cb7214baf7` |

## Reproduction

From the repository root, with the repository lockfile and cached dependencies:

```sh
python3 tui-dispatch-core/benches/retrospective.py
```

The runner builds six temporary git archives under `target/retrospective-01-03/`,
copies in the benchmarks and current root lockfile, and builds all 18 release
executables before measuring anything. It clears this crate's release artifacts
between builds: Cargo can otherwise reuse stale same-name/version artifacts
across archives with older commit mtimes. Dependency artifacts remain cached.
All six archives resolve to the same lockfile hash, recorded in metadata.
No checkout or index is changed. Omit offline mode with `--online` if needed.

There are three fresh-process runs, alternating before/after ordering. Each
workload has one discarded warmup and seven measured samples. All builds,
verification, and timed executions run sequentially; no build/test jobs compete
with measurements. Every timer uses real elapsed time. `testing-time` is measured
with Tokio's clock running; no virtual-time interval is reported as performance.

The two phases can also be run separately:

```sh
python3 tui-dispatch-core/benches/retrospective.py --build-only
python3 tui-dispatch-core/benches/retrospective.py --measure-only
```

Pass `01`, `02`, or `03` to select items; use a separate `--results` and
`--work-dir` to preserve an existing run. The runner records source, binary,
and lockfile hashes, exact build commands, feature sets, machine/toolchain
metadata, and per-execution timestamps. See
[metadata.json](results/retrospective-01-03/metadata.json),
[runs.json](results/retrospective-01-03/runs.json),
[full timing table](results/retrospective-01-03/summary.md), and
[sample extrema and extra metrics](results/retrospective-01-03/summary.json).
Raw samples are the adjacent `ITEM-PHASE-CONFIG-runN.jsonl` files.

The same workloads can benchmark the current implementation without archives:

```sh
cargo bench --offline -p tui-dispatch-core --bench roadmap_lifecycle --no-default-features --features tasks,subscriptions
cargo bench --offline -p tui-dispatch-core --bench roadmap_keybindings --no-default-features
cargo bench --offline -p tui-dispatch-core --bench roadmap_runtime --no-default-features
cargo bench --offline -p tui-dispatch-core --bench roadmap_runtime --no-default-features --features tasks,subscriptions
cargo bench --offline -p tui-dispatch-core --bench roadmap_runtime --no-default-features --features tasks,subscriptions,testing-time
```

## Workloads and limits

**01:** `tasks,subscriptions` and `debug,tasks,subscriptions` (debug compiled in
but no adapter attached). Delivery sends 8192 completions in windows of 64 on
current-thread and four-worker Tokio runtimes. Throughput includes registration,
spawning, delivery, and receiving; latency starts when the user future produces
its action and ends at receipt. Pause contention releases 1024 barrier-synchronized
tasks on four workers while a separate OS thread repeatedly pauses/resumes and
forwards drained actions. A final drain after producers finish makes the known
old race measurable without hanging or discarding actions. Pause cycle counts
and final drains are recorded; wall-clock races do not replace deterministic tests.

Cleanup uses the direct real runtime with 0/64/512 tasks **and** the same number
of streams. Owned drop probes prove destruction of futures and streams. Setup
and registration are excluded. Cancellation starts after the first draw parks;
normal quit includes enqueueing its quit action. Render errors include the first
draw and poller setup, using a writer that fails immediately. Both synchronous
exit cost and latency to actual owned-work destruction are recorded. Historical
error/cancellation paths retain the work while the runtime stays alive: their
destruction latency is unavailable, and forced owner-drop/reaping is reported
separately. The terminal poller sleeps for 60 seconds during these short cases.
These are direct-loop measurements, not performance claims about all four loop
variants; those variants have normal behavioral regression coverage.

**02:** minimal features and `serde`. Fixtures have 16/128/512 commands per scope,
one global scope plus 1/8 contexts, with distinct keys or all commands colliding
onto eight keys. All keys are accepted by both historical parsers. Each cached
lookup sample performs 262144 borrowed lookups; every sample asserts zero
allocations. Cold compilation starts with uncompiled registered bindings.
Unchecked registration receives preallocated caller-owned strings and reports
per-command cost for the global scope; its two context-labelled repetitions have
the same workload. Validation and single checked add/reject/replace operations
have no previous equivalent and receive initial cost baselines. Checked operations
modify the global scope of a valid fixture; context counts remain part of the
fixture but are outside that operation's validation scope. Allocation counters
forward alloc/zeroed-alloc/realloc/dealloc to System and count allocation requests
and requested bytes during the operation, excluding fixture construction and
result destruction. These are parsing/cache costs, not Cargo compilation times.

**03:** minimal features; `tasks,subscriptions`; the same with `testing-time`;
and each async configuration with `debug` compiled in but disabled. Real-loop
latency processes 1024 one-at-a-time raw key events through normalization, mapping,
the reducer, and an 80×24 TestBackend draw. Event-to-render ends when a receiver
acknowledges the completed synchronous draw, including its scheduling cost.
The producer timestamp precedes raw-channel enqueue. Terminal setup, source
installation, and shutdown are excluded. This measures in-memory event-to-frame
latency, not terminal I/O or Crossterm's polling cadence.

The parent has no injectable source. Its archive gets a small
[benchmark-only patch](results/retrospective-01-03/legacy-source.patch) that
replaces the terminal producer with the same channel handoff and cancellable
idle producer used after the change. It does not backport the factory field,
guard changes, event-loop logic, or wake tracker. This permits equivalent input
at the real loop's raw-event boundary. Source factory/setup overhead is outside
the comparison; the new harness itself has no previous equivalent.

Idle samples leave that loop without input for 100 ms. They report process CPU
time using POSIX `clock()`, elapsed wall time, runtime-future polls, and requests
to its wrapped waker. These counts are runtime wake requests, not kernel wakeups;
polls can also come from the enclosing driver's timer. The counter wrapper is
only present in the idle workload. CPU samples include timer/reactor overhead
and must be interpreted with their observed variability.

Managed work uses 1024 tasks in windows of 64 with 0/8/64 self-waking Pending
polls before completion. Costs include registration/spawn/receive; derived
ns/poll amortizes those costs and is not a pure isolated poll measurement.
A yielding stream supplies 8192 actions, self-waking once per item, to exercise
subscription tracking separately. Harness baselines use 0/64/512 runnable tasks
(eight self-wakes), including reducer dispatch, action capture, and 1×1 dirty
draws. Sleeping-task baselines first park 0/64/512 one-hour timers, then time
128 calls to `run_until_idle`; timers remain pending and no time advances.

## Results and regression review

Ranges below are minimum–maximum **per-run medians**, across three runs.
Each raw file retains all seven samples; `summary.json` also records their
within-run extrema and medians of latency percentiles, allocations, and CPU time.
There are 6342 measured samples across 54 process executions. No timing or
resource assertion failed. `make verify` passed before the final measurements.

### 01: task delivery and cleanup

The following ranges combine minimal and debug-disabled builds. Per-completion
throughput cost is elapsed batch time divided by action count; latency percentiles
are completion-to-receiver times, not percentiles of the batch averages.

| Workload | Before | After |
| --- | ---: | ---: |
| Single-worker delivery, ns/completion | 254–288 | 254–260 |
| Single-worker p95 / p99, µs | 2.67–3.13 / 2.75–3.17 | 2.83–2.88 / 2.92–2.96 |
| Four-worker delivery, ns/completion | 602–650 | 647–690 |
| Four-worker p95 / p99, µs | 32.3–35.7 / 38.2–42.2 | 31.3–35.9 / 37.7–42.2 |
| Pause contention, ns/completion | 246–307 | 499–556 |
| Normal quit, 512 tasks + 512 streams, synchronous µs | 23.2–24.7 | 24.1–25.4 |
| Normal quit, owned-work destruction µs | 63.8–65.0 | 64.8–66.6 |
| Cancellation, synchronous µs | 0.08, work retained | 24.2–25.2 |
| Cancellation, owned-work destruction µs | unavailable until owner dropped | 65.0–66.3 |
| Render error, synchronous µs | 1.42–1.54, work retained | 25.4–26.5 |
| Render error, owned-work destruction µs | unavailable until owner dropped | 65.9–68.1 |

The four-worker minimal-feature medians overlap closely (before 641–650 ns,
after 647–657 ns). The debug-disabled build increases from 602–616 to 679–690 ns,
about 10–15%; this is recorded rather than hidden by combining configurations.
The synchronization change adds a delivery mutex shared with pause/resume.
Under deliberate contention it roughly doubles per-completion elapsed cost and
reduces toggler progress (after per-run medians 76–109 cycles, before 265–488).
This is an accepted correctness cost: delivery and resume/drain now share an
atomic boundary, preventing completions from being stranded behind a resume.
The ordinary delivery latency percentiles remain comparable. None of these
finite timed runs happened to strand an old completion; scheduler-controlled
spawn/debounce regressions in `tasks.rs` establish the race fix independently.

Before the change, cancellation and render errors retain all 1024 drop-probed
owners at the largest size. Their small exit times therefore do not represent
successful cleanup. Forced runtime drop then takes approximately 64–65 µs to
destroy the work. Afterward every exit destroys it while the runtime remains
alive; cleanup scales from about 8.5–10.2 µs at 64 tasks + 64 streams to
65–68 µs at 512 + 512. Normal-quit destruction increases by at most a few µs in
these fixtures. The accepted new error/cancellation cost is the cleanup that
those paths previously omitted.

### 02: keybindings

The table combines minimal and serde builds. Large fixtures use 512 commands
per scope; eight contexts plus globals means 4608 command definitions.
Allocation instrumentation is active during these timed keybinding operations,
so allocator counter atomics are included in the fixture cost.

| Workload | Before | After |
| --- | ---: | ---: |
| Cached lookup, 512 commands/scope, ns | 15.2–16.1 | 15.2–19.8 |
| Unchecked global registration, ns/command | 33.7–35.2 | 34.4–36.5 |
| Cold compile, 1 context, distinct keys, µs | 128.8–132.3 | 177.8–183.9 |
| Cold compile, 8 contexts, distinct keys, µs | 568.8–587.2 | 786.5–808.3 |
| Cold compile, 8 contexts, collision-heavy, µs | 257.6–267.8 | 385.8–402.1 |
| Validate, 1 context, distinct keys, µs | new capability | 192.5–196.8 |
| Validate, 8 contexts, distinct keys, µs | new capability | 873.4–911.3 |
| Validate, 8 contexts, collision-heavy, µs | new capability | 437.7–468.5 |
| One checked global addition, µs | new capability | 138.5–142.6 |
| One rejected conflicting addition, µs | new capability | 136.0–142.0 |
| One explicit replacement, µs | new capability | 181.1–188.4 |

Every hot lookup performed zero allocations. One of the three after-processes
in each feature configuration has lookup medians near 19.5 ns; the other two
are near 15.4 ns. Source review finds the cached lookup body unchanged. These
measurements do not isolate the cause of that process-level variation; retain
the observed upper range and do not claim zero hot-path cost.

Cold compilation has a repeatable increase: roughly 0.22 ms for the largest
distinct-key fixture and 0.13 ms for its collision-heavy counterpart. Review of
the implementation finds command sorting for deterministic collision precedence
and stricter parsing on this path. The cost is accepted for deterministic
setup, with cached lookup retaining its allocation-free interface. For the
largest minimal-feature distinct fixture, allocation requests fall from 13908
to 13339 while requested bytes rise from 1141037 to 1250353. Collision-heavy
requests fall from 9318 to 4726 and bytes from 312416 to 164260. The additional
sorting cost remains visible despite fewer allocation requests.

Checked edits clone and validate the affected scope to preserve atomicity.
Their initial cost grows with that scope's size; they do not walk unrelated
contexts. For bulk configuration loading, unchecked registration followed by
one validation avoids repeatedly validating the same growing scope. These
benchmarks measure one edit, not the cumulative cost of building a whole
configuration exclusively through checked additions.

### 03: runtime, wake tracking, and harness

Real-loop and idle ranges combine all five feature configurations. There is
no collecting debugger here: that capability was introduced later in item 07.

| Real-loop workload | Before | After |
| --- | ---: | ---: |
| Event-to-reducer, mean ns/event within sample | 345–395 | 340–383 |
| Event-to-completed-frame, µs/event | 46.2–49.2 | 46.9–49.3 |
| Event-to-frame p99, µs | 77.2–82.8 | 77.3–82.0 |
| Idle CPU per requested 100 ms, µs | 32–44 | 32–46 |
| Idle runtime-future wake requests | 0 | 0 |

Actual idle elapsed medians are 106–111 ms due to timer scheduling/coalescing;
CPU is about 0.03–0.04% of one core during that interval. Individual CPU samples
range from 16 to 72 µs, with zero runtime wake requests in every sample.
No repeatable event-to-frame or idle regression is established. The small
minimal-feature event-to-reducer improvement is not a promise of a faster loop:
the sub-microsecond path and benchmark-only parent input seam limit attribution.

Managed-work costs below use `tasks,subscriptions`, with tracking shown
separately; debug-disabled variants are retained in the full results.

| Workload | Before production | After production | Before testing-time | After testing-time |
| --- | ---: | ---: | ---: | ---: |
| Spawn + receive, no Pending polls, µs/task | 0.538–0.541 | 0.494–0.548 | 0.523–0.550 | 0.638–0.865 |
| Eight Pending polls, µs/task | 0.868–1.015 | 0.852–0.877 | 0.764–1.022 | 1.276–1.465 |
| 64 Pending polls, µs/task | 2.266–2.398 | 2.312–2.343 | 2.188–2.331 | 3.891–4.088 |
| Yielding stream, ns/item | 55.6–55.8 | 55.2–55.5 | 52.2–56.6 | 72.0–83.3 |

Production spawn/poll costs overlap the parent. `testing-time` now adds ready
flags, weak-reference maintenance, and a wrapping waker allocation on each poll;
its measured overhead is accepted for deterministic runnable-work detection.
At 64 Pending polls the amortized cost rises from 33.7–35.9 to 59.9–62.9 ns/poll
in the tracking configuration. This is an opt-in testing cost; production builds
without the feature use direct Tokio spawning. Subscriptions show a smaller but
repeatable tracking increase, measured independently of task registration.

New harness costs, combining tracking and debug-tracking builds:

| Tasks | Settle runnable work with eight self-wakes, µs | Settle already sleeping timers, ns/call |
| ---: | ---: | ---: |
| 0 | 0.167 | 136–142 |
| 64 | 33.9–35.5 | 282–293 |
| 512 | 288.0–301.2 | 993–996 |

Sleeping timers remain registered and pending after all 128 settling calls.
The sleeping scan grows with the tracked task count; it does not wait for
timer deadlines. These are initial harness baselines, not an artificial
comparison with a parent that has no harness.

## Same-machine review budgets

These are manual review triggers for repeated **per-run medians** on this
machine/toolchain and these exact fixtures. They are not CI assertions or
portable runtime guarantees. Investigate timing outside these budgets with
the raw ranges, including feature configuration, rather than applying a
universal percentage threshold.

| Fixture | Review trigger |
| --- | --- |
| 01 single-worker delivery | >350 ns/completion; p95 >4 µs or p99 >5 µs |
| 01 four-worker delivery | >800 ns/completion; p95 >45 µs or p99 >60 µs |
| 01 pause contention | >800 ns/completion; p95 >50 µs or p99 >60 µs |
| 01 cleanup, 64 tasks + 64 streams | synchronous exit >6 µs or destruction >15 µs |
| 01 cleanup, 512 + 512 | synchronous exit >40 µs or destruction >100 µs |
| 02 cached lookup | >25 ns or any allocation |
| 02 unchecked registration | >70 ns/command at 512 commands |
| 02 cold compile, 512 commands, 1 / 8 contexts | >250 µs / >1 ms |
| 02 cold compile, 8 collision-heavy contexts | >550 µs |
| 02 validation, 512 commands, 1 / 8 contexts | >250 µs / >1.2 ms |
| 02 validation, 8 collision-heavy contexts | >600 µs |
| 02 checked add/reject / replace, 512 global commands | >200 µs / >250 µs |
| 03 event-to-reducer | mean >500 ns or p99 >5 µs |
| 03 event-to-frame | mean >60 µs, p95 >90 µs, or p99 >100 µs |
| 03 idle | >100 µs CPU per requested 100 ms; recurring runtime wake requests |
| 03 production tasks, 0 / 8 / 64 Pending polls | >0.75 / 1.2 / 3 µs per task |
| 03 tracked tasks, 0 / 8 / 64 Pending polls | >1.2 / 2 / 5 µs per task |
| 03 yielding stream, production / tracking | >80 / 110 ns per item |
| 03 harness runnable, 64 / 512 tasks | >50 / 400 µs |
| 03 harness sleeping, 0 / 64 / 512 tasks | >250 / 500 / 1500 ns per settle |

Any retained task/stream owners after the fixed cleanup paths, action loss or
duplication, hot-lookup allocation, or failure to settle sleeping work needs
review independently of timing. Deterministic correctness assertions remain
in the normal regression suite; wall-clock contention cannot prove race safety.
