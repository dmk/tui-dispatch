//! Item 23: direct and EventBus harness input, rendering, and idle settling.
use std::{cell::RefCell, rc::Rc, time::Instant};

use ratatui::widgets::Paragraph;
use tui_dispatch_core::{
    testing::{key, RuntimeTestHarness},
    Action, DefaultBindingContext as Context, EventBus, EventRoutingState, HandlerResponse,
    Keybindings, NoEffect, NumericComponentId as Id, RawEvent, ReducerResult, Runtime, Store,
};

const KEYS: usize = 2048;

#[derive(Clone, Debug)]
struct Increment;

impl Action for Increment {
    fn name(&self) -> &'static str {
        "increment"
    }
}

#[derive(Default)]
struct State(u16);

impl EventRoutingState<Id, Context> for State {
    fn focused(&self) -> Option<Id> {
        Some(Id(1))
    }

    fn modal(&self) -> Option<Id> {
        None
    }

    fn binding_context(&self, _: Id) -> Context {
        Context
    }

    fn default_context(&self) -> Context {
        Context
    }
}

fn reduce(state: &mut State, _: Increment) -> ReducerResult {
    state.0 += 1;
    ReducerResult::changed()
}

async fn measure<Routing>(
    app: RuntimeTestHarness<State, Increment, NoEffect, Store<State, Increment>, Routing>,
    burst: usize,
) -> (u128, u128, u128, u128) {
    let frames = Rc::new(RefCell::new(Vec::with_capacity(KEYS + 1)));
    let drawn = Rc::clone(&frames);
    let mut app = app
        .with_size(8, 1)
        .with_render(move |frame, area, state, _| {
            frame.render_widget(Paragraph::new(state.0.to_string()), area);
            drawn.borrow_mut().push(Instant::now());
        });
    app.run_until_idle().await;
    frames.borrow_mut().clear();

    let start = Instant::now();
    for _ in 0..KEYS {
        app.run_until_idle().await;
    }
    let idle = start.elapsed().as_nanos() / KEYS as u128;
    assert!(frames.borrow().is_empty());

    let mut latency = Vec::with_capacity(KEYS);
    let event_key = key("x");
    let start = Instant::now();
    for _ in 0..KEYS / burst {
        let queued = Instant::now();
        for _ in 0..burst {
            app.inject(RawEvent::Key(event_key));
        }
        app.run_until_idle().await;
        latency.extend(
            frames
                .borrow_mut()
                .drain(..)
                .map(|drawn| (drawn - queued).as_nanos()),
        );
    }
    let per_key = start.elapsed().as_nanos() / KEYS as u128;
    assert_eq!(latency.len(), KEYS);
    assert_eq!(app.take_actions().len(), KEYS);
    latency.sort_unstable();
    (
        idle,
        per_key,
        latency[KEYS / 2],
        latency[(KEYS * 99).div_ceil(100) - 1],
    )
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    println!("route,burst,sample,idle_ns,ns_per_key,p50_ns,p99_ns");
    for sample in 0..=7 {
        for burst in [1, 256] {
            let direct = RuntimeTestHarness::from_runtime(Runtime::new(State::default(), reduce))
                .with_event_mapper(|_, _| Increment);
            let mut bus = EventBus::new();
            bus.register(Id(1), |_, _| HandlerResponse::action(Increment));
            let routed = RuntimeTestHarness::from_runtime(
                Runtime::new(State::default(), reduce).with_event_bus(bus, Keybindings::new()),
            );
            let (direct, routed) = if sample % 2 == 0 {
                (measure(direct, burst).await, measure(routed, burst).await)
            } else {
                let routed = measure(routed, burst).await;
                (measure(direct, burst).await, routed)
            };
            for (route, (idle, per_key, p50, p99)) in [("direct", direct), ("bus", routed)] {
                println!("{route},{burst},{sample},{idle},{per_key},{p50},{p99}");
            }
        }
    }
}
