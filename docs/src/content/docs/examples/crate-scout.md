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

Crate Scout uses the default unbounded action queue. In the bounded test
configuration, typing while debugger processing is paused can fill the queue.
The first rejected edit then ends the run with a visible I/O error. The same
test installs `with_event_send_error_handler` to capture each rejected edit,
then resumes and submits the query using later keystrokes.

## Patterns to copy

- Keep the submitted query, page, selection, and request state in the store.
  Carry the loaded crate and its scroll position in the details screen variant.
- Keep reducers synchronous. Emit effects to start or cancel work. Give searches
  a shared task key so new work cancels the previous task. Carry the resource's
  request ID through the effect and completion. Use `begin_fresh()` for a new
  query or page and `begin()` to refresh with cached results visible.
- Mount the search field and result list through ComponentHost. Use
  `mount_command_palette_with_style` to bind the modal and install shortcuts
  from one registry. The registry also supplies the footer help and lives
  outside the serializable store. Request a redraw when rebinding so the
  palette and footer update on the next frame.
- Reuse the interactive reducer, routing, and effect handler when testing. Inject
  a backend that controls when replies arrive, then check the resulting actions
  and rendered state through the routed runtime harness.

## Project layout and features

The interactive app lives in `src/`. The scripted runner and its controlled
backend live in `scenario/`, and release benchmarks live in `benches/`.
The default build includes the debugger and the scenario CLI, which enables
the runtime's `testing-time` feature. For an interactive-only build, use
`cargo run -p crate-scout --no-default-features`. Add `--features observation`
to include the debugger in that build.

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

The example uses the [routed runtime harness](../../patterns/runtime-testing/#eventbus-and-mounted-components)
on a test terminal and emits one JSON state per step. The scripted backend
releases replies on demand and records when a keyed task is dropped. A reply
supplied after cancellation still goes through the completion action, where
the reducer can reject it. Set `"observe": false` to run without collection.
