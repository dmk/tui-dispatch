# Debugger processing controls

Item 13, measured on macOS 26.6.2 (25G83), arm64, Rust 1.95.0
(`59807616e`, LLVM 22.1.2), Cargo bench profile. Before is
`bd53872ba8f7e555b88188f6e3d6e4661755acd5`; after is this implementation
on top of that commit. Hardware: Mac16,10, Apple M4, 16 GiB RAM. Both use the working tree's Cargo.lock. The machine is
the same Mac mini used for the earlier debugger measurements; CPU scheduling
and warmup cause substantial scalar-case variation, so retain all raw samples.

## Reproduction and scope

```sh
cargo bench --offline -p tui-dispatch-debug --bench debug_observation
cargo bench --offline -p tui-dispatch-debug --bench debug_transport
cargo bench --offline -p tui-dispatch-debug --bench debug_controls
cargo bench --offline -p tui-dispatch-debug --bench debug_controls --features tasks
cargo bench --offline -p tui-dispatch-debug --bench debug_controls --features tasks,testing-time
```

Archive the before commit to a temporary directory and copy Cargo.lock into it.
Build the observation/transport benchmarks there and in the working tree with
`--no-run`, preserving each executable before rebuilding. Run three before/after
pairs, alternating execution order, with no builds/tests running. The paired
runs here used default debug-crate features (core debug enabled; testing-time off).
Each raw file in [results/controls/](results/controls/) identifies its workload,
including disabled collection, no server, idle client, active reader and slow
client modes. Observation includes allocation/retained-heap probes. Transport
includes full snapshots, incremental updates, gaps and reconnects.

`debug_controls` uses a real production runtime, injected idle event source,
1x1 TestBackend and 1,024 queued actions; it uses no harness or virtual time.
One warmup plus nine timed batches excludes state/queue/terminal setup. The
adapter requests one step per root; this is runtime execution cost, not socket
round-trip latency. A step requests a redraw, so its cost includes the empty
frame. Cases use scalar, 4 KiB and 64 KiB states with capacity 64, with collection
disabled/enabled. Restore samples time queue replacement and cancellation
requests for 0/32/1,024 roots and, with tasks enabled, the same number of pending
tasks. Future destruction happens at subsequent scheduler yields outside the
restore timer; correctness tests separately assert actual future destruction.
`/usr/bin/time -l` records whole-process RSS, including setup and allocator caches.
The testing-time run still uses real elapsed time and separately measures the
compiled wake-tracking configuration.

## Paired results

Ranges are the minimum–maximum of three per-run medians, ns/dispatch, capacity 64:

| State / mode | Before | After |
| --- | ---: | ---: |
| scalar / disabled | 6.02–19.21 | 6.84–19.04 |
| scalar / collecting | 217.94–676.92 | 217.93–682.29 |
| 4 KiB / disabled | 23.11–27.83 | 23.76–24.74 |
| 4 KiB / collecting | 371.91–380.70 | 374.51–378.91 |
| 64 KiB / disabled | 59.57–61.20 | 58.11–59.24 |
| 64 KiB / collecting | 1388.02–1406.58 | 1384.77–1399.09 |

Allocation counts and bytes allocated per dispatch are unchanged in all paired
observation cases. Collector retained/peak heap increases by 32 bytes, the
optional restored checkpoint. A restored checkpoint additionally retains one
serialized state until the next observed action; history capacity still bounds
record count rather than payload bytes.

Capacity-64 full-snapshot p50 latency ranges (us) are 161.54–186.96 before versus
162.04–186.25 after for scalar state, 422.12–533.42 versus 534.58–540.00 for
4 KiB, and 5235.71–5257.17 versus 5225.46–5238.92 for 64 KiB. The 4 KiB result
has a faster before outlier; its two other before medians are near 533 us.
Accept the observed after upper range as the baseline, without claiming a
speedup. Attached scalar dispatch samples also vary widely; raw distributions
are retained rather than treating their slowest sample as a reproducible
regression. No additional per-client action-history queue is introduced.

## Initial runtime baseline and review budgets

With tasks off and collection enabled, normal/stepped ns per root ranges are
349–646 / 368–387 (scalar), 450–469 / 474–487 (4 KiB), and
1280–1293 / 1311–1332 (64 KiB). Disabled stepped processing is 205–337 ns/root.
Accept the measured per-step redraw/control work. Restore with no queued roots
costs 208–375 ns across sizes; discarding 1,024 roots costs 3.17–3.46 us.

Keep the existing causal-tracing dispatch/transport review budgets. For this
new 1x1 runtime workload, investigate repeatable collecting-step medians above
500 / 600 / 1600 ns (scalar / 4 KiB / 64 KiB), disabled steps above 400 ns,
and task-free 1,024-root restore above 5 us. These are same-machine manual
review triggers derived from these samples, not CI timing assertions. Slow
consumer and allocation comparisons remain in the paired raw reports. The
minimal build compiles these controls out; this report does not add a new
minimal-build runtime comparison to the existing lifecycle/runtime baselines.

Task-enabled collecting steps cost 369–383 / 465–475 / 1341–1378 ns/root
(scalar / 4 KiB / 64 KiB). The separate tasks+testing-time build costs
363–648 / 484–565 / 1315–1346 ns/root. Cancelling 1,024 pending tasks and
discarding 1,024 roots costs 14.79–15.46 us in production, versus 15.33–26.96 us
with testing-time enabled, across state sizes. This is cancellation-request cost,
not a claim about when all destructors finish. Whole-process peak RSS ranges are
9.53–9.61 MiB (tasks) and 9.34–9.38 MiB (testing-time); setup and queued task
allocations are included. Use separate review triggers of 20 us for production
and 35 us for testing-time at 1,024 tasks/roots, and 12 MiB process RSS for this
full matrix. Allow 750 / 700 / 1600 ns collecting-step medians in the test-feature
build; its scalar warmup variation must not reset production budgets.
