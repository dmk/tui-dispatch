//! Application commands shared by shortcuts, help, and interactive menus.

use std::{
    collections::BTreeMap,
    fmt,
    sync::atomic::{AtomicU64, Ordering},
};

use crossterm::event::{KeyEvent, KeyEventKind};

use crate::{ConflictPolicy, DefaultBindingContext, KeybindingErrors, Keybindings};

type Availability<S> = Box<dyn Fn(&S) -> bool>;
static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);

struct Definition<S, A> {
    description: String,
    action: Box<dyn Fn(&S) -> A>,
    enabled: Option<Availability<S>>,
}

impl<S, A> Definition<S, A> {
    fn is_enabled(&self, state: &S) -> bool {
        self.enabled.as_ref().is_none_or(|enabled| enabled(state))
    }

    fn info<'a>(&'a self, id: &'a str, keys: Option<&'a [String]>, state: &S) -> CommandInfo<'a> {
        CommandInfo {
            id,
            description: &self.description,
            keys: keys.unwrap_or_default(),
            enabled: self.is_enabled(state),
        }
    }
}

/// A named action with help text, optional global keys, and optional availability.
pub struct Command<S, A> {
    id: String,
    keys: Vec<String>,
    definition: Definition<S, A>,
}

impl<S, A> Command<S, A> {
    /// Define a command identified by `id`. The action factory receives the current state.
    pub fn new(
        id: impl Into<String>,
        description: impl Into<String>,
        action: impl Fn(&S) -> A + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            keys: Vec::new(),
            definition: Definition {
                description: description.into(),
                action: Box::new(action),
                enabled: None,
            },
        }
    }

    /// Set the command's default global shortcuts in [`crate::parse_key_string`] format.
    pub fn keys(mut self, keys: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.keys = keys.into_iter().map(Into::into).collect();
        self
    }

    /// Supply a predicate evaluated when generating help and whenever the command is invoked.
    pub fn enabled(mut self, enabled: impl Fn(&S) -> bool + 'static) -> Self {
        self.definition.enabled = Some(Box::new(enabled));
        self
    }
}

/// One help entry. Availability reflects the state supplied when help was generated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandInfo<'a> {
    pub id: &'a str,
    pub description: &'a str,
    pub keys: &'a [String],
    pub enabled: bool,
}

/// Registration or rebinding failed. The registry is unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommandRegistryError {
    EmptyId,
    DuplicateId(String),
    UnknownId(String),
    Keybindings(KeybindingErrors),
}

impl fmt::Display for CommandRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyId => f.write_str("command ID is empty"),
            Self::DuplicateId(id) => write!(f, "command {id:?} is already registered"),
            Self::UnknownId(id) => write!(f, "unknown command {id:?}"),
            Self::Keybindings(errors) => errors.fmt(f),
        }
    }
}

impl std::error::Error for CommandRegistryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Keybindings(errors) => Some(errors),
            _ => None,
        }
    }
}

/// Owns app-wide command definitions and their current global shortcuts.
///
/// Invoking a command produces an action for the caller to dispatch through the store.
pub struct CommandRegistry<S, A> {
    definitions: BTreeMap<String, Definition<S, A>>,
    bindings: Keybindings<DefaultBindingContext>,
    revision: u64,
}

impl<S, A> Default for CommandRegistry<S, A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S, A> CommandRegistry<S, A> {
    pub fn new() -> Self {
        Self {
            definitions: BTreeMap::new(),
            bindings: Keybindings::new(),
            revision: 0,
        }
    }

    /// Register a unique, non-blank ID. Invalid or conflicting shortcuts are rejected.
    pub fn register(&mut self, command: Command<S, A>) -> Result<(), CommandRegistryError> {
        let Command {
            id,
            keys,
            definition,
        } = command;
        if id.trim().is_empty() {
            return Err(CommandRegistryError::EmptyId);
        }
        if self.definitions.contains_key(&id) {
            return Err(CommandRegistryError::DuplicateId(id));
        }
        if !keys.is_empty() {
            self.bindings
                .try_add_global(id.clone(), keys, ConflictPolicy::Reject)
                .map_err(CommandRegistryError::Keybindings)?;
        }
        self.definitions.insert(id, definition);
        self.revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Replace all shortcuts for `id`. Invalid or conflicting keys leave bindings unchanged.
    /// An empty list (for example, `Vec::<String>::new()`) removes all shortcuts for the command.
    pub fn rebind(
        &mut self,
        id: &str,
        keys: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<(), CommandRegistryError> {
        if !self.definitions.contains_key(id) {
            return Err(CommandRegistryError::UnknownId(id.into()));
        }
        self.bindings
            .try_add_global(id, keys, ConflictPolicy::Reject)
            .map_err(CommandRegistryError::Keybindings)?;
        self.revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// A revision for invalidating cached command metadata after registration or rebinding.
    /// Availability depends on app state and can change independently of this revision.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Borrow the same bindings used to generate help and invoke shortcuts.
    pub fn keybindings(&self) -> &Keybindings<DefaultBindingContext> {
        &self.bindings
    }

    /// Generate help in command ID order, including unbound and disabled commands.
    pub fn help(&self, state: &S) -> Vec<CommandInfo<'_>> {
        let bindings = self.bindings.global_bindings();
        self.definitions
            .iter()
            .map(|(id, definition)| definition.info(id, bindings.get(id).map(Vec::as_slice), state))
            .collect()
    }

    /// Look up one help entry with its current shortcuts and availability.
    pub fn command_info(&self, id: &str, state: &S) -> Option<CommandInfo<'_>> {
        let (id, definition) = self.definitions.get_key_value(id)?;
        let keys = self.bindings.global_bindings().get(id).map(Vec::as_slice);
        Some(definition.info(id, keys, state))
    }

    /// Check whether a registered command can run in the current state.
    pub fn is_enabled(&self, id: &str, state: &S) -> bool {
        self.definitions
            .get(id)
            .is_some_and(|definition| definition.is_enabled(state))
    }

    /// Produce the action for a known, enabled command.
    pub fn invoke(&self, id: &str, state: &S) -> Option<A> {
        let definition = self.definitions.get(id)?;
        definition
            .is_enabled(state)
            .then(|| (definition.action)(state))
    }

    /// Resolve a key press or repeat and invoke its command against the current state.
    pub fn invoke_key(&self, key: &KeyEvent, state: &S) -> Option<A> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        let id = self.bindings.get_command_ref(key, DefaultBindingContext)?;
        self.invoke(id, state)
    }
}
