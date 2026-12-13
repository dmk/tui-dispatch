//! Standalone debugger; the app keeps ownership of its terminal and execution.

mod client {
    use std::{
        collections::VecDeque,
        io,
        path::PathBuf,
        sync::Arc,
        time::{Duration, Instant},
    };

    use clap::Parser;
    use crossterm::{
        event::{self, Event},
        execute,
        terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
    };
    use ratatui::{backend::CrosstermBackend, Terminal};
    use tokio::sync::watch;
    use tui_dispatch_core::{process_raw_event, RawEvent};
    use tui_dispatch_debug::{
        control::{ComponentTarget, DebugCommand},
        debug::DebugInspector,
        recording::RecordingReader,
        records::{DebugSnapshot, SnapshotRecord},
    };

    #[cfg(unix)]
    use tui_dispatch_debug::transport::DebugClient;

    #[derive(Parser)]
    #[command(about = "Inspect a running tui-dispatch app or a recording")]
    struct Args {
        /// Unix socket path exposed by the app
        #[arg(required_unless_present = "recording", conflicts_with = "recording")]
        socket: Option<PathBuf>,
        /// Open a .tuidbg recording instead of a socket
        #[arg(long)]
        recording: Option<PathBuf>,
        /// Follow the recording until its writer finishes (or quit with q)
        #[arg(long, requires = "recording", conflicts_with = "once")]
        follow: bool,
        /// Maximum recording records retained by the inspector
        #[arg(long, default_value_t = 1024, value_parser = clap::value_parser!(u32).range(1..), requires = "recording")]
        history_limit: u32,
        /// Print one JSON snapshot and exit without opening a terminal UI
        #[arg(long)]
        once: bool,
    }

    struct TerminalGuard;
    impl Drop for TerminalGuard {
        fn drop(&mut self) {
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
        }
    }

    struct SourceUpdate {
        snapshot: Arc<DebugSnapshot>,
        status: String,
        session_id: Option<String>,
    }
    type Update = Option<Result<SourceUpdate, String>>;

    #[cfg(unix)]
    #[derive(Default)]
    struct LiveHistory {
        records: VecDeque<SnapshotRecord>,
        cursor: Option<tui_dispatch_debug::protocol::SessionCursor>,
        last_gap: Option<tui_dispatch_debug::protocol::EventGap>,
    }

    #[cfg(unix)]
    impl LiveHistory {
        fn apply(&mut self, update: tui_dispatch_debug::transport::DebugUpdate) -> SourceUpdate {
            let history = update.history;
            if self
                .cursor
                .as_ref()
                .is_some_and(|cursor| cursor.session_id != history.session_id)
            {
                self.records.clear();
                self.last_gap = None;
            }
            self.cursor = Some(history.cursor());
            while self
                .records
                .front()
                .is_some_and(|record| record.sequence < history.retained_from)
            {
                self.records.pop_front();
            }
            self.records.extend(history.records);
            if history.gap.is_some() {
                self.last_gap = history.gap;
            }
            let status = self
                .last_gap
                .as_ref()
                .map(|gap| {
                    format!(
                        "Connected · missing events {}–{}",
                        gap.missing.start(),
                        gap.missing.end()
                    )
                })
                .unwrap_or_else(|| "Connected".into());
            SourceUpdate {
                snapshot: Arc::new(DebugSnapshot {
                    state: history.checkpoint.state,
                    history: self.records.iter().cloned().collect(),
                    components: update.components,
                    control: update.control,
                }),
                status,
                session_id: Some(history.session_id),
            }
        }
    }

    fn apply_source(
        inspector: &mut DebugInspector,
        current_session: &mut Option<String>,
        source: &SourceUpdate,
    ) {
        if &source.session_id != current_session {
            *inspector = DebugInspector::new().fullscreen();
            *current_session = source.session_id.clone();
        }
        inspector.update_snapshot(Arc::clone(&source.snapshot));
    }

    #[derive(Clone, Default)]
    struct ControlIntent {
        pause_parity: bool,
        steps: u64,
        highlight: Option<ComponentTarget>,
    }

    #[cfg(unix)]
    async fn live_connection(
        client: &mut DebugClient,
        sender: &watch::Sender<Update>,
        controls: &mut watch::Receiver<ControlIntent>,
        history: &mut LiveHistory,
    ) -> io::Result<()> {
        let mut previous = controls.borrow_and_update().clone();
        let mut available = false;
        let mut poll = tokio::time::interval(Duration::from_millis(250));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let mut command_error = None;
            tokio::select! {
                _ = poll.tick() => {},
                changed = controls.changed() => {
                    if changed.is_err() { return Ok(()); }
                    let current = controls.borrow_and_update().clone();
                    if available {
                        let mut requests = Vec::new();
                        if current.pause_parity != previous.pause_parity { requests.push(DebugCommand::TogglePause); }
                        for _ in 0..current.steps.saturating_sub(previous.steps) { requests.push(DebugCommand::Step); }
                        if current.highlight != previous.highlight { requests.push(DebugCommand::Highlight(current.highlight.clone())); }
                        for request in requests {
                            if let Err(error) = client.command(request).await {
                                if error.kind() == io::ErrorKind::Unsupported { command_error = Some(error.to_string()); }
                                else { return Err(error); }
                            }
                        }
                    }
                    previous = current;
                }
            }
            // Never cancel an in-flight socket request to process UI input: the
            // watch slot coalesces new selection/toggle intentions until it ends.
            let update = match client.updates(history.cursor.as_ref()).await {
                Ok(update) => update,
                Err(error)
                    if matches!(
                        error.get_ref().and_then(|e| e.downcast_ref()),
                        Some(tui_dispatch_debug::protocol::ProtocolError::SessionMismatch { .. })
                    ) =>
                {
                    // Explicitly start a new source; never interpret old cursors
                    // or pinned details in a new process's sequence space.
                    client.updates(None).await?
                }
                Err(error) => return Err(error),
            };
            let mut source = history.apply(update);
            let snapshot = &source.snapshot;
            let was_available = available;
            available = snapshot.control.is_some();
            if available && !was_available {
                previous = controls.borrow_and_update().clone();
                if previous.highlight.is_some() {
                    let _ = client
                        .command(DebugCommand::Highlight(previous.highlight.clone()))
                        .await;
                }
            }
            if let Some(error) = command_error {
                source.status.push_str(&format!(" · Control: {error}"));
            }
            if sender.send(Some(Ok(source))).is_err() {
                return Ok(());
            }
        }
    }

    async fn socket_snapshot(path: &std::path::Path) -> io::Result<DebugSnapshot> {
        #[cfg(unix)]
        {
            DebugClient::connect(path).await?.snapshot().await
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "socket attachment requires Unix",
            ))
        }
    }

    fn snapshot(history: &VecDeque<SnapshotRecord>) -> DebugSnapshot {
        DebugSnapshot {
            state: history.back().map(|r| r.state.clone()).unwrap_or_default(),
            history: history.iter().cloned().collect(),
            components: None,
            control: None,
        }
    }

    fn retain(history: &mut VecDeque<SnapshotRecord>, record: SnapshotRecord, limit: usize) {
        if history.len() == limit {
            history.pop_front();
        }
        history.push_back(record);
    }

    fn read_recording(path: &std::path::Path, limit: usize) -> io::Result<(DebugSnapshot, bool)> {
        let mut reader = RecordingReader::open(path)?;
        let mut history = VecDeque::new();
        loop {
            match reader.read_next() {
                Ok(Some(record)) => retain(&mut history, record, limit),
                Ok(None) => return Ok((snapshot(&history), false)),
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    return Ok((snapshot(&history), true))
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn follow_recording(
        path: &std::path::Path,
        limit: usize,
        sender: &watch::Sender<Update>,
    ) -> io::Result<()> {
        let mut reader = RecordingReader::follow(path)?;
        let mut history = VecDeque::new();
        let mut dirty = true;
        let mut published = Instant::now();
        loop {
            let finished =
                match tokio::time::timeout(Duration::from_millis(250), reader.next()).await {
                    Ok(Ok(Some(record))) => {
                        retain(&mut history, record, limit);
                        dirty = true;
                        false
                    }
                    Ok(Ok(None)) => true,
                    Ok(Err(error)) => return Err(error),
                    Err(_) => false,
                };
            if finished || (dirty && published.elapsed() >= Duration::from_millis(250)) {
                let status = if finished {
                    "Recording · finished"
                } else {
                    "Recording · following"
                };
                if sender
                    .send(Some(Ok(SourceUpdate {
                        snapshot: Arc::new(snapshot(&history)),
                        status: status.into(),
                        session_id: None,
                    })))
                    .is_err()
                {
                    return Ok(());
                }
                published = Instant::now();
                dirty = false;
            }
            if finished {
                return Ok(());
            }
        }
    }

    pub async fn run() -> io::Result<()> {
        let args = Args::parse();
        if args.once {
            let snapshot = if let Some(path) = &args.recording {
                let (snapshot, incomplete) = read_recording(path, args.history_limit as usize)?;
                if incomplete {
                    eprintln!("Recording has an incomplete tail; showing complete records");
                }
                snapshot
            } else {
                socket_snapshot(args.socket.as_ref().unwrap()).await?
            };
            serde_json::to_writer_pretty(io::stdout().lock(), &snapshot)?;
            println!();
            return Ok(());
        }

        enable_raw_mode()?;
        let _guard = TerminalGuard;
        execute!(io::stdout(), EnterAlternateScreen)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        let (sender, mut receiver) = watch::channel(None);
        let (control_sender, control_receiver) = watch::channel(ControlIntent::default());
        // A watch slot retains only the latest snapshot. Slow rendering never
        // creates a backlog, and network waits cannot prevent keyboard handling.
        let reader = tokio::spawn(async move {
            #[cfg(unix)]
            let mut control_receiver = control_receiver;
            #[cfg(not(unix))]
            let _ = control_receiver;
            if let Some(path) = args.recording {
                let result = if args.follow {
                    follow_recording(&path, args.history_limit as usize, &sender).await
                } else {
                    read_recording(&path, args.history_limit as usize).map(
                        |(snapshot, incomplete)| {
                            let status = if incomplete {
                                "Recording · incomplete tail"
                            } else {
                                "Recording · finished"
                            };
                            let _ = sender.send(Some(Ok(SourceUpdate {
                                snapshot: Arc::new(snapshot),
                                status: status.into(),
                                session_id: None,
                            })));
                        },
                    )
                };
                if let Err(error) = result {
                    let _ = sender.send(Some(Err(error.to_string())));
                }
                return;
            }
            #[cfg(unix)]
            let mut history = LiveHistory::default();
            #[cfg(unix)]
            loop {
                match DebugClient::connect(args.socket.as_ref().unwrap()).await {
                    Ok(mut client) => {
                        if let Err(error) = live_connection(
                            &mut client,
                            &sender,
                            &mut control_receiver,
                            &mut history,
                        )
                        .await
                        {
                            let _ = sender.send(Some(Err(error.to_string())));
                        } else {
                            return;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(Some(Err(error.to_string())));
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            #[cfg(not(unix))]
            let _ = sender.send(Some(Err("socket attachment requires Unix".into())));
        });
        // Aborting on every exit path also covers draw/input errors.
        struct ReaderGuard(tokio::task::JoinHandle<()>);
        impl Drop for ReaderGuard {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let _reader = ReaderGuard(reader);
        let mut inspector = DebugInspector::new().fullscreen();
        let mut status = "Connecting…".to_owned();
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        let mut first_draw = true;
        let mut current_session = None;
        loop {
            tick.tick().await;
            let mut redraw = first_draw;
            if receiver.has_changed().unwrap_or(false) {
                match receiver.borrow_and_update().as_ref() {
                    Some(Ok(source)) => {
                        let next = &source.snapshot;
                        let next_status = &source.status;
                        status = match &next.control {
                            Some(control) if control.paused != control.pause_requested => format!(
                                "{next_status} · {}",
                                if control.pause_requested {
                                    "pausing…"
                                } else {
                                    "resuming…"
                                }
                            ),
                            Some(control) => format!(
                                "{next_status} · {}",
                                if control.paused { "PAUSED" } else { "running" }
                            ),
                            None => format!("{next_status} · read only"),
                        };
                        apply_source(&mut inspector, &mut current_session, source);
                    }
                    Some(Err(error)) => {
                        status = format!("Source error: {error}");
                        inspector.update_control_status(None);
                    }
                    None => {}
                }
                redraw = true;
            }
            while event::poll(Duration::ZERO)? {
                let event = match event::read()? {
                    Event::Key(key) => RawEvent::Key(key),
                    Event::Mouse(mouse) => RawEvent::Mouse(mouse),
                    Event::Resize(width, height) => RawEvent::Resize(width, height),
                    _ => continue,
                };
                if inspector.handle_event(&process_raw_event(event)) {
                    return Ok(());
                }
                redraw = true;
            }
            for command in inspector.take_commands() {
                control_sender.send_modify(|intent| match command {
                    DebugCommand::TogglePause => intent.pause_parity = !intent.pause_parity,
                    DebugCommand::Highlight(ref target) => intent.highlight = target.clone(),
                    DebugCommand::Step => intent.steps = intent.steps.saturating_add(1),
                    _ => {} // Injection/restoration are exposed through the embedded client API.
                });
            }
            if !redraw {
                continue;
            }
            first_draw = false;
            terminal.draw(|frame| inspector.render(frame, &status))?;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use tui_dispatch_debug::{observe::DebugRecord, recording::RecordingWriter};

        #[cfg(unix)]
        #[test]
        fn incremental_history_is_bounded_without_duplicates_and_preserves_gap_notice() {
            use tui_dispatch_debug::{observe::DebugCollector, transport::DebugUpdate};
            let collector = DebugCollector::new(serde_json::json!(0), 2);
            let mut history = LiveHistory::default();
            let update =
                |cursor: Option<&tui_dispatch_debug::protocol::SessionCursor>| DebugUpdate {
                    history: collector.resume(cursor).unwrap(),
                    components: None,
                    control: None,
                };
            for n in 1..=2 {
                collector.publish(DebugRecord::dispatch(
                    n,
                    "Add",
                    serde_json::json!(n),
                    serde_json::json!(n),
                    true,
                ));
            }
            let first = history.apply(update(None));
            assert_eq!(first.snapshot.history.len(), 2);
            let unchanged = history.apply(update(history.cursor.as_ref()));
            assert_eq!(first.snapshot, unchanged.snapshot);
            assert!(!unchanged.status.contains("missing"));
            for n in 3..=500 {
                collector.publish(DebugRecord::dispatch(
                    n,
                    "Add",
                    serde_json::json!(n),
                    serde_json::json!(n),
                    true,
                ));
            }
            let resumed = history.apply(update(history.cursor.as_ref()));
            assert_eq!(
                resumed
                    .snapshot
                    .history
                    .iter()
                    .map(|r| r.sequence)
                    .collect::<Vec<_>>(),
                [499, 500]
            );
            assert!(resumed.status.contains("missing events 3–498"));
            let unchanged = history.apply(update(history.cursor.as_ref()));
            assert_eq!(unchanged.snapshot, resumed.snapshot);
            assert_eq!(unchanged.status, resumed.status);

            let other = DebugCollector::new(serde_json::json!(42), 2);
            other.publish(DebugRecord::dispatch(
                1,
                "Other",
                serde_json::json!(null),
                serde_json::json!(43),
                true,
            ));
            let next = history.apply(DebugUpdate {
                history: other.resume(None).unwrap(),
                components: None,
                control: None,
            });
            assert_eq!(next.snapshot.history.len(), 1);
            assert_eq!(next.snapshot.history[0].sequence, 1);
            assert!(!next.status.contains("missing"));

            // A pinned detail for sequence 1 must not survive another session
            // which reuses that sequence for a different action.
            let mut inspector = DebugInspector::new().fullscreen();
            let mut session = None;
            apply_source(&mut inspector, &mut session, &first);
            inspector.handle_event(&tui_dispatch_core::EventKind::Key(
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Enter,
                    crossterm::event::KeyModifiers::NONE,
                ),
            ));
            apply_source(&mut inspector, &mut session, &next);
            assert_eq!(inspector.selected_record().unwrap().name, "Other");
            assert_eq!(session.as_deref(), Some(other.session_id()));
        }

        #[cfg(unix)]
        #[test]
        fn incremental_inspector_uses_restored_state_when_it_missed_the_checkpoint() {
            use serde_json::json;
            use tui_dispatch_core::{
                runtime::{ProcessingCommand, RestorePolicy},
                ReducerResult, Runtime,
            };
            use tui_dispatch_debug::{
                observe::{DebugCollector, DebugRuntimeExt},
                transport::DebugUpdate,
            };

            #[derive(Clone, Debug, serde::Serialize, tui_dispatch_macros::Action)]
            enum Msg {
                Add(i32),
            }

            fn reduce(state: &mut i32, Msg::Add(amount): Msg) -> ReducerResult {
                *state += amount;
                ReducerResult::changed()
            }

            let collector = DebugCollector::new(json!(0), 2);
            let mut runtime = Runtime::new(0, reduce).with_observer(collector.observer());
            let update = |cursor| DebugUpdate {
                history: collector.resume(cursor).unwrap(),
                components: None,
                control: None,
            };
            runtime.store_mut().dispatch(Msg::Add(5));
            let mut cache = LiveHistory::default();
            let before = cache.apply(update(None));
            let mut inspector = DebugInspector::new();
            let mut session = None;
            apply_source(&mut inspector, &mut session, &before);

            runtime
                .debug_command(ProcessingCommand::Restore {
                    state: 100,
                    policy: RestorePolicy::DiscardPendingAndCancelTasks,
                })
                .unwrap();
            runtime.store_mut().dispatch(Msg::Add(1));
            let after = cache.apply(update(cache.cursor.as_ref()));
            apply_source(&mut inspector, &mut session, &after);
            assert!(inspector.select_sequence(2));
            let diff = inspector.selected_diff().unwrap();
            assert_eq!(diff[0].before, Some(json!(100)));
            assert_eq!(diff[0].after, Some(json!(101)));
        }

        #[tokio::test]
        async fn following_publishes_bounded_history_and_finishes_without_a_terminal() {
            tokio::time::timeout(Duration::from_secs(3), async {
                let path =
                    std::env::temp_dir().join(format!("td-follow-cli-{}", std::process::id()));
                struct Cleanup(PathBuf);
                impl Drop for Cleanup {
                    fn drop(&mut self) {
                        let _ = std::fs::remove_file(&self.0);
                    }
                }
                let mut writer = RecordingWriter::create(&path).unwrap();
                let _cleanup = Cleanup(path.clone());
                let (sender, mut receiver) = watch::channel(None);
                let worker = tokio::spawn(async move { follow_recording(&path, 2, &sender).await });
                for sequence in 1..=5 {
                    writer
                        .append(&DebugRecord::dispatch(
                            sequence,
                            "Add",
                            serde_json::json!(sequence),
                            serde_json::json!(sequence),
                            true,
                        ))
                        .unwrap();
                }
                writer.flush().unwrap();
                receiver.changed().await.unwrap();
                {
                    let update = receiver.borrow_and_update();
                    let SourceUpdate {
                        snapshot, status, ..
                    } = update.as_ref().unwrap().as_ref().unwrap();
                    assert_eq!(snapshot.state, serde_json::json!(5));
                    assert_eq!(
                        snapshot
                            .history
                            .iter()
                            .map(|r| r.sequence)
                            .collect::<Vec<_>>(),
                        [4, 5]
                    );
                    assert!(status.contains("following"));
                }
                writer.finish().unwrap();
                receiver.changed().await.unwrap();
                let update = receiver.borrow_and_update();
                let SourceUpdate {
                    snapshot, status, ..
                } = update.as_ref().unwrap().as_ref().unwrap();
                assert_eq!(snapshot.history.len(), 2);
                assert!(status.contains("finished"));
                worker.await.unwrap().unwrap();
            })
            .await
            .unwrap();
        }
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    client::run().await
}
