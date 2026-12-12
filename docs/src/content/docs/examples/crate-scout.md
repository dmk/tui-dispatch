---
title: Crate Scout
description: Search an offline crate catalog with mounted components and cancellable effects
---

Run the example from the repository root.

```sh
cargo run -p crate-scout
```

Type or paste `tui` and press Enter. Use ↑/↓ to select a crate, Page Up/Down
to change pages, and Enter to inspect the selected package. In the detail view,
use ↑/↓ to scroll and Escape to return to the same results row. The bundled
catalog is a snapshot of published crate manifests. Search and detail views
work offline.

Use `/` to edit the query again or F5 to refresh the current page. A refresh
keeps cached rows visible and preserves the selected crate by name when the
reply arrives. Escape cancels a pending search or refresh from the results
screen. Ctrl+P opens the command palette with the first enabled command selected.
Ctrl+C quits from the main screens.

## Inspect a live session

```sh
cargo run -p crate-scout -- --debug
```

Search for `tui`, then press F12 to freeze the frame. Press A to inspect the
submit and completion actions, S to see the query and cached results state, or C
to inspect the mounted widgets. Press F12 again to resume. W saves a JSON state
snapshot while the debugger is open. This mode uses the built-in
[debug layer](../../debugging/debug-layer/).

## Patterns to copy

- Keep the submitted query, page, selection, and request state in the store.
  Carry the loaded crate and its scroll position in the details screen variant.
- Keep reducers synchronous. Emit effects to start or cancel work. Give searches
  a shared task key so new work cancels the previous task, and validate request
  identity before applying a completion. Use `RefreshableResource::begin()` when
  a refresh should keep cached results visible.
- Mount the search field, result list, and palette through ComponentHost. Use
  EventBus modal routing for the palette and one command registry for command
  execution, shortcut lookup, and footer help. Keep the registry outside the
  serializable store.
- Reuse the interactive reducer, routing, and effect handler when testing. Inject
  a backend that controls when replies arrive, then check the resulting actions
  and state through the usual application loop.

## Temporary wiring

| Workaround in Crate Scout | Roadmap follow-up |
| --- | --- |
| `src/terminal.rs` forwards one terminal event at a time so buffered Enter sees the draft from the preceding key. | Item 21 moves this ordering guarantee into the runtime. |
| `src/state.rs` replaces the resource for a fresh page or query and keeps an app-wide request serial to reject older replies. | Item 22 adds a fresh-start operation that clears the data and advances the resource's existing generation. |
| `scenario/` injects raw events into the real loop and waits for task completion or cancellation explicitly. | Item 23 adds a deterministic harness for routed runtimes and mounted widgets. |
| `src/app.rs` and `src/ui.rs` share the registry through `Rc<RefCell<_>>`, supply a palette props adapter, and route live shortcuts by hand. | Item 25 simplifies mounted palette and live shortcut setup. |

The interactive app lives in `src/`. The scripted runner and its controlled
backend live in `scenario/`, and release benchmarks live in `benches/`.
The default build includes the debugger and the scenario CLI. For an
interactive-only build, use `cargo run -p crate-scout --no-default-features`.
Add `--features observation` to include the debugger in that build.

## Run a headless scenario

```json
{
  "observe": true,
  "steps": [
    {"paste": "tui"},
    {"press": "enter"},
    {"complete": {"request": 1, "items": ["ratatui"], "pages": 1}},
    {"press": "enter"},
    {"press": "esc"}
  ]
}
```

Save it as `scenario.json` and run the following command.

```sh
cargo run -p crate-scout -- --headless-scenario scenario.json
```

The example runs the same routed event loop on a test terminal and emits one
JSON state per step. The scripted backend releases replies on demand and
records when a keyed task is dropped. A reply supplied after cancellation still
goes through the completion action, where the reducer can reject it. The
scenario driver currently injects raw events into the production loop and
coordinates task completion directly. Set `"observe": false` to run without
collection.
