//! Owned debug records shared by socket snapshots and recording files.

use crate::observe::{DebugRecord, DispatchOutcome};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tui_dispatch_core::DispatchError;

/// Consistent dispatch state/history plus the latest published component frame.
///
/// State is the latest collected boundary or restore checkpoint, falling back
/// to the supplied initial state. It may lag the app when collection is disabled. History count
/// is bounded by the collector; snapshots are limited to `transport::MAX_SNAPSHOT_BYTES`
/// on the wire. `DebugClient::snapshot` returns the full retained history;
/// incremental `updates` use the same owned record representation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebugSnapshot {
    pub state: Value,
    pub history: Vec<SnapshotRecord>,
    /// Latest app-published component frame, independent of dispatch history.
    /// `None` means unavailable (including older servers and action recordings).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<Vec<crate::debug::ComponentSnapshot>>,
    /// Live controls are unavailable in recordings and older/read-only servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<crate::control::ControlStatus>,
}

/// State restored immediately before a dispatch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreBaseline {
    /// A captured state. JSON null is a valid state.
    Captured(Value),
    /// Capture failed or an intervening dispatch was missed.
    Unavailable,
}

impl RestoreBaseline {
    pub(crate) fn state(&self) -> Option<&Value> {
        match self {
            Self::Captured(state) => Some(state),
            Self::Unavailable => None,
        }
    }
}

/// Owned wire representation of a dispatch record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotRecord {
    pub sequence: u64,
    pub action_id: u64,
    pub parent_action_id: Option<u64>,
    pub name: String,
    pub action: Value,
    pub state: Value,
    pub changed: bool,
    pub outcome: SnapshotOutcome,
    pub serialization_errors: Vec<String>,
    /// The last restore before this dispatch, when one was observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_baseline: Option<Arc<RestoreBaseline>>,
}

/// Dispatch outcomes with owned rejection details for use across processes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotOutcome {
    Applied,
    Cancelled,
    DepthExceeded {
        max_depth: usize,
        action: String,
    },
    ActionBudgetExceeded {
        max_actions: usize,
        processed: usize,
        action: String,
    },
    /// Preserves diagnostic text if core adds another outcome.
    Other(String),
}

impl From<DispatchOutcome> for SnapshotOutcome {
    fn from(outcome: DispatchOutcome) -> Self {
        match outcome {
            DispatchOutcome::Applied => SnapshotOutcome::Applied,
            DispatchOutcome::Cancelled => SnapshotOutcome::Cancelled,
            DispatchOutcome::Rejected(DispatchError::DepthExceeded { max_depth, action }) => {
                SnapshotOutcome::DepthExceeded {
                    max_depth,
                    action: action.into(),
                }
            }
            DispatchOutcome::Rejected(DispatchError::ActionBudgetExceeded {
                max_actions,
                processed,
                action,
            }) => SnapshotOutcome::ActionBudgetExceeded {
                max_actions,
                processed,
                action: action.into(),
            },
            other => SnapshotOutcome::Other(format!("{other:?}")),
        }
    }
}

impl From<DebugRecord> for SnapshotRecord {
    fn from(record: DebugRecord) -> Self {
        Self {
            sequence: record.sequence,
            action_id: record.action_id,
            parent_action_id: record.parent_action_id,
            name: record.name,
            action: record.action,
            state: record.state,
            changed: record.changed,
            outcome: record.outcome.into(),
            serialization_errors: record.serialization_errors,
            restore_baseline: record.restore_baseline,
        }
    }
}

// Borrow JSON payloads when writing a collected record; do not clone snapshots.
#[derive(Serialize)]
pub(crate) struct RecordRef<'a> {
    sequence: u64,
    action_id: u64,
    parent_action_id: Option<u64>,
    name: &'a str,
    action: &'a Value,
    state: &'a Value,
    changed: bool,
    outcome: SnapshotOutcome,
    serialization_errors: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    restore_baseline: Option<&'a RestoreBaseline>,
}

impl<'a> From<&'a DebugRecord> for RecordRef<'a> {
    fn from(record: &'a DebugRecord) -> Self {
        Self {
            sequence: record.sequence,
            action_id: record.action_id,
            parent_action_id: record.parent_action_id,
            name: &record.name,
            action: &record.action,
            state: &record.state,
            changed: record.changed,
            outcome: record.outcome.clone().into(),
            serialization_errors: &record.serialization_errors,
            restore_baseline: record.restore_baseline.as_deref(),
        }
    }
}
