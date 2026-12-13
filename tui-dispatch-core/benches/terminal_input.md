# Terminal input performance

Roadmap item 18, measured 2026-12-13 on a Mac mini (Mac16,10, Apple M4, 16 GB
RAM), Darwin 25.6.0 arm64. Rust 1.95.0 (`59807616e`, LLVM 22.1.2). The key
baseline uses commit `1ef90eaff0066c053c373569dd69b979510abb75` with the key
burst fixture. The current results use the item 18 working tree based on that
commit. The release runs use the minimal core configuration.

```sh
for run in 1 2 3; do
  cargo bench --offline -p tui-dispatch-core --bench terminal_input --no-default-features
done
```

The table shows ranges of process medians across three runs. Each run warms
each workload, records seven timed batches, and then counts allocation
requests and bytes in a separate batch. The key workload alternates four
keys through normalization and EventBus with one focused handler and a warm
keymap. Focus alternates gained and lost events. The paste and focus routing
workloads run with one or eight handlers that receive the full event and emit
zero actions.

Paste normalization starts with owned Crossterm payloads prepared before each
batch. It moves their buffers into shared event values and retains the outputs
until the batch ends. Paste routing starts with an already normalized event.
These measurements exclude terminal polling, payload construction, rendering,
and reducer work.

| Operation | Batch size | Median ns/event | Allocations/event | Bytes/event |
| --- | ---: | ---: | ---: | ---: |
| Normalize and route keys before | 100,000 | 87.6–107.3 | 3 | 92 |
| Normalize and route keys after | 100,000 | 89.7–104.3 | 3 | 92 |
| Normalize 32 B paste | 20,000 | 10.4–10.6 | 1 | 40 |
| Normalize 4 KiB paste | 2,000 | 10.2–11.3 | 1 | 40 |
| Normalize 1 MiB paste | 24 | 12.1–12.2 | 1 | 40 |
| Route paste to one handler, all sizes | 50,000 | 51.1–54.4 | 2 | 32 |
| Route paste to eight handlers, all sizes | 50,000 | 112.3–120.6 | 2 | 144 |
| Route focus to one handler | 50,000 | 49.5–51.5 | 2 | 32 |
| Route focus to eight handlers | 50,000 | 104.1–107.7 | 2 | 144 |

The key burst's median ranges overlap and allocations stayed at three per event.
The before and after timed batches ranged from 86.3 to 114.6 ns and 89.1 to
159.8 ns respectively. For 1 MiB pastes, normalization batches ranged from
10.4 to 15.6 ns and eight-handler routing from 108.5 to 121.2 ns. The 40-byte
shared allocation moves the original string and makes routing allocation costs
independent of payload size. An owning-crate test checks both the original
buffer address and shared ownership as the event passes through handlers.

Review triggers on this machine are medians over 125 ns for keys, 20 ns for
normalization, 70 ns for one-handler routing, or 155 ns for eight-handler
routing. Review any increase in measured allocations or bytes and any
payload-size dependence in routing.
