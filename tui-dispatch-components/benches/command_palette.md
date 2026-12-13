# Command palette performance

Roadmap item 14, measured 2026-12-13 on a Mac mini (Mac16,10, Apple M4,
4 performance and 6 efficiency cores, 16 GB RAM), Darwin 25.6.0 arm64.
Rust 1.95.0 (`59807616e`, LLVM 22.1.2). The benchmark measures the item 14
working tree based on `35cf9a3cc1079abc4fc7228c917f9200d568ca69`.

```sh
cargo bench --offline -p tui-dispatch-components --bench command_palette
```

The optimized runs use default features with no debug or test time tracking.
Each workload has a warmup batch, seven timed batches, and a separate batch
counting allocations and reallocations. Registry registration and terminal
rendering are outside the timed workload. Each registry has 26 shortcuts, four
descriptions of command categories, and half its commands enabled. The search
workload alternates a description, two terms, a shortcut, and a miss. Opening
includes generating help, building the search index, and dropping the palette.

Ranges are the lowest and highest batch medians across three process runs.

| Operation | 32 commands | 256 commands | 1024 commands | Allocation requests per operation |
| --- | ---: | ---: | ---: | ---: |
| Existing cached key lookup | 10.5–20.5 ns | 10.5–10.6 ns | 10.6–11.0 ns | 0 |
| Shortcut lookup and invocation | 18.8–22.2 ns | 20.1–21.0 ns | 22.5–23.2 ns | 0 |
| Generate help | 0.36–0.44 µs | 2.38–2.70 µs | 10.39–10.89 µs | 1 |
| Open palette | 1.35–1.44 µs | 9.30–9.58 µs | 37.03–38.46 µs | 34 / 258 / 1026 |
| Warm search | 0.32–0.34 µs | 2.22–2.39 µs | 8.72–8.84 µs | 1 |

In the first process the 32-command lookup samples ranged from 16.6 to 30.0 ns.
In the other two processes they stayed within 10.3–10.7 ns. At 256 and 1024
commands, registry invocation added about 10–13 ns for the definition lookup,
availability check, and action factory. Direct `Keybindings` callers use the
existing lookup path.

An initial palette implementation used formatting and lowercasing allocations
for each command. In one process run, opening 1024 commands took 136.59 µs
(135.93–139.48 µs across batches) and made 4130 allocation requests. Building
each search string in one buffer brings that to 1026 requests for this ASCII
fixture. Non-ASCII metadata uses Unicode lowercasing, which can allocate a
second buffer. Warm search reuses the result buffer and allocates once to
normalize the query.

Review triggers for these fixtures on the same machine are a median above
40 ns or any allocation for shortcut invocation, above 2.5/15/60 µs for
palette opening, or above 0.6/4/15 µs for warm search at the three command counts.

## Mounted palette

Roadmap item 17, measured 2026-12-13 on the same Mac mini (Mac16,10, Apple M4,
16 GB RAM), Darwin 25.6.0 arm64, with Rust 1.95.0 (`59807616e`, LLVM 22.1.2).
The before run uses commit `8d2e3e6aa6c8915b06f812e24e647facf6b6dd8b`; the
after run uses the item 17 working tree based on that commit. Both use the
release benchmark and the crate's default feature set, with no debug or virtual
time.

```sh
for run in 1 2 3; do
  cargo bench --offline -p tui-dispatch-components --bench command_palette
done
```

Results are ranges of process medians across three runs, with seven steady-state
timed batches per process. Each operation has a warmup and a separate allocation
batch. The mounted workloads reuse item 14's registry sizes, descriptions, 26
shortcuts, and state-dependent availability. Input alternates Space and Backspace
with `open` as the base query, either directly or through the modal EventBus and
host. Warm draws use a 60×8 test terminal and show five result rows. Rebinding
alternates F1 and F2 for the first command and drives the next input. The
standalone comparison rebuilds the palette and reapplies its query after rebinding.

| Operation | 32 commands | 256 commands | 1024 commands | Allocation requests per operation |
| --- | ---: | ---: | ---: | ---: |
| Item 14 warm search before | 0.308–0.328 µs | 2.234–2.307 µs | 8.599–9.050 µs | 1 |
| Item 14 warm search after | 0.183–0.185 µs | 1.141–1.165 µs | 4.302–4.411 µs | 1 |
| Item 14 palette opening before | 1.30–1.44 µs | 8.96–9.29 µs | 36.60–37.20 µs | 34 / 258 / 1026 |
| Item 14 palette opening after | 1.44–1.51 µs | 9.86–11.03 µs | 38.00–41.46 µs | 34 / 258 / 1026 |
| Standalone input | 0.184–0.191 µs | 1.205–1.213 µs | 4.585–4.727 µs | 1 |
| Mounted routed input | 0.258–0.271 µs | 1.194–1.296 µs | 4.422–4.626 µs | 4 |
| Standalone draw | 15.64–15.98 µs | 15.43–15.47 µs | 15.24–15.55 µs | 67 |
| Mounted draw | 15.67–16.27 µs | 15.34–15.86 µs | 15.35–15.90 µs | 67 |
| Registry rebind alone | 4.93–5.66 µs | 5.14–5.40 µs | 4.95–5.15 µs | 194 |
| Rebind and reopen, then input | 6.76–7.56 µs | 16.60–16.89 µs | 48.26–49.88 µs | 230 / 454 / 1222 |
| Rebind and route mounted input | 6.16–6.88 µs | 12.39–13.03 µs | 33.15–34.12 µs | 199 |

The initial mounted implementation formatted every matching row. At 1024 commands
its warm draw measured 60.07–60.82 µs and made 1581 allocation requests. Drawing
only the viewport brings that to 15.35–15.90 µs and 67 requests. Parsing the first
search term once per edit roughly halves warm search latency at the two larger
sizes. The mounted input path adds three allocation requests through EventBus
routing. At 32 commands it adds about 65–87 ns per edit. Rebinding 1024 commands
reuses search buffers and saves 1023 allocation requests compared with reopening.

The standalone palette's measured cold opening cost increased by up to about 5 µs
at 1024 commands and stays inside the item 14 budget at each size with the same
allocation counts. The largest median for invocation stayed below 25 ns with zero
allocations. At 1024 commands, mounted draw batches ranged from 15.24 to 15.95 µs
and mounted rebind batches ranged from 33.05 to 34.17 µs.

Review triggers on this machine are mounted input above 0.4/2/7 µs at the
three command counts, mounted drawing above 22 µs at any size, or mounted
rebinding and input above 9/17/44 µs. Review any increase above 4 allocation
requests for a warm routed edit, 67 per warm frame, or 199 per mounted rebind
with these workloads.
