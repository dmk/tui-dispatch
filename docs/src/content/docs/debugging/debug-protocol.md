---
title: Debug protocol
description: Version negotiation, reconnect cursors, checkpoints, and event gaps
---

The Unix debugger transport negotiates the highest common version before any
snapshot, history, or control request. This release supports version **1**.
An incompatible offer returns `ProtocolError::VersionMismatch`; unversioned socket
peers must be upgraded together. Recording files use their own format version.

## Incremental clients

```rust
use tui_dispatch_debug::transport::DebugClient;

let mut client = DebugClient::connect(socket_path).await?;
let initial = client.updates(None).await?;
let cursor = initial.history.cursor();

// Save the cursor together with the records already received.
let mut client = DebugClient::connect(socket_path).await?;
let next = client.updates(Some(&cursor)).await?;
if let Some(gap) = &next.history.gap {
    eprintln!("Missing events: {:?}", gap.missing);
}
```

A cursor contains the collector's session ID and last received sequence. Sequence
zero identifies its initial state. Cloned collectors and rebound servers share a
session; a new collector gets a new random identity, even at the same socket path.
A cursor from another session returns `SessionMismatch`. A cursor beyond the latest
sequence returns `CursorAhead`. These errors are carried by `io::Error` and can be
inspected with `error.get_ref().and_then(|e| e.downcast_ref::<ProtocolError>())`.
They leave the connection usable, including for an explicit `updates(None)` reset.

Each successful update contains:

- `records`: retained records strictly after the cursor, in sequence order.
- `gap`: the inclusive missing range between the cursor and retained records.
- `checkpoint`: latest collected sequence and its state, even if no new records exist.
- `retained_from`: the oldest server-retained sequence, or latest + 1 for empty history.
- `session_id`, plus current component telemetry and optional live control status.

Discard cached records before `retained_from`, append the new records, then save the
returned cursor. The resulting cache stays within the server's history capacity.
`None` starts at sequence zero and reports an evicted prefix if one exists. A
checkpoint restores the current view. A restore updates checkpoint state at the
existing sequence, even when no new records arrive. The next captured dispatch
carries the latest restore baseline. A checkpoint alone cannot reconstruct
evicted records. Collection disabled or configured with zero capacity captures
no new dispatch boundaries.

The standalone debugger follows these rules, retains its last snapshot during
connection loss, and keeps the last gap visible across subsequent polls. A session
change clears its history and pinned details. `snapshot()` remains a full-history
request for one-off consumers.

## Wire contract: version 1

Integers are unsigned and big-endian. JSON uses Serde's externally tagged enum
representation. Each frame is a `u32` byte length followed by that many UTF-8 JSON
bytes. A connection starts with request byte `0`, then a framed
`{"versions":[1]}`. The reply is a framed `Result<Welcome, ProtocolError>`, where
`Welcome` is `{"version":1,"session_id":"..."}`. A mismatch closes that connection.

After negotiation the sequential request types are:

| Byte | Request body | Reply body |
| --- | --- | --- |
| 1 | None | `DebugSnapshot` |
| 2 | Framed `DebugCommand` | `ControlReply` (`Accepted` or `Rejected`) |
| 3 | Framed `Option<SessionCursor>` | `Result<DebugUpdate, ProtocolError>` |

Hello, cursor, and command bodies are bounded to 4096 bytes. Snapshot/history
replies are bounded to 16 MiB and control replies to 8192 bytes. The server accepts
at most eight clients. Negotiation, request bodies, and writes have five-second
deadlines; clients apply a five-second deadline to the entire request. Malformed,
oversized, inconsistent, interrupted, or timed-out replies invalidate the client;
reconnect before another request. There is no fallback to unversioned peers.

Protocol version 1 records can carry an optional `restore_baseline` field.
It contains `{"captured": <state>}` (including JSON null) or `"unavailable"`
when capture failed or the first dispatch was missed. Clients that support the
field can use it after a reconnect without having observed the restore checkpoint.
Earlier tui-dispatch clients ignore the field. Records from earlier servers lack
restore metadata and continue to use predecessor-based diffs. The reply limit
covers the record and its baseline together.

Collection keeps one bounded history, independent of clients. A poll copies only
its requested suffix and current checkpoint under the history lock. Serialization
and network writes happen after releasing it. A slow reader holds one bounded
reply, with no queued dispatches or second history inside the server.

## Custom histories

`protocol::SessionHistory` provides the same cursor/gap semantics for custom
producers. Supply an identity and capacity, then push contiguous sequences starting
at one. Duplicate, reordered, or skipped sequences return `InvalidSequence` without
modifying history. `with_initial_state` supplies the sequence-zero checkpoint;
capacity zero retains only the latest checkpoint and reports all unseen records
as missing. Record capacities bound count, not JSON bytes.
