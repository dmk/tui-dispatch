use std::{
    future::{poll_fn, Future},
    pin::Pin,
    task::Poll,
    time::Duration,
};

use ratatui::{backend::TestBackend, Terminal};
#[cfg(feature = "subscriptions")]
use tui_dispatch_core::ActionChannel;
use tui_dispatch_core::{
    runtime::ActionSendError, Action, DefaultBindingContext as Context, EventBus,
    EventRoutingState, HandlerResponse, Keybindings, NumericComponentId as Id, RawEvent,
    ReducerResult, Runtime,
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Message {
    Add(i32),
    Quit,
}

impl Action for Message {
    fn name(&self) -> &'static str {
        match self {
            Self::Add(_) => "add",
            Self::Quit => "quit",
        }
    }
}

#[derive(Default)]
struct State(Vec<i32>);

impl EventRoutingState<Id, Context> for State {
    fn focused(&self) -> Option<Id> {
        None
    }
    fn modal(&self) -> Option<Id> {
        None
    }
    fn binding_context(&self, _: Id) -> Context {
        Context
    }
    fn default_context(&self) -> Context {
        Context
    }
}

fn reduce(state: &mut State, action: Message) -> ReducerResult {
    let Message::Add(n) = action else {
        return ReducerResult::unchanged();
    };
    state.0.push(n);
    ReducerResult::changed()
}

async fn assert_waiting<T>(mut future: Pin<&mut impl Future<Output = T>>) {
    poll_fn(|cx| {
        assert!(future.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
}

#[cfg(feature = "subscriptions")]
#[tokio::test]
async fn custom_sender_recovers_actions_and_waits_for_capacity() {
    let (tx, mut rx) = ActionChannel::bounded(1);
    tx.try_send(Message::Add(1)).unwrap();
    assert_eq!(
        tx.try_send(Message::Add(2)),
        Err(ActionSendError::Full(Message::Add(2)))
    );
    let mut waiting = Box::pin(tx.send(Message::Add(3)));
    assert_waiting(waiting.as_mut()).await;
    assert_eq!(rx.recv().await, Some(Message::Add(1)));
    waiting.await.unwrap();

    let mut closing = Box::pin(tx.send(Message::Add(4)));
    assert_waiting(closing.as_mut()).await;
    rx.close();
    assert_eq!(closing.await.unwrap_err().0, Message::Add(4));
    assert_eq!(rx.recv().await, Some(Message::Add(3)));
    assert_eq!(rx.recv().await, None);
    assert_eq!(
        tx.try_send(Message::Quit),
        Err(ActionSendError::Closed(Message::Quit))
    );
}

#[tokio::test]
async fn synchronous_and_waiting_senders_recover_actions_on_full_and_closed() {
    let runtime = Runtime::new(State::default(), reduce).with_action_capacity(1);
    let tx = runtime.action_tx();
    runtime.enqueue(Message::Add(1)).unwrap();
    assert!(matches!(
        runtime.enqueue(Message::Add(2)),
        Err(ActionSendError::Full(Message::Add(2)))
    ));
    assert_eq!(runtime.pending_action_count(), 1);

    let mut blocked = Box::pin(tx.send(Message::Add(3)));
    assert_waiting(blocked.as_mut()).await;
    drop(runtime);
    tx.closed().await;
    assert_eq!(blocked.await.unwrap_err().0, Message::Add(3));
    assert!(matches!(
        tx.try_send(Message::Add(4)),
        Err(ActionSendError::Closed(Message::Add(4)))
    ));
}

#[cfg(feature = "testing-time")]
#[tokio::test]
async fn harness_fallible_enqueue_reports_full_and_stopped() {
    use tui_dispatch_core::testing::RuntimeTestHarness;

    let runtime = Runtime::new(State::default(), reduce).with_action_capacity(1);
    let tx = runtime.action_tx();
    let mut app = RuntimeTestHarness::from_runtime(runtime)
        .with_quit_predicate(|action| *action == Message::Quit);
    app.try_enqueue(Message::Add(1)).unwrap();
    assert_eq!(
        app.try_enqueue(Message::Add(2)),
        Err(ActionSendError::Full(Message::Add(2)))
    );
    let mut waiting = Box::pin(tx.send(Message::Add(3)));
    assert_waiting(waiting.as_mut()).await;
    app.run_until_idle().await;
    waiting.await.unwrap();
    app.run_until_idle().await;
    assert_eq!(app.take_actions(), [Message::Add(1), Message::Add(3)]);

    app.try_enqueue(Message::Quit).unwrap();
    app.run_until_idle().await;
    assert!(app.is_stopped());
    assert_eq!(
        app.try_enqueue(Message::Add(4)),
        Err(ActionSendError::Closed(Message::Add(4)))
    );
}

fn buffered_keys(
    tx: tokio::sync::mpsc::UnboundedSender<RawEvent>,
    stop: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()> {
    for key in ["1", "2", "esc"] {
        tx.send(RawEvent::Key(tui_dispatch_core::testing::key(key)))
            .unwrap();
    }
    tokio::spawn(async move { stop.cancelled().await })
}

fn burst(event: &tui_dispatch_core::EventKind, state: &State) -> Vec<Message> {
    use crossterm::event::KeyCode;

    let tui_dispatch_core::EventKind::Key(key) = event else {
        unreachable!()
    };
    match key.code {
        KeyCode::Char('1') => vec![Message::Add(1), Message::Add(2), Message::Add(3)],
        KeyCode::Char('2') => {
            assert_eq!(state.0, [1]);
            vec![Message::Add(4)]
        }
        KeyCode::Esc => {
            assert_eq!(state.0, [1, 4]);
            vec![Message::Quit]
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn routed_event_actions_report_saturation_without_staging() {
    let rejected = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = rejected.clone();
    let runtime = Runtime::new(State::default(), reduce)
        .with_action_capacity(1)
        .with_event_send_error_handler(move |error| observed.borrow_mut().push(error))
        .with_event_source(buffered_keys);
    let feeder = runtime.action_tx();
    let mut bus = EventBus::new();
    bus.register_global(|event, state| HandlerResponse::actions(burst(&event.kind, state)));
    let mut runtime = runtime.with_event_bus(bus, Keybindings::new());
    let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        runtime.run(
            &mut terminal,
            |_, _, _, _, _| {},
            |action| *action == Message::Quit,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(runtime.state().0, [1, 4]);
    assert_eq!(
        rejected.borrow().as_slice(),
        [
            ActionSendError::Full(Message::Add(2)),
            ActionSendError::Full(Message::Add(3))
        ]
    );
    assert!(feeder.is_closed());
    assert_eq!(runtime.pending_action_count(), 0);
}

#[tokio::test]
async fn direct_events_keep_processing_after_reported_rejections() {
    let rejected = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = rejected.clone();
    let mut runtime = Runtime::new(State::default(), reduce)
        .with_action_capacity(1)
        .with_event_send_error_handler(move |error| observed.borrow_mut().push(error))
        .with_event_source(buffered_keys);
    let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        runtime.run_with_effects(
            &mut terminal,
            |_, _, _, _| {},
            burst,
            |action| *action == Message::Quit,
            |_, _| {},
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(runtime.state().0, [1, 4]);
    assert_eq!(
        rejected.borrow().as_slice(),
        [
            ActionSendError::Full(Message::Add(2)),
            ActionSendError::Full(Message::Add(3))
        ]
    );
}

#[tokio::test]
async fn effect_emissions_report_full_without_blocking_or_reordering() {
    let mut runtime = Runtime::new(State::default(), |state: &mut State, action| {
        let first = action == Message::Add(1);
        let result = reduce(state, action).map_effect(|_| ());
        if first {
            result.with(())
        } else {
            result
        }
    })
    .with_action_capacity(2)
    .with_event_source(|_, stop| tokio::spawn(async move { stop.cancelled().await }));
    runtime.enqueue(Message::Add(1)).unwrap();
    runtime.enqueue(Message::Add(2)).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        runtime.run_with_effects(
            &mut terminal,
            |_, _, _, _| {},
            |_, _| None::<Message>,
            |action| *action == Message::Add(3),
            |(), ctx| {
                ctx.emit(Message::Add(3)).unwrap();
                assert_eq!(
                    ctx.emit(Message::Add(4)),
                    Err(ActionSendError::Full(Message::Add(4)))
                );
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(runtime.state().0, [1, 2]);
}

#[tokio::test]
async fn direct_event_actions_default_to_an_explicit_run_error() {
    let mut runtime = Runtime::new(State::default(), reduce)
        .with_action_capacity(1)
        .with_event_source(|tx, _| {
            tokio::spawn(async move {
                tx.send(RawEvent::Key(tui_dispatch_core::testing::key("enter")))
                    .unwrap();
            })
        });
    let action_tx = runtime.action_tx();
    let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
    let error = tokio::time::timeout(
        Duration::from_secs(2),
        runtime.run(
            &mut terminal,
            |_, _, _, _| {},
            |_, _| vec![Message::Add(1), Message::Add(2)],
            |_| false,
        ),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert!(action_tx.is_closed());
}

#[cfg(all(feature = "debug", feature = "tasks", feature = "subscriptions"))]
mod controlled {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::sync::{mpsc, Notify};
    use tokio_stream::StreamExt;
    use tui_dispatch_core::{
        runtime::{DebugAdapter, ProcessingCommand, ProcessingCommand::*, RestorePolicy},
        EventKind, Frame, Rect, RenderContext, RuntimeActionSender,
    };

    type Command = ProcessingCommand<State, Message>;
    type Applied = Result<(), &'static str>;

    struct Adapter {
        commands: mpsc::UnboundedReceiver<Command>,
        results: mpsc::UnboundedSender<Applied>,
        wake: Arc<Notify>,
    }

    impl DebugAdapter<State, Message> for Adapter {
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
            _: &EventKind,
            _: &State,
            _: &RuntimeActionSender<Message>,
        ) -> Option<bool> {
            None
        }
        fn log_action(&mut self, _: &Message) {}
        fn is_enabled(&self) -> bool {
            false
        }
        fn control_notify(&self) -> Option<Arc<Notify>> {
            Some(self.wake.clone())
        }
        fn take_processing_command(&mut self) -> Option<Command> {
            self.commands.try_recv().ok()
        }
        fn processing_command_applied(&mut self, result: Applied) {
            self.results.send(result).unwrap();
        }
    }

    struct Controls {
        commands: mpsc::UnboundedSender<Command>,
        results: mpsc::UnboundedReceiver<Applied>,
        wake: Arc<Notify>,
    }

    impl Controls {
        fn new() -> (Self, Adapter) {
            let (command_tx, commands) = mpsc::unbounded_channel();
            let (results, result_rx) = mpsc::unbounded_channel();
            let wake = Arc::new(Notify::new());
            (
                Self {
                    commands: command_tx,
                    results: result_rx,
                    wake: wake.clone(),
                },
                Adapter {
                    commands,
                    results,
                    wake,
                },
            )
        }

        async fn apply(&mut self, command: Command) -> Applied {
            self.commands.send(command).unwrap();
            self.wake.notify_one();
            self.results.recv().await.unwrap()
        }
    }

    fn paused_runtime(capacity: usize) -> (Runtime<State, Message>, Controls) {
        let (controls, adapter) = Controls::new();
        let mut runtime = Runtime::new(State::default(), reduce)
            .with_action_capacity(capacity)
            .with_debug(adapter)
            .with_event_source(|_, _| tokio::spawn(std::future::pending()));
        runtime.debug_command(PauseProcessing).unwrap();
        (runtime, controls)
    }

    #[tokio::test]
    async fn queued_keys_observe_pause_step_resume_and_restore_boundaries() {
        use crossterm::event::KeyCode;
        use tui_dispatch_core::testing::key;

        let (mut controls, adapter) = Controls::new();
        let mut runtime = Runtime::new(State::default(), reduce)
            .with_action_capacity(2)
            .with_debug(adapter)
            .with_event_source(|tx, stop| {
                for name in ["1", "2", "3", "4", "5", "6", "esc"] {
                    tx.send(RawEvent::Key(key(name))).unwrap();
                }
                tokio::spawn(async move { stop.cancelled().await })
            });
        let old_sender = runtime.action_tx();
        let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
        let mut mapped_against = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(2),
            runtime.run(
                &mut terminal,
                |_, _, _, _| {},
                |event, state| {
                    mapped_against.push(state.0.clone());
                    let EventKind::Key(key) = event else {
                        unreachable!()
                    };
                    let KeyCode::Char(digit) = key.code else {
                        return Message::Quit;
                    };
                    let commands = &controls.commands;
                    match digit {
                        '1' | '4' => commands.send(PauseProcessing).unwrap(),
                        '2' => commands.send(Step).unwrap(),
                        '3' => commands.send(ResumeProcessing).unwrap(),
                        '5' => {
                            commands
                                .send(Restore {
                                    state: State(vec![100]),
                                    policy: RestorePolicy::DiscardPendingAndCancelTasks,
                                })
                                .unwrap();
                            commands.send(ResumeProcessing).unwrap();
                        }
                        _ => {}
                    }
                    Message::Add(digit.to_digit(10).unwrap() as i32)
                },
                |action| *action == Message::Quit,
            ),
        )
        .await
        .unwrap()
        .unwrap();

        for _ in 0..6 {
            assert_eq!(controls.results.try_recv(), Ok(Ok(())));
        }
        assert_eq!(
            mapped_against,
            [
                vec![],
                vec![],
                vec![1],
                vec![1, 2, 3],
                vec![1, 2, 3],
                vec![100],
                vec![100, 6],
            ]
        );
        assert_eq!(runtime.state().0, [100, 6]);
        assert!(old_sender.is_closed());
    }

    #[tokio::test]
    async fn saturated_routed_runtime_steps_one_root_and_resumes_in_order() {
        tokio::time::timeout(Duration::from_secs(2), async {
            let (mut runtime, mut controls) = paused_runtime(2);
            let sent = runtime.action_tx();
            let mut dispatched = runtime.subscribe_actions();
            runtime.enqueue(Message::Add(1)).unwrap();
            runtime.enqueue(Message::Add(2)).unwrap();
            let (pulled, mut items) = mpsc::unbounded_channel();
            runtime.subscriptions().stream(
                "numbers",
                tokio_stream::iter(3..=6).map(move |n| {
                    pulled.send(n).unwrap();
                    Message::Add(n)
                }),
            );

            let mut runtime = runtime.with_event_bus(EventBus::new(), Keybindings::new());
            let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
            let drive = async {
                assert_eq!(items.recv().await, Some(3));
                assert!(items.try_recv().is_err());
                assert_eq!(
                    controls.apply(Inject(Message::Add(100))).await,
                    Err("runtime action queue is full")
                );
                controls.apply(Step).await.unwrap();
                assert_eq!(dispatched.recv().await.unwrap(), "add");
                assert_eq!(items.recv().await, Some(4));
                assert!(items.try_recv().is_err());
                assert!(dispatched.try_recv().is_err());
                assert!(matches!(
                    sent.try_send(Message::Quit),
                    Err(ActionSendError::Full(Message::Quit))
                ));
                controls.apply(ResumeProcessing).await.unwrap();
                for _ in 2..=6 {
                    assert_eq!(dispatched.recv().await.unwrap(), "add");
                }
                sent.send(Message::Quit).await.unwrap();
            };
            let (result, ()) = tokio::join!(
                runtime.run(
                    &mut terminal,
                    |_, _, _, _, _| {},
                    |action| *action == Message::Quit
                ),
                drive
            );
            result.unwrap();
            assert_eq!(runtime.state().0, [1, 2, 3, 4, 5, 6]);
            assert!(sent.is_closed());
            assert!(runtime.subscriptions().is_empty());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn restore_and_run_cancellation_release_blocked_managed_producers() {
        for restore in [true, false] {
            tokio::time::timeout(Duration::from_secs(2), async {
                let (mut runtime, mut controls) = paused_runtime(1);
                let old = runtime.action_tx();
                runtime.enqueue(Message::Add(1)).unwrap();
                let task_ready = Arc::new(AtomicUsize::new(0));
                let stream_ready = Arc::new(AtomicUsize::new(0));
                let task = task_ready.clone();
                runtime
                    .tasks()
                    .debounce("load", Duration::ZERO, async move {
                        task.fetch_add(1, Ordering::SeqCst);
                        Message::Add(2)
                    });
                let stream = stream_ready.clone();
                runtime.subscriptions().stream(
                    "stream",
                    tokio_stream::iter(3..8).map(move |n| {
                        stream.fetch_add(1, Ordering::SeqCst);
                        Message::Add(n)
                    }),
                );
                let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
                let assert_blocked = async {
                    let mut external = Box::pin(old.send(Message::Add(99)));
                    assert_waiting(external.as_mut()).await;
                    while task_ready.load(Ordering::SeqCst) == 0
                        || stream_ready.load(Ordering::SeqCst) == 0
                    {
                        tokio::task::yield_now().await;
                    }
                    assert_eq!(stream_ready.load(Ordering::SeqCst), 1);
                    if restore {
                        controls
                            .apply(Restore {
                                state: State(vec![100]),
                                policy: RestorePolicy::DiscardPendingAndCancelTasks,
                            })
                            .await
                            .unwrap();
                        old.closed().await;
                        assert_eq!(external.await.unwrap_err().0, Message::Add(99));
                    }
                };
                tokio::select! {
                    result = runtime.run_with_effects(
                        &mut terminal, |_, _, _, _| {}, |_, _| None::<Message>, |_| false, |_, _| {}
                    ) => panic!("run exited before cancellation: {result:?}"),
                    _ = assert_blocked => {},
                }
                assert!(old.is_closed());
                assert!(runtime.tasks().is_empty() && runtime.subscriptions().is_empty());
                assert_eq!(
                    runtime.state().0,
                    if restore { vec![100] } else { Vec::new() }
                );
                assert_eq!(runtime.pending_action_count(), 0);
                runtime.enqueue(Message::Add(10)).unwrap();
                assert!(matches!(
                    runtime.enqueue(Message::Add(20)),
                    Err(ActionSendError::Full(Message::Add(20)))
                ));
                while Arc::strong_count(&stream_ready) != 1 {
                    tokio::task::yield_now().await;
                }
                assert_eq!(stream_ready.load(Ordering::SeqCst), 1);
            })
            .await
            .unwrap();
        }
    }
}

#[cfg(all(feature = "debug", feature = "subscriptions", feature = "testing-time"))]
#[tokio::test(start_paused = true)]
async fn a_saturated_subscription_retains_at_most_one_configured_batch() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio_stream::StreamExt;
    use tui_dispatch_core::{
        runtime::ProcessingCommand::*, testing::RuntimeTestHarness, BatchConfig, PausePolicy,
    };

    let runtime = Runtime::new(State::default(), reduce).with_action_capacity(1);
    let mut app = RuntimeTestHarness::from_runtime(runtime);
    app.debug_command(PauseProcessing).await.unwrap();
    app.enqueue(Message::Add(0));
    let pulled = Arc::new(AtomicUsize::new(0));
    let observed = pulled.clone();
    app.runtime_mut().subscriptions().stream_batched(
        "batches",
        tokio_stream::iter(1..=9).map(move |n| {
            observed.fetch_add(1, Ordering::SeqCst);
            n
        }),
        BatchConfig::new(3, Duration::from_secs(1)),
        PausePolicy::Buffer { capacity: 4 },
        |items| Message::Add(items.into_iter().sum()),
    );
    app.run_until_idle().await;
    assert_eq!(pulled.load(Ordering::SeqCst), 3);
    assert_eq!(app.pending_action_count(), 1);
    app.debug_command(Step).await.unwrap();
    assert_eq!(pulled.load(Ordering::SeqCst), 6);
    assert_eq!(app.pending_action_count(), 1);
    app.debug_command(ResumeProcessing).await.unwrap();
    assert_eq!(app.state().0, [0, 6, 15, 24]);
}
