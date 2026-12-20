use std::{cell::RefCell, io, rc::Rc};

use crossterm::event::{KeyCode, KeyEventKind};
use ratatui::{backend::Backend as TerminalBackend, layout::Rect, Frame, Terminal};
use tui_dispatch::{
    Command, CommandRegistry, EffectContext, EventKind, EventRoutingState, EventType,
    HandlerResponse, Keybindings, Runtime, SimpleEventBus, TaskKey,
};
use tui_dispatch_components::{HostedRuntime, RuntimeHostExt};

use crate::{
    backend::SearchBackend,
    state::{reduce, Action, Effect, Screen, State},
    ui::{Host, Views},
};

pub(crate) type Registry = Rc<RefCell<CommandRegistry<State, Action>>>;
type Context = tui_dispatch::DefaultBindingContext;
#[cfg(feature = "scenario")]
pub(crate) type AppHarness =
    tui_dispatch::testing::RoutedRuntimeTestHarness<State, Action, Effect, Route, Context>;
const SEARCH_TASK: &str = "catalog search";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, tui_dispatch::ComponentId)]
pub(crate) enum Route {
    Shortcuts,
    Search,
    Results,
    Palette,
}

impl EventRoutingState<Route, Context> for State {
    fn focused(&self) -> Option<Route> {
        match self.screen {
            Screen::Search | Screen::Results => Some(Route::Shortcuts),
            Screen::Details { .. } => None,
        }
    }

    fn modal(&self) -> Option<Route> {
        self.palette_open.then_some(Route::Palette)
    }

    fn binding_context(&self, _: Route) -> Context {
        Default::default()
    }

    fn default_context(&self) -> Context {
        Default::default()
    }
}

fn registry() -> CommandRegistry<State, Action> {
    type AppCommand = Command<State, Action>;
    let mut registry = CommandRegistry::new();
    let commands = [
        AppCommand::new("search", "Edit query", |_| Action::EditQuery)
            .keys(["/"])
            .enabled(|state| matches!(state.screen, Screen::Results)),
        AppCommand::new("details", "Open crate", |state: &State| {
            Action::OpenDetails(
                state
                    .selected
                    .clone()
                    .expect("available command has a selection"),
            )
        })
        .keys(["enter"])
        .enabled(|state| matches!(state.screen, Screen::Results) && state.selected.is_some()),
        AppCommand::new("refresh", "Refresh", |_| Action::Refresh)
            .keys(["f5"])
            .enabled(|state| matches!(state.screen, Screen::Results)),
        AppCommand::new("next_page", "Next page", |_| Action::ChangePage(1))
            .keys(["pagedown"])
            .enabled(|state| state.can_page(1)),
        AppCommand::new("previous_page", "Previous page", |_| Action::ChangePage(-1))
            .keys(["pageup"])
            .enabled(|state| state.can_page(-1)),
        AppCommand::new("back", "Back / cancel", |_| Action::Back)
            .keys(["esc"])
            .enabled(State::can_back),
        AppCommand::new("palette", "Commands", |_| Action::OpenPalette)
            .keys(["ctrl+p"])
            .enabled(|state| !state.palette_open),
        AppCommand::new("quit", "Quit", |_| Action::Quit).keys(["ctrl+c"]),
    ];
    for command in commands {
        registry.register(command).expect("valid app command");
    }
    registry
}

pub(crate) struct App<B> {
    runtime: HostedRuntime<State, Action, Effect, Route, Context>,
    pub registry: Registry,
    views: Views,
    backend: B,
}

impl<B: SearchBackend + 'static> App<B> {
    pub fn new(
        backend: B,
        configure: impl FnOnce(Runtime<State, Action, Effect>, &Host) -> Runtime<State, Action, Effect>,
    ) -> Self {
        let registry = Rc::new(RefCell::new(registry()));
        let views = Views::mount(Rc::clone(&registry));
        let mut bus = SimpleEventBus::new();
        views.host.bind(&mut bus, Route::Search, views.search);
        views.host.bind(&mut bus, Route::Results, views.results);
        views.host.bind(&mut bus, Route::Palette, views.palette);
        bus.subscribe(Route::Search, EventType::Paste);

        // The palette gets modal precedence. On the two other input screens,
        // app commands run before the widget subscriptions. This lets the list
        // handle arrows and the registry handle Enter as a different action.
        let live = Rc::clone(&registry);
        bus.register(Route::Shortcuts, move |event, state| {
            shortcut(&event.kind, state, &live)
        });
        let live = Rc::clone(&registry);
        let max_scroll = views.detail_max_scroll.clone();
        bus.register_global(move |event, state| match event.kind {
            EventKind::Resize(..) => HandlerResponse::ignored().with_render(),
            EventKind::Key(key) if key.kind != KeyEventKind::Release => {
                let Screen::Details { scroll, .. } = state.screen else {
                    return HandlerResponse::ignored();
                };
                let offset = match key.code {
                    KeyCode::Up => scroll.saturating_sub(1),
                    KeyCode::Down => scroll.saturating_add(1),
                    _ => return shortcut(&event.kind, state, &live),
                }
                .min(max_scroll.get());
                if offset == scroll {
                    HandlerResponse::ignored()
                } else {
                    HandlerResponse::action(Action::ScrollDetails(offset))
                }
            }
            _ => HandlerResponse::ignored(),
        });

        let runtime = configure(Runtime::new(State::default(), reduce), &views.host)
            .with_event_bus(bus, Keybindings::new())
            .with_component_host(views.host.clone());

        Self {
            runtime,
            registry,
            views,
            backend,
        }
    }

    #[cfg(all(test, feature = "scenario"))]
    pub fn action_tx(&self) -> tui_dispatch::RuntimeActionSender<Action> {
        self.runtime.action_tx()
    }

    pub async fn run<T: TerminalBackend>(
        mut self,
        mut terminal: Terminal<T>,
        after_draw: impl FnMut(&mut Frame, &State),
    ) -> io::Result<()>
    where
        T::Error: Send + Sync + 'static,
    {
        let handle_effect = effect_handler(self.backend, &self.views);
        let mut render = renderer(self.views, self.registry, after_draw);
        self.runtime
            .run_with_effects(
                &mut terminal,
                |frame, area, state, _, _| render(frame, area, state),
                |action| matches!(action, Action::Quit),
                handle_effect,
            )
            .await
    }

    #[cfg(feature = "scenario")]
    pub fn into_test_harness(
        self,
        after_draw: impl FnMut(&mut Frame, &State) + 'static,
    ) -> AppHarness {
        let handle_effect = effect_handler(self.backend, &self.views);
        let mut render = renderer(self.views, self.registry, after_draw);
        self.runtime
            .into_test_harness()
            .with_render(move |frame, area, state, _| render(frame, area, state))
            .with_quit_predicate(|action| matches!(action, Action::Quit))
            .with_effect_handler(handle_effect)
    }
}

fn renderer(
    views: Views,
    registry: Registry,
    mut after_draw: impl FnMut(&mut Frame, &State),
) -> impl FnMut(&mut Frame, Rect, &State) {
    move |frame, area, state| {
        views.render(frame, area, state, &registry.borrow());
        after_draw(frame, state);
    }
}

fn effect_handler(
    backend: impl SearchBackend,
    views: &Views,
) -> impl FnMut(Effect, &mut EffectContext<Action>) {
    let host = views.host.clone();
    let palette = views.palette;
    move |effect, ctx| match effect {
        Effect::Search(request) => {
            let id = request.id;
            let reply = backend.search(request);
            ctx.tasks().spawn(
                SEARCH_TASK,
                async move { Action::DidSearch(id, reply.await) },
            );
        }
        Effect::CancelSearch => ctx.tasks().cancel(&TaskKey::new(SEARCH_TASK)),
        Effect::ResetPalette => host.reset_mounted(palette),
    }
}

fn shortcut(kind: &EventKind, state: &State, registry: &Registry) -> HandlerResponse<Action> {
    let EventKind::Key(key) = kind else {
        return HandlerResponse::ignored();
    };
    registry
        .borrow()
        .invoke_key(key, state)
        .map_or_else(HandlerResponse::ignored, HandlerResponse::action)
}
