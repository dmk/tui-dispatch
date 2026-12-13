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
