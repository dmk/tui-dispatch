# Restored state in dispatch history

Roadmap item 16, measured 2026-12-13 on a Mac mini (Mac16,10, Apple M4, 16 GiB),
macOS 26.6.2 (25G83), arm64, Rust 1.95.0 (`59807616e`, LLVM 22.1.2). The
baseline is `496c1b8c8c0d1b7cbd643655c913f57dfb40e8de`. The comparison uses
this implementation with the same Cargo.lock
(SHA-256 `27723d1b1f7763d1d0ef4f025672d8e6c2f451d27a43440bd7a4c7ad3b61bd55`).

## Reproduction

```sh
cargo bench --offline -p tui-dispatch-debug --no-default-features --bench restore_history
cargo bench --offline -p tui-dispatch-debug --no-default-features --bench debug_observation
```

Archive the baseline, copy Cargo.lock and `restore_history.rs` into it, and
register the new benchmark target from the debug crate's Cargo.toml. Build the
two revisions with separate target directories and `--no-run`, then alternate
before/after and after/before process order for five pairs without builds or
tests running. [Raw results and binary hashes](results/restore-history/)

A cycle restores state once or eight times through the runtime's processing
command API and dispatches one action through its observed store. It includes
constructing the input state and excludes rendering. The 64-record history is
prefilled before timing. Each process runs one warmup and nine samples of 128
cycles per case. The socket cases use a separate Tokio worker for transport.
An attached reader polls incremental history, and a slow reader leaves a
full snapshot body unread. Allocation probes run without socket workers and
measure net live heap and peak growth relative to prefilled history.
Diff timings measure selection against a state with a single changed field.
State restore requires core's debug feature. The no-observer and disabled
cases exercise the restore path with ordinary observation inactive.

## Results

Ranges span the five run medians, in µs per cycle. Paired change is the median
of the five within-pair percentage changes.

| State and observer | Restores | Before | After | Paired change |
| --- | ---: | ---: | ---: | ---: |
| Scalar, no observer | 1 | 0.18–0.57 | 0.18–0.58 | +3.2% |
| Scalar, disabled | 1 | 0.26–0.86 | 0.29–0.94 | +9.1% |
| Scalar, collecting | 1 | 0.39–1.27 | 0.41–1.29 | +7.4% |
| Scalar, collecting | 8 | 2.35–4.56 | 2.60–4.85 | +11.3% |
| 4 KiB, collecting | 1 | 0.64–1.10 | 0.69–1.20 | +9.1% |
| 4 KiB, collecting | 8 | 3.44–4.63 | 3.68–4.93 | +6.5% |
| 64 KiB, collecting | 1 | 3.30–3.83 | 3.52–4.10 | +7.0% |
| 64 KiB, collecting | 8 | 19.91–21.61 | 20.87–22.82 | +12.7% |
| 4 KiB, attached reader | 1 | 0.62–0.84 | 0.68–0.79 | +5.9% |
| 4 KiB, slow reader | 1 | 0.57–0.69 | 0.61–0.68 | +6.3% |

Scalar scheduler variation is most visible in the first pair. The disabled
64 KiB, eight-restore case showed a +28% paired median and changes in both
directions, with ranges of 16.11–21.07 µs before and 16.18–21.24 µs after.
Explicit restore serializes a checkpoint even with dispatch collection
disabled. With the record feature, restore also allocates a shared handle for
the baseline. Accept the added time on the explicit restore path. Retaining
one baseline in the record lets later readers inspect the same boundary.

| State | Checkpoint JSON bytes | Restored record JSON bytes, before → after | Additional retained heap at 64 restored records | Diff medians, before → after |
| --- | ---: | ---: | ---: | ---: |
| Scalar | 49 | 178 → 234 | 44,096 B | 0.26–0.68 → 0.25–0.66 µs |
| 4 KiB | 4,145 | 4,274 → 8,426 | 306,240 B | 0.35–0.57 → 0.35–0.53 µs |
| 64 KiB | 65,585 | 65,714 → 131,306 | 4,238,400 B | 1.49–1.63 → 1.49–1.64 µs |

Wire and recording framing bytes are excluded from these JSON sizes. The heap
probe starts with the record slots already populated, so the figures isolate
the cost of retained baselines. Repeating the restore eight times per cycle
produces the same retained sizes. The peak increase over prefilled history in
the 64 KiB case was 4,370,808 B with one restore and 4,370,850 B with eight.
The baseline is shared with the immediate checkpoint in memory. Its JSON
appears once in the first post-restore record.

For same-machine review, investigate repeatable collecting medians above
1.35 µs at 4 KiB or 4.3 µs at 64 KiB for one restore, and 5.2 µs or 24 µs
respectively for eight restores. At 64 KiB, review additional retained heap
above 4.25 MB for 64 restored records or selected diff medians above 1.8 µs.
For the 4 KiB one-restore socket cases, review repeatable medians above
0.9 µs for active and 0.8 µs for slow readers. These are review thresholds
for this measured workload.

## Ordinary dispatch

The `debug_observation` comparison covers dispatches without restores, with
collection disabled or enabled and with different history read rates. At
capacity 64 and without reads, active collection ranged from 356–444 ns before
to 358–424 ns after for 4 KiB and from 1,328–1,377 ns to 1,343–1,382 ns for
64 KiB. Paired medians changed by −0.3% and +0.6%, respectively. Allocation
counts stayed the same. A full 64-record history added 504 retained bytes net
in all active workloads, including the optional baseline slots.
