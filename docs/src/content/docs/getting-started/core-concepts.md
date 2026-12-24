---
title: Core Concepts
description: Key terminology and concepts in tui-dispatch
---

If you're familiar with [Redux](https://redux.js.org/introduction/core-concepts) or [The Elm Architecture](https://guide.elm-lang.org/architecture/), many concepts will feel familiar.

## Core

The bare minimum to build an app:

### Action
A description of something that happened or should happen. Actions are immutable, cloneable values sent to the store for processing. (See also: [Redux Actions](https://redux.js.org/tutorials/fundamentals/part-2-concepts-data-flow#actions))

```rust
#[derive(Clone, Debug, Action)]
enum AppAction {
    CountIncrement,
    CountDecrement,
    WeatherFetch,
    WeatherDidLoad(WeatherData),
    Quit,
}
```

**Intent actions** trigger work: `WeatherFetch`, `SearchStart`
**Result actions** report outcomes: `WeatherDidLoad`, `SearchDidComplete`

### State
The application's data. A plain Rust struct holding everything the app "knows".

```rust
#[derive(Default)]
struct AppState {
    count: i32,
    weather: Option<WeatherData>,
    is_loading: bool,
}
```

### Reducer
A pure function that takes current state and an action, mutates the state, and returns a `ReducerResult`. (See also: [Redux Reducers](https://redux.js.org/tutorials/fundamentals/part-3-state-actions-reducers))

Reducers without effects use the default `ReducerResult` type:
```rust
fn reducer(state: &mut AppState, action: AppAction) -> ReducerResult {
    match action {
        AppAction::CountIncrement => {
            state.count += 1;
            ReducerResult::changed()
        }
        AppAction::Quit => ReducerResult::unchanged(),
    }
}
```

Reducers that emit effects name the effect type:
```rust
fn reducer(state: &mut AppState, action: AppAction) -> ReducerResult<Effect> {
    match action {
        AppAction::WeatherFetch => {
            state.is_loading = true;
            ReducerResult::changed().with(Effect::FetchWeather)
        }
        AppAction::WeatherDidLoad(data) => {
            state.weather = Some(data);
            state.is_loading = false;
            ReducerResult::changed()
        }
    }
}
```

### Store
Container that holds state and applies the reducer when actions are dispatched. (See also: [Redux Store](https://redux.js.org/tutorials/fundamentals/part-4-store))

```rust
let mut store = Store::new(AppState::default(), reducer);
let result = store.dispatch(AppAction::CountIncrement);
assert!(result.changed);
```

### Dispatch
The act of sending an action to the store for processing. (See also: [Redux Data Flow](https://redux.js.org/tutorials/fundamentals/part-2-concepts-data-flow))

```rust
store.dispatch(action);                  // Process immediately through the store
action_tx.send(another_action).await?;   // Enqueue from an async producer
```

## Extensions

Add these when your app needs them. None are required.

### Runtime
Event/action/render loop helper so apps don't have to hand-write the loop. `Runtime<S, A>` is the no-effect runtime shape; `Runtime<S, A, E>` runs reducers that can emit effects.

Optional capabilities are attached additively with `with_*` builders. `with_event_bus(bus, keybindings)` keeps the value as a `Runtime` and routes events through the bus.

```rust
let mut runtime = Runtime::new(state, reducer)
    .with_debug(debug)
    .with_event_bus(bus, keybindings);

runtime.run(terminal, render, is_quit).await?;
```

`run_with_hooks(...)` is the post-render integration seam wrappers consume when they need to touch the bus after each frame. `ComponentHost` users normally get this through `RuntimeHostExt::with_component_host(...)`.

External sends, routed actions, effect emissions, task completions, and
subscriptions share a FIFO once they enter the runtime queue. Debugger tracing
preserves that order, and a debugger step consumes its next root action. A quit
action takes its place in the queue and stops the loop when dequeued.

`Runtime::action_tx()` returns a cloneable `RuntimeActionSender<A>`. Both it and
the sender from `ActionChannel` (available with the `subscriptions` feature)
offer the same sending operations.

- `try_send(action)` attempts admission immediately and returns the original
  action in `ActionSendError::Full` or `ActionSendError::Closed`.
- `send(action).await` waits for capacity and returns the original action in
  the error if the receiver closes. Cancelling the future drops the unsent action.

#### Migrating synchronous sends to 0.8

Audit calls on senders from `Runtime::action_tx()`, `EffectContext::action_tx()`
and `ActionChannel`. Both `sender.send(action);` and
`let _ = sender.send(action);` can still compile while dropping an unpolled
future. The action is never queued, even with an unbounded sender.

- In an async producer, use `sender.send(action).await?` or handle the error
  explicitly. A closed receiver returns `SendError(action)`.
- In synchronous code, use `sender.try_send(action)?` if the caller can handle
  the failure. Otherwise, match on the error and decide what to do with the
  original action. `Full(action)` means you can retry when there is room.
  `Closed(action)` means that sender can no longer deliver it.
- Replace `sender.send_async(action).await` with `sender.send(action).await`.
- Check the results from `Runtime::enqueue` and `EffectContext::emit` as well.
  They use the same nonblocking admission contract as `try_send`.

These changes apply to tui-dispatch senders. A raw
`tokio::sync::mpsc::UnboundedSender` still sends synchronously.

#### Bounded action delivery

The default queue is unbounded. To limit queued roots, call
`Runtime::with_action_capacity(capacity)` before obtaining senders, enqueuing
actions, or starting managed work.

```rust
let mut runtime = Runtime::new(state, reducer).with_action_capacity(64);
let sender = runtime.action_tx();
tokio::spawn(async move {
    while let Some(action) = input.recv().await {
        if sender.send(action).await.is_err() {
            break;
        }
    }
});
```

Wait for capacity from a separate producer task so the runtime can drain its
queue. `Runtime::enqueue`, `EffectContext::emit`, and the test harness's
`try_enqueue` are immediate operations with the same errors as `try_send`.

The runtime offers actions returned by an event mapper or EventBus in order.
By default, the first rejection ends the run with an I/O error. This makes missed
input visible when the app has supplied no way to report it. To keep running,
install `with_event_send_error_handler`. The handler receives each rejected
action. For example, if an event produces two actions with one free slot, the
runtime can dispatch the first action and hand ownership of the second to the
handler.

During active processing, actions admitted for one input event finish their
synchronous dispatches before the next event is routed. Buffered keys can read
updated text, selection, and focus. Other producers share the same FIFO queue,
and the runtime can route input while asynchronous effects are still running.

Each task can hold one completion while waiting for capacity. An unbatched
subscription can have one source item in flight. Batched subscriptions keep at
most one assembled batch awaiting admission, with additional paused source items
governed by their configured pause policy. An entire batch occupies one root slot.

During debugger processing pause, producers can fill the queue and a step consumes
one slot. Restoration and the end of a bounded run disconnect existing senders and
cancel managed work. Obtain a fresh sender afterward. The configured capacity
applies to the replacement queue.

Apps can skip the runtime helpers entirely and drive `Store` from a custom loop — Layer 0 stays fully usable on its own.

### Effect
For apps with async operations. A declarative description of a side effect, returned from the reducer as data. The main loop executes effects outside the reducer. This pattern comes from [The Elm Architecture](https://guide.elm-lang.org/effects/) where commands describe what to do without doing it.

```rust
enum Effect {
    FetchWeather { lat: f64, lon: f64 },
    CopyToClipboard(String),
    SaveFile(PathBuf),
}
```

### ReducerResult
The return type of an effect reducer. Contains whether state changed and any effects to execute.

```rust
ReducerResult::unchanged()            // No change, no effects
ReducerResult::changed()              // State changed, no effects
ReducerResult::effect(e)              // No change, one effect
ReducerResult::changed().with(e)      // State changed, one effect
ReducerResult::effects(v).mark_changed() // State changed, multiple effects
child.map_effect(Effect::Child)       // Wrap child effects, preserve changed
left.merge(right)                    // Append effects, OR change flags
```

The same `Store` type works for reducers with and without effects:
```rust
let mut store = Store::new(AppState::default(), reducer);
let result = store.dispatch(action);
// result.changed: bool
// result.effects: Vec<Effect>
```

### EventBus
For apps with multiple focusable components. Routes input based on focus state and resolves keybindings. Opt-in app shortcuts can take priority over focused widgets when no modal is open.

Requires two app-level types: `ComponentId` to represent focusable targets, and `EventRoutingState` to read focus from your state.

```rust
#[derive(ComponentId, Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum AppComponentId { Main }

impl EventRoutingState<AppComponentId, DefaultBindingContext> for AppState {
    fn focused(&self) -> Option<AppComponentId> { Some(AppComponentId::Main) }
    fn modal(&self) -> Option<AppComponentId> { None }
    fn binding_context(&self, _id: AppComponentId) -> DefaultBindingContext { DefaultBindingContext }
    fn default_context(&self) -> DefaultBindingContext { DefaultBindingContext }
}

let mut bus: SimpleEventBus<AppState, Action, AppComponentId> = SimpleEventBus::new();
bus.register(AppComponentId::Main, |event, state| {
    let actions = handle_event(&event.kind, state);
    if actions.is_empty() {
        HandlerResponse::ignored()
    } else {
        HandlerResponse::actions(actions)
    }
});
```

See [Event Bus](/tui-dispatch/patterns/event-bus/) for the full guide.

### TaskManager
For async operations. Manages one-shot tasks with automatic cancellation. Requires `features = ["tasks"]`.

```rust
let mut tasks = TaskManager::new(action_tx);
tasks.spawn("weather", async move { Action::DidLoad(api::fetch().await) });
tasks.debounce("search", Duration::from_millis(200), async move { ... });
```

### Subscriptions
For continuous action sources like timers and streams. Requires `features = ["subscriptions"]`.

```rust
let mut subs = Subscriptions::new(action_tx);
subs.interval("tick", Duration::from_millis(100), || Action::Tick);
subs.stream("events", event_stream.map(Action::Event));
```

### Component
The minimal reusable UI contract. A struct that renders from props and can emit actions from raw `EventKind`.

```rust
impl Component<AppAction> for Counter {
    type Props<'a> = &'a AppState;

    fn handle_event(&mut self, event: &EventKind, props: Self::Props<'_>) -> impl IntoIterator<Item = AppAction> {
        match event {
            EventKind::Key(key) if key.code == KeyCode::Up => Some(AppAction::Increment),
            _ => None,
        }
    }

    fn render(&mut self, frame: &mut Frame, area: Rect, props: Self::Props<'_>) {
        // render UI
    }
}
```

This is the simplest Layer 2 tool. For the full decision guide, see [Components Overview](/tui-dispatch/components/).

### InteractiveComponent
For reusable widgets with local UI state that need routed input and explicit render hints.

Interactive widgets receive `ComponentInput` and return `HandlerResponse<A>`, so they can express:

- semantic commands like `next`, `prev`, `select`
- raw key input for text entry
- `needs_render` when local widget state changes without app-state changes

See [Interactive Widgets](/tui-dispatch/components/interactive/).

### ComponentHost
For long-lived mounted widget instances and one-time props wiring.

`ComponentHost` owns interactive widget instances and can optionally bind them into `EventBus`, which keeps widget-local runtime state out of app state while still preserving store-centric architecture.

See [Component Host](/tui-dispatch/components/host/).

### RenderContext
Context passed to render functions, providing access to debug state.

```rust
fn render_app(frame: &mut Frame, area: Rect, state: &AppState, ctx: RenderContext) {
    if ctx.debug_enabled { /* show debug info */ }
}
```

### Keybindings
For user-configurable key mappings. A shared configuration that maps keys to command names, scoped by context.

```rust
let mut bindings = Keybindings::new();
bindings.add_global("quit", vec!["q".to_string()]);
bindings.add(Context::Search, "submit", vec!["enter".to_string()]);
```

See [Keybindings](/tui-dispatch/patterns/keybindings/) for the full guide.

## Derive Macros

### `#[derive(Action)]`
Generates the `Action` trait implementation. Required for all action enums.

```rust
#[derive(Clone, Debug, Action)]
enum AppAction { ... }
```

### `#[action(infer_categories)]`
Auto-generates category methods based on action variant name prefixes.

```rust
#[derive(Action)]
#[action(infer_categories)]
enum Action {
    SearchStart,      // category: "search", is_search() = true
    SearchClear,      // category: "search", is_search() = true
    DidLoadData,      // category: "async_result", is_async_result() = true
    Quit,             // category: None
}
```

Categories enable `reducer_compose!` for routing actions by category.

### `#[action(category = "...")]` (variant attribute)
Explicitly set the category for a specific variant, overriding inference:

```rust
#[derive(Action)]
#[action(infer_categories)]
enum Action {
    // Inferred: "search"
    SearchStart,

    // Override: "network" instead of inferred "api"
    #[action(category = "network")]
    ApiFetch,

    // Override: "network" (no prefix to infer from)
    #[action(category = "network")]
    Reconnect,
}
```

### `#[action(skip_category)]` (variant attribute)
Exclude a variant from category inference entirely:

```rust
#[derive(Action)]
#[action(infer_categories)]
enum Action {
    SearchStart,       // category: "search"

    #[action(skip_category)]
    InternalTick,      // category: None (not categorized)
}
```

### `#[derive(DebugState)]`
Auto-generates debug overlay sections for state inspection.

```rust
#[derive(DebugState)]
struct AppState {
    #[debug(section = "Connection")]
    host: String,

    #[debug(skip)]
    cache: HashMap<String, Data>,
}
```

## Data Flow

Core flow (no extensions):
```
Terminal Input → map to Action → store.dispatch(action) → reducer → render if changed
```

With effects:
```
reducer returns ReducerResult { changed, effects }
  → render if changed
  → for each effect: spawn async task → send result action back to dispatch
```

With EventBus:
```
Terminal Input → EventBus routes to focused handler → handler returns actions → dispatch
```
