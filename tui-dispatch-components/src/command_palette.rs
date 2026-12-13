//! Search and invoke application commands in a terminal UI.

use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
    Frame,
};
use tui_dispatch_core::{CommandInfo, CommandRegistry, EventKind};

use crate::{SelectList, SelectListBehavior, SelectListRenderProps, SelectListStyle};

/// Result of forwarding an event to an open palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandPaletteEvent<A> {
    /// The event was not a key. The app can handle it normally.
    Ignored,
    /// The palette captured the key and stays open.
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
    commands: Vec<(CommandInfo<'a>, String)>,
    visible: Vec<CommandInfo<'a>>,
    query: String,
    selected: usize,
    list: SelectList<CommandInfo<'a>>,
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
            commands,
            visible,
            query: String::new(),
            selected: 0,
            list: SelectList::new(),
        }
    }

    /// Filter by ID, description, and configured shortcuts. All whitespace-separated terms
    /// must match, ignoring case. A new query selects the first match.
    pub fn search(&mut self, query: impl AsRef<str>) {
        let query = query.as_ref();
        if self.query != query {
            self.query.clear();
            self.query.push_str(query);
            self.query_changed();
        }
    }

    fn query_changed(&mut self) {
        self.update_visible();
        self.selected = 0;
    }

    fn update_visible(&mut self) {
        let query = self.query.to_lowercase();
        self.visible.clear();
        self.visible
            .extend(self.commands.iter().filter_map(|(command, searchable)| {
                query
                    .split_whitespace()
                    .all(|term| searchable.contains(term))
                    .then_some(*command)
            }));
    }

    /// Update the availability shown by the palette after app state changes.
    /// The query and selection are preserved.
    pub fn refresh(&mut self, state: &S) {
        for (command, _) in &mut self.commands {
            command.enabled = self.registry.is_enabled(command.id, state);
        }
        self.update_visible();
    }

    /// Matching commands in registry order.
    pub fn entries(&self) -> &[CommandInfo<'a>] {
        &self.visible
    }

    /// The currently highlighted command, if the query has a match.
    pub fn selected(&self) -> Option<&CommandInfo<'a>> {
        self.visible.get(self.selected)
    }

    /// Invoke the selected command. Availability is checked against `state` on every call.
    pub fn activate(&self, state: &S) -> Option<A> {
        self.registry.invoke(self.selected()?.id, state)
    }

    /// Handle an event while the palette is open. Type to filter, use Up/Down to select,
    /// Enter to activate, and Escape to close. The app controls whether activation closes it.
    pub fn handle_event(&mut self, event: &EventKind, state: &S) -> CommandPaletteEvent<A> {
        let EventKind::Key(key) = event else {
            return CommandPaletteEvent::Ignored;
        };
        if key.kind == KeyEventKind::Release {
            return CommandPaletteEvent::Handled;
        }
        match key.code {
            KeyCode::Esc => return CommandPaletteEvent::Close,
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                if let Some(action) = self.activate(state) {
                    return CommandPaletteEvent::Activate(action);
                }
            }
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(self.visible.len().saturating_sub(1));
            }
            KeyCode::Backspace if !self.query.is_empty() => {
                self.query.pop();
                self.query_changed();
            }
            KeyCode::Char(c)
                if !c.is_control() && (key.modifiers & !KeyModifiers::SHIFT).is_empty() =>
            {
                self.query.push(c);
                self.query_changed();
            }
            _ => {}
        }
        CommandPaletteEvent::Handled
    }

    /// Draw the palette over the supplied area. Use [`crate::centered_rect`] for a modal.
    pub fn render(&mut self, frame: &mut Frame, area: Rect) {
        let area = area.intersection(frame.area());
        let block = Block::bordered().title("Command Palette");
        let inner = block.inner(area);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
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
        self.list.render_widget(
            frame,
            results,
            SelectListRenderProps {
                items: &self.visible,
                count: self.visible.len(),
                selected: self.selected,
                is_focused: true,
                style: SelectListStyle::minimal(),
                behavior: SelectListBehavior::default(),
                render_item: &render_command,
            },
        );
    }
}

fn search_text(command: CommandInfo<'_>) -> String {
    let key_bytes: usize = command.keys.iter().map(|key| key.len() + 1).sum();
    let mut text =
        String::with_capacity(command.id.len() + 1 + command.description.len() + key_bytes);
    text.push_str(command.id);
    text.push('\n');
    text.push_str(command.description);
    for key in command.keys {
        text.push('\n');
        text.push_str(key);
    }
    if text.is_ascii() {
        text.make_ascii_lowercase();
        text
    } else {
        text.to_lowercase()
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
