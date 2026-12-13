use crossterm::event::KeyEventKind;
use tui_dispatch_core::{testing::key, Command, CommandRegistry, CommandRegistryError};

#[test]
fn rebind_updates_cached_lookup_and_help_atomically() {
    let mut registry = CommandRegistry::<(), &str>::new();
    registry
        .register(Command::new("save", "Save", |_| "save").keys(["ctrl+s", "f2"]))
        .unwrap();
    registry
        .register(Command::new("open", "Open", |_| "open").keys(["ctrl+o"]))
        .unwrap();
    assert_eq!(registry.invoke_key(&key("ctrl+s"), &()), Some("save"));

    assert!(matches!(
        registry.rebind("save", ["control-o", "unknown-key"]),
        Err(CommandRegistryError::Keybindings(errors))
            if errors.invalid_keys().eq(["unknown-key"]) && errors.conflicts().count() == 1
    ));
    assert!(matches!(
        registry.register(Command::new("save", "Duplicate", |_| "duplicate")),
        Err(CommandRegistryError::DuplicateId(_))
    ));
    assert!(matches!(
        registry.register(Command::new("other", "Other", |_| "other").keys(["f2"])),
        Err(CommandRegistryError::Keybindings(_))
    ));
    assert!(matches!(
        registry.rebind("other", ["f3"]),
        Err(CommandRegistryError::UnknownId(_))
    ));
    let help = registry.help(&());
    assert_eq!(
        help.iter().map(|command| command.id).collect::<Vec<_>>(),
        ["open", "save"]
    );
    assert_eq!(help[1].keys, ["ctrl+s", "f2"]);
    assert_eq!(registry.invoke_key(&key("ctrl+s"), &()), Some("save"));

    registry.rebind("save", ["f3"]).unwrap();
    assert_eq!(registry.help(&())[1].keys, ["f3"]);
    assert_eq!(registry.invoke_key(&key("ctrl+s"), &()), None);
    assert_eq!(registry.invoke_key(&key("f2"), &()), None);
    assert_eq!(registry.invoke_key(&key("f3"), &()), Some("save"));
    assert_eq!(registry.invoke_key(&key("ctrl+o"), &()), Some("open"));

    registry.rebind("save", [] as [&str; 0]).unwrap();
    assert!(registry.help(&())[1].keys.is_empty());
    assert_eq!(registry.invoke_key(&key("f3"), &()), None);
    assert_eq!(registry.invoke("save", &()), Some("save"));
}

#[test]
fn shortcut_and_direct_invocation_use_the_live_availability_predicate() {
    let mut registry = CommandRegistry::<i32, i32>::new();
    registry
        .register(
            Command::new("double", "Double count", |count| count * 2)
                .keys(["ctrl+d"])
                .enabled(|count| *count > 0),
        )
        .unwrap();

    let mut shortcut = key("ctrl+d");
    assert!(!registry.help(&0)[0].enabled);
    assert_eq!(registry.invoke("double", &0), None);
    assert_eq!(registry.invoke_key(&shortcut, &0), None);
    assert_eq!(registry.invoke("double", &4), Some(8));
    assert_eq!(registry.invoke_key(&shortcut, &3), Some(6));
    shortcut.kind = KeyEventKind::Repeat;
    assert_eq!(registry.invoke_key(&shortcut, &3), Some(6));
    shortcut.kind = KeyEventKind::Release;
    assert_eq!(registry.invoke_key(&shortcut, &3), None);
}
