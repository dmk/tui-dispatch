use std::time::Duration;

use crossterm::event::KeyCode;
use ratatui::{backend::TestBackend, Terminal};
use tui_dispatch_core::{
    testing::key, Action, DefaultBindingContext as Context, EventBus, EventKind, EventRoutingState,
    HandlerResponse, Keybindings, NumericComponentId as Id, RawEvent, ReducerResult, Runtime,
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Message {
    Edit(usize),
    Read(usize),
    Background,
    Quit,
}

impl Action for Message {
    fn name(&self) -> &'static str {
        match self {
            Self::Edit(_) => "edit",
            Self::Read(_) => "read",
            Self::Background => "background",
            Self::Quit => "quit",
        }
    }
}

#[derive(Default)]
struct State(usize);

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

fn reduce(state: &mut State, message: Message) -> ReducerResult {
    if let Message::Edit(value) = message {
        state.0 = value;
        ReducerResult::changed()
    } else {
        ReducerResult::unchanged()
    }
}

fn map(event: &EventKind, state: &State) -> Vec<Message> {
    use Message::*;
    let EventKind::Key(key) = event else {
        return vec![];
    };
    match key.code {
        KeyCode::Char('x') => vec![Edit(state.0 + 1)],
        KeyCode::F(2) => vec![Edit(state.0 + 1), Edit(state.0 + 2)],
        KeyCode::Enter => vec![Read(state.0)],
        KeyCode::Esc => vec![Quit],
        _ => vec![],
    }
}

const CYCLES: usize = 64;

async fn assert_order(routed: bool, effects: bool, capacity: Option<usize>) {
    use Message::*;
    let paired = capacity == Some(2);
    let mut runtime = Runtime::new(State::default(), reduce).with_event_source(move |tx, stop| {
        for name in (0..CYCLES)
            .flat_map(|_| [if paired { "f2" } else { "x" }, "enter"])
            .chain(["esc"])
        {
            tx.send(RawEvent::Key(key(name))).unwrap();
        }
        tokio::spawn(async move { stop.cancelled().await })
    });
    if let Some(capacity) = capacity {
        runtime = runtime.with_action_capacity(capacity);
    }
    let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
    let mut processed = Vec::new();
    let quit = |message: &Message| {
        processed.push(message.clone());
        *message == Quit
    };
    let run = async {
        if routed {
            let mut bus = EventBus::new();
            bus.register(Id(1), |event, state| {
                HandlerResponse::actions(map(&event.kind, state))
            });
            let mut runtime = runtime.with_event_bus(bus, Keybindings::new());
            if effects {
                runtime
                    .run_with_effects(&mut terminal, |_, _, _, _, _| {}, quit, |_, _| {})
                    .await
            } else {
                runtime.run(&mut terminal, |_, _, _, _, _| {}, quit).await
            }
        } else if effects {
            runtime
                .run_with_effects(&mut terminal, |_, _, _, _| {}, map, quit, |_, _| {})
                .await
        } else {
            runtime.run(&mut terminal, |_, _, _, _| {}, map, quit).await
        }
    };
    tokio::time::timeout(Duration::from_secs(2), run)
        .await
        .unwrap()
        .unwrap();

    let mut expected = Vec::new();
    for cycle in 0..CYCLES {
        if paired {
            expected.extend([
                Edit(2 * cycle + 1),
                Edit(2 * cycle + 2),
                Read(2 * cycle + 2),
            ]);
        } else {
            expected.extend([Edit(cycle + 1), Read(cycle + 1)]);
        }
    }
    expected.push(Quit);
    assert_eq!(
        processed, expected,
        "routed={routed}, effects={effects}, capacity={capacity:?}"
    );
}

#[tokio::test]
async fn buffered_keys_observe_every_admitted_update_in_all_loop_variants() {
    for routed in [false, true] {
        for effects in [false, true] {
            for capacity in [None, Some(1), Some(2)] {
                assert_order(routed, effects, capacity).await;
            }
        }
    }
}

#[tokio::test]
async fn a_perpetually_nonempty_action_queue_cannot_starve_input() {
    use Message::*;
    let mut runtime = Runtime::new(State::default(), reduce)
        .with_action_capacity(4)
        .with_event_source(|tx, stop| {
            for name in ["f2", "enter", "esc"] {
                tx.send(RawEvent::Key(key(name))).unwrap();
            }
            tokio::spawn(async move { stop.cancelled().await })
        });
    let tx = runtime.action_tx();
    tx.try_send(Background).unwrap();
    tx.try_send(Background).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
    let mut input_actions = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(2),
        runtime.run(
            &mut terminal,
            |_, _, _, _| {},
            map,
            |message| {
                if *message == Background {
                    // Refill synchronously while another background root is queued.
                    tx.try_send(Background).unwrap();
                } else {
                    input_actions.push(message.clone());
                }
                *message == Quit
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(input_actions, [Edit(1), Edit(2), Read(2), Quit]);
}

#[cfg(feature = "tasks")]
#[tokio::test]
async fn buffered_keys_continue_while_the_preceding_events_task_is_pending() {
    use std::{cell::Cell, future};
    use Message::*;

    let mut runtime = Runtime::new(State::default(), |state, action| {
        if reduce(state, action).changed {
            ReducerResult::changed().with(())
        } else {
            ReducerResult::unchanged()
        }
    })
    .with_event_source(|tx, stop| {
        for name in ["x", "enter", "esc"] {
            tx.send(RawEvent::Key(key(name))).unwrap();
        }
        tokio::spawn(async move { stop.cancelled().await })
    });
    let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
    let started = Cell::new(false);
    let mut read = false;
    tokio::time::timeout(
        Duration::from_secs(2),
        runtime.run_with_effects(
            &mut terminal,
            |_, _, _, _| {},
            map,
            |action| {
                if let Read(value) = action {
                    assert_eq!(*value, 1);
                    assert!(started.get());
                    read = true;
                }
                *action == Quit
            },
            |(), ctx| {
                started.set(true);
                ctx.tasks().spawn("pending", future::pending::<Message>());
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(read);
}
