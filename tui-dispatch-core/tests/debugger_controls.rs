//! PLAN 13: processing pause queues completions; stepping consumes exactly one action.
//! Proposed restore policy discards pending actions and invalidates running work.
#![cfg(all(feature = "testing-time", feature = "debug", feature = "tasks"))]

#[derive(Clone, Debug, PartialEq, Eq)]
enum TestAction {
    Add(i32),
    Fetch,
    Loaded(i32),
}
impl tui_dispatch_core::Action for TestAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Add(_) => "Add",
            Self::Fetch => "Fetch",
            Self::Loaded(_) => "Loaded",
        }
    }
}
#[derive(Default)]
struct State {
    count: i32,
}
fn reduce(state: &mut State, action: TestAction) -> tui_dispatch_core::ReducerResult {
    match action {
        TestAction::Add(n) => state.count += n,
        TestAction::Loaded(n) => state.count = n,
        _ => return tui_dispatch_core::ReducerResult::unchanged(),
    }
    tui_dispatch_core::ReducerResult::changed()
}
use tui_dispatch_core::runtime::{ProcessingCommand as DebugCommand, RestorePolicy};
use tui_dispatch_core::{
    testing::RuntimeTestHarness, Middleware, ReducerResult, Runtime, StoreWithMiddleware,
};

#[tokio::test]
async fn pause_step_and_resume_have_explicit_queue_semantics() {
    let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
    let mut runtime = Runtime::new(State::default(), reduce);
    runtime.tasks().spawn("fetch", async move {
        TestAction::Loaded(completion_rx.await.unwrap())
    });
    let mut app = RuntimeTestHarness::from_runtime(runtime);
    app.debug_command(DebugCommand::PauseProcessing)
        .await
        .unwrap();
    app.enqueue(TestAction::Add(1));
    completion_tx.send(10).unwrap();
    app.run_until_idle().await;
    assert_eq!(app.state().count, 0);
    assert_eq!(app.active_task_count(), 0);
    assert_eq!(app.pending_action_count(), 2);
    app.debug_command(DebugCommand::Step).await.unwrap();
    assert_eq!(app.state().count, 1);
    assert_eq!(app.pending_action_count(), 1);
    app.debug_command(DebugCommand::ResumeProcessing)
        .await
        .unwrap();
    app.run_until_idle().await;
    assert_eq!(app.state().count, 10);
    assert_eq!(
        app.take_actions(),
        [TestAction::Add(1), TestAction::Loaded(10)]
    );
}

#[derive(Debug)]
enum Effect {
    Fetch,
}

fn reduce_with_effects(state: &mut State, action: TestAction) -> ReducerResult<Effect> {
    match action {
        TestAction::Fetch => ReducerResult::effect(Effect::Fetch),
        TestAction::Add(amount) => {
            state.count += amount;
            ReducerResult::changed()
        }
        TestAction::Loaded(count) => {
            state.count = count;
            ReducerResult::changed()
        }
    }
}

struct InjectAfterFetch;

impl Middleware<State, TestAction> for InjectAfterFetch {
    fn before(&mut self, _: &TestAction, _: &State) -> bool {
        true
    }

    fn after(&mut self, action: &TestAction, _: bool, _: &State) -> Vec<TestAction> {
        if matches!(action, TestAction::Fetch) {
            vec![TestAction::Add(1)]
        } else {
            vec![]
        }
    }
}

#[tokio::test]
async fn step_finishes_the_dispatch_transaction_but_queues_its_async_completion() {
    let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
    let mut completion_rx = Some(completion_rx);
    let store = StoreWithMiddleware::new(State::default(), reduce_with_effects, InjectAfterFetch);
    let mut app = RuntimeTestHarness::from_runtime(Runtime::from_store(store)).with_effect_handler(
        move |Effect::Fetch, ctx| {
            let completion = completion_rx.take().expect("effect executes exactly once");
            ctx.tasks().spawn("fetch", async move {
                TestAction::Loaded(completion.await.unwrap())
            });
        },
    );
    app.debug_command(DebugCommand::PauseProcessing)
        .await
        .unwrap();
    app.enqueue(TestAction::Fetch);
    app.run_until_idle().await;
    assert_eq!(app.state().count, 0);
    assert_eq!(app.active_task_count(), 0);
    app.debug_command(DebugCommand::Step).await.unwrap();
    assert_eq!(
        app.state().count,
        1,
        "step includes synchronous middleware injections"
    );
    assert_eq!(app.active_task_count(), 1, "step executes emitted effects");
    assert_eq!(app.pending_action_count(), 0);
    completion_tx.send(10).unwrap();
    app.run_until_idle().await;
    assert_eq!(app.state().count, 1, "step must leave processing paused");
    assert_eq!(app.active_task_count(), 0);
    assert_eq!(app.pending_action_count(), 1);
    app.debug_command(DebugCommand::Step).await.unwrap();
    assert_eq!(app.state().count, 10);
    assert_eq!(app.pending_action_count(), 0);
}

#[tokio::test]
async fn injection_uses_the_reducer_and_restoration_discards_old_work() {
    let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
    let mut runtime = Runtime::new(State::default(), reduce);
    runtime.tasks().spawn("old-fetch", async move {
        TestAction::Loaded(completion_rx.await.unwrap())
    });
    let mut app = RuntimeTestHarness::from_runtime(runtime);
    app.debug_command(DebugCommand::Inject(TestAction::Add(4)))
        .await
        .unwrap();
    app.run_until_idle().await;
    assert_eq!(app.state().count, 4);
    assert_eq!(app.take_actions(), [TestAction::Add(4)]);
    assert_eq!(app.active_task_count(), 1);
    app.debug_command(DebugCommand::PauseProcessing)
        .await
        .unwrap();
    app.enqueue(TestAction::Loaded(99));
    app.debug_command(DebugCommand::Restore {
        state: State { count: 2 },
        policy: RestorePolicy::DiscardPendingAndCancelTasks,
    })
    .await
    .unwrap();
    app.debug_command(DebugCommand::ResumeProcessing)
        .await
        .unwrap();
    app.run_until_idle().await;
    assert_eq!(app.state().count, 2);
    assert_eq!(app.pending_action_count(), 0);
    assert_eq!(app.active_task_count(), 0);
    assert!(
        completion_tx.send(99).is_err(),
        "restoring must cancel the in-flight task, not merely hide its registration"
    );
}

#[tokio::test]
async fn an_empty_step_does_not_grant_credit_to_a_future_action() {
    let mut app = RuntimeTestHarness::from_runtime(Runtime::new(State::default(), reduce));
    app.debug_command(DebugCommand::Step).await.unwrap();
    app.enqueue(TestAction::Add(3));
    app.run_until_idle().await;
    assert_eq!(app.state().count, 0);
    assert_eq!(app.pending_action_count(), 1);
    app.debug_command(DebugCommand::Step).await.unwrap();
    assert_eq!(app.state().count, 3);
}

#[tokio::test]
async fn restore_disconnects_old_producers_and_accepts_new_work() {
    let mut app = RuntimeTestHarness::from_runtime(Runtime::new(State::default(), reduce));
    let stale = app.runtime_mut().action_tx();
    app.enqueue(TestAction::Add(99));
    app.debug_command(DebugCommand::Restore {
        state: State { count: 2 },
        policy: RestorePolicy::DiscardPendingAndCancelTasks,
    })
    .await
    .unwrap();
    assert!(stale.try_send(TestAction::Add(99)).is_err());
    app.runtime_mut()
        .tasks()
        .spawn("new", async { TestAction::Add(5) });
    app.run_until_idle().await;
    assert_eq!(app.state().count, 7);
    assert_eq!(app.take_actions(), [TestAction::Add(5)]);
}

#[cfg(feature = "subscriptions")]
#[tokio::test]
async fn restoration_drops_subscriptions_and_their_pending_emissions() {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut runtime = Runtime::new(State::default(), reduce);
    runtime.subscriptions().stream(
        "old",
        tokio_stream::wrappers::UnboundedReceiverStream::new(rx),
    );
    let mut app = RuntimeTestHarness::from_runtime(runtime);
    app.debug_command(DebugCommand::PauseProcessing)
        .await
        .unwrap();
    tx.send(TestAction::Add(99)).unwrap();
    app.run_until_idle().await;
    assert_eq!(app.pending_action_count(), 1);
    app.debug_command(DebugCommand::Restore {
        state: State { count: 2 },
        policy: RestorePolicy::DiscardPendingAndCancelTasks,
    })
    .await
    .unwrap();
    assert!(tx.is_closed());
    assert_eq!(app.pending_action_count(), 0);
    app.debug_command(DebugCommand::ResumeProcessing)
        .await
        .unwrap();
    app.runtime_mut()
        .subscriptions()
        .stream("new", tokio_stream::iter([TestAction::Add(3)]));
    app.run_until_idle().await;
    assert_eq!(app.state().count, 5);
}

#[tokio::test]
async fn unsupported_restore_preserves_pending_work() {
    struct CustomStore(tui_dispatch_core::Store<State, TestAction>);
    impl tui_dispatch_core::RuntimeStore<State, TestAction> for CustomStore {
        fn state(&self) -> &State {
            self.0.state()
        }
        fn dispatch(&mut self, action: TestAction) -> ReducerResult {
            self.0.dispatch(action)
        }
    }
    let runtime = Runtime::from_store(CustomStore(tui_dispatch_core::Store::new(
        State::default(),
        reduce,
    )));
    let mut app = RuntimeTestHarness::from_runtime(runtime);
    app.enqueue(TestAction::Add(3));
    assert!(app
        .debug_command(DebugCommand::Restore {
            state: State { count: 99 },
            policy: RestorePolicy::DiscardPendingAndCancelTasks
        })
        .await
        .is_err());
    assert_eq!(app.state().count, 0);
    assert_eq!(app.pending_action_count(), 1);
    app.run_until_idle().await;
    assert_eq!(app.state().count, 3);
}
