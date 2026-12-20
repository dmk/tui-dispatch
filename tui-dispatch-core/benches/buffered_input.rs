//! Item 21: input-to-render latency through the production loop.
use std::{hint::black_box, time::Instant};

use ratatui::{backend::TestBackend, Terminal};
use tokio::sync::{mpsc, oneshot};
use tui_dispatch_core::{
    testing::key, Action, DefaultBindingContext as Context, EventBus, EventRoutingState,
    HandlerResponse, Keybindings, NumericComponentId as Id, RawEvent, ReducerResult, Runtime,
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Message {
    Key,
    Background,
    Quit,
}

impl Action for Message {
    fn name(&self) -> &'static str {
        match self {
            Self::Key => "key",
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

fn reduce(state: &mut State, action: Message) -> ReducerResult {
    if action == Message::Key {
        state.0 += 1;
        ReducerResult::changed()
    } else {
        ReducerResult::unchanged()
    }
}

const KEYS: usize = 2048;
const SAMPLES: usize = 7;

async fn sample(routed: bool, burst: usize, busy: bool) -> (u128, u128, u128) {
    let (source, ready) = oneshot::channel();
    let mut source = Some(source);
    let mut runtime = Runtime::new(State::default(), reduce).with_event_source(move |tx, stop| {
        source.take().unwrap().send(tx).unwrap();
        tokio::spawn(async move { stop.cancelled().await })
    });
    let actions = runtime.action_tx();
    if busy {
        for _ in 0..8 {
            actions.try_send(Message::Background).unwrap();
        }
    }

    let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
    let (drawn, mut frames) = mpsc::unbounded_channel();
    let mut last = 0;
    let mut render = |state: &State| {
        black_box(state.0);
        if state.0 != last {
            last = state.0;
            drawn.send(Instant::now()).unwrap();
        }
    };
    let quit = |message: &Message| {
        if *message == Message::Background {
            actions.try_send(Message::Background).unwrap();
        }
        *message == Message::Quit
    };
    let run = async {
        if routed {
            let mut bus = EventBus::new();
            bus.register(Id(1), |_, _| HandlerResponse::action(Message::Key));
            let mut runtime = runtime.with_event_bus(bus, Keybindings::new());
            runtime
                .run(&mut terminal, |_, _, state, _, _| render(state), quit)
                .await
        } else {
            runtime
                .run(
                    &mut terminal,
                    |_, _, state, _| render(state),
                    |_, _| Message::Key,
                    quit,
                )
                .await
        }
    };
    let driver = async {
        let events = ready.await.unwrap();
        let event_key = key("x");
        let mut latencies = Vec::with_capacity(KEYS);
        let start = Instant::now();
        for _ in 0..KEYS / burst {
            let queued = Instant::now();
            for _ in 0..burst {
                events.send(RawEvent::Key(event_key)).unwrap();
            }
            for _ in 0..burst {
                latencies.push(
                    frames
                        .recv()
                        .await
                        .unwrap()
                        .duration_since(queued)
                        .as_nanos(),
                );
            }
        }
        let per_key = start.elapsed().as_nanos() / KEYS as u128;
        actions.try_send(Message::Quit).unwrap();
        latencies.sort_unstable();
        (
            per_key,
            latencies[KEYS / 2],
            latencies[(KEYS * 99).div_ceil(100) - 1],
        )
    };
    let (result, samples) = tokio::join!(run, driver);
    result.unwrap();
    samples
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    println!("route,burst,busy,sample,ns_per_key,p50_ns,p99_ns");
    for routed in [false, true] {
        let route = if routed { "bus" } else { "direct" };
        for (burst, busy) in [(1, false), (256, false), (1, true), (256, true)] {
            sample(routed, burst, busy).await;
            for repeat in 1..=SAMPLES {
                let (per_key, p50, p99) = sample(routed, burst, busy).await;
                println!("{route},{burst},{busy},{repeat},{per_key},{p50},{p99}");
            }
        }
    }
}
