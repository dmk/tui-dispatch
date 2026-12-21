use std::{cell::RefCell, rc::Rc};

use crossterm::event::KeyEventKind;
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::Paragraph,
};
use tui_dispatch_components::{
    commands, BorderStyle, ComponentHost, ModalStyle, MountedCommandPalette, Padding,
};
use tui_dispatch_core::{
    testing::{key, RenderHarness},
    Action, BindingContext, Command, CommandRegistry, ConflictPolicy, EventBus, EventKind,
    EventRoutingState, GlobalKeyPolicy, HandlerResponse, Keybindings, NumericComponentId as Id,
    RouteTarget,
};

const PALETTE: Id = Id(1);
const PAGE: Id = Id(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppAction {
    Open,
    Save,
    SaveAll,
    ClosePalette,
}

impl Action for AppAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Save => "save",
            Self::SaveAll => "save_all",
            Self::ClosePalette => "close_palette",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Context {
    Page,
    Palette,
}

impl BindingContext for Context {
    fn name(&self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::Palette => "palette",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::all().iter().copied().find(|ctx| ctx.name() == name)
    }

    fn all() -> &'static [Self] {
        &[Self::Page, Self::Palette]
    }
}

struct State {
    open: bool,
    can_save: bool,
}

impl EventRoutingState<Id, Context> for State {
    fn focused(&self) -> Option<Id> {
        Some(PAGE)
    }

    fn modal(&self) -> Option<Id> {
        self.open.then_some(PALETTE)
    }

    fn binding_context(&self, id: Id) -> Context {
        if id == PALETTE {
            Context::Palette
        } else {
            Context::Page
        }
    }

    fn default_context(&self) -> Context {
        Context::Page
    }
}

fn props(state: &State) -> &State {
    state
}

#[test]
fn one_registry_drives_shortcut_priority_help_and_the_open_palette() {
    let mut registry = CommandRegistry::new();
    registry
        .register(Command::new("save", "Save", |_| AppAction::Save).keys(["f2"]))
        .unwrap();
    registry
        .register(
            Command::new("open", "Open", |_| AppAction::Open)
                .keys(["s"])
                .enabled(|state: &State| state.can_save),
        )
        .unwrap();
    let host = ComponentHost::new();
    let mut bus = EventBus::new();
    bus.register(PAGE, |event, _| {
        assert_eq!(event.target, RouteTarget::Focused(PAGE));
        match event.kind {
            EventKind::Key(k) if k == key("s") || k == key("a") => {
                HandlerResponse::action(AppAction::SaveAll)
            }
            _ => HandlerResponse::ignored(),
        }
    });
    let (palette, live) =
        host.mount_command_palette(&mut bus, PALETTE, registry, |_| AppAction::ClosePalette);
    let bindings = Keybindings::new();
    let press = |bus: &mut EventBus<_, _, _, _>, input, state| {
        bus.handle_event(&EventKind::Key(key(input)), state, &bindings)
            .actions
    };
    let closed = State {
        open: false,
        can_save: true,
    };
    let open = State {
        open: true,
        ..closed
    };
    let disabled = State {
        can_save: false,
        ..closed
    };
    assert_eq!(press(&mut bus, "s", &closed), [AppAction::Open]);
    assert_eq!(press(&mut bus, "s", &disabled), [AppAction::SaveAll]);
    assert_eq!(press(&mut bus, "a", &closed), [AppAction::SaveAll]);
    assert_eq!(press(&mut bus, "f2", &closed), [AppAction::Save]);
    assert!(press(&mut bus, "s", &open).is_empty());
    assert!(press(&mut bus, "a", &open).is_empty());

    live.rebind("save", ["f4"]).unwrap();
    assert_eq!(
        live.registry().command_info("save", &open).unwrap().keys,
        ["f4"]
    );
    let mut terminal = RenderHarness::new(60, 8);
    let text = terminal.render_to_string_plain(|frame| {
        host.render(palette, frame, frame.area(), &open);
    });
    assert!(text.contains("> sa") && text.contains("Save  f4"), "{text}");
    assert!(!text.contains("Open") && !text.contains("f2"), "{text}");
    assert_eq!(press(&mut bus, "enter", &open), [AppAction::Save]);
    assert_eq!(press(&mut bus, "esc", &open), [AppAction::ClosePalette]);
    assert!(press(&mut bus, "f2", &closed).is_empty());
    assert_eq!(press(&mut bus, "f4", &closed), [AppAction::Save]);

    host.unbind(&mut bus, PALETTE);
    host.unmount(palette).unwrap();
    assert!(press(&mut bus, "f4", &closed).is_empty());
}

#[test]
fn modal_style_dims_the_underlay_and_paints_the_panel() {
    let host = ComponentHost::<State, AppAction, Id, Context>::new();
    let background = Color::Rgb(24, 38, 52);
    let foreground = Color::Rgb(226, 235, 245);
    let palette = host.mount::<MountedCommandPalette<State, AppAction>, _>(
        move || {
            let mut style = ModalStyle::with_bg_and_border(background, BorderStyle::all());
            style.base.fg = Some(foreground);
            style.base.padding = Padding::xy(2, 1);
            MountedCommandPalette::new(Rc::default()).with_modal_style(style)
        },
        props,
    );
    let state = State {
        open: true,
        can_save: true,
    };
    let mut terminal = RenderHarness::new(40, 10);
    let buffer = terminal.render(|frame| {
        frame.render_widget(Paragraph::new("Underlay"), frame.area());
        frame.render_widget(
            Paragraph::new("Previous view").style(Style::new().add_modifier(Modifier::BOLD)),
            Rect::new(6, 3, 20, 1),
        );
        host.render(palette, frame, Rect::new(5, 1, 30, 8), &state);
    });
    assert_eq!(buffer[(0, 0)].symbol(), "U");
    assert!(buffer[(0, 0)].modifier.contains(Modifier::DIM));
    assert_eq!(buffer[(5, 1)].fg, Color::Cyan);
    assert_eq!(buffer[(6, 3)].symbol(), " ");
    assert!(buffer[(6, 3)].modifier.is_empty());
    assert_eq!(buffer[(6, 3)].bg, background);
    assert_eq!(buffer[(8, 3)].symbol(), ">");
    assert_eq!(buffer[(8, 3)].fg, foreground);
}

#[test]
fn mounted_palette_routes_local_commands_and_stays_in_sync_with_live_shortcuts() {
    let mut registry = CommandRegistry::new();
    registry
        .register(Command::new("open", "Open", |_| AppAction::Open).keys(["ctrl+j", "s"]))
        .unwrap();
    registry
        .register(Command::new("save", "Save", |_| AppAction::Save))
        .unwrap();
    registry
        .register(
            Command::new("save_all", "Save all", |_: &State| AppAction::SaveAll)
                .keys(["f2"])
                .enabled(|state| state.can_save),
        )
        .unwrap();

    let registry = Rc::new(RefCell::new(registry));
    let host = ComponentHost::<State, AppAction, Id, Context>::new();
    let shared = Rc::clone(&registry);
    let palette = host.mount::<MountedCommandPalette<State, AppAction>, _>(
        move || {
            MountedCommandPalette::new(Rc::clone(&shared)).with_close(|_| AppAction::ClosePalette)
        },
        props,
    );
    let mut bus = EventBus::new().with_global_key_policy(GlobalKeyPolicy::keys(vec![(
        key("ctrl+j").code,
        key("ctrl+j").modifiers,
    )]));
    host.bind(&mut bus, PALETTE, palette);
    bus.register(PAGE, |_, _| HandlerResponse::ignored());
    let shared = Rc::clone(&registry);
    bus.register_global(move |event, state| {
        let EventKind::Key(key) = event.kind else {
            return HandlerResponse::ignored();
        };
        shared
            .borrow()
            .invoke_key(&key, state)
            .map_or_else(HandlerResponse::ignored, HandlerResponse::action)
    });

    let mut bindings = Keybindings::new();
    bindings.add_global("open", vec!["s".into()]);
    for (command, key) in [
        (commands::NEXT, "ctrl+j"),
        (commands::CONFIRM, "tab"),
        (commands::CANCEL, "f8"),
    ] {
        bindings
            .try_add(Context::Palette, command, [key], ConflictPolicy::Reject)
            .unwrap();
    }

    let mut state = State {
        open: false,
        can_save: true,
    };
    let mut route = |input: &str, state: &State| {
        bus.handle_event(&EventKind::Key(key(input)), state, &bindings)
    };
    assert_eq!(route("ctrl+j", &state).actions, [AppAction::Open]);
    assert_eq!(route("s", &state).actions, [AppAction::Open]);

    state.open = true;
    for input in ["s", "a", "ctrl+j"] {
        let result = route(input, &state);
        assert!(result.actions.is_empty());
        assert!(result.needs_render);
    }
    registry.borrow_mut().rebind("save_all", ["f4"]).unwrap();
    // Insertion changes the selected command's index while the palette stays open.
    registry
        .borrow_mut()
        .register(Command::new("save-before", "Save copy", |_| {
            AppAction::Save
        }))
        .unwrap();

    let mut repeat = key("tab");
    repeat.kind = KeyEventKind::Repeat;
    assert!(bus
        .handle_event(&EventKind::Key(repeat), &state, &bindings)
        .actions
        .is_empty());

    let mut route = |input: &str, state: &State| {
        bus.handle_event(&EventKind::Key(key(input)), state, &bindings)
    };
    // Drive activation before a draw and verify render uses the live availability later.
    state.can_save = false;
    assert!(route("tab", &state).actions.is_empty());
    let mut terminal = RenderHarness::new(60, 8);
    let mut draw = |state: &State| {
        terminal.render_to_string_plain(|frame| host.render(palette, frame, frame.area(), state))
    };
    let text = draw(&state);
    assert!(
        text.contains("> sa") && text.contains("[unavailable] Save all  f4"),
        "{text}"
    );
    assert!(!text.contains("Open") && !text.contains("f2"), "{text}");
    state.can_save = true;
    assert_eq!(route("tab", &state).actions, [AppAction::SaveAll]);
    assert_eq!(
        registry
            .borrow()
            .command_info("save_all", &state)
            .unwrap()
            .keys,
        ["f4"]
    );
    assert_eq!(route("f8", &state).actions, [AppAction::ClosePalette]);
    state.open = false;
    assert!(!route("f2", &state).needs_render);
    assert!(route("f2", &state).actions.is_empty());
    assert_eq!(route("f4", &state).actions, [AppAction::SaveAll]);
}

#[test]
fn rebinding_removes_a_shortcut_match_even_without_an_intervening_draw() {
    let mut registry = CommandRegistry::new();
    registry
        .register(Command::new("save", "Save", |_| AppAction::Save).keys(["f2"]))
        .unwrap();
    let registry = Rc::new(RefCell::new(registry));
    let host = ComponentHost::<State, AppAction, Id, Context>::new();
    let shared = Rc::clone(&registry);
    let palette = host.mount::<MountedCommandPalette<State, AppAction>, _>(
        move || MountedCommandPalette::new(Rc::clone(&shared)),
        props,
    );
    let mut bus = EventBus::new();
    host.bind(&mut bus, PALETTE, palette);
    let bindings = Keybindings::new();
    let state = State {
        open: true,
        can_save: true,
    };
    let mut route = |input| bus.handle_event(&EventKind::Key(key(input)), &state, &bindings);
    route("f");
    route("2");
    assert_eq!(route("enter").actions, [AppAction::Save]);

    let mut replacement = CommandRegistry::new();
    replacement
        .register(Command::new("other", "Other", |_| AppAction::Open).keys(["f4"]))
        .unwrap();
    *registry.borrow_mut() = replacement;
    let result = route("enter");
    assert!(result.actions.is_empty());
    assert!(result.needs_render);
    registry.borrow_mut().rebind("other", ["f2"]).unwrap();
    assert_eq!(route("enter").actions, [AppAction::Open]);
}

#[test]
fn mounted_palette_treats_paste_as_search_text() {
    use crossterm::event::Event as TerminalEvent;
    use tui_dispatch_core::process_raw_event;

    let mut registry = CommandRegistry::new();
    registry
        .register(Command::new("open", "Open", |_| AppAction::Open).keys(["s"]))
        .unwrap();
    registry
        .register(Command::new("save_all", "Save all", |_| AppAction::SaveAll))
        .unwrap();
    let registry = Rc::new(RefCell::new(registry));
    let host = ComponentHost::<State, AppAction, Id, Context>::new();
    let shared = Rc::clone(&registry);
    let palette = host.mount::<MountedCommandPalette<State, AppAction>, _>(
        move || {
            MountedCommandPalette::new(Rc::clone(&shared)).with_close(|_| AppAction::ClosePalette)
        },
        props,
    );
    let mut bus = EventBus::new();
    host.bind(&mut bus, PALETTE, palette);
    let mut bindings = Keybindings::new();
    bindings.add(Context::Palette, commands::CONFIRM, vec!["s".into()]);
    let state = State {
        open: true,
        can_save: true,
    };
    let first = process_raw_event(TerminalEvent::Paste("s".into()).into());
    let rest = process_raw_event(TerminalEvent::Paste("ave\r\nall\u{1b}".into()).into());
    for event in [first, rest] {
        let result = bus.handle_event(&event, &state, &bindings);
        assert!(result.actions.is_empty() && result.needs_render);
    }

    let mut terminal = RenderHarness::new(45, 6);
    let screen =
        terminal.render_to_string_plain(|frame| host.render(palette, frame, frame.area(), &state));
    assert!(screen.contains("> save all"), "{screen}");
    assert_eq!(
        bus.handle_event(&EventKind::Key(key("enter")), &state, &bindings)
            .actions,
        [AppAction::SaveAll]
    );
}
