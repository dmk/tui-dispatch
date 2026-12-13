//! Bounded dispatch collection without an overlay, terminal, or connected client.

use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
};

use crate::debug::ComponentSnapshot;
pub use crate::records::RestoreBaseline;
use serde::Serialize;
use serde_json::Value;
use tui_dispatch_core::{Action, Middleware, Store, StoreWithMiddleware};

pub use tui_dispatch_core::observe::{DispatchObservation, DispatchObserver, DispatchOutcome};
use tui_dispatch_core::observe::{EffectTrace, TaskObserver, TaskTrace};

/// A causal event. IDs are unique within a collector; references can outlive
/// bounded trace retention. Action payloads and snapshots live in `records()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraceEvent {
    /// An actual dispatch boundary, including cancelled and rejected actions.
    Action {
        id: u64,
        sequence: u64,
        name: String,
        parent_action: Option<u64>,
        parent_task: Option<u64>,
    },
    /// An effect emitted by this action's reducer. No Debug/Serialize bound on effects.
    Effect {
        id: u64,
        parent_action: u64,
        index: usize,
    },
    /// A managed task spawned during this effect's handler (including debounce).
    TaskStarted {
        id: u64,
        parent_effect: u64,
        key: String,
    },
}

impl TraceEvent {
    /// Collector-local identity, shared across actions, effects, and tasks.
    pub fn id(&self) -> u64 {
        match self {
            Self::Action { id, .. } | Self::Effect { id, .. } | Self::TaskStarted { id, .. } => *id,
        }
    }
}

/// An owned snapshot of one action's dispatch boundary.
#[derive(Debug, Clone, PartialEq)]
pub struct DebugRecord {
    /// Monotonically increasing within this collector, starting at one.
    pub sequence: u64,
    /// Action identity shared with the collector's causal trace.
    pub action_id: u64,
    /// The injecting action, if observed by this observer handle.
    pub parent_action_id: Option<u64>,
    /// The action's stable variant name.
    pub name: String,
    /// Serialized action, including its payload.
    pub action: Value,
    /// State immediately after this action, before injected actions run.
    pub state: Value,
    /// Whether this action's reducer reported a change, excluding children.
    pub changed: bool,
    /// Applied, cancelled, or rejected by dispatch limits.
    pub outcome: DispatchOutcome,
    /// Serialization failures; the corresponding value is `null`.
    pub serialization_errors: Vec<String>,
    /// Baseline for the first recorded boundary after a restore.
    pub restore_baseline: Option<Arc<RestoreBaseline>>,
}

impl DebugRecord {
    /// Construct an applied dispatch record for a custom producer.
    /// [`DebugCollector::publish`] assigns collector-local sequence/action IDs.
    pub fn dispatch(
        sequence: u64,
        name: impl Into<String>,
        action: Value,
        state: Value,
        changed: bool,
    ) -> Self {
        Self {
            sequence,
            action_id: sequence,
            parent_action_id: None,
            name: name.into(),
            action,
            state,
            changed,
            outcome: DispatchOutcome::Applied,
            serialization_errors: Vec::new(),
            restore_baseline: None,
        }
    }
}

struct History {
    records: VecDeque<DebugRecord>,
    restore_checkpoint: Option<Arc<RestoreBaseline>>,
    next_sequence: u64,
    generation: u64,
    trace: VecDeque<TraceEvent>,
    next_trace_id: u64,
}

impl History {
    fn trace_id(&mut self) -> Option<u64> {
        let id = self.next_trace_id;
        self.next_trace_id = id.checked_add(1)?;
        Some(id)
    }

    fn push_trace(&mut self, event: TraceEvent, capacity: usize) {
        if self.trace.len() == capacity {
            self.trace.pop_front();
        }
        self.trace.push_back(event);
    }
}

struct CausalSink {
    shared: Weak<Shared>,
    generation: u64,
}

impl TaskObserver for CausalSink {
    fn task_started(&self, parent_effect: u64, key: &str) -> Option<u64> {
        let shared = self.shared.upgrade()?;
        if !shared.enabled.load(Ordering::Acquire) {
            return None;
        }
        let mut history = shared.history.lock().unwrap();
        if !shared.enabled.load(Ordering::Acquire) || self.generation != history.generation {
            return None;
        }
        let Some(id) = history.trace_id() else {
            shared.enabled.store(false, Ordering::Release);
            return None;
        };
        history.push_trace(
            TraceEvent::TaskStarted {
                id,
                parent_effect,
                key: key.into(),
            },
            shared.capacity,
        );
        Some(id)
    }
}

struct Shared {
    enabled: AtomicBool,
    initial_state: Value,
    capacity: usize,
    session_id: String,
    history: Mutex<History>,
    components: Mutex<Option<Vec<ComponentSnapshot>>>,
    remote: OnceLock<Arc<crate::control::RemoteShared>>,
}

/// Shared, bounded history with no dependency on rendering.
///
/// Oldest records are evicted when capacity is reached. Capacity bounds record
/// count, not bytes: full JSON snapshots can be large. Clones share collection
/// state; each `observer()` has its own injection ancestry. Disabled or zero
/// capacity collection performs no action/state serialization.
#[derive(Clone)]
pub struct DebugCollector {
    shared: Arc<Shared>,
}

impl DebugCollector {
    /// Create a collector with an explicit initial snapshot and record capacity.
    pub fn new(initial_state: Value, capacity: usize) -> Self {
        Self {
            shared: Arc::new(Shared {
                enabled: AtomicBool::new(capacity > 0),
                initial_state,
                capacity,
                // Independently seeded hashers supply a process-independent random
                // identity without a runtime, clock, socket, or per-dispatch work.
                session_id: {
                    use std::hash::{BuildHasher, Hasher};
                    let random = || {
                        std::collections::hash_map::RandomState::new()
                            .build_hasher()
                            .finish()
                    };
                    format!("{:016x}{:016x}", random(), random())
                },
                components: Mutex::new(None),
                remote: OnceLock::new(),
                history: Mutex::new(History {
                    records: VecDeque::new(),
                    restore_checkpoint: None,
                    next_sequence: 1,
                    generation: 0,
                    trace: VecDeque::new(),
                    next_trace_id: 1,
                }),
            }),
        }
    }

    /// Initial snapshot supplied at construction (not retained again per action).
    pub fn initial_state(&self) -> &Value {
        &self.shared.initial_state
    }

    /// Create a handle to attach to one store. Handles share history and IDs.
    pub fn observer(&self) -> DebugObserver {
        DebugObserver {
            collector: self.clone(),
            ancestors: Vec::new(),
            generation: 0,
            sink: None,
            parent_task: None,
            last_action: None,
            effect_count: 0,
            effects: Vec::new(),
            pending_restore: None,
        }
    }

    /// Copy the independently bounded causal events in collection order.
    /// Capacity is the same as record capacity, measured in events rather than actions.
    /// Missing ancestors may have been evicted or collected before a disable/enable gap.
    pub fn trace(&self) -> Vec<TraceEvent> {
        self.shared
            .history
            .lock()
            .unwrap()
            .trace
            .iter()
            .cloned()
            .collect()
    }

    /// Copy the retained records in dispatch order.
    pub fn records(&self) -> Vec<DebugRecord> {
        self.shared
            .history
            .lock()
            .unwrap()
            .records
            .iter()
            .cloned()
            .collect()
    }

    /// Identity shared by every clone and socket server using this collector.
    /// A new collector starts a new session, even when its socket path is reused.
    pub fn session_id(&self) -> &str {
        &self.shared.session_id
    }

    /// Copy only records newer than the cursor, under one consistent history lock.
    /// No history is retained per consumer. A missing cursor starts at sequence zero.
    pub fn resume(
        &self,
        cursor: Option<&crate::protocol::SessionCursor>,
    ) -> Result<crate::protocol::HistoryResume, crate::protocol::ProtocolError> {
        use crate::protocol::{event_gap, validate_cursor, Checkpoint, HistoryResume};
        let history = self.shared.history.lock().unwrap();
        let latest = history.next_sequence - 1;
        let after = validate_cursor(self.session_id(), latest, cursor)?;
        let retained_from = history
            .records
            .front()
            .map(|r| r.sequence)
            .unwrap_or(history.next_sequence);
        Ok(HistoryResume {
            session_id: self.session_id().into(),
            retained_from,
            gap: event_gap(after, retained_from),
            records: history
                .records
                .iter()
                .filter(|r| r.sequence > after)
                .cloned()
                .map(Into::into)
                .collect(),
            checkpoint: Checkpoint {
                sequence: latest,
                state: match history.restore_checkpoint.as_deref() {
                    Some(restore) => restore.state().unwrap_or(&Value::Null).clone(),
                    None => history
                        .records
                        .back()
                        .map_or(&self.shared.initial_state, |record| &record.state)
                        .clone(),
                },
            },
        })
    }

    /// Replace component telemetry with the latest complete rendered frame.
    /// Call on the UI thread after rendering, using a component registry or
    /// `ComponentHost::mounted_components()`. Socket workers only copy this
    /// owned snapshot; they never access UI objects on another thread.
    /// Disabled collection retains its last published frame.
    pub fn set_components(&self, components: Vec<ComponentSnapshot>) {
        if self.is_enabled() {
            *self.shared.components.lock().unwrap() = Some(components);
        }
    }

    /// Latest component frame, or `None` if the app has never published one.
    /// An empty published frame is distinct from unavailable telemetry.
    pub fn components(&self) -> Option<Vec<ComponentSnapshot>> {
        self.shared.components.lock().unwrap().clone()
    }

    pub(crate) fn remote(&self) -> Option<&Arc<crate::control::RemoteShared>> {
        self.shared.remote.get()
    }

    pub(crate) fn remote_or_init(&self) -> Arc<crate::control::RemoteShared> {
        self.shared
            .remote
            .get_or_init(crate::control::RemoteShared::new)
            .clone()
    }

    pub(crate) fn component_area(
        &self,
        target: &crate::control::ComponentTarget,
    ) -> Option<ratatui::layout::Rect> {
        self.shared
            .components
            .lock()
            .unwrap()
            .as_ref()?
            .iter()
            .find(|component| target.matches(component))
            .and_then(|component| component.last_area)
    }

    /// Publish an already serialized boundary from a custom producer.
    ///
    /// Prefer `observer()` for stores. Disabled collection ignores the record.
    /// The supplied sequence and action ID are replaced with collector-local IDs;
    /// an optional parent ID must already refer to this collector's ID space.
    pub fn publish(&self, mut record: DebugRecord) {
        let mut history = self.shared.history.lock().unwrap();
        if !self.shared.enabled.load(Ordering::Acquire) {
            return;
        }
        let sequence = history.next_sequence;
        let Some(next) = sequence.checked_add(1) else {
            self.shared.enabled.store(false, Ordering::Release);
            return;
        };
        let Some(id) = history.trace_id() else {
            self.shared.enabled.store(false, Ordering::Release);
            return;
        };
        history.next_sequence = next;
        record.sequence = sequence;
        record.action_id = id;
        history.push_trace(
            TraceEvent::Action {
                id,
                sequence,
                name: record.name.clone(),
                parent_action: record.parent_action_id,
                parent_task: None,
            },
            self.shared.capacity,
        );
        if history.records.len() == self.shared.capacity {
            history.records.pop_front();
        }
        history.restore_checkpoint = None;
        history.records.push_back(record);
    }

    /// Enable or disable new collection, retaining existing history.
    pub fn set_enabled(&self, enabled: bool) {
        let mut history = self.shared.history.lock().unwrap();
        self.shared
            .enabled
            .store(enabled && self.shared.capacity > 0, Ordering::Release);
        history.generation = history.generation.wrapping_add(1);
    }

    /// Whether new dispatches will be collected.
    pub fn is_enabled(&self) -> bool {
        self.shared.enabled.load(Ordering::Acquire)
    }
}

/// Store observation handle produced by [`DebugCollector::observer`].
///
/// State and actions must serialize; effects need no serialization or cloning.
/// Serialization failures are recorded explicitly and never cancel reduction.
pub struct DebugObserver {
    collector: DebugCollector,
    ancestors: Vec<u64>,
    generation: u64,
    sink: Option<Arc<dyn TaskObserver>>,
    parent_task: Option<TaskTrace>,
    last_action: Option<u64>,
    effect_count: usize,
    effects: Vec<(usize, EffectTrace)>,
    pending_restore: Option<PendingRestore>,
}

// The checkpoint is shared by readers, but only this store's next dispatch
// can use the restored state as a baseline.
struct PendingRestore {
    baseline: Option<Arc<RestoreBaseline>>,
    dispatch_started: bool,
}

impl<S: Serialize, A: Action + Serialize> DispatchObserver<S, A> for DebugObserver {
    fn is_enabled(&self) -> bool {
        self.collector.is_enabled()
    }

    fn begin_dispatch(&mut self, parent: Option<TaskTrace>) {
        self.parent_task = parent;
        self.last_action = None;
        self.effects.clear();
        self.effect_count = 0;
        if let Some(restore) = &mut self.pending_restore {
            if restore.dispatch_started {
                // The previous dispatch produced no record, for example while
                // collection was disabled. Its state transition is unknown.
                restore.baseline = None;
            }
            restore.dispatch_started = true;
        }
    }

    fn observe_effects(&mut self, count: usize) {
        let start = self.effect_count;
        self.effect_count += count;
        let Some(parent_action) = self.last_action.take() else {
            return;
        };
        if count == 0 || !self.collector.is_enabled() {
            return;
        }
        let shared = &self.collector.shared;
        let mut history = shared.history.lock().unwrap();
        if !shared.enabled.load(Ordering::Acquire) || history.generation != self.generation {
            return;
        }
        let sink = self
            .sink
            .get_or_insert_with(|| {
                Arc::new(CausalSink {
                    shared: Arc::downgrade(shared),
                    generation: self.generation,
                })
            })
            .clone();
        for index in 0..count {
            let Some(id) = history.trace_id() else {
                shared.enabled.store(false, Ordering::Release);
                break;
            };
            history.push_trace(
                TraceEvent::Effect {
                    id,
                    parent_action,
                    index,
                },
                shared.capacity,
            );
            self.effects.push((
                start + index,
                EffectTrace {
                    id,
                    observer: sink.clone(),
                },
            ));
        }
    }

    fn take_effect_traces(&mut self) -> Vec<(usize, EffectTrace)> {
        std::mem::take(&mut self.effects)
    }

    fn restored(&mut self, state: &S) {
        // Restores are explicit, rare controls, independent of collection enablement.
        let baseline = Arc::new(match serde_json::to_value(state) {
            Ok(value) => RestoreBaseline::Captured(value),
            Err(_) => RestoreBaseline::Unavailable,
        });
        self.collector
            .shared
            .history
            .lock()
            .unwrap()
            .restore_checkpoint = Some(baseline.clone());
        self.pending_restore = Some(PendingRestore {
            baseline: Some(baseline),
            dispatch_started: false,
        });
        self.parent_task = None;
        self.ancestors.clear();
    }

    fn observe(&mut self, action: &A, state: &S, observation: DispatchObservation) {
        if !self.collector.is_enabled() {
            return;
        }
        // User serializers run outside the history lock. Readers only contend
        // with bounded history insertion, not full snapshot construction.
        let mut serialization_errors = Vec::new();
        let mut serialize = |value: Result<Value, serde_json::Error>, label: &str| {
            value.unwrap_or_else(|error| {
                serialization_errors.push(format!("{label}: {error}"));
                Value::Null
            })
        };
        let action_value = serialize(serde_json::to_value(action), "action");
        let state_value = serialize(serde_json::to_value(state), "state");
        let name = action.name().to_owned();
        let shared = &self.collector.shared;
        let mut history = shared.history.lock().unwrap();
        if !shared.enabled.load(Ordering::Acquire) {
            return;
        }
        if self.generation != history.generation {
            self.ancestors.clear();
            self.generation = history.generation;
            self.sink = None;
        }
        let sequence = history.next_sequence;
        let Some(next) = sequence.checked_add(1) else {
            shared.enabled.store(false, Ordering::Release);
            return;
        };
        let Some(id) = history.trace_id() else {
            shared.enabled.store(false, Ordering::Release);
            return;
        };
        history.next_sequence = next;
        self.last_action = Some(id);
        self.ancestors.truncate(observation.depth);
        let parent_action_id = observation
            .depth
            .checked_sub(1)
            .and_then(|index| self.ancestors.get(index))
            .copied();
        // Missing ancestors can occur if collection was enabled inside a chain.
        self.ancestors.resize(observation.depth, 0);
        self.ancestors.push(id);
        let parent_action_id = parent_action_id.filter(|id| *id != 0);
        let parent_task = if observation.depth == 0 {
            self.parent_task
                .as_ref()
                .filter(|parent| {
                    self.sink
                        .as_ref()
                        .is_some_and(|sink| Arc::ptr_eq(sink, &parent.observer))
                })
                .map(|parent| parent.id)
        } else {
            None
        };
        history.push_trace(
            TraceEvent::Action {
                id,
                sequence,
                name: name.clone(),
                parent_action: parent_action_id,
                parent_task,
            },
            shared.capacity,
        );
        let record = DebugRecord {
            sequence,
            action_id: id,
            parent_action_id,
            name,
            action: action_value,
            state: state_value,
            changed: observation.changed,
            outcome: observation.outcome,
            serialization_errors,
            restore_baseline: self.pending_restore.take().map(|restore| {
                // If a child is the first captured boundary, the root is missing.
                restore
                    .baseline
                    .filter(|_| observation.depth == 0)
                    .unwrap_or_else(|| Arc::new(RestoreBaseline::Unavailable))
            }),
        };
        if history.records.len() == shared.capacity {
            history.records.pop_front();
        }
        history.restore_checkpoint = None;
        history.records.push_back(record);
    }
}

/// Attach passive collection to a store before passing it to `Runtime::from_store`.
pub trait DebugStoreExt<S, A: Action>: Sized {
    /// Install an observer without changing middleware or dispatch behavior.
    fn with_observer(self, observer: impl DispatchObserver<S, A> + 'static) -> Self;
}

impl<S, A: Action, E> DebugStoreExt<S, A> for Store<S, A, E> {
    fn with_observer(mut self, observer: impl DispatchObserver<S, A> + 'static) -> Self {
        self.set_observer(observer);
        self
    }
}

impl<S, A: Action, E, M: Middleware<S, A>> DebugStoreExt<S, A> for StoreWithMiddleware<S, A, E, M> {
    fn with_observer(mut self, observer: impl DispatchObserver<S, A> + 'static) -> Self {
        self.set_observer(observer);
        self
    }
}

/// Attach passive observation to the runtime's owned store, without an overlay.
pub trait DebugRuntimeExt<S, A: Action>: Sized {
    fn with_observer(self, observer: impl DispatchObserver<S, A> + 'static) -> Self;
}

impl<S: 'static, A: Action, E, Routing> DebugRuntimeExt<S, A>
    for tui_dispatch_core::Runtime<S, A, E, Routing, Store<S, A, E>>
{
    fn with_observer(mut self, observer: impl DispatchObserver<S, A> + 'static) -> Self {
        self.store_mut().set_observer(observer);
        self
    }
}

impl<S: 'static, A: Action, E, Routing, M: Middleware<S, A>> DebugRuntimeExt<S, A>
    for tui_dispatch_core::Runtime<S, A, E, Routing, StoreWithMiddleware<S, A, E, M>>
{
    fn with_observer(mut self, observer: impl DispatchObserver<S, A> + 'static) -> Self {
        self.store_mut().set_observer(observer);
        self
    }
}
