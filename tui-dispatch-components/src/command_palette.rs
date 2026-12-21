//! Search and invoke application commands in a terminal UI.

use std::{
    cell::{Ref, RefCell},
    rc::Rc,
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
    Frame,
};
use tui_dispatch_core::{
    Action, BindingContext, Command, CommandInfo, CommandRegistry, CommandRegistryError,
    ComponentId, EventBus, EventKind, EventType, HandlerResponse,
};

use crate::text_input::single_line_paste;
use crate::{
    commands, ComponentDebugEntry, ComponentDebugState, ComponentHost, ComponentInput,
    InteractiveComponent, Modal, ModalStyle, Mounted, SelectList, SelectListBehavior,
    SelectListRenderProps, SelectListStyle,
};

/// Result of forwarding an event to an open palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandPaletteEvent<A> {
    /// The event was neither a key nor a paste. The app can handle it normally.
    Ignored,
    /// The palette captured the input and stays open.
    Handled,
    /// The user pressed Escape.
    Close,
    /// The selected command produced an action for the app to dispatch.
    Activate(A),
}

/// A searchable view of the command registry. Create one when opening the palette.
///
/// The palette borrows the registry while open. Its query and selection are local UI state.
pub struct CommandPalette<'a, S, A> {
    registry: &'a CommandRegistry<S, A>,
    palette: Palette<CommandInfo<'a>>,
}

impl<'a, S, A> CommandPalette<'a, S, A> {
    /// Build the palette from the same metadata as generated help, including disabled commands.
    pub fn from_registry(registry: &'a CommandRegistry<S, A>, state: &S) -> Self {
        let visible = registry.help(state);
        let commands = visible
            .iter()
            .map(|&command| (command, search_text(command)))
            .collect();
        Self {
            registry,
            palette: Palette {
                commands,
                visible,
                ..Palette::default()
            },
        }
    }

    /// Filter by ID, description, and configured shortcuts. All whitespace-separated terms
    /// must match, ignoring case. A new query selects the first match.
    pub fn search(&mut self, query: impl AsRef<str>) {
        let query = query.as_ref();
        if self.palette.query != query {
            self.palette.query.clear();
            self.palette.query.push_str(query);
            self.palette.query_changed();
        }
    }

    /// Update the availability shown by the palette after app state changes.
    /// The query and selection are preserved.
    pub fn refresh(&mut self, state: &S) {
        for (command, _) in &mut self.palette.commands {
            command.enabled = self.registry.is_enabled(command.id, state);
        }
        self.palette.update_visible();
    }

    /// Matching commands in registry order.
    pub fn entries(&self) -> &[CommandInfo<'a>] {
        &self.palette.visible
    }

    /// The currently highlighted command, if the query has a match.
    pub fn selected(&self) -> Option<&CommandInfo<'a>> {
        self.palette.selected()
    }

    /// Invoke the selected command. Availability is checked against `state` on every call.
    pub fn activate(&self, state: &S) -> Option<A> {
        self.registry.invoke(self.selected()?.id, state)
    }

    /// Handle an event while the palette is open. Type or paste to filter, use Up/Down to select,
    /// Enter to activate, and Escape to close. The app controls whether activation closes it.
    pub fn handle_event(&mut self, event: &EventKind, state: &S) -> CommandPaletteEvent<A> {
        let input = match event {
            EventKind::Key(key) => PaletteInput::from_key(*key),
            EventKind::Paste(text) => PaletteInput::Paste(text),
            _ => return CommandPaletteEvent::Ignored,
        };
        match input {
            PaletteInput::Close => return CommandPaletteEvent::Close,
            PaletteInput::Activate => {
                if let Some(action) = self.activate(state) {
                    return CommandPaletteEvent::Activate(action);
                }
            }
            input => {
                self.palette.apply(input);
            }
        }
        CommandPaletteEvent::Handled
    }

    /// Draw the palette over the supplied area. Use [`crate::centered_rect`] for a modal.
    pub fn render(&mut self, frame: &mut Frame, area: Rect) {
        self.palette.render(frame, area, &render_command);
    }
}

type CloseAction<S, A> = Rc<dyn Fn(&S) -> A>;

/// Live commands shared by a mounted palette, its shortcuts, and app help.
///
/// Keep this handle alongside the app's store. Update the registry between event
/// deliveries or draws, and request a redraw when the app would otherwise wait.
pub struct PaletteCommands<S, A>(Rc<RefCell<CommandRegistry<S, A>>>);

impl<S, A> Clone for PaletteCommands<S, A> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<S, A> PaletteCommands<S, A> {
    /// Borrow live command metadata and help for the current app state.
    /// Drop the borrow before registering or rebinding commands.
    pub fn registry(&self) -> Ref<'_, CommandRegistry<S, A>> {
        self.0.borrow()
    }

    /// Register an additional command.
    pub fn register(&self, command: Command<S, A>) -> Result<(), CommandRegistryError> {
        self.0.borrow_mut().register(command)
    }

    /// Replace a command's shortcuts. Invalid or conflicting keys leave them unchanged.
    pub fn rebind(
        &self,
        id: &str,
        keys: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<(), CommandRegistryError> {
        self.0.borrow_mut().rebind(id, keys)
    }
}

impl<S, A, Id, Ctx> ComponentHost<S, A, Id, Ctx>
where
    S: 'static,
    A: Action,
    Id: ComponentId + 'static,
    Ctx: BindingContext + 'static,
{
    /// Mount and bind a palette, with app-wide shortcuts from the same registry.
    ///
    /// Return `id` from [`EventRoutingState::modal`](tui_dispatch_core::EventRoutingState::modal)
    /// while the palette is open. Enabled shortcuts take priority over focused
    /// widgets when no modal is active. Escape emits the supplied close action.
    pub fn mount_command_palette(
        &self,
        bus: &mut EventBus<S, A, Id, Ctx>,
        id: Id,
        registry: CommandRegistry<S, A>,
        on_close: impl Fn(&S) -> A + 'static,
    ) -> (Mounted<MountedCommandPalette<S, A>>, PaletteCommands<S, A>) {
        self.mount_palette(bus, id, registry, on_close, None)
    }

    /// Mount a palette with the same routing as [`Self::mount_command_palette`]
    /// and draw it as a styled modal.
    pub fn mount_command_palette_with_style(
        &self,
        bus: &mut EventBus<S, A, Id, Ctx>,
        id: Id,
        registry: CommandRegistry<S, A>,
        on_close: impl Fn(&S) -> A + 'static,
        style: ModalStyle,
    ) -> (Mounted<MountedCommandPalette<S, A>>, PaletteCommands<S, A>) {
        self.mount_palette(bus, id, registry, on_close, Some(style))
    }

    fn mount_palette(
        &self,
        bus: &mut EventBus<S, A, Id, Ctx>,
        id: Id,
        registry: CommandRegistry<S, A>,
        on_close: impl Fn(&S) -> A + 'static,
        modal_style: Option<ModalStyle>,
    ) -> (Mounted<MountedCommandPalette<S, A>>, PaletteCommands<S, A>) {
        fn props<S>(state: &S) -> &S {
            state
        }

        let registry = Rc::new(RefCell::new(registry));
        let for_palette = Rc::clone(&registry);
        let on_close: CloseAction<S, A> = Rc::new(on_close);
        let palette = self.mount::<MountedCommandPalette<S, A>, _>(
            move || MountedCommandPalette {
                on_close: Some(Rc::clone(&on_close)),
                modal_style: modal_style.clone(),
                ..MountedCommandPalette::new(Rc::clone(&for_palette))
            },
            props,
        );
        self.bind(bus, id, palette);
        let for_shortcuts = Rc::clone(&registry);
        bus.register_shortcut_handler(id, move |key, state| {
            for_shortcuts.borrow().invoke_key(key, state)
        });
        (palette, PaletteCommands(registry))
    }
}

/// A persistent palette for [`crate::ComponentHost`] and [`tui_dispatch_core::EventBus`].
///
/// Keep the shared registry beside app state. Register or rebind commands between event
/// deliveries or frames, and the palette picks up the changes on its next input or draw.
/// Route input to this component by making it the modal or focused target while open.
/// On first use, it highlights the first enabled command, or the first match if all are disabled.
pub struct MountedCommandPalette<S, A> {
    registry: Rc<RefCell<CommandRegistry<S, A>>>,
    palette: Palette<usize>,
    ids: Vec<String>,
    revision: Option<u64>,
    on_close: Option<CloseAction<S, A>>,
    modal_style: Option<ModalStyle>,
}

impl<S, A> MountedCommandPalette<S, A> {
    pub fn new(registry: Rc<RefCell<CommandRegistry<S, A>>>) -> Self {
        Self {
            registry,
            palette: Palette::default(),
            ids: Vec::new(),
            revision: None,
            on_close: None,
            modal_style: None,
        }
    }

    /// Emit an app action on Escape or a routed [`commands::CANCEL`].
    /// The app can use this action to clear the modal or focus.
    pub fn with_close(mut self, on_close: impl Fn(&S) -> A + 'static) -> Self {
        self.on_close = Some(Rc::new(on_close));
        self
    }

    /// Use [`Modal`] to draw the palette over the current frame.
    /// Set a background and border for an opaque, titled dialog. The app
    /// controls focus, visibility, and dismissal through its event routing.
    pub fn with_modal_style(mut self, style: ModalStyle) -> Self {
        self.modal_style = Some(style);
        self
    }

    fn sync(&mut self, registry: &CommandRegistry<S, A>, state: &S) -> bool {
        if self.revision == Some(registry.revision()) {
            return false;
        }
        let help = registry.help(state);
        let previous = self.palette.selected().and_then(|&index| {
            help.binary_search_by_key(&self.ids[index].as_str(), |command| command.id)
                .ok()
        });
        self.ids.resize_with(help.len(), String::new);
        self.palette
            .commands
            .resize_with(help.len(), Default::default);
        for (index, &command) in help.iter().enumerate() {
            let id = &mut self.ids[index];
            if *id != command.id {
                id.clear();
                id.push_str(command.id);
            }
            let entry = &mut self.palette.commands[index];
            entry.0 = index;
            set_search_text(&mut entry.1, command);
        }
        self.palette.update_visible();
        self.palette.selected = previous
            .and_then(|index| self.palette.visible.binary_search(&index).ok())
            .unwrap_or_else(|| {
                self.palette
                    .visible
                    .iter()
                    .position(|&index| help[index].enabled)
                    .unwrap_or_default()
            });
        self.revision = Some(registry.revision());
        true
    }

    fn handle_input(&mut self, input: PaletteInput<'_>, state: &S) -> HandlerResponse<A> {
        let shared = Rc::clone(&self.registry);
        let registry = shared.borrow();
        let needs_render = self.sync(&registry, state);
        let mut response = HandlerResponse::ignored().with_consumed(true);
        response.needs_render = needs_render;
        match input {
            PaletteInput::Close => {
                // The app may update the shared registry from its close callback.
                drop(registry);
                if let Some(close) = &self.on_close {
                    response.actions.push(close(state));
                }
            }
            PaletteInput::Activate => {
                if let Some(&index) = self.palette.selected() {
                    response
                        .actions
                        .extend(registry.invoke(&self.ids[index], state));
                }
            }
            input => response.needs_render |= self.palette.apply(input),
        }
        response
    }
}

impl<S, A> ComponentDebugState for MountedCommandPalette<S, A> {
    fn debug_state(&self) -> Vec<ComponentDebugEntry> {
        vec![ComponentDebugEntry::new("query", &self.palette.query)]
    }
}

impl<S: 'static, A: 'static, Ctx> InteractiveComponent<A, Ctx> for MountedCommandPalette<S, A> {
    type Props<'a> = &'a S;

    fn subscriptions() -> &'static [EventType] {
        &[]
    }

    fn update(&mut self, input: ComponentInput<'_, Ctx>, state: &S) -> HandlerResponse<A> {
        let input = match input {
            ComponentInput::Key(key) => PaletteInput::from_key(key),
            ComponentInput::Paste(text) => {
                return self.handle_input(PaletteInput::Paste(&text), state)
            }
            ComponentInput::Command { name, .. } => {
                PaletteInput::from_command(name, KeyEventKind::Press).unwrap_or(PaletteInput::None)
            }
            _ => return HandlerResponse::ignored(),
        };
        self.handle_input(input, state)
    }

    fn update_bound_key(
        &mut self,
        key: KeyEvent,
        name: &str,
        _ctx: Ctx,
        state: &S,
    ) -> HandlerResponse<A> {
        let input = PaletteInput::from_command(name, key.kind)
            .unwrap_or_else(|| PaletteInput::from_key(key));
        self.handle_input(input, state)
    }

    fn render(&mut self, frame: &mut Frame, area: Rect, state: &S) {
        let shared = Rc::clone(&self.registry);
        let registry = shared.borrow();
        self.sync(&registry, state);
        let render_item = |&index: &usize| {
            let command = registry
                .command_info(&self.ids[index], state)
                .expect("palette index references a registered command");
            render_command(&command)
        };
        if let Some(style) = &self.modal_style {
            let title = Line::styled(
                " Command Palette ",
                Style::new().add_modifier(Modifier::BOLD),
            );
            let inner = Modal::render_chrome(frame, area, style, true, Some(title));
            self.palette
                .render_content(frame, inner, style.base.fg, &render_item);
        } else {
            self.palette.render(frame, area, &render_item);
        }
    }
}

enum PaletteInput<'a> {
    None,
    Close,
    Activate,
    Previous,
    Next,
    First,
    Last,
    Backspace,
    Insert(char),
    Paste(&'a str),
}

impl PaletteInput<'_> {
    fn from_key(key: KeyEvent) -> Self {
        if key.kind == KeyEventKind::Release {
            return Self::None;
        }
        match key.code {
            KeyCode::Esc => Self::Close,
            KeyCode::Enter if key.kind == KeyEventKind::Press => Self::Activate,
            KeyCode::Up => Self::Previous,
            KeyCode::Down => Self::Next,
            KeyCode::Backspace => Self::Backspace,
            KeyCode::Char(c)
                if !c.is_control() && (key.modifiers & !KeyModifiers::SHIFT).is_empty() =>
            {
                Self::Insert(c)
            }
            _ => Self::None,
        }
    }

    fn from_command(name: &str, kind: KeyEventKind) -> Option<Self> {
        Some(match name {
            commands::PREV | commands::UP => Self::Previous,
            commands::NEXT | commands::DOWN => Self::Next,
            commands::FIRST | commands::HOME => Self::First,
            commands::LAST | commands::END => Self::Last,
            commands::CANCEL => Self::Close,
            commands::SELECT | commands::CONFIRM | commands::SUBMIT => {
                if kind == KeyEventKind::Press {
                    Self::Activate
                } else {
                    Self::None
                }
            }
            _ => return None,
        })
    }
}

struct Palette<T> {
    commands: Vec<(T, String)>,
    visible: Vec<T>,
    query: String,
    selected: usize,
    list: SelectList<T>,
}

impl<T> Default for Palette<T> {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            visible: Vec::new(),
            query: String::new(),
            selected: 0,
            list: SelectList::new(),
        }
    }
}

impl<T: Copy> Palette<T> {
    fn query_changed(&mut self) {
        self.update_visible();
        self.selected = 0;
    }

    fn update_visible(&mut self) {
        let query = self.query.to_lowercase();
        let mut terms = query.split_whitespace();
        self.visible.clear();
        let Some(first_term) = terms.next() else {
            self.visible
                .extend(self.commands.iter().map(|&(command, _)| command));
            return;
        };
        self.visible
            .extend(self.commands.iter().filter_map(|(command, searchable)| {
                (searchable.contains(first_term)
                    && terms.clone().all(|term| searchable.contains(term)))
                .then_some(*command)
            }));
    }

    fn selected(&self) -> Option<&T> {
        self.visible.get(self.selected)
    }

    fn apply(&mut self, input: PaletteInput<'_>) -> bool {
        let previous = self.selected;
        match input {
            PaletteInput::Previous => self.selected = previous.saturating_sub(1),
            PaletteInput::Next => {
                self.selected = (previous + 1).min(self.visible.len().saturating_sub(1));
            }
            PaletteInput::First => self.selected = 0,
            PaletteInput::Last => self.selected = self.visible.len().saturating_sub(1),
            PaletteInput::Backspace if self.query.pop().is_some() => {
                self.query_changed();
                return true;
            }
            PaletteInput::Insert(c) => {
                self.query.push(c);
                self.query_changed();
                return true;
            }
            PaletteInput::Paste(text) => {
                let before = self.query.len();
                self.query.extend(single_line_paste(text));
                if self.query.len() != before {
                    self.query_changed();
                    return true;
                }
            }
            _ => {}
        }
        self.selected != previous
    }

    fn render(&mut self, frame: &mut Frame, area: Rect, render_item: &dyn Fn(&T) -> Line<'static>) {
        let area = area.intersection(frame.area());
        let block = Block::bordered().title("Command Palette");
        let inner = block.inner(area);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        self.render_content(frame, inner, None, render_item);
    }

    fn render_content(
        &mut self,
        frame: &mut Frame,
        inner: Rect,
        foreground: Option<Color>,
        render_item: &dyn Fn(&T) -> Line<'static>,
    ) {
        if inner.is_empty() {
            return;
        }

        let prompt = Rect { height: 1, ..inner };
        let query = if self.query.is_empty() {
            Span::styled("Search commands", Style::new().add_modifier(Modifier::DIM))
        } else {
            Span::raw(&self.query)
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![Span::raw("> "), query])),
            prompt,
        );

        let results = Rect {
            y: inner.y + 1,
            height: inner.height - 1,
            ..inner
        };
        if results.is_empty() {
            return;
        }
        if self.visible.is_empty() {
            frame.render_widget(Paragraph::new("No matching commands"), results);
            return;
        }
        let mut style = SelectListStyle::minimal();
        style.base.fg = foreground.or(style.base.fg);
        self.list.render_viewport(
            frame,
            results,
            SelectListRenderProps {
                items: &self.visible,
                count: self.visible.len(),
                selected: self.selected,
                is_focused: true,
                style,
                behavior: SelectListBehavior::default(),
                render_item,
            },
        );
    }
}

fn search_text(command: CommandInfo<'_>) -> String {
    let key_bytes: usize = command.keys.iter().map(|key| key.len() + 1).sum();
    let mut text =
        String::with_capacity(command.id.len() + 1 + command.description.len() + key_bytes);
    write_search_text(&mut text, command);
    text
}

fn set_search_text(text: &mut String, command: CommandInfo<'_>) {
    let key_bytes: usize = command.keys.iter().map(|key| key.len() + 1).sum();
    text.clear();
    text.reserve_exact(command.id.len() + 1 + command.description.len() + key_bytes);
    write_search_text(text, command);
}

fn write_search_text(text: &mut String, command: CommandInfo<'_>) {
    text.push_str(command.id);
    text.push('\n');
    text.push_str(command.description);
    for key in command.keys {
        text.push('\n');
        text.push_str(key);
    }
    if text.is_ascii() {
        text.make_ascii_lowercase();
    } else {
        *text = text.to_lowercase();
    }
}

fn render_command(command: &CommandInfo<'_>) -> Line<'static> {
    let mut spans = Vec::new();
    if !command.enabled {
        spans.push(Span::styled(
            "[unavailable] ",
            Style::new().add_modifier(Modifier::DIM),
        ));
    }
    spans.push(Span::raw(if command.description.is_empty() {
        command.id.to_owned()
    } else {
        command.description.to_owned()
    }));
    if !command.keys.is_empty() {
        spans.push(Span::styled(
            format!("  {}", command.keys.join(", ")),
            Style::new().add_modifier(Modifier::DIM),
        ));
    }
    Line::from(spans)
}
