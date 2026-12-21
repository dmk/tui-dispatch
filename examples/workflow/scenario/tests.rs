use super::*;

async fn press(session: &mut Session, key: &str) {
    session.step(Step::Press(key.into())).await.unwrap();
}

async fn complete(session: &mut Session, request: u64, names: &[&str], pages: usize) {
    session
        .step(Step::Complete {
            request,
            items: names.iter().map(|name| (*name).into()).collect(),
            pages,
            error: None,
        })
        .await
        .unwrap();
}

fn screen(session: &Session) -> ratatui::buffer::Buffer {
    session.harness.buffer().clone()
}

fn text(session: &Session) -> String {
    let buffer = screen(session);
    buffer
        .content()
        .chunks(usize::from(buffer.area.width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test(start_paused = true)]
async fn buffered_search_and_selection_match_the_production_loop() {
    use ratatui::{backend::TestBackend, Terminal};
    use tokio::sync::{mpsc, oneshot};

    const SEARCH: [&str; 4] = ["t", "u", "i", "enter"];
    const DETAILS: [&str; 2] = ["down", "enter"];
    let key = |name| RawEvent::Key(parse_key_string(name).unwrap());
    let mut session = Session::start(88, 20, false).await.unwrap();
    for name in SEARCH {
        session.input(key(name)).unwrap();
    }
    session.settle().await.unwrap();
    let search = (session.snapshot(), screen(&session));
    assert_eq!(search.0.query, "tui");
    assert!(text(&session).contains("Loading matches"));
    complete(&mut session, 1, &["first", "second"], 1).await;

    for name in DETAILS {
        session.input(key(name)).unwrap();
    }
    session.settle().await.unwrap();
    let details = (session.snapshot(), screen(&session));
    assert_eq!(details.0.screen, "details");
    assert!(text(&session).contains("Fixture description for second"));
    session.finish().await.unwrap();

    let backend = ScriptedBackend::default();
    let (source, ready) = oneshot::channel();
    let app = App::new(backend.clone(), |runtime, _| {
        let mut source = Some(source);
        runtime.with_event_source(move |tx, stop| {
            source.take().unwrap().send(tx).unwrap();
            tokio::spawn(async move { stop.cancelled().await })
        })
    });
    let actions = app.action_tx();
    let (drawn, mut frames) = mpsc::unbounded_channel();
    let run = app.run(
        Terminal::new(TestBackend::new(88, 20)).unwrap(),
        move |frame, state| {
            drawn
                .send((Snapshot::rendered(state), frame.buffer_mut().clone()))
                .unwrap();
        },
    );
    let input = async {
        let events = ready.await.unwrap();
        for name in SEARCH {
            events.send(key(name)).unwrap();
        }
        loop {
            let actual = frames.recv().await.unwrap();
            if actual.0.loading {
                assert_eq!(actual, search);
                break;
            }
        }
        let reply = backend
            .fixture_page(1, vec!["first".into(), "second".into()], 1)
            .unwrap();
        assert!(backend.deliver(1, Ok(reply)).await.unwrap().is_none());
        while frames.recv().await.unwrap().0.loading {}
        for name in DETAILS {
            events.send(key(name)).unwrap();
        }
        loop {
            let actual = frames.recv().await.unwrap();
            if actual.0.screen == "details" {
                assert_eq!(actual, details);
                break;
            }
        }
        actions.try_send(Action::Quit).unwrap();
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::try_join!(run, async {
            input.await;
            Ok(())
        })
    })
    .await
    .unwrap()
    .unwrap();
}

#[cfg(feature = "observation")]
#[tokio::test]
async fn bounded_search_can_report_rejected_keys_and_recover_after_pause() {
    use crossterm::event::KeyCode;
    use ratatui::{backend::TestBackend, layout::Rect, Frame, Terminal};
    use tui_dispatch::{
        runtime::{DebugAdapter, ProcessingCommand},
        ActionSendError, EventKind, RenderContext, RuntimeActionSender,
    };

    #[derive(Default)]
    struct ResumeOnF2(bool);

    impl DebugAdapter<State, Action> for ResumeOnF2 {
        fn render(
            &mut self,
            frame: &mut Frame,
            state: &State,
            ctx: RenderContext,
            render: &mut dyn FnMut(&mut Frame, Rect, &State, RenderContext),
        ) {
            render(frame, frame.area(), state, ctx);
        }

        fn handle_event(
            &mut self,
            event: &EventKind,
            _: &State,
            _: &RuntimeActionSender<Action>,
        ) -> Option<bool> {
            if matches!(event, EventKind::Key(key) if key.code == KeyCode::F(2)) {
                self.0 = true;
                return Some(false);
            }
            None
        }

        fn log_action(&mut self, _: &Action) {}

        fn is_enabled(&self) -> bool {
            false
        }

        fn take_processing_command(&mut self) -> Option<ProcessingCommand<State, Action>> {
            std::mem::take(&mut self.0).then_some(ProcessingCommand::ResumeProcessing)
        }
    }

    for report_rejections in [false, true] {
        let rejected = Rc::new(RefCell::new(Vec::new()));
        let reported = Rc::clone(&rejected);
        let app = App::new(ScriptedBackend::default(), |runtime, _| {
            let mut runtime = runtime
                .with_action_capacity(1)
                .with_debug(ResumeOnF2::default())
                .with_event_source(|tx, stop| {
                    for name in ["x", "y", "f2", "end", "u", "i", "enter", "ctrl+c"] {
                        tx.send(RawEvent::Key(parse_key_string(name).unwrap()))
                            .unwrap();
                    }
                    tokio::spawn(async move { stop.cancelled().await })
                });
            if report_rejections {
                runtime = runtime.with_event_send_error_handler(move |error| {
                    let ActionSendError::Full(Action::DraftChanged(draft)) = error else {
                        panic!("unexpected rejection: {error:?}");
                    };
                    reported.borrow_mut().push(draft);
                });
            }
            runtime
                .debug_command(ProcessingCommand::PauseProcessing)
                .unwrap();
            runtime.enqueue(Action::DraftChanged("t".into())).unwrap();
            runtime
        });

        let mut submitted = String::new();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            app.run(
                Terminal::new(TestBackend::new(88, 20)).unwrap(),
                |_, state| {
                    submitted.clone_from(&state.query);
                },
            ),
        )
        .await
        .unwrap();

        if report_rejections {
            result.unwrap();
            assert_eq!(rejected.borrow().as_slice(), ["x", "y"]);
            assert_eq!(submitted, "tui");
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
            assert!(submitted.is_empty());
        }
    }
}

#[tokio::test]
async fn keyboard_search_restores_the_highlight_and_scrolled_viewport_on_page_two() {
    let mut session = Session::start(88, 9, false).await.unwrap();
    for key in ["t", "u", "i", "enter"] {
        press(&mut session, key).await;
    }
    assert_eq!(session.snapshot().query, "tui");
    assert!(text(&session).contains("Loading matches"));
    complete(&mut session, 1, &["page-one"], 2).await;
    press(&mut session, "pagedown").await;
    let second_page = ["crate-a", "crate-b", "crate-c", "crate-d", "crate-e"];
    complete(&mut session, 2, &second_page, 2).await;
    assert_eq!(session.snapshot().selected.as_deref(), Some("crate-a"));
    for _ in 0..4 {
        press(&mut session, "down").await;
    }
    let before = screen(&session);
    assert!(!text(&session).contains("crate-a"));
    assert!(text(&session).contains("> crate-e"));
    press(&mut session, "enter").await;
    assert_eq!(session.snapshot().screen, "details");
    assert!(text(&session).contains("Fixture description for crate-e"));
    assert!(text(&session).contains("License: MIT"));
    for _ in 0..4 {
        press(&mut session, "down").await;
    }
    assert!(text(&session).contains("ratatui 0.30"));
    press(&mut session, "esc").await;
    assert_eq!(session.snapshot().selected.as_deref(), Some("crate-e"));
    assert_eq!(session.snapshot().page, 2);
    assert_eq!(screen(&session), before);
    press(&mut session, "pageup").await;
    complete(&mut session, 3, &["page-one"], 2).await;
    assert_eq!(session.snapshot().page, 1);
    session.finish().await.unwrap();
}

#[tokio::test]
async fn empty_search_and_failed_refresh_can_be_retried_with_stable_selection() {
    let mut session = Session::start(88, 16, false).await.unwrap();
    session.step(Step::Paste("nothing".into())).await.unwrap();
    press(&mut session, "enter").await;
    complete(&mut session, 1, &[], 1).await;
    assert!(text(&session).contains("No matching crates"));
    press(&mut session, "/").await;
    assert_eq!(session.snapshot().screen, "search");
    press(&mut session, "ctrl+a").await;
    press(&mut session, "ctrl+k").await;
    session.step(Step::Paste("widgets".into())).await.unwrap();
    press(&mut session, "enter").await;
    assert_eq!(session.snapshot().query, "widgets");
    complete(&mut session, 2, &["first", "chosen", "last"], 1).await;
    press(&mut session, "down").await;
    press(&mut session, "f5").await;
    session
        .step(Step::Complete {
            request: 3,
            items: vec![],
            pages: 1,
            error: Some("backend offline".into()),
        })
        .await
        .unwrap();
    assert!(text(&session).contains("Refresh failed: backend offline"));
    assert!(text(&session).contains("> chosen"));
    press(&mut session, "f5").await;
    assert!(text(&session).contains("Refreshing this page"));
    complete(&mut session, 4, &["chosen", "new", "first"], 1).await;
    assert_eq!(session.snapshot().selected.as_deref(), Some("chosen"));
    assert!(session.snapshot().error.is_none());
    assert!(text(&session).contains("> chosen"));
    session.finish().await.unwrap();
}

#[tokio::test]
async fn opening_the_palette_selects_the_first_enabled_command_each_time() {
    let mut session = Session::start(88, 20, false).await.unwrap();
    session.step(Step::Search("tui".into())).await.unwrap();
    complete(&mut session, 1, &["crate-a"], 1).await;

    press(&mut session, "ctrl+p").await;
    assert!(text(&session).contains("> Open crate"));
    press(&mut session, "enter").await;
    assert_eq!(session.snapshot().screen, "details");
    press(&mut session, "esc").await;

    press(&mut session, "ctrl+p").await;
    session.step(Step::Paste("back".into())).await.unwrap();
    assert!(text(&session).contains("[unavailable] Back / cancel"));
    press(&mut session, "esc").await;
    press(&mut session, "ctrl+p").await;
    assert!(text(&session).contains("> Open crate"));
    press(&mut session, "enter").await;
    assert_eq!(session.snapshot().screen, "details");
    session.finish().await.unwrap();
}

#[tokio::test]
async fn details_keep_the_open_record_when_a_refresh_replaces_the_page() {
    let mut session = Session::start(88, 20, false).await.unwrap();
    session.step(Step::Search("tui".into())).await.unwrap();
    complete(&mut session, 1, &["original"], 1).await;
    press(&mut session, "f5").await;
    press(&mut session, "enter").await;
    complete(&mut session, 2, &["replacement"], 1).await;

    assert_eq!(session.snapshot().screen, "details");
    assert!(text(&session).contains("Fixture description for original"));
    press(&mut session, "esc").await;
    assert_eq!(session.snapshot().screen, "results");
    assert_eq!(session.snapshot().selected.as_deref(), Some("replacement"));
    session.finish().await.unwrap();
}

#[tokio::test]
async fn modal_escape_and_rebinding_share_the_live_registry() {
    let mut session = Session::start(88, 20, false).await.unwrap();
    session
        .step(Step::Rebind {
            command: "palette".into(),
            keys: vec!["ctrl+p".into(), "p".into()],
        })
        .await
        .unwrap();
    session
        .step(Step::Rebind {
            command: "details".into(),
            keys: vec!["enter".into(), "t".into()],
        })
        .await
        .unwrap();
    // An enabled shortcut captures a printable key from the focused search field.
    press(&mut session, "p").await;
    assert!(text(&session).contains("Command Palette"));
    press(&mut session, "p").await;
    assert!(text(&session).contains("> p"));
    press(&mut session, "esc").await;
    // A disabled shortcut leaves the same kind of key available for text entry.
    for input in ["t", "u", "i"] {
        press(&mut session, input).await;
    }
    press(&mut session, "enter").await;
    assert_eq!(session.snapshot().query, "tui");
    complete(&mut session, 1, &["crate-a"], 1).await;
    press(&mut session, "f5").await;
    press(&mut session, "ctrl+p").await;
    session.step(Step::Paste("refresh".into())).await.unwrap();
    let frames = session.frames();
    session
        .step(Step::Rebind {
            command: "refresh".into(),
            keys: vec!["f6".into()],
        })
        .await
        .unwrap();
    assert_eq!(session.frames(), frames + 1);
    assert!(text(&session).contains("Refresh  f6"));
    assert!(!text(&session).contains("Refresh  f5"));
    press(&mut session, "esc").await;
    assert!(session.snapshot().loading);
    assert!(text(&session).contains("F6 Refresh"));
    press(&mut session, "f5").await;
    assert!(session.snapshot().cancelled_requests.is_empty());
    press(&mut session, "ctrl+p").await;
    session.step(Step::Paste("refresh".into())).await.unwrap();
    press(&mut session, "enter").await;
    assert!(!session.snapshot().palette_open);
    assert_eq!(session.snapshot().cancelled_requests, [2]);
    press(&mut session, "esc").await;
    press(&mut session, "f6").await;
    assert!(session.snapshot().loading);
    assert_eq!(session.snapshot().cancelled_requests, [2, 3]);
    session.finish().await.unwrap();
}
