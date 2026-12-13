use std::{sync::Arc, time::Duration};

use crossterm::event::Event as TerminalEvent;
use ratatui::{backend::TestBackend, Terminal};
use tui_dispatch_core::{
    process_raw_event, testing::key, Action, DefaultBindingContext as Context, EventBus, EventKind,
    EventRoutingState, EventType, GlobalKeyPolicy, HandlerResponse, Keybindings,
    NumericComponentId as Id, RawEvent, ReducerResult, RouteTarget, Runtime,
};

const TEXT: &str = "q\r\nПривіт 👋\t\u{1b}[A\u{3}";
const FOCUSED: Id = Id(1);
const MODAL: Id = Id(2);
const LISTENER: Id = Id(3);
const GLOBAL: Id = Id(4);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Input {
    Paste(Arc<String>),
    Focus(bool),
    Shortcut,
    Quit,
    Routed(RouteTarget<Id>),
}

impl Action for Input {
    fn name(&self) -> &'static str {
        "input"
    }
}

#[derive(Default)]
struct State {
    modal: bool,
    inputs: Vec<Input>,
}

impl EventRoutingState<Id, Context> for State {
    fn focused(&self) -> Option<Id> {
        Some(FOCUSED)
    }

    fn modal(&self) -> Option<Id> {
        self.modal.then_some(MODAL)
    }

    fn binding_context(&self, _: Id) -> Context {
        Context
    }

    fn default_context(&self) -> Context {
        Context
    }
}

fn reduce(state: &mut State, input: Input) -> ReducerResult {
    state.inputs.push(input);
    ReducerResult::changed()
}

#[tokio::test]
async fn direct_runtime_maps_complete_terminal_inputs_in_order() {
    let mut runtime = Runtime::new(State::default(), reduce).with_event_source(|tx, token| {
        tokio::spawn(async move {
            for event in [
                TerminalEvent::FocusGained,
                TerminalEvent::Paste(TEXT.into()),
                TerminalEvent::FocusLost,
                TerminalEvent::Key(key("esc")),
            ] {
                tx.send(RawEvent::from(event)).unwrap();
            }
            token.cancelled().await;
        })
    });
    let mut terminal = Terminal::new(TestBackend::new(10, 2)).unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        runtime.run(
            &mut terminal,
            |_, _, _, _| {},
            |event, _| match event {
                EventKind::FocusGained => Some(Input::Focus(true)),
                EventKind::FocusLost => Some(Input::Focus(false)),
                EventKind::Paste(text) => Some(Input::Paste(Arc::clone(text))),
                EventKind::Key(event) if *event == key("esc") => Some(Input::Quit),
                _ => None,
            },
            |action| matches!(action, Input::Quit),
        ),
    )
    .await
    .expect("the final key should quit the runtime")
    .unwrap();

    assert_eq!(
        runtime.state().inputs,
        [
            Input::Focus(true),
            Input::Paste(Arc::new(TEXT.into())),
            Input::Focus(false)
        ]
    );
}

#[test]
fn paste_shares_the_original_text_and_routes_without_a_shortcut() {
    let mut bus = EventBus::<State, Input, Id, Context>::new();
    bus.register(FOCUSED, |event, _| match event.kind {
        EventKind::Paste(text) => {
            assert_eq!(event.target, RouteTarget::Focused(FOCUSED));
            assert!(event.command.is_none());
            HandlerResponse::actions_passthrough([Input::Paste(text)])
        }
        _ => HandlerResponse::ignored(),
    });
    bus.register(MODAL, |event, _| match event.kind {
        EventKind::Paste(text) => {
            assert_eq!(event.target, RouteTarget::Modal(MODAL));
            assert!(event.command.is_none());
            HandlerResponse::action(Input::Paste(text))
        }
        _ => HandlerResponse::ignored(),
    });
    bus.register(LISTENER, |event, _| match event.kind {
        EventKind::Paste(text) => {
            assert_eq!(event.target, RouteTarget::Subscriber(LISTENER));
            assert!(event.command.is_none());
            HandlerResponse::action(Input::Paste(text))
        }
        _ => HandlerResponse::ignored(),
    });
    bus.subscribe(LISTENER, EventType::Paste);
    bus.register_global(|event, _| {
        if event.command == Some("quit") {
            HandlerResponse::action(Input::Shortcut)
        } else {
            HandlerResponse::ignored()
        }
    });

    let mut bindings = Keybindings::new();
    bindings.add_global("quit", vec!["q".into(), "esc".into(), "ctrl+c".into()]);
    let mut state = State::default();
    for text in ["q", TEXT] {
        let text = text.to_owned();
        let allocation = text.as_ptr();
        let event = process_raw_event(TerminalEvent::Paste(text).into());
        let EventKind::Paste(text) = &event else {
            panic!("expected one paste event");
        };
        assert_eq!(
            allocation,
            text.as_ptr(),
            "normalization should move the buffer"
        );

        let actions = bus.handle_event(&event, &state, &bindings).actions;
        assert_eq!(actions.len(), 2);
        for action in actions {
            let Input::Paste(received) = action else {
                panic!("paste should never resolve to a shortcut");
            };
            assert!(Arc::ptr_eq(text, &received));
        }
    }
    assert_eq!(
        bus.handle_event(&EventKind::Key(key("q")), &state, &bindings)
            .actions,
        [Input::Shortcut]
    );

    state.modal = true;
    let result = bus.handle_event(
        &process_raw_event(TerminalEvent::Paste(TEXT.into()).into()),
        &state,
        &bindings,
    );
    assert_eq!(result.actions, [Input::Paste(Arc::new(TEXT.into()))]);
}

#[test]
fn terminal_focus_broadcasts_while_a_modal_is_active() {
    let mut bus = EventBus::<State, Input, Id, Context>::new()
        .with_global_key_policy(GlobalKeyPolicy::custom(|_| false));
    for id in [MODAL, FOCUSED, LISTENER, GLOBAL] {
        bus.register(id, |event, _| {
            assert!(event.command.is_none());
            HandlerResponse::action(Input::Routed(event.target))
        });
    }
    bus.subscribe(MODAL, EventType::Focus); // The modal is called once.
    bus.subscribe(LISTENER, EventType::Focus);
    bus.subscribe(GLOBAL, EventType::Global);
    bus.register_global(|event, _| HandlerResponse::action(Input::Routed(event.target)));
    let state = State {
        modal: true,
        ..State::default()
    };
    let bindings = Keybindings::new();

    for event in [TerminalEvent::FocusGained, TerminalEvent::FocusLost] {
        let event = process_raw_event(event.into());
        assert_eq!(event.event_type(), EventType::Focus);
        assert!(event.is_global() && event.is_broadcast());
        assert_eq!(
            bus.handle_event(&event, &state, &bindings).actions,
            [
                Input::Routed(RouteTarget::Modal(MODAL)),
                Input::Routed(RouteTarget::Focused(FOCUSED)),
                Input::Routed(RouteTarget::Subscriber(LISTENER)),
                Input::Routed(RouteTarget::Subscriber(GLOBAL)),
                Input::Routed(RouteTarget::Global),
            ]
        );
    }
}
