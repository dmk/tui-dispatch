# Runtime backpressure performance

Roadmap item 19, measured 2026-12-13 on a Mac mini (Mac16,10, Apple M4, 16 GB
RAM), Darwin 25.6.0 arm64. Rust 1.95.0 (`59807616e`, LLVM 22.1.2).
The before comparison uses commit `1ef90eaff0066c053c373569dd69b979510abb75`
with the item 18 working tree. The after comparison adds item 19 to that tree.

```sh
cargo bench --offline -p tui-dispatch-core --bench causal_delivery --no-default-features --features tasks -- --mixed
cargo bench --offline -p tui-dispatch-core --bench runtime_backpressure --no-default-features --features tasks,subscriptions
cargo bench --offline -p tui-dispatch-core --bench runtime_backpressure --no-default-features --features tasks,subscriptions,debug
cargo bench --offline -p tui-dispatch-core --bench runtime_backpressure --no-default-features --features tasks,subscriptions,debug,testing-time
```

Each command was run three times. Tables show ranges of process medians. The
unbounded mixed fixture uses 99 timed samples per run. The new fixture uses
nine samples plus one warmup and a current-thread Tokio executor with a 1×1
test terminal. It forwards 8,192 stream items or starts 1,024 distinct tasks.
Each result carries a 1 KiB allocation created during delivery. Runtime,
producer registrations, and terminal setup are outside the timer. Rendering
is limited to the initial frame for throughput runs.

### Existing unbounded mixed delivery

| Task chains per run | Before, ns/chain | After, ns/chain |
| ---: | ---: | ---: |
| 32 | 355–1,066 | 366–1,074 |
| 256 | 386–465 | 438–991 |
| 1,024 | 499–641 | 556–624 |

The first process runs showed wide scheduling variance. In the two subsequent
runs at each configuration, the 256-chain medians were 386–390 ns before the
change and 438–448 ns after. The initial implementation stored the bounded
delivery future in every task. The final unbounded task path keeps synchronous
completion delivery and a channel tag for the shared sender. The observed
48–62 ns per chain is the observed increase for the shared sender and task path in
this synthetic workload.

### Saturated throughput

| Capacity | Stream ns/item, minimal | Task ns/item, minimal | Stream ns/item, debug compiled in | Task ns/item, debug compiled in | Stream ns/item, debug and tracking | Task ns/item, debug and tracking |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Unbounded | 78–214 | 117–203 | 86–235 | 130–228 | 88–203 | 161–245 |
| 1 | 352–418 | 422–437 | 414–522 | 436–476 | 462–581 | 500–531 |
| 16 | 181–185 | 310–314 | 221–258 | 332–364 | 241–267 | 401–416 |
| 256 | 179–180 | 241–245 | 235–266 | 285–298 | 251–258 | 314–327 |

The debug-compiled throughput cases use the same reducer with no debugger
adapter. The separately reported tracking configuration includes Tokio wake
tracking for managed tasks. Capacity one alternates producer and consumer
frequently. A larger capacity reduces handoffs and permits more queued
payloads.

### Paused production loop

These runs use real time and a local adapter applying the production processing
commands. A stream offers 2,048 payloads while the runtime is paused. Held
bytes count the live payloads in the queue and in the stream's single blocked
send. They exclude allocator overhead and queue metadata. After saturation,
the driver records wakes during a 1 ms idle timer. Step includes applying the
command and processing one action. Resume latency is amortized over the
remaining stream. Cancellation includes cancelling the source and dropping
the bounded queue. The unbounded queue retains admitted roots until runtime drop.

| Capacity | Held payload | Idle runtime wakes | Step, µs | Resume, ns/item | Cancellation, µs |
| --- | ---: | ---: | ---: | ---: | ---: |
| Unbounded | 2,048 KiB | 0 | 2.46–2.54 | 88–124 | 3.04–3.08 |
| 1 | 2 KiB | 0 | 2.33–2.46 | 475–589 | 9.75–10.92 |
| 16 | 17 KiB | 0 | 2.33–2.58 | 261–282 | 10.38–10.71 |
| 256 | 257 KiB | 0 | 2.08–2.25 | 249–260 | 36.25–36.50 |

The tracking build kept the same payload bound and zero idle wakes. At
capacity 16 its medians were 2.33–2.63 µs per step, 279–282 ns per resumed
item, and 10.75–11.67 µs for cancellation. The slowest individual production
step at that capacity was 15.46 µs.

Review on this machine if repeated 256-chain unbounded medians exceed 470 ns
after warmup, if the capacity 16 minimal stream or task medians exceed
230 or 365 ns/item respectively, or if capacity 16 debugger step, resume,
or cancellation medians exceed 4 µs, 340 ns/item, or 15 µs. The paused payload
bound and absence of an idle wake loop are deterministic expectations.

### Unbounded debugger transport recheck

Run the existing debugger fixture with its production features and Unix sockets.
At 256 pairs, one process run produced the following stepped medians across nine
timed batches, with separate allocation samples.

```sh
cargo bench --offline -p tui-dispatch-debug --no-default-features --features tasks --bench dispatch_order
```

| Mode | Million roots/s | Task p99, µs | Allocation requests/root | Bytes/root |
| --- | ---: | ---: | ---: | ---: |
| Collection disabled | 1.82 | 81.88 | 1.05 | 228.05 |
| Collecting, no client | 1.22 | 148.12 | 8.57 | 4999.93 |
| Polling client | 0.91 | 327.71 | 10.10 | 8453.97 |
| Unread client snapshot | 1.33 | 140.00 | 8.57 | 4999.93 |

The first transport recheck used 292.05 bytes per root in disabled stepped
delivery. Removing the extra nested async state from unbounded tasks saved
64 bytes per root across all four modes. The final allocation counts and
stepped timing stay inside the existing [dispatch order review budgets](../../tui-dispatch-debug/benches/dispatch_order.md).
