//! Optional dispatch observation, independent of rendering and serialization.

use crate::{Action, DispatchError};
use std::sync::Arc;

/// Result at an individual action's dispatch boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DispatchOutcome {
    /// The reducer ran (including reducers reporting no state change).
    Applied,
    /// Middleware cancelled the action before reduction.
    Cancelled,
    /// Dispatch limits rejected the action before middleware or reduction.
    Rejected(DispatchError),
}

/// Metadata for one action, before synchronous middleware injections run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchObservation {
    /// Zero for a root action; increases for each level of middleware injection.
    pub depth: usize,
    /// Whether this action's reducer reported a change, excluding child actions.
    pub changed: bool,
    /// How this action was processed.
    pub outcome: DispatchOutcome,
}

/// A passive observer of dispatches on a store.
///
/// The callback receives state immediately after reduction (or unchanged state
/// for cancellation/rejection), before `Middleware::after` and child dispatches.
/// Panics propagate; observers must not panic. Reducer panics are not observed.
/// No callbacks are made for direct `state_mut` edits.
pub trait DispatchObserver<S, A: Action>: Send + Sync {
    /// Whether observation is active. Disabled observers need not clone actions.
    fn is_enabled(&self) -> bool {
        true
    }

    /// Begin a root dispatch, optionally carrying managed task ancestry.
    fn begin_dispatch(&mut self, _parent: Option<TaskTrace>) {}

    /// Observe the effects emitted by the most recently observed action.
    /// Called even when disabled in middleware chains to preserve effect positions.
    fn observe_effects(&mut self, _count: usize) {}

    /// Drain effect contexts in flattened reducer-result order.
    fn take_effect_traces(&mut self) -> Vec<(usize, EffectTrace)> {
        Vec::new()
    }

    /// State was replaced by a debugger restore, without an action dispatch.
    fn restored(&mut self, _state: &S) {}

    /// Inspect one dispatch boundary. State and action are borrowed, not cloned.
    fn observe(&mut self, action: &A, state: &S, observation: DispatchObservation);
}

/// Passive, serialization-free task tracing supplied by an observer.
pub trait TaskObserver: Send + Sync {
    /// Allocate an identity for a task actually spawned by an effect handler.
    /// Returning `None` disables tracing for this task.
    fn task_started(&self, parent_effect: u64, key: &str) -> Option<u64>;
}

/// Effect ancestry captured at its reducer boundary, before middleware children.
#[derive(Clone)]
pub struct EffectTrace {
    /// Observer-local effect identity.
    pub id: u64,
    /// Observer responsible for tasks spawned by this effect.
    pub observer: Arc<dyn TaskObserver>,
}

/// Task ancestry carried alongside its completion action, never inferred from payloads.
#[derive(Clone)]
pub struct TaskTrace {
    /// Observer-local task identity.
    pub id: u64,
    /// Identity of the tracing observer (also scopes IDs to one collection generation).
    pub observer: Arc<dyn TaskObserver>,
}
