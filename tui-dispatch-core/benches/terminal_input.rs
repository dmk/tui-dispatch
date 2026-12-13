//! Run with `cargo bench --offline -p tui-dispatch-core --bench terminal_input --no-default-features`.
#[path = "retrospective_support/allocations.rs"]
mod allocations;

use std::{hint::black_box, time::Instant};

use crossterm::event::Event;
use tui_dispatch_core::{
    process_raw_event, testing::key, Action, DefaultBindingContext as Context, EventBus, EventKind,
    EventRoutingState, EventType, HandlerResponse, Keybindings, NumericComponentId as Id, RawEvent,
};

const SAMPLES: usize = 7;

struct State;
#[derive(Clone, Debug)]
struct InputAction;

impl Action for InputAction {
    fn name(&self) -> &'static str {
        "input"
    }
}

impl EventRoutingState<Id, Context> for State {
    fn focused(&self) -> Option<Id> {
        Some(Id(0))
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

fn measure<T, R>(
    label: &str,
    count: usize,
    mut setup: impl FnMut() -> T,
    mut run: impl FnMut(T) -> R,
) {
    black_box(run(setup()));
    let mut times = [0.0; SAMPLES];
    for sample in &mut times {
        let input = setup();
        let now = Instant::now();
        let output = run(input);
        *sample = now.elapsed().as_secs_f64() * 1e9 / count as f64;
        black_box(output);
    }
    let input = setup();
    allocations::start();
    let output = run(input);
    let (allocs, bytes) = allocations::stop();
    black_box(output);
    times.sort_by(f64::total_cmp);
    println!(
        "{label:34} n={count:6} ns/event min={:7.1} median={:7.1} max={:7.1} allocs={:.2} bytes={:.2}",
        times[0],
        times[SAMPLES / 2],
        times[SAMPLES - 1],
        allocs as f64 / count as f64,
        bytes as f64 / count as f64,
    );
}

fn main() {
    let mut bus = EventBus::<State, InputAction, Id, Context>::new();
    bus.register(Id(0), |event, _| {
        black_box(event);
        HandlerResponse::ignored()
    });
    let mut bindings = Keybindings::new();
    bindings.add_global("submit", vec!["enter".into()]);
    let keys = [key("a"), key("enter"), key("esc"), key("ctrl+c")];
    measure(
        "normalize and route key burst",
        100_000,
        || (),
        |_| {
            for i in 0..100_000 {
                let event = process_raw_event(RawEvent::Key(black_box(keys[i % keys.len()])));
                black_box(bus.handle_event(&event, &State, &bindings));
            }
        },
    );

    let paste_bursts = [(32, 20_000), (4_096, 2_000), (1_048_576, 24)];
    for (size, count) in paste_bursts {
        let text = "x".repeat(size);
        let label = format!("normalize paste {size} B");
        measure(
            &label,
            count,
            || {
                let inputs = (0..count)
                    .map(|_| Event::Paste(text.clone()))
                    .collect::<Vec<_>>();
                (inputs, Vec::with_capacity(count))
            },
            |(inputs, mut outputs)| {
                for input in inputs {
                    outputs.push(process_raw_event(RawEvent::from(black_box(input))));
                }
                outputs
            },
        );
    }

    for handlers in [1, 8] {
        let mut bus = EventBus::<State, InputAction, Id, Context>::new();
        for id in (0..handlers).map(Id) {
            bus.register(id, |event, _| {
                if let EventKind::Paste(text) = event.kind {
                    black_box(text.as_str());
                }
                HandlerResponse::ignored()
            });
            bus.subscribe_many(id, &[EventType::Paste, EventType::Focus]);
        }
        let bindings = Keybindings::new();
        for (size, _) in paste_bursts {
            let input = process_raw_event(Event::Paste("x".repeat(size)).into());
            measure(
                &format!("route paste {size} B / {handlers} handlers"),
                50_000,
                || (),
                |_| {
                    for _ in 0..50_000 {
                        black_box(bus.handle_event(black_box(&input), &State, &bindings));
                    }
                },
            );
        }

        let focus = [EventKind::FocusGained, EventKind::FocusLost];
        measure(
            &format!("route focus / {handlers} handlers"),
            50_000,
            || (),
            |_| {
                for i in 0..50_000 {
                    black_box(bus.handle_event(black_box(&focus[i % 2]), &State, &bindings));
                }
            },
        );
    }
}
