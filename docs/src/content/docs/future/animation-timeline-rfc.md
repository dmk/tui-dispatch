---
title: Animation Timeline RFC
description: Lightweight render-time animation primitive for tui-dispatch
---

Status: draft idea (revised v2 after design review).

## Summary

Add an optional, feature-gated animation timeline to `Runtime` that provides a clock for
render-time animations and requests redraws at a capped cadence.

Animations remain a function of application state plus timeline time. The framework does
not own animation state, register named animations, dispatch animation actions by
default, or mutate reducer state. The timeline owns only a clock and render invalidation.

```rust
// `animation` feature flag, Layer 1 extension (parallel to tasks/subscriptions/debug).
let timeline = AnimationTimeline::new(AnimationConfig::fps(30));

let mut runtime = Runtime::new(state, reducer)
    .with_animation_timeline(timeline.clone()); // keep a clone for pause/resume control

runtime.run(
    &mut terminal,
    // The frame rides in RenderContext — no need to capture the timeline for reading.
    move |frame, area, state, ctx| {
        render_app(frame, area, state, ctx); // ctx.animation: elapsed / delta / index
    },
    map_event,
    should_quit,
).await?;
```

## Goals

- Keep animations opt-in, feature-gated, and lightweight.
- Preserve existing `Store`, reducer, component, and event APIs unchanged.
- Let app state decide what should animate and with which parameters.
- Let render code sample timeline time without storing animation progress in app state.
- Support deterministic tests and debug replay via manual timeline control.
- Integrate with `EventBus` only as an opt-in notification source, never hidden mutation.
- Stay compatible with Ratatui's immediate-mode rendering and ecosystem effect crates.
- Keep the idle-CPU guarantee available: a paused timeline returns the app to
  event-driven rendering with no fixed-cadence wakeups.

## Non-Goals

- No built-in tween registry or keyed animation store.
- No automatic app actions for animation frames.
- No reducer-owned animation progress.
- No required component animation trait.
- No attempt to model every easing, spring, or transition API in the first version.
- No replacement for richer Ratatui effect libraries such as Tachyonfx.

## Why not just an interval subscription?

Apps can already get periodic actions today with
`subscriptions.interval("tick", Duration::from_millis(33), || Action::Tick)`. That path
is the wrong tool for visual animation: it floods the action log and forces every
frame-rate tick through the reducer and into snapshots. The timeline exists precisely to
**separate render cadence from the action pipeline** — visual animation advances without
emitting actions or growing state, while logical ticks (when an app wants them) stay
explicit and opt-in.

## Ratatui Alignment

Ratatui leaves event handling and redraw cadence to the application or framework. Its app
recipes commonly model both logical `Tick` events and render-frame events, while Ratatui
itself focuses on drawing a complete frame into a buffer and diffing it to the terminal.

This RFC follows that split:

- the timeline is a runtime-owned render cadence and clock
- rendering remains immediate-mode: every draw renders a complete frame
- event-bus ticks are optional notifications, not required for visual animation
- app actions remain explicit when a developer wants ticks to mutate app state
- richer visual effects can be layered on top by render code or external crates

Render cadence (`frame_interval`) and logical tick cadence (`PollerConfig` / any
`EventKind::Tick` source) are configured independently, matching the common Ratatui
`frame_rate` vs `tick_rate` pattern.

## Tachyonfx Compatibility

The timeline is compatible with Tachyonfx at the design level. Tachyonfx effects are
post-render buffer transforms: render normal Ratatui widgets first, then process effects
against `frame.buffer_mut()` with the elapsed frame delta.

```rust
render_app_widgets(frame, area, state);
effects.process_effects(ctx.animation.delta.into(), frame.buffer_mut(), area);
```

This works because `ctx.animation.delta` is the wall-clock time for a newly presented
**animation frame**, and zero for an incidental redraw of an animation index already
presented — see Delta Semantics below. Effects advance by exactly the amount the timeline
advanced, even if state changes cause extra renders in between.

tui-dispatch should not wrap or re-export Tachyonfx. The integration point is just
`AnimationFrame::delta`, render cadence, and access to the normal Ratatui frame buffer.

One dependency caveat: Tachyonfx has moved across Ratatui compatibility lines over time,
including the newer `ratatui-core` split. Before shipping an example or official guide,
verify the exact compatible Tachyonfx version against tui-dispatch's current Ratatui
version.

## Proposed Shape

```rust
pub struct AnimationConfig {
    pub frame_interval: Duration,
}

impl AnimationConfig {
    /// Frames per second. `fps` is clamped to a minimum of 1 (`fps(0)` becomes `fps(1)`).
    pub fn fps(fps: u16) -> Self {
        let fps = fps.max(1);
        Self { frame_interval: Duration::from_secs(1) / u32::from(fps) }
    }
}
// Deliberately no `Default`: cadence must be chosen explicitly, because a live timeline
// trades the idle-CPU-zero property for fixed-cadence redraws (see Idle Cadence).

#[derive(Clone, Copy, Debug, Default)]
pub struct AnimationFrame {
    /// Total time the timeline has advanced.
    pub elapsed: Duration,
    /// Wall-clock time since the previous animation frame (0 for the first frame).
    pub delta: Duration,
    /// Monotonic frame counter, incremented once per advance.
    pub index: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineMode { Live, Manual }

#[derive(Clone)] // cloneable handle over shared interior state
pub struct AnimationTimeline { /* Arc<…> */ }

impl AnimationTimeline {
    /// Live timeline: the runtime advances it on its own frame timer.
    pub fn new(config: AnimationConfig) -> Self;
    /// Manual timeline: nothing advances it except explicit `advance`/`set_elapsed`.
    /// Use for tests and replay.
    pub fn manual(config: AnimationConfig) -> Self;

    /// Pure, idempotent read of the last computed frame. Safe to call any number of
    /// times per render and from tests.
    pub fn frame(&self) -> AnimationFrame;

    pub fn pause(&self);
    pub fn resume(&self);
    pub fn is_paused(&self) -> bool;
    pub fn mode(&self) -> TimelineMode;

    /// Advance the clock and recompute the stored frame:
    /// `elapsed += delta`, `frame.delta = delta`, `index += 1`.
    /// In live mode the runtime calls this; in manual mode the app/test does.
    pub fn advance(&self, delta: Duration);

    /// Jump to an absolute elapsed time. `frame.delta` becomes the saturating difference
    /// from the previous elapsed; `index += 1`. Used by replay/scrub.
    pub fn set_elapsed(&self, elapsed: Duration);
}
```

`Runtime::with_animation_timeline(timeline)` adds an independent frame-cadence timer to
the runtime loop, as a third `select!` branch alongside the event poller and action
channel. When that timer fires and the timeline is `Live` and not paused, the runtime
calls `advance(real_wall_delta)` and marks the shell for render. The poller cadence
(`PollerConfig`) is unaffected.

Render invalidation is separate from event notification: by default, animation frames
cause redraws **without** producing app actions. Routing `EventKind::Tick` into
`map_event`/the bus on each frame is a strictly opt-in mode for components that want to
react to timeline progress; if an app wants timeline time to mutate state, it subscribes
to ticks and emits explicit actions, keeping mutation visible in the action pipeline.

## Delta Semantics

The timeline's stored `delta` is the wall-clock time between **animation frames**, owned
by `advance()`. The runtime then derives a presentation delta for each terminal draw:

- `advance(d)` (runtime in live mode, caller in manual mode) sets `frame.delta = d`,
  adds `d` to `elapsed`, and bumps `index`. This is the only place a new frame is
  computed.
- `frame()` is a pure read of the last computed frame.
- The first draw for a new frame index receives that stored delta in `RenderContext`.
- A later draw at the same index retains `elapsed` and `index` but receives `delta = 0`.

Renders can be triggered by the frame timer or by a state-changing action setting
`should_render`. Without presentation normalization, an incremental processor such as
Tachyonfx would consume the same nonzero delta twice. The runtime therefore tracks the
last presented animation index and constructs one shared `RenderContext` per draw.
`frame()` itself remains idempotent and safe to call repeatedly.

## Idle Cadence (whose job it is to stop ticking)

A live, unpaused timeline turns the app into a fixed-cadence render loop (e.g. 30 fps = a
wake + full redraw every ~33 ms) even when nothing is visually changing. This is inherent
to animation and fine *while something is animating* — but the framework deliberately has
no animation registry, so it cannot know when nothing is animating.

Therefore the **application owns idle cadence**: pause the timeline when no animation is
active and resume it when one begins. A paused timeline contributes no frame-timer
wakeups, restoring the event-driven, idle-CPU-≈0 behavior. Recommended pattern: track
"is anything animating?" in app state, and reconcile after each update —

```rust
// after dispatch / in a post-update hook
let animating = state.has_active_animation();
match (animating, timeline.is_paused()) {
    (true,  true)  => timeline.resume(),
    (false, false) => timeline.pause(),
    _ => {}
}
```

The docs should lead with this so users don't ship an app that redraws 30×/second at
rest.

## Render Context Integration

The animation frame rides in the existing `RenderContext` rather than through a
separately captured timeline handle, so there is a single render-context surface:

```rust
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct RenderContext {
    pub debug_enabled: bool,
    pub animation: AnimationFrame, // zero (elapsed/delta/index = 0) when no timeline attached
}
```

`AnimationFrame` is `Copy`, so `RenderContext` stays `Copy`. Render code that does not
animate ignores the field; the zero default means no `Option` unwrapping at call sites.
This is a non-breaking addition because `RenderContext` is non-exhaustive and is constructed
through `RenderContext::new(...)` or `Default`. Apps still keep a timeline clone for
pause/resume control, but no longer capture it just to read the frame.

## Debug Integration

The debug layer controls the timeline cursor when animation support is enabled. It owns
debug-time playback control, not application animation state.

- entering debug freeze stores the prior `(mode, paused)` and pauses the timeline
- leaving debug freeze restores that prior mode and paused state (not merely "unpause" —
  a manual timeline must stay manual)
- stepping or scrubbing timeline time uses `set_elapsed` and requests a recapture/render
- stepping does not dispatch app actions by default
- the overlay can show elapsed time, frame index, delta, cadence, and paused/live mode

Debug says "render at elapsed 420 ms"; the app still decides what that means. (The
timeline pause is a clock-only pause with no queued actions, so it avoids the
pause/resume lost-action hazard that affects the task manager.)

## Snapshots, Replay, and Testing

Animation deliberately keeps progress out of the store, which creates one obligation: a
state snapshot alone no longer fully describes the screen, because the screen also
depends on timeline elapsed. To keep the framework's "a snapshot reproduces the screen"
guarantee intact:

- **Snapshots record timeline elapsed and mode alongside state.** When animation is
  enabled, the debug layer captures `timeline.frame().elapsed` with each state snapshot.
- **Replay restores it.** Replay stays action-centric; before rendering a replayed frame,
  a manual timeline is set to the recorded elapsed:

  ```rust
  let timeline = AnimationTimeline::manual(AnimationConfig::fps(30));
  timeline.set_elapsed(Duration::from_millis(420));
  ```

As long as render output is a pure function of `state + AnimationFrame`, tests and replay
render deterministic animation frames without adding animation actions to the action log.
Apps that do not use animation are unaffected — no extra snapshot fields, no behavior
change.

## Resolved Decisions (formerly Open Questions)

- **Tick routing on each frame:** default is render-only (no `map_event(Tick)`); tick
  routing is strictly opt-in for apps that intentionally react to timeline progress.
- **`AnimationConfig::default()`:** intentionally omitted — cadence is chosen explicitly
  to avoid silently shipping an always-on 60 fps redraw loop.
- **Debug stepping that also routes ticks:** available as the same opt-in tick mode, off
  by default.
- **Independent render vs tick cadence:** yes — `frame_interval` (render) and the poller
  / tick sources are configured separately, per the Ratatui idiom.

## Remaining Open Questions

- Should `with_animation_timeline` accept a closure to auto-reconcile pause/resume from
  state (`Fn(&State) -> bool` "is animating"), so apps don't hand-write the idle pattern,
  or is the explicit hook clearer?
- Should `frame()` expose a convenience `seconds_f32()`/`progress(period)` helper for
  common easing math, or stay minimal and leave that to user/ecosystem code?
- For very high `fps` relative to the 16 ms poller cadence, should the runtime coalesce
  the two timers, or is running them independently in `select!` acceptable?
