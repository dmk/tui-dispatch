use crossterm::event::KeyEventKind;
use tui_dispatch_components::{CommandPalette, CommandPaletteEvent};
use tui_dispatch_core::{
    testing::{key, RenderHarness},
    Command, CommandRegistry, EventKind,
};

#[test]
fn render_and_keyboard_activation_share_rebound_metadata_and_current_availability() {
    let mut registry = CommandRegistry::<bool, &str>::new();
    registry
        .register(Command::new("find", "Find notes", |_| "find").keys(["ctrl+f"]))
        .unwrap();
    registry
        .register(Command::new("write", "Save notes", |_| "save").enabled(|ready| *ready))
        .unwrap();
    registry.rebind("write", ["ctrl+s"]).unwrap();

    let mut palette = CommandPalette::from_registry(&registry, &true);
    let mut terminal = RenderHarness::new(60, 8);
    assert_eq!(palette.entries(), registry.help(&true));
    palette.search("NoTeS");
    assert_eq!(palette.entries().len(), 2);
    assert_eq!(palette.selected().unwrap().id, "find");

    assert_eq!(
        palette.handle_event(&EventKind::Key(key("down")), &true),
        CommandPaletteEvent::Handled
    );
    assert_eq!(palette.selected().unwrap().id, "write");
    let submit = EventKind::Key(key("enter"));
    assert_eq!(
        palette.handle_event(&submit, &true),
        CommandPaletteEvent::Activate("save")
    );
    assert_eq!(
        palette.handle_event(&submit, &false),
        CommandPaletteEvent::Handled
    );

    palette.refresh(&false);
    assert!(!palette.selected().unwrap().enabled);
    let text = terminal.render_to_string_plain(|frame| palette.render(frame, frame.area()));
    assert!(text.contains("[unavailable] Save notes  ctrl+s"), "{text}");

    palette.search("NOTES ctrl+s");
    assert_eq!(palette.entries(), &registry.help(&false)[1..]);
    assert_eq!(palette.activate(&true), Some("save"));
    palette.search("missing");
    assert!(palette.selected().is_none());
    assert_eq!(
        palette.handle_event(&submit, &true),
        CommandPaletteEvent::Handled
    );
    let text = terminal.render_to_string_plain(|frame| palette.render(frame, frame.area()));
    assert!(text.contains("No matching commands"));
}

#[test]
fn terminal_key_input_filters_and_ignores_releases_and_repeated_activation() {
    let mut registry = CommandRegistry::<(), &str>::new();
    registry
        .register(Command::new("coffee", "Café", |_| "coffee"))
        .unwrap();
    let mut palette = CommandPalette::from_registry(&registry, &());
    palette.search("caf");
    for input in ["é", "x"] {
        palette.handle_event(&EventKind::Key(key(input)), &());
    }
    assert!(palette.entries().is_empty());
    let mut backspace = key("backspace");
    backspace.kind = KeyEventKind::Release;
    palette.handle_event(&EventKind::Key(backspace), &());
    assert!(palette.entries().is_empty());
    palette.handle_event(&EventKind::Key(key("backspace")), &());
    assert_eq!(palette.selected().unwrap().id, "coffee");

    let mut enter = key("enter");
    enter.kind = KeyEventKind::Repeat;
    assert_eq!(
        palette.handle_event(&EventKind::Key(enter), &()),
        CommandPaletteEvent::Handled
    );
    assert_eq!(
        palette.handle_event(&EventKind::Key(key("esc")), &()),
        CommandPaletteEvent::Close
    );
}

#[test]
fn palette_draw_scrolls_with_selection_and_resets_to_the_start_on_search() {
    let mut registry = CommandRegistry::<(), usize>::new();
    for index in 0..8 {
        registry
            .register(Command::new(
                format!("entry-{index}"),
                format!("Entry {index}"),
                move |_| index,
            ))
            .unwrap();
    }
    let mut palette = CommandPalette::from_registry(&registry, &());
    let mut terminal = RenderHarness::new(30, 6);
    for _ in 0..5 {
        palette.handle_event(&EventKind::Key(key("down")), &());
    }
    let text = terminal.render_to_string_plain(|frame| palette.render(frame, frame.area()));
    assert!(
        text.contains("Entry 3") && text.contains("Entry 5"),
        "{text}"
    );
    assert!(
        !text.contains("Entry 2") && !text.contains("Entry 6"),
        "{text}"
    );
    assert_eq!(palette.activate(&()), Some(5));

    palette.search("entry");
    let text = terminal.render_to_string_plain(|frame| palette.render(frame, frame.area()));
    assert!(
        text.contains("Entry 0") && text.contains("Entry 2"),
        "{text}"
    );
    assert!(!text.contains("Entry 3"), "{text}");
}
