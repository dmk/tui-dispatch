---
title: Dispatch observation
description: Collect action outcomes and state snapshots without an overlay
---

`DebugCollector` captures dispatches without a terminal, a debug overlay, or a
connected debugger. Attach it to a store, then use that store directly or pass it
to `Runtime::from_store`:

```rust
use serde_json::json;
use tui_dispatch::{Runtime, StoreWithMiddleware};
use tui_dispatch::observe::{DebugCollector, DebugStoreExt};

let collector = DebugCollector::new(json!({ "count": 0 }), 256);
let store = StoreWithMiddleware::new(state, reducer, middleware)
    .with_observer(collector.observer());
let runtime = Runtime::from_store(store);
// Run the runtime, then inspect collector.records().
```

The collector lives in `tui_dispatch_debug::observe` and is also re-exported by
`tui_dispatch::observe` when the facade's `debug` feature is enabled. State and
actions must implement `serde::Serialize`; effects need no additional traits.
`Store` supports the same attachment API.

Each record contains a sequence number, action ID, injecting parent ID, action
name and serialized payload, outcome, change flag, and full JSON state snapshot.
Applied actions are captured immediately after their reducer, before
`Middleware::after` and injected actions. Cancelled actions and dispatch-limit
rejections capture the unchanged state at that boundary. A reducer reporting no
change still produces an applied record. The change flag excludes child actions.
Direct `state_mut` edits and reducer panics do not produce records.

The oldest records are evicted at the configured capacity. IDs keep increasing
across eviction and are scoped to the collector; a parent may already be evicted.
Cloned collectors share history. Create a separate `observer()` handle for each
store to keep injection ancestry separate. `initial_state()` returns the snapshot
you supplied at construction; collection does not validate it against the store.

`collector.set_enabled(false)` retains history and skips new serialization.
Capacity zero disables collection. Re-enabling preserves sequence numbers; work
processed while disabled is absent from history. Serialization errors appear in
`serialization_errors`, with `null` for the failed payload or snapshot.

Capacity bounds record count, not bytes. Full snapshots scale with state size,
and `records()` clones the retained history. Use a modest capacity and avoid
copying large histories on every dispatch. No background workers or I/O run in
the collector. The overlay's existing action logging remains independent.

For a separate terminal UI, expose this collector through the
[standalone debugger](/debugging/debugger-attach/).

For custom observers, enable `tui-dispatch-core`'s `debug` feature and implement
`observe::DispatchObserver`. This borrowed callback requires no serialization.
Install it with `set_observer`; `clear_observer` removes it. Observer panics
propagate. With `debug` compiled out, the store has no observer field or callbacks.

## Causal tracing

With the `tasks` feature enabled, runtime observation also links actions to their
emitted effects, managed tasks, and completion actions:

```rust
use tui_dispatch::observe::{DebugCollector, DebugRuntimeExt, TraceEvent};

let collector = DebugCollector::new(serde_json::json!(null), 256);
let runtime = Runtime::new(state, reducer).with_observer(collector.observer());
// Run with an effect handler that calls ctx.tasks().spawn(...) or .debounce(...).
for event in collector.trace() {
    if let TraceEvent::Action { name, parent_task: Some(task), .. } = event {
        println!("{name} completed task {task}");
    }
}
```

`TraceEvent::Effect` identifies its emitting action and its index in that action's
own effect list. `TaskStarted` identifies the effect handler and task key. Each
spawn, including replacement under the same key, gets a distinct ID. Completion
ancestry travels alongside the action through the runtime queue; matching names,
payloads, and completion order have no role in correlation. Injected actions retain
their injecting parent, and their effects retain the correct emitting action.

Action IDs now share a collector-local namespace with effect and task IDs; use
`sequence` for dispatch cursors and ordering. `DebugRecord::action_id` matches the
corresponding trace action ID. The trace has its own event-count capacity, equal
to the record capacity. Effects and tasks can evict older trace events before their
associated action records expire; references to evicted ancestors remain valid IDs.
`trace()` clones only the retained events. Trace graphs are currently available
locally through this API; socket snapshots and recording files still carry dispatch
records, without the effect/task graph.

Cancellation before task completion produces no completion action. A dispatch
rejected after partial reduction may contain emitted effects in the trace, but
its handlers do not run. Disabling collection skips new events and serialization;
re-enabling starts a new causal generation so old tasks cannot acquire misleading
parents across the gap. Direct emissions via `ctx.emit`, raw action senders,
subscriptions, and tasks started outside an effect handler have no task parent.

Use `tasks.resume_and_send()` (also available on its pause handle) to deliver paused
completions while preserving metadata. The embedded debugger also preserves this metadata.
`resume()` still returns plain actions for manual processing and discards their
causal metadata. Effects need no `Debug`, `Clone`, or `Serialize` bound. Custom
core observers can opt into the defaulted effect/task hooks without serialization.
