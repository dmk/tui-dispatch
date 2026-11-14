//! Versioned debugger history and session-scoped reconnect cursors.
//!
//! Sequence zero denotes the initial state. A cursor means “already received
//! through this sequence”; missing inclusive ranges are never silently skipped.

use std::{collections::VecDeque, fmt, ops::RangeInclusive};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::records::SnapshotRecord;

/// Versions implemented by this crate, in no required order.
pub const SUPPORTED_VERSIONS: &[u32] = &[1];

/// Choose the highest common version. Empty offers are mismatches too.
pub fn negotiate_version(client: &[u32], server: &[u32]) -> Result<u32, ProtocolError> {
    client
        .iter()
        .copied()
        .filter(|version| server.contains(version))
        .max()
        .ok_or_else(|| ProtocolError::VersionMismatch {
            client: client.to_vec(),
            server: server.to_vec(),
        })
}

/// Recoverable protocol rejections; I/O/framing failures remain I/O errors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProtocolError {
    VersionMismatch { client: Vec<u32>, server: Vec<u32> },
    SessionMismatch { expected: String, actual: String },
    CursorAhead { cursor: u64, latest: u64 },
    InvalidSequence { previous: u64, received: u64 },
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VersionMismatch { client, server } => {
                write!(
                    f,
                    "debug protocol version mismatch: client {client:?}, server {server:?}"
                )
            }
            Self::SessionMismatch { expected, actual } => {
                write!(
                    f,
                    "debug session changed: expected {expected}, received {actual}"
                )
            }
            Self::CursorAhead { cursor, latest } => {
                write!(
                    f,
                    "debug cursor {cursor} is ahead of latest sequence {latest}"
                )
            }
            Self::InvalidSequence { previous, received } => {
                write!(f, "debug sequence {received} does not follow {previous}")
            }
        }
    }
}

impl std::error::Error for ProtocolError {}

/// Save this together with the history already received, across connections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCursor {
    pub session_id: String,
    pub sequence: u64,
}

/// Records evicted before a consumer could receive them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventGap {
    pub missing: RangeInclusive<u64>,
}

/// Latest collected state, including sequence zero before any records exist.
/// This may lag application state while collection is disabled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub sequence: u64,
    pub state: Value,
}

/// Incremental history after a cursor, plus a current state checkpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryResume {
    pub session_id: String,
    /// Oldest retained sequence, or latest + 1 when no records are retained.
    pub retained_from: u64,
    pub gap: Option<EventGap>,
    pub records: Vec<SnapshotRecord>,
    pub checkpoint: Checkpoint,
}

impl HistoryResume {
    pub fn cursor(&self) -> SessionCursor {
        SessionCursor {
            session_id: self.session_id.clone(),
            sequence: self.checkpoint.sequence,
        }
    }
}

pub(crate) fn validate_cursor(
    session_id: &str,
    latest: u64,
    cursor: Option<&SessionCursor>,
) -> Result<u64, ProtocolError> {
    let Some(cursor) = cursor else { return Ok(0) };
    if cursor.session_id != session_id {
        return Err(ProtocolError::SessionMismatch {
            expected: cursor.session_id.clone(),
            actual: session_id.into(),
        });
    }
    if cursor.sequence > latest {
        return Err(ProtocolError::CursorAhead {
            cursor: cursor.sequence,
            latest,
        });
    }
    Ok(cursor.sequence)
}

pub(crate) fn event_gap(after: u64, retained_from: u64) -> Option<EventGap> {
    let first_missing = after.checked_add(1)?;
    (first_missing < retained_from).then(|| EventGap {
        missing: first_missing..=retained_from - 1,
    })
}

/// Bounded history for custom producers. A collector already owns its history;
/// socket servers query it directly rather than retaining a second copy here.
/// Capacity counts records, not JSON bytes. Capacity zero keeps only a checkpoint.
pub struct SessionHistory {
    session_id: String,
    capacity: usize,
    records: VecDeque<SnapshotRecord>,
    // Used before the first record and for zero-capacity histories.
    checkpoint: Checkpoint,
}

impl SessionHistory {
    /// Start with a null initial state. Use `with_initial_state` if it is known.
    pub fn new(session_id: impl Into<String>, capacity: usize) -> Self {
        Self::with_initial_state(session_id, capacity, Value::Null)
    }

    pub fn with_initial_state(
        session_id: impl Into<String>,
        capacity: usize,
        state: Value,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            capacity,
            records: VecDeque::new(),
            checkpoint: Checkpoint { sequence: 0, state },
        }
    }

    /// Append the next sequence. Reject duplicates, reordering, and holes without
    /// modifying history. Producers assign contiguous sequences starting at one;
    /// `u64::MAX` is reserved for the empty retention boundary at exhaustion.
    pub fn push(&mut self, record: impl Into<SnapshotRecord>) -> Result<(), ProtocolError> {
        let record = record.into();
        let previous = self
            .records
            .back()
            .map(|r| r.sequence)
            .unwrap_or(self.checkpoint.sequence);
        if record.sequence == u64::MAX || previous.checked_add(1) != Some(record.sequence) {
            return Err(ProtocolError::InvalidSequence {
                previous,
                received: record.sequence,
            });
        }
        if self.capacity == 0 {
            self.checkpoint = Checkpoint {
                sequence: record.sequence,
                state: record.state,
            };
        } else {
            if self.records.len() == self.capacity {
                self.records.pop_front();
            }
            self.records.push_back(record);
        }
        Ok(())
    }

    fn latest(&self) -> Checkpoint {
        match self.records.back() {
            Some(record) => Checkpoint {
                sequence: record.sequence,
                state: record.state.clone(),
            },
            None => self.checkpoint.clone(),
        }
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn resume(&self, session_id: &str, after: u64) -> Result<HistoryResume, ProtocolError> {
        let checkpoint = self.latest();
        let cursor = SessionCursor {
            session_id: session_id.into(),
            sequence: after,
        };
        validate_cursor(&self.session_id, checkpoint.sequence, Some(&cursor))?;
        let retained_from = self
            .records
            .front()
            .map(|r| r.sequence)
            .unwrap_or_else(|| checkpoint.sequence.saturating_add(1));
        Ok(HistoryResume {
            session_id: self.session_id.clone(),
            retained_from,
            gap: event_gap(after, retained_from),
            records: self
                .records
                .iter()
                .filter(|r| r.sequence > after)
                .cloned()
                .collect(),
            checkpoint,
        })
    }
}
