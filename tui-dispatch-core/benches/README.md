# Resource performance baseline

Roadmap item 04, measured 2026-11-01. This is an initial cost/scaling baseline:
`DataResource` has no equivalent retained-data/request-ID operation to compare.
The implementation is an uncommitted working-tree change based on
`61a1a8725ff6c3088ff3871d164955cb7214baf7`.

Measured source SHA-256 identifiers:

```text
f28536baf80d48827825ca02f30b939a74a5bd6e66c74c39edeab1b2deb77659  src/resource.rs
089462236e8789ce19fc9603686d994077c21a1f5fdff3506ed127745de8dfb6  benches/refreshable_resources.rs
```

Environment: Mac mini Mac16,10, Apple M4 (4 performance + 6 efficiency cores),
16 GiB RAM; macOS 26.6.2 (25G83), aarch64-apple-darwin.
Rust 1.95.0 (`59807616e`, 2026-04-14), LLVM 22.1.2; Cargo's optimized bench profile.
The machine was not running the verification suite during these measurements.

Run each command three times, sequentially:

```sh
cargo bench -p tui-dispatch-core --bench refreshable_resources --no-default-features --offline
cargo bench -p tui-dispatch-core --bench refreshable_resources --all-features --offline
```

[Raw results](results/refreshable_resources-2026-11-01.txt) include every run's
minimum, median, maximum, and allocation counters. Each metadata workload uses
10,000 warmup iterations and nine samples of 1,000,000 operations. Payloads are
allocated and touched before measurement. Owned-result workloads use one warmup
batch and nine measured batches: 16,384 completions for empty payloads, 16 for
nonempty payloads. Allocating/filling payloads is excluded, but dropping rejected
results or replaced data is included. Times use `std::time::Instant`, not virtual
time; they are batch-average operation costs, not delivery latency percentiles.

## Results

Ranges below are the minimum and maximum **per-run medians**, in ns/operation,
across three runs. “Failure” includes `begin()` and an accepted typed error;
“cancel” includes `begin()` and cancellation. Stale completion rejects a trivial
error while retaining the indicated data. Owned-result rows consume a `Vec<u8>`
of the indicated size; replacement also includes `begin()`.

| Workload | Retained/result size | Minimal features | All features |
| --- | ---: | ---: | ---: |
| Begin + failure | 0 | 8.16–9.54 | 8.43–10.20 |
| Begin + failure | 64 KiB | 8.16–8.62 | 8.18–8.83 |
| Begin + failure | 8 MiB | 8.25–8.83 | 8.74–8.84 |
| Begin + cancel | 0 | 8.38–8.67 | 8.36–8.63 |
| Begin + cancel | 64 KiB | 8.44–8.65 | 8.34–8.67 |
| Begin + cancel | 8 MiB | 8.35–8.48 | 8.38–8.48 |
| Stale completion | 0 | 0.77–0.78 | 0.77–0.78 |
| Stale completion | 64 KiB | 0.78–0.78 | 0.78–0.78 |
| Stale completion | 8 MiB | 0.77–0.78 | 0.78–0.78 |
| Reject owned result | 0 | 0.81–0.88 | 0.87–0.88 |
| Reject owned result | 64 KiB | 67.69–70.31 | 67.75–70.31 |
| Reject owned result | 8 MiB | 49.44–49.50 | 49.50–54.69 |
| Replace owned data | 0 | 2.24–2.27 | 2.11–2.25 |
| Replace owned data | 64 KiB | 67.69–70.31 | 67.69–67.69 |
| Replace owned data | 8 MiB | 31.25–39.06 | 36.44–44.25 |

The failure path corresponds to about 98–123 million operations/second and stale
rejection to about 1.28–1.30 billion/second in this tight loop. Metadata costs do
not grow with retained payload size. The first failure workload varies more
(individual batch averages 3.01–17.59 ns); subsequent medians overlap across
feature sets. These runs do not establish a meaningful feature-dependent change.
Owned-result timings include the system allocator's free behavior, which need not
grow monotonically with allocation size. Custom destructors may cost much more.

Every timed workload reported zero allocations and zero allocated bytes.
`RefreshableResource<Vec<u8>, ()>` occupies 48 bytes on this target, 24 beyond the
Vec descriptor. Retained buffers are neither cloned nor moved during refresh;
normal tests check pointer stability with a non-Clone 8 MiB payload and immediate
destruction of rejected results. One resource stores at most one value, one error,
and one pending ID; it has no completion queue. The owned-result benchmark prepares
at most 136 MiB of payloads (one retained + 16 incoming 8 MiB buffers), outside the
timer. This is an owned-payload bound, not an RSS measurement or a runtime queue
benchmark. End-to-end task delivery is outside this synchronous state type.

## Regression review budgets

For this machine/toolchain, investigate repeated run medians above 12 ns for
begin+failure, 10 ns for begin+cancel, 1 ns for stale-error rejection, 1.2 ns for
empty owned rejection, 3 ns for empty replacement, and 90 ns for either nonempty
owned-result path. These workload-specific review thresholds exceed the measured
variation; they are not CI wall-clock assertions or portable promises. Any
allocation in a measured operation, payload copying during refresh, or retained
obsolete completions needs review regardless of timing. The accepted cost is
constant metadata plus destruction of caller-owned values, which supports typed
errors and deterministic stale-result rejection without payload-size overhead.

## Fresh queries

Roadmap item 22 was measured on 2026-12-15 on the same Mac mini, macOS build,
and Rust toolchain described above. The before runs used commit
`301c34f8153761cdf148ceff2b12f6f5f1a56064`. The after runs used the item 22
working tree based on that commit.

```text
1e84c42cef571f17994ec978598a3621f7af31b54a22c7f82e7b35e43a399194  src/resource.rs
265f5cd0e000812afb5bb568363024e0523086e2cd293193b9185707d0d3b760  benches/refreshable_resources.rs
```

Run these optimized commands three times each, sequentially.

```sh
cargo bench -p tui-dispatch-core --bench refreshable_resources --no-default-features --offline
cargo bench -p tui-dispatch-core --bench refreshable_resources --all-features --offline
```

The before and after runs used the existing refresh and stale-reply workloads
described above. The after runs also time superseding a pending request using
`begin()` and `begin_fresh()` with the same preloaded `Vec<u8>` sizes. The
drop-only control clears a preallocated `Option<Vec<u8>>`. Each workload has one
warmup and nine measured batches of 16,384, 256, or 16 inputs for the empty,
64 KiB, or 8 MiB payload respectively. Retained starts traverse each batch
128 times to resolve sub-nanosecond costs at the smallest batch size. Fresh
starts and the drop-only control traverse it once. Timing excludes allocation,
initialization, and final batch cleanup. The largest batch owns 128 MiB of data
at setup. All timed workloads reported zero allocations.

Ranges show the lowest and highest of three run medians in ns/op for each
feature set.

| Workload | Payload | Minimal features | All features |
| --- | ---: | ---: | ---: |
| Retained start | 0 B | 0.697–0.716 | 0.699–0.737 |
| Fresh start | 0 B | 0.890–0.893 | 0.888–0.893 |
| Drop payload only | 0 B | 0.407–0.409 | 0.407–0.524 |
| Retained start | 64 KiB | 0.566–0.567 | 0.558–0.566 |
| Fresh start | 64 KiB | 32.227–32.715 | 32.227–32.391 |
| Drop payload only | 64 KiB | 32.062–32.066 | 32.062 |
| Retained start | 8 MiB | 0.610–0.631 | 0.610 |
| Fresh start | 8 MiB | 33.812–44.250 | 31.250–39.062 |
| Drop payload only | 8 MiB | 28.688–44.250 | 31.250–33.812 |

Across sizes and feature sets, begin plus cancellation was 8.301–8.363 ns
before and 8.339–8.366 ns after. Begin plus failure was 8.148–10.613 ns before
and 8.150–10.407 ns after. Stale-error rejection shifted from 0.720–0.760 ns to
0.739–0.768 ns and remains within the 1 ns review budget. For stale owned
8 MiB results, medians were 44.312–52.125 ns before and 46.875–52.062 ns after.

Fresh starts cost about 0.16–0.20 ns more than retained starts with empty
buffers. At 64 KiB, fresh-start medians were within 0.7 ns of the drop
control in every run. The largest 8 MiB gap between medians in the same run
was 5.25 ns, with fresh-start samples ranging from 23.438 to 54.688 ns.
Immediate payload destruction accounts for most of the fresh-start cost
with nonempty buffers. For this machine, review repeated empty fresh-start
medians above 1.3 ns, repeated gaps above 12 ns between fresh starts and
the drop control for either nonempty size, or any allocation during a start.

## Stream delivery

Roadmap item 05 benchmarks and results are documented in [stream_policies.md](stream_policies.md).

## Reducer composition

Roadmap item 06 benchmarks and results are documented in [reducer_composition.md](reducer_composition.md).
