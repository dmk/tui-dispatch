use std::{future, time::Duration};

use ratatui::{backend::TestBackend, Terminal};
use serde_json::json;
use tokio::{sync::Notify, time::timeout};
use tui_dispatch::{control::DebugCommand, transport::DebugClient};

use crate::{map_event, serve, support::TempDir, Action};

#[tokio::test]
async fn socket_observes_local_and_opt_in_remote_actions() {
    let directory = TempDir::new();
    for controls in [false, true] {
        let path = directory.path().join("counter.sock");
        let (runtime, server) = serve(&path, controls).await.unwrap();
        let mut runtime =
            runtime.with_event_source(|_events, _cancel| tokio::spawn(future::pending()));
        runtime.store_mut().dispatch(Action::Add(1));
        let mut client = DebugClient::connect(&path).await.unwrap();
        let snapshot = client.snapshot().await.unwrap();
        assert_eq!(snapshot.state, json!({"count": 1}));
        assert_eq!(snapshot.history.len(), 1);
        assert_eq!(snapshot.control.is_some(), controls);

        let inject = DebugCommand::Inject(serde_json::to_value(Action::Add(3)).unwrap());
        if controls {
            let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
            let rendered = Notify::new();
            let action_tx = runtime.action_tx();
            let run = runtime.run(
                &mut terminal,
                |_, _, state, _| {
                    if state.count == 4 {
                        rendered.notify_one();
                    }
                },
                map_event,
                |action| matches!(action, Action::Quit),
            );
            let inspect = async {
                client.command(inject).await.unwrap();
                rendered.notified().await;
                let snapshot = client.snapshot().await.unwrap();
                assert_eq!(snapshot.state, json!({"count": 4}));
                assert_eq!(snapshot.history.len(), 2);
                assert_eq!(snapshot.history[1].state, snapshot.state);
                action_tx.try_send(Action::Quit).unwrap();
            };
            let (result, ()) =
                timeout(Duration::from_secs(5), async { tokio::join!(run, inspect) })
                    .await
                    .unwrap();
            result.unwrap();
            assert_eq!(runtime.state().count, 4);
        } else {
            let error = client.command(inject).await.unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
            assert_eq!(client.snapshot().await.unwrap().state, json!({"count": 1}));
        }

        drop(client);
        server.shutdown().await.unwrap();
    }
}
