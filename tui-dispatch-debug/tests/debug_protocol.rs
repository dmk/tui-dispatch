use serde_json::json;
use tui_dispatch_debug::{
    observe::{DebugCollector, DebugRecord},
    protocol::{negotiate_version, ProtocolError, SessionCursor, SessionHistory},
};

fn record(sequence: u64) -> DebugRecord {
    DebugRecord::dispatch(
        sequence,
        "Add",
        json!({"amount":1}),
        json!({"count":sequence}),
        true,
    )
}

#[test]
fn highest_shared_version_is_order_independent_and_empty_offers_fail() {
    assert_eq!(negotiate_version(&[2, 1, 3, 2], &[1, 2]).unwrap(), 2);
    for (client, server) in [
        (&[][..], &[1][..]),
        (&[1][..], &[][..]),
        (&[1][..], &[2][..]),
    ] {
        let error = negotiate_version(client, server).unwrap_err();
        assert_eq!(
            error,
            ProtocolError::VersionMismatch {
                client: client.into(),
                server: server.into()
            }
        );
        assert_eq!(
            serde_json::from_str::<ProtocolError>(&serde_json::to_string(&error).unwrap()).unwrap(),
            error
        );
    }
}

#[test]
fn bounded_history_resumes_at_all_eviction_boundaries() {
    let mut history = SessionHistory::with_initial_state("session-a", 2, json!({"count":0}));
    let empty = history.resume("session-a", 0).unwrap();
    assert!(empty.gap.is_none());
    assert!(empty.records.is_empty());
    assert_eq!(empty.checkpoint.sequence, 0);
    assert_eq!(empty.checkpoint.state, json!({"count":0}));
    for sequence in 1..=4 {
        history.push(record(sequence)).unwrap();
    }
    assert_eq!(history.len(), 2);
    for after in 0..=4 {
        let resumed = history.resume("session-a", after).unwrap();
        assert_eq!(resumed.retained_from, 3);
        assert_eq!(
            resumed.gap.as_ref().map(|gap| gap.missing.clone()),
            (after < 2).then_some(after + 1..=2)
        );
        assert_eq!(
            resumed
                .records
                .iter()
                .map(|r| r.sequence)
                .collect::<Vec<_>>(),
            (3..=4)
                .filter(|sequence| *sequence > after)
                .collect::<Vec<_>>()
        );
        assert_eq!(resumed.checkpoint.state, json!({"count":4}));
        assert_eq!(
            resumed.cursor(),
            SessionCursor {
                session_id: "session-a".into(),
                sequence: 4
            }
        );
    }
    assert!(matches!(
        history.resume("old-process", 4),
        Err(ProtocolError::SessionMismatch { .. })
    ));
    assert_eq!(
        history.resume("session-a", 5).unwrap_err(),
        ProtocolError::CursorAhead {
            cursor: 5,
            latest: 4
        }
    );
    for sequence in [0, 1, 4, 6] {
        assert!(matches!(
            history.push(record(sequence)),
            Err(ProtocolError::InvalidSequence { .. })
        ));
    }
    assert_eq!(
        history.resume("session-a", 0).unwrap().checkpoint.sequence,
        4
    );
    history.push(record(5)).unwrap();
}

#[test]
fn zero_capacity_custom_history_keeps_checkpoint_and_reports_all_loss() {
    let mut history = SessionHistory::new("empty", 0);
    for sequence in 1..=4 {
        history.push(record(sequence)).unwrap();
    }
    assert!(history.is_empty());
    let resumed = history.resume("empty", 1).unwrap();
    assert_eq!(resumed.gap.unwrap().missing, 2..=4);
    assert!(resumed.records.is_empty());
    assert_eq!(resumed.checkpoint.state, json!({"count":4}));
}

#[test]
fn collector_cursors_share_identity_and_resume_only_collected_boundaries() {
    let collector = DebugCollector::new(json!(0), 2);
    assert_eq!(collector.clone().session_id(), collector.session_id());
    assert_ne!(
        DebugCollector::new(json!(0), 2).session_id(),
        collector.session_id()
    );
    for sequence in 1..=4 {
        collector.publish(record(sequence));
    }
    let before = collector.resume(None).unwrap();
    assert_eq!(before.gap.as_ref().unwrap().missing, 1..=2);
    collector.set_enabled(false);
    collector.publish(record(5));
    assert_eq!(collector.resume(None).unwrap(), before);
    let cursor = before.cursor();
    assert!(collector.resume(Some(&cursor)).unwrap().records.is_empty());
    collector.set_enabled(true);
    collector.publish(record(500)); // Custom IDs are reassigned by the collector.
    let resumed = collector.resume(Some(&cursor)).unwrap();
    assert!(resumed.gap.is_none());
    assert_eq!(resumed.records[0].sequence, 5);
    assert_eq!(resumed.checkpoint.state, json!({"count":500}));
}

#[cfg(unix)]
mod socket {
    use super::*;
    use std::{
        io,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
    };
    use tui_dispatch_debug::transport::{DebugClient, DebugServer};

    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = PathBuf::from(format!(
                "/tmp/td-proto-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn socket(&self) -> PathBuf {
            self.0.join("app.sock")
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn bounded(work: impl std::future::Future<Output = ()>) {
        tokio::time::timeout(Duration::from_secs(10), work)
            .await
            .expect("protocol must not hang");
    }
    fn typed(error: &io::Error) -> &ProtocolError {
        error.get_ref().unwrap().downcast_ref().unwrap()
    }

    #[tokio::test]
    async fn reconnect_resumes_after_cursor_and_reports_exact_gap_and_checkpoint() {
        bounded(async {
            let directory = Directory::new();
            let collector = DebugCollector::new(json!({"count":0}), 2);
            let server = DebugServer::bind(directory.socket(), collector.clone())
                .await
                .unwrap();
            collector.publish(record(1));
            let mut client = DebugClient::connect(directory.socket()).await.unwrap();
            let first = client.updates(None).await.unwrap();
            assert_eq!(client.version(), Some(1));
            assert_eq!(client.session_id(), Some(collector.session_id()));
            assert_eq!(first.history.records[0].sequence, 1);
            let cursor = first.history.cursor();
            assert!(client
                .updates(Some(&cursor))
                .await
                .unwrap()
                .history
                .records
                .is_empty());
            drop(client);
            for sequence in 2..=4 {
                collector.publish(record(sequence));
            }
            let mut client = DebugClient::connect(directory.socket()).await.unwrap();
            let resumed = client.updates(Some(&cursor)).await.unwrap();
            assert_eq!(resumed.history.gap.unwrap().missing, 2..=2);
            assert_eq!(
                resumed
                    .history
                    .records
                    .iter()
                    .map(|r| r.sequence)
                    .collect::<Vec<_>>(),
                [3, 4]
            );
            assert_eq!(resumed.history.checkpoint.sequence, 4);
            assert_eq!(resumed.history.checkpoint.state, json!({"count":4}));
            let future = SessionCursor {
                sequence: 5,
                ..cursor
            };
            assert!(matches!(
                typed(&client.updates(Some(&future)).await.unwrap_err()),
                ProtocolError::CursorAhead {
                    cursor: 5,
                    latest: 4
                }
            ));
            assert_eq!(client.snapshot().await.unwrap().history.len(), 2);
            server.shutdown().await.unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn server_restart_preserves_session_but_a_new_collector_rejects_old_cursors() {
        bounded(async {
            let directory = Directory::new();
            let collector = DebugCollector::new(json!(0), 2);
            collector.publish(record(1));
            let server = DebugServer::bind(directory.socket(), collector.clone())
                .await
                .unwrap();
            let cursor = DebugClient::connect(directory.socket())
                .await
                .unwrap()
                .updates(None)
                .await
                .unwrap()
                .history
                .cursor();
            server.shutdown().await.unwrap();
            let server = DebugServer::bind(directory.socket(), collector)
                .await
                .unwrap();
            let mut client = DebugClient::connect(directory.socket()).await.unwrap();
            assert!(client
                .updates(Some(&cursor))
                .await
                .unwrap()
                .history
                .records
                .is_empty());
            server.shutdown().await.unwrap();
            let replacement = DebugCollector::new(json!(42), 2);
            let server = DebugServer::bind(directory.socket(), replacement.clone())
                .await
                .unwrap();
            let mut client = DebugClient::connect(directory.socket()).await.unwrap();
            assert_eq!(
                typed(&client.updates(Some(&cursor)).await.unwrap_err()),
                &ProtocolError::SessionMismatch {
                    expected: cursor.session_id,
                    actual: replacement.session_id().into(),
                }
            );
            let fresh = client.updates(None).await.unwrap();
            assert_eq!(fresh.history.checkpoint.sequence, 0);
            assert_eq!(fresh.history.checkpoint.state, json!(42));
            server.shutdown().await.unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn version_mismatch_is_typed_and_poisons_only_the_incompatible_connection() {
        bounded(async {
            let directory = Directory::new();
            let collector = DebugCollector::new(json!(0), 2);
            let server = DebugServer::bind(directory.socket(), collector)
                .await
                .unwrap();
            let mut incompatible = DebugClient::connect_with_versions(directory.socket(), &[])
                .await
                .unwrap();
            let error = incompatible.snapshot().await.unwrap_err();
            assert!(matches!(
                typed(&error),
                ProtocolError::VersionMismatch { .. }
            ));
            assert_eq!(
                incompatible.snapshot().await.unwrap_err().kind(),
                io::ErrorKind::BrokenPipe
            );
            assert!(DebugClient::connect(directory.socket())
                .await
                .unwrap()
                .updates(None)
                .await
                .is_ok());
            server.shutdown().await.unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn rejects_legacy_requests_oversized_hello_and_oversized_cursor() {
        bounded(async {
            let directory = Directory::new();
            let collector = DebugCollector::new(json!(0), 2);
            let server = DebugServer::bind(directory.socket(), collector)
                .await
                .unwrap();
            for legacy in [true, false] {
                let mut peer = UnixStream::connect(directory.socket()).await.unwrap();
                peer.write_u8(if legacy { 1 } else { 0 }).await.unwrap();
                if !legacy {
                    peer.write_u32(4097).await.unwrap();
                }
                assert!(peer.read_u8().await.is_err());
            }
            // Complete a valid hello, then send a cursor length without a body.
            let mut peer = UnixStream::connect(directory.socket()).await.unwrap();
            peer.write_all(&[0, 0, 0, 0, 16]).await.unwrap();
            peer.write_all(br#"{"versions":[1]}"#).await.unwrap();
            let len = peer.read_u32().await.unwrap();
            let mut bytes = vec![0; len as usize];
            peer.read_exact(&mut bytes).await.unwrap();
            peer.write_u8(3).await.unwrap();
            peer.write_u32(4097).await.unwrap();
            assert!(peer.read_u8().await.is_err());
            server.shutdown().await.unwrap();
        })
        .await;
    }
    async fn reply_json(stream: &mut UnixStream, value: &serde_json::Value) {
        let bytes = serde_json::to_vec(value).unwrap();
        stream.write_u32(bytes.len() as u32).await.unwrap();
        stream.write_all(&bytes).await.unwrap();
    }
    async fn read_request(stream: &mut UnixStream, kind: u8) {
        assert_eq!(stream.read_u8().await.unwrap(), kind);
        let len = stream.read_u32().await.unwrap() as usize;
        let mut bytes = vec![0; len];
        stream.read_exact(&mut bytes).await.unwrap();
    }
    async fn mock_hello(stream: &mut UnixStream) {
        read_request(stream, 0).await;
        reply_json(stream, &json!({"Ok":{"version":1,"session_id":"mock"}})).await;
    }

    #[tokio::test]
    async fn interrupted_hello_or_partial_update_poison_the_connection() {
        bounded(async {
            for interrupt_hello in [true, false] {
                let directory = Directory::new();
                let listener = tokio::net::UnixListener::bind(directory.socket()).unwrap();
                let mut client = DebugClient::connect(directory.socket()).await.unwrap();
                let (mut peer, _) = listener.accept().await.unwrap();
                {
                    let request = client.updates(None);
                    tokio::pin!(request);
                    tokio::select! {
                        result = &mut request => panic!("request must await a complete reply: {result:?}"),
                        _ = async {
                            if interrupt_hello { read_request(&mut peer, 0).await; }
                            else {
                                mock_hello(&mut peer).await;
                                read_request(&mut peer, 3).await;
                                peer.write_u32(100).await.unwrap();
                                peer.write_all(b"{").await.unwrap();
                            }
                        } => {}
                    }
                }
                assert_eq!(client.updates(None).await.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
                assert_eq!(client.snapshot().await.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
            }
        }).await;
    }

    #[tokio::test]
    async fn invalid_welcome_or_inconsistent_history_cannot_advance_the_cursor() {
        bounded(async {
            for case in 0..5 {
                let directory = Directory::new();
                let listener = tokio::net::UnixListener::bind(directory.socket()).unwrap();
                let peer = tokio::spawn(async move {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    if case == 0 {
                        read_request(&mut stream, 0).await;
                        reply_json(&mut stream, &json!({"Ok":{"version":2,"session_id":"mock"}})).await;
                    } else {
                        mock_hello(&mut stream).await;
                        read_request(&mut stream, 3).await;
                        if case == 1 {
                            stream.write_u32(tui_dispatch_debug::transport::MAX_SNAPSHOT_BYTES as u32 + 1).await.unwrap();
                        } else {
                            let collector = DebugCollector::new(json!(0), 2);
                            collector.publish(record(1));
                            let mut history = collector.resume(None).unwrap();
                            history.session_id = "mock".into();
                            match case {
                                2 => history.retained_from = 0,
                                3 => history.records[0].sequence = 2,
                                4 => history.session_id = "other".into(),
                                _ => unreachable!(),
                            }
                            reply_json(&mut stream, &json!({"Ok": {"history":history,"components":null,"control":null}})).await;
                        }
                    }
                });
                let mut client = DebugClient::connect(directory.socket()).await.unwrap();
                assert_eq!(client.updates(None).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
                assert_eq!(client.updates(None).await.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
                peer.await.unwrap();
            }
        }).await;
    }

    #[tokio::test]
    async fn silent_peer_hits_handshake_deadline_and_requires_reconnect() {
        bounded(async {
            let directory = Directory::new();
            let listener = tokio::net::UnixListener::bind(directory.socket()).unwrap();
            let mut client = DebugClient::connect(directory.socket()).await.unwrap();
            let (_peer, _) = listener.accept().await.unwrap();
            assert_eq!(
                client.updates(None).await.unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
            assert_eq!(
                client.snapshot().await.unwrap_err().kind(),
                io::ErrorKind::BrokenPipe
            );
        })
        .await;
    }
}
