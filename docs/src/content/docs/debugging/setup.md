---
title: Debugger setup
description: Run examples for dispatch observation, the in-app overlay, recordings, and live attachment
---

The `tui-dispatch` facade enables `debug` by default. With default features
disabled, enable `features = ["debug"]` to use these examples in your app.
Set `default-features = false` without `debug` for a minimal build. The examples
use no `tasks`, `subscriptions`, or `testing-time` features.

## Collect and record dispatches

[`observe_counter.rs`](https://github.com/dmk/tui-dispatch/blob/main/examples/debugger/src/observe_counter.rs)
attaches a `DebugCollector` with `DebugStoreExt::with_observer`. The collector
serializes the action and state after each dispatch. The example prints both
records and can save them to a new file. Both modes work without a terminal UI
on all supported platforms.

```sh
cargo run -p debugger-example --bin observe-counter
cargo run -p debugger-example --bin observe-counter -- counter.tuidbg
cargo run -p tui-dispatch-debug -- --recording counter.tuidbg
```

For a runtime you already own, attach the observer with `DebugRuntimeExt`.
Use `RecordingWriter` to append each record once, in dispatch order, and call
`finish()` to close the file. See [dispatch observation](../debug-observation/)
and the [recording file guide](../recording-files/).

## Open the overlay or attach a debugger

[`debug_counter.rs`](https://github.com/dmk/tui-dispatch/blob/main/examples/debugger/src/debug_counter.rs)
installs `DebugLayer::simple()` on a `Runtime`. Use ↑ and ↓ to change the count,
F12 to open the overlay, and `s` or `a` to inspect state or actions. The overlay
uses `DebugState` sections and keeps its own action log. It can run by itself on
supported terminals.

```sh
cargo run -p debugger-example --bin debug-counter
```

On Unix, start the same example with a socket path in a private directory.
The runtime observer and `DebugServer` share one collector, so late clients see
retained history. The socket is read-only unless you pass `--controls`.

```sh
socket_dir=$(mktemp -d)
echo "$socket_dir/counter.sock"
cargo run -p debugger-example --bin debug-counter -- --socket "$socket_dir/counter.sock"
```

In a second terminal, pass the printed path to the standalone debugger.

```sh
cargo run -p tui-dispatch-debug -- /path/to/counter.sock
```

## Opt in to typed controls

Restart the example with `--controls` alongside `--socket`. The overlay's
`with_processing_controls::<State>(collector.clone())` shares the same
collector the runtime observes into and the server reads from. The action and
state types now also need `Deserialize` so the adapter can validate requests.

In the standalone debugger, use `P` to pause, `.` to step one queued action,
and `p` to resume. An embedded Unix client can also inject a typed action.
The counter's `Add(3)` action uses the following JSON representation.

```rust
use tui_dispatch::{control::DebugCommand, transport::DebugClient};

let mut client = DebugClient::connect(socket_path).await?;
client.command(DebugCommand::Inject(serde_json::json!({"Add": 3}))).await?;
```

The reply confirms that the request was queued. Inspect a subsequent snapshot
to see the applied state. See [standalone debugger controls](../debugger-attach/#processing-controls)
for stepping, restoration, and disconnect behavior.
