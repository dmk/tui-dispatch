# Debug protocol performance

Roadmap item 11, measured 2026-11-08 on a Mac mini Mac16,10, Apple M4
(4 performance + 6 efficiency cores), 16 GB RAM, macOS 26.6.2 (25G83),
aarch64-apple-darwin. Rust 1.95.0 (`59807616e`, LLVM 22.1.2), optimized
Cargo bench profile. Before: `cc2fe0b78218590465ed7a254ceab11ae0e1919b`.
After: uncommitted implementation; exact source hashes are in
[`results/protocol-sources.txt`](results/protocol-sources.txt).

## Reproduction and scope

Set `DEVELOPER_DIR=/Library/Developer/CommandLineTools`. Run sequentially without
other build jobs, three times per case and feature configuration:

```sh
cargo bench --offline -p tui-dispatch-core --bench debug_dispatch --no-default-features
cargo bench --offline -p tui-dispatch-core --bench debug_dispatch --no-default-features --features debug
TUI_DEBUG_TRANSPORT_CASE=65536,64,delta-reader cargo bench --offline -p tui-dispatch-debug --bench debug_transport
TUI_DEBUG_TRANSPORT_CASE=65536,64,delta-reader cargo bench --offline -p tui-dispatch-debug --bench debug_transport --all-features
```

The transport matrix uses state sizes 0 / 4096 / 65536 bytes, capacity 64, and
modes `disabled`, `no-server`, `reader`, `slow`, `delta-reader`, `delta-slow`.
The last two replace full-snapshot polling/unread replies with history updates.
The initial comparison only has the original four modes. Additional scaling
runs use 4096 bytes, capacities 1 / 1024, and `delta-reader`, in both feature sets.

Default debug-crate features include core debug; all features add tasks,
subscriptions, and JSON schema. Neither enables `testing-time`. Core production
sources are unchanged; minimal/debug-only measurements separately check the
compiled-out and unobserved paths (0.91–2.05 / 0.99–1.12 ns plain dispatch,
19.46–21.00 / 19.88–22.33 ns middleware dispatch). Their comparisons remain in
[transport.md](transport.md); this implementation adds no core hook.

Build the before revision in an archived tree with the same ignored `Cargo.lock`.
Use a **separate target directory** for that tree, and save each built executable
before switching feature sets. The paired comparison alternates the saved before
and after binaries, reversing execution order every other pair: five pairs per
size and `disabled` / `no-server` mode, with both feature sets. Its raw results
are [`protocol-paired.txt`](results/protocol-paired.txt).

Each transport run uses two Tokio workers, 256 warmup dispatches, then nine
batches of 256 with 2 ms gaps. Actions contain an increment plus a string of
state size / 16. Dispatch figures are batch averages, not individual percentiles.
Reader tasks are stopped before sequential latency measurements. The slow client
reads a reply header and leaves the body unread; only large replies necessarily
exercise kernel backpressure. No per-client action queue is created.

After a full-snapshot warmup, measure 100 full round trips and 100 of each
incremental pattern: unchanged cursor, one new dispatch, capacity + 1 dispatches
(eviction gap), and reconnect with a current cursor. Dispatch/setup is outside
the latency timer. Reconnect includes negotiation, but excludes socket connect.
Updates include a current checkpoint even when no records are new. Wire sizes
include the JSON Result envelope, excluding request bytes and the four-byte header.
The benchmark counts response bytes without allocating another response buffer.

Raw matrices and build commands are in [`protocol-before.txt`](results/protocol-before.txt),
[`protocol-after.txt`](results/protocol-after.txt),
[`protocol-builds.txt`](results/protocol-builds.txt), and
[`protocol-scaling.txt`](results/protocol-scaling.txt).

## Dispatch and existing full snapshots

Sequential before/after runs had visible scheduling variation, especially for
small states. Interleaved no-client comparisons overlap across all sizes and
both configurations. For example, ranges of five per-run medians, ns/dispatch:

| State / mode | Default before | Default after | All before | All after |
| --- | ---: | ---: | ---: | ---: |
| Scalar, disabled | 3.9–9.3 | 3.7–7.3 | 5.2–14.5 | 4.4–14.3 |
| Scalar, collecting | 196–522 | 402–503 | 244–474 | 220–525 |
| 4 KiB, collecting | 523–915 | 585–862 | 809–915 | 796–936 |
| 64 KiB, collecting | 2095–3524 | 2455–2934 | 2155–3369 | 2050–3415 |

This does not establish a small percentage regression threshold. Session identity
is allocated once at construction; publish/observer dispatch paths are unchanged.
With incremental readers, capacity-64 dispatch medians were 240–671 / 388–517 /
1415–1632 ns across both configurations for the three sizes. Blocked incremental
readers were 209–492 / 364–426 / 1461–1643 ns. Full-snapshot readers had larger
outliers, up to 3853 ns in the largest case, still below item 08's 6 us review budget.

Existing full-snapshot reader p50 changed from 76–82 to 79–191 us (scalar),
389–422 to 413–851 us (4 KiB), and 5.28–5.32 to 5.46–5.58 ms (64 KiB), combining
both feature sets and three runs. The small-case increases and a large-case p95
outlier of 12.73 ms are accepted within the previous 0.5 / 1.5 / 8 ms p50 and
1 / 2 / 15 ms p95 review budgets. These noisy runs do not isolate their cause;
they must not be presented as proof that full snapshots got faster or have zero
cost. The standalone client now uses incremental polling.

## Initial incremental baseline

Capacity 64, after stopping the incremental reader. Ranges cover three runs and
both feature sets; p50/p95 are individual real-time request percentiles, us.

| State | Full JSON bytes | Unchanged JSON bytes | Unchanged p50 / p95 | One-new JSON bytes | One-new p50 / p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Scalar | 12,910 | 210 | 11–20 / 12–41 | 410 | 12–25 / 13–40 |
| 4 KiB | 295,534 | 4,306 | 12–14 / 15–20 | 8,858 | 23–26 / 27–35 |
| 64 KiB | 4,534,894 | 65,746 | 88–93 / 102–115 | 135,578 | 167–174 / 184–190 |

A gap returns all retained records plus the checkpoint and explicit missing range:
p50 79–199 us / 414–439 us / 5.48–5.60 ms; p95 94–359 us / 432–503 us /
5.69–5.82 ms. An unchanged reconnect, including hello, costs p50 22–45 /
24–25 / 103–107 us. Scalar reconnect p95 had a 361 us outlier; large-state p95
was 116–121 us. Reporting gaps does not reconstruct evicted events.

For 4 KiB states, capacity 1 → 1024 changes unchanged-poll p50 from 11.7–12.8 to
14.3–14.6 us. The retained history is scanned but its unchanged records are not
cloned/serialized. Gap recovery scales from 20.9–24.0 us to 6.88–6.97 ms p50
(7.18–7.50 ms p95 at capacity 1024). One-new polls remain 21.2–25.6 us p50.
An unchanged large-state poll is about 69 times smaller than its full snapshot;
at four polls/second it transfers about 0.26 MB/s instead of 18.1 MB/s.

## Memory and review budgets

Build `debug_transport_memory` with each feature set, then run its executable
under `/usr/bin/time -l`, with `TUI_DEBUG_TRANSPORT_CASE` as above. Do not wrap
Cargo/compilation in the RSS measurement. Three processes per size/mode/feature
are in [`protocol-memory.txt`](results/protocol-memory.txt). This counting-allocator
variant accounts for all threads and conservatively counts old/new realloc storage
together at the peak; its timings are not used for latency conclusions.

| State, capacity 64 | Incremental reader peak RSS | Unread reply peak RSS | Peak accounted heap, both modes |
| --- | ---: | ---: | ---: |
| Scalar | 2.89–3.05 MiB | 2.91–2.98 MiB | 0.283–0.303 MiB |
| 4 KiB | 4.38–5.05 MiB | 4.38–4.48 MiB | 2.312 MiB |
| 64 KiB | 32.86–37.27 MiB | 28.38–28.73 MiB | 33.194 MiB |

Every run returned to 1,868 live bytes after dropping the runtime and owned state,
independent of payload size. RSS includes allocator caches and OS/runtime costs.
Measurements include full/gap/reconnect requests after the original reader stops;
they exclude inspector rendering and its local history cache. Normal tests bound
that cache, verify gap notices survive unchanged polls, and reset it across sessions.
The server still bounds history by count, eight clients, and 16 MiB reply frames;
JSON copying scales with configured state/history sizes and is not a byte quota.

Accepted cost: one session identity per collector and one negotiation per connection;
per-poll checkpoint serialization remains proportional to current state size. No
additional collector history or dispatch queue is retained for disconnected/slow
consumers. Keep item 08's full-snapshot, 6 us dispatch, 50 MiB RSS, and 40 MiB
accounted-heap review triggers for its capacity-64 cases. Initial incremental
review triggers are p50 0.1 / 0.1 / 0.3 ms and p95 0.5 ms for unchanged, one-new,
and current-cursor reconnect across the measured sizes; gap recovery uses the
full-snapshot budgets. At capacity 1024 / 4 KiB, review unchanged p50 over 0.1 ms,
one-new p50 over 0.15 ms, or gap p50/p95 over 12/20 ms. These are same-machine
manual review thresholds based on measured variation, not CI timing assertions.
