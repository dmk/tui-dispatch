use std::{cell::Cell, rc::Rc};

use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Wrap},
    Frame,
};
use tui_dispatch::{
    format_key_for_display, CommandRegistry, DefaultBindingContext, SimpleEventBus,
};
use tui_dispatch_components::{
    BorderStyle, ComponentHost, ModalStyle, Mounted, MountedCommandPalette, Padding, SelectList,
    SelectListProps, SelectListStyle, TextInput, TextInputProps, TextInputStyle,
};

use crate::{
    app::{Registry, Route},
    state::{Action, Package, Screen, State},
};

pub(crate) type Host = ComponentHost<State, Action, Route, DefaultBindingContext>;

pub(crate) struct Views {
    pub host: Host,
    pub search: Mounted<TextInput>,
    pub results: Mounted<SelectList<Package>>,
    pub palette: Mounted<MountedCommandPalette<State, Action>>,
    pub detail_max_scroll: Rc<Cell<u16>>,
}

impl Views {
    pub fn mount(
        bus: &mut SimpleEventBus<State, Action, Route>,
        registry: CommandRegistry<State, Action>,
    ) -> (Self, Registry) {
        let host = Host::new();
        let search = host.mount(TextInput::new, search_props);
        let results = host.mount(SelectList::new, results_props);
        host.bind(bus, Route::Search, search);
        host.bind(bus, Route::Results, results);
        let mut style = ModalStyle::with_bg_and_border(Color::Rgb(24, 38, 52), BorderStyle::all());
        style.base.fg = Some(Color::Rgb(226, 235, 245));
        style.base.padding = Padding::xy(2, 1);
        let (palette, commands) = host.mount_command_palette_with_style(
            bus,
            Route::Palette,
            registry,
            |_| Action::ClosePalette,
            style,
        );
        (
            Self {
                host,
                search,
                results,
                palette,
                detail_max_scroll: Rc::default(),
            },
            commands,
        )
    }

    pub fn render(
        &self,
        frame: &mut Frame,
        area: Rect,
        state: &State,
        registry: &CommandRegistry<State, Action>,
    ) {
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(2),
        ])
        .areas(area);
        frame.render_widget(
            Line::from(vec![
                Span::styled(
                    " Crate Scout ",
                    Style::new().fg(Color::Black).bg(Color::Cyan),
                ),
                Span::raw("  Offline crate catalog"),
            ]),
            header,
        );

        match &state.screen {
            Screen::Search => {
                let [field, help] =
                    Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(body);
                self.host.render(self.search, frame, field, state);
                frame.render_widget(
                    Paragraph::new("Type or paste a crate name, then press Enter."),
                    help,
                );
            }
            Screen::Results => {
                let [status, list] =
                    Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(body);
                render_status(frame, status, state);
                self.host.render(self.results, frame, list, state);
            }
            Screen::Details { package, scroll } => {
                self.render_details(frame, body, package, *scroll)
            }
        }

        frame.render_widget(
            Paragraph::new(footer_text(state, registry)).wrap(Wrap { trim: true }),
            footer,
        );
        if state.palette_open {
            let dialog = area.centered(Constraint::Length(62), Constraint::Length(14));
            self.host.render(self.palette, frame, dialog, state);
        }
    }

    fn render_details(&self, frame: &mut Frame, area: Rect, item: &Package, scroll: u16) {
        let mut lines = vec![
            Line::styled(&item.description, Style::new().add_modifier(Modifier::BOLD)),
            Line::raw(format!("License: {}", item.license)),
        ];
        detail_entries(&mut lines, "Feature flags", &item.features);
        detail_entries(&mut lines, "Dependencies", &item.dependencies);
        let details = Paragraph::new(lines)
            .block(Block::bordered().title(format!(" {} {} ", item.name, item.version)))
            .wrap(Wrap { trim: true });
        let max_scroll = details
            .line_count(area.width)
            .saturating_sub(area.height.into());
        let max_scroll = u16::try_from(max_scroll).unwrap_or(u16::MAX);
        self.detail_max_scroll.set(max_scroll);
        frame.render_widget(details.scroll((scroll.min(max_scroll), 0)), area);
    }
}

fn search_props(state: &State) -> TextInputProps<'_, Action> {
    TextInputProps {
        value: &state.draft,
        placeholder: "Search crates",
        is_focused: matches!(state.screen, Screen::Search) && !state.palette_open,
        style: TextInputStyle::default(),
        on_change: Rc::new(Action::DraftChanged),
        on_submit: Rc::new(Action::Submit),
        on_cursor_move: None,
        on_cancel: None,
    }
}

fn results_props(state: &State) -> SelectListProps<'_, Package, Action> {
    let mut props = SelectListProps::new(
        state.items(),
        state.selected_index().unwrap_or_default(),
        Rc::new(Action::Select),
        &result_row,
    );
    props.is_focused = matches!(state.screen, Screen::Results) && !state.palette_open;
    props.style = SelectListStyle::minimal();
    props
}

fn result_row(item: &Package) -> Line<'static> {
    Line::from(vec![
        Span::styled(item.name.clone(), Style::new().add_modifier(Modifier::BOLD)),
        Span::styled(format!(" {}", item.version), Style::new().fg(Color::Cyan)),
        Span::raw(format!(
            "  {}",
            item.description.lines().next().unwrap_or_default()
        )),
    ])
}

fn render_status(frame: &mut Frame, area: Rect, state: &State) {
    let status = match (
        state.results.is_loading(),
        state.results.data(),
        state.results.error(),
    ) {
        (true, Some(_), _) => Line::raw("Refreshing this page…"),
        (true, None, _) => Line::raw("Loading matches…"),
        (false, data, Some(error)) => {
            let message = if data.is_some() {
                "Refresh failed"
            } else {
                "Search failed"
            };
            Line::styled(
                format!("{message}: {error}"),
                Style::new().fg(Color::Yellow),
            )
        }
        (false, Some(page), None) if page.items.is_empty() => Line::raw("No matching crates"),
        (false, None, None) => Line::raw("Search cancelled"),
        _ => Line::raw("↑/↓ Move selection"),
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::raw(format!(
                "{}   ·   Page {} of {}",
                state.query, state.page, state.pages
            )),
            status,
        ]),
        area,
    );
}

fn detail_entries<'a>(lines: &mut Vec<Line<'a>>, label: &'static str, entries: &'a [String]) {
    lines.push(Line::default());
    lines.push(Line::styled(label, Style::new().fg(Color::Cyan)));
    if entries.is_empty() {
        lines.push(Line::raw("None"));
    } else {
        lines.extend(entries.iter().map(Line::raw));
    }
}

fn footer_text(state: &State, registry: &CommandRegistry<State, Action>) -> String {
    if state.palette_open {
        return "↑/↓ Move   Enter Run   Esc Dismiss".to_owned();
    }
    let help = registry.help(state);
    let order = [
        "search",
        "details",
        "refresh",
        "previous_page",
        "next_page",
        "back",
        "palette",
        "quit",
    ];
    order
        .iter()
        .filter_map(|id| {
            help.iter()
                .find(|command| command.id == *id && command.enabled)
        })
        .filter(|command| !command.keys.is_empty())
        .map(|command| {
            let keys = command
                .keys
                .iter()
                .map(|key| format_key_for_display(key))
                .collect::<Vec<_>>();
            format!("{} {}", keys.join("/"), command.description)
        })
        .collect::<Vec<_>>()
        .join("   ")
}
