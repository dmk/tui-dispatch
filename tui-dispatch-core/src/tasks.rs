//! Task manager for async operations
//!
//! Provides lifecycle management for async tasks with support for:
//! - Automatic cancellation when spawning with same key
//! - Debounced execution
//! - Manual cancellation
//!
//! # Example
//!
//! ```ignore
//! use tui_dispatch::tasks::{TaskManager, TaskKey};
//! use std::time::Duration;
//!
//! let (action_tx, mut action_rx) = tokio::sync::mpsc::unbounded_channel();
//! let mut tasks = TaskManager::new(action_tx);
//!
//! // Spawn a task - any existing task with same key is cancelled
//! tasks.spawn(TaskKey::new("fetch"), async {
//!     let data = fetch_data().await;
//!     Action::DidFetch(data)
//! });
//!
//! // Debounced task - waits before executing, resets on each call
//! tasks.debounce(TaskKey::new("search"), Duration::from_millis(200), async {
//!     let results = search(query).await;
//!     Action::DidSearch(results)
//! });
//!
//! // Cancel a specific task
//! tasks.cancel(&TaskKey::new("fetch"));
//!
//! // Cancel all tasks (e.g., on shutdown)
//! tasks.cancel_all();
//! ```

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};

use crate::{runtime::RuntimeAction, Action, RuntimeActionSender};

/// Identifies a task for cancellation and replacement.
///
/// Tasks with the same key are mutually exclusive - spawning a new task
/// with a key that's already running will cancel the existing task.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct TaskKey(String);

impl TaskKey {
    /// Create a new task key.
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// Get the key name.
    pub fn name(&self) -> &str {
        &self.0
    }
}

impl From<&'static str> for TaskKey {
    fn from(s: &'static str) -> Self {
        Self::new(s)
    }
}

impl From<String> for TaskKey {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// Handle for pausing/resuming a TaskManager.
///
/// This is a lightweight, cloneable handle that can be used to pause and resume
/// task action delivery without needing mutable access to the TaskManager.
/// Useful for debug layer integration.
#[derive(Clone)]
pub struct TaskPauseHandle<A> {
    paused: Arc<AtomicBool>,
    queued_actions: Arc<Mutex<Vec<RuntimeAction<A>>>>,
    action_tx: TaskSender<A>,
    bounded_pause: Option<watch::Sender<bool>>,
}

#[derive(Clone)]
enum TaskSender<A> {
    Standalone(mpsc::UnboundedSender<A>),
    Runtime(RuntimeActionSender<A>),
}

impl<A> TaskSender<A> {
    fn send(&self, completion: RuntimeAction<A>) {
        match self {
            Self::Standalone(tx) => {
                let _ = tx.send(completion.action);
            }
            Self::Runtime(tx) => tx.send_completion(completion),
        }
    }
}

impl<A> TaskPauseHandle<A> {
    /// Pause the task manager.
    ///
    /// When paused, completed tasks hold their actions. Bounded runtime tasks
    /// remain cancellable while holding their completion.
    pub fn pause(&self) {
        if let Some(pause) = &self.bounded_pause {
            pause.send_replace(true);
            return;
        }
        let _queue = self.queued_actions.lock().unwrap();
        self.paused.store(true, Ordering::SeqCst);
    }

    /// Resume the task manager and drain queued actions.
    ///
    /// Returns all actions queued by an unbounded manager. With a bounded
    /// runtime, waiting tasks deliver directly after resume.
    pub fn resume(&self) -> Vec<A> {
        if let Some(pause) = &self.bounded_pause {
            pause.send_replace(false);
            return Vec::new();
        }
        let mut queue = self.queued_actions.lock().unwrap();
        self.paused.store(false, Ordering::SeqCst);
        std::mem::take(&mut *queue)
            .into_iter()
            .map(|queued| queued.action)
            .collect()
    }

    /// Resume and send queued completions to their original action channel.
    /// Unlike manually re-enqueuing [`Self::resume`] results, this preserves tracing.
    pub fn resume_and_send(&self) {
        if let Some(pause) = &self.bounded_pause {
            pause.send_replace(false);
            return;
        }
        let mut queue = self.queued_actions.lock().unwrap();
        self.paused.store(false, Ordering::SeqCst);
        for queued in queue.drain(..) {
            self.action_tx.send(queued);
        }
    }

    /// Resume and send runtime completions with their original causal metadata.
    /// For a standalone task manager, return the completions for manual dispatch.
    #[cfg(feature = "debug")]
    pub fn resume_preserving_trace(&self) -> Vec<A> {
        self.resume_with_actions(Vec::new())
    }

    /// Resume after a debugger freeze, processing its queued actions first.
    ///
    /// Runtime-managed actions enter the root queue here, with completion
    /// metadata intact. With a bounded runtime, resume the waiting completions
    /// and return the supplied actions for the caller to admit. A standalone
    /// task manager returns the combined actions for manual dispatch.
    #[cfg(feature = "debug")]
    pub fn resume_with_actions(&self, mut actions: Vec<A>) -> Vec<A> {
        if let Some(pause) = &self.bounded_pause {
            pause.send_replace(false);
            return actions;
        }
        let mut queue = self.queued_actions.lock().unwrap();
        self.paused.store(false, Ordering::SeqCst);
        match &self.action_tx {
            TaskSender::Runtime(tx) => {
                for action in actions.drain(..) {
                    let _ = tx.try_send(action);
                }
                for queued in queue.drain(..) {
                    self.action_tx.send(queued);
                }
            }
            TaskSender::Standalone(_) => {
                actions.extend(queue.drain(..).map(|queued| queued.action))
            }
        }
        actions
    }

    /// Check if the task manager is paused.
    pub fn is_paused(&self) -> bool {
        self.bounded_pause.as_ref().map_or_else(
            || self.paused.load(Ordering::SeqCst),
            |pause| *pause.borrow(),
        )
    }
}

impl<A> TaskSender<A> {
    fn deliver_unbounded(
        &self,
        paused: &AtomicBool,
        queued_actions: &Mutex<Vec<RuntimeAction<A>>>,
        action: RuntimeAction<A>,
    ) {
        // Pause, resume/drain, and delivery share this lock. In particular,
        // a completion cannot enqueue behind a resume that already drained.
        let mut queue = queued_actions.lock().unwrap();
        if paused.load(Ordering::SeqCst) {
            queue.push(action);
        } else {
            self.send(action);
        }
    }
}

async fn deliver_bounded<A>(
    tx: RuntimeActionSender<A>,
    mut pause: watch::Receiver<bool>,
    action: RuntimeAction<A>,
) {
    loop {
        let paused = *pause.borrow_and_update();
        tokio::select! {
            biased;
            _ = tx.closed() => return,
            changed = pause.changed() => {
                if changed.is_err() { return; }
            }
            permit = tx.reserve(), if !paused => {
                let Ok(permit) = permit else { return; };
                // Commit within the same read lock that pause() must take for writing.
                let gate = pause.borrow();
                if !*gate {
                    permit.send(action);
                    return;
                }
            }
        }
    }
}

/// Manages async task lifecycle with automatic cancellation.
///
/// The task manager maintains a registry of running tasks by key.
/// When a new task is spawned with a key that already exists,
/// the existing task is automatically cancelled before the new one starts.
///
/// Supports pausing completion delivery. With a bounded runtime, each task
/// holds its own completion while waiting for resume or queue capacity.
///
/// # Type Parameters
///
/// - `A`: The action type that tasks produce
pub struct TaskManager<A> {
    pub(crate) spawner: crate::work::WorkSpawner,
    tasks: HashMap<TaskKey, AbortHandle>,
    action_tx: TaskSender<A>,
    #[cfg(test)]
    before_delivery: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    /// Whether the task manager is paused (actions are queued instead of sent)
    paused: Arc<AtomicBool>,
    /// Actions queued while paused
    queued_actions: Arc<Mutex<Vec<RuntimeAction<A>>>>,
    bounded_pause: Option<watch::Sender<bool>>,
    #[cfg(feature = "debug")]
    effect_trace: Option<crate::observe::EffectTrace>,
}

impl<A> TaskManager<A>
where
    A: Action,
{
    /// Create a new task manager.
    ///
    /// The `action_tx` channel is used to send actions back to the main loop
    /// when tasks complete.
    pub fn new(action_tx: mpsc::UnboundedSender<A>) -> Self {
        Self::with_sender(TaskSender::Standalone(action_tx))
    }

    pub(crate) fn for_runtime(action_tx: RuntimeActionSender<A>) -> Self {
        Self::with_sender(TaskSender::Runtime(action_tx))
    }

    fn with_sender(action_tx: TaskSender<A>) -> Self {
        let bounded_pause = matches!(&action_tx, TaskSender::Runtime(tx) if tx.is_bounded())
            .then(|| watch::channel(false).0);
        Self {
            tasks: HashMap::new(),
            action_tx,
            spawner: crate::work::WorkSpawner::default(),
            #[cfg(test)]
            before_delivery: None,
            paused: Arc::new(AtomicBool::new(false)),
            queued_actions: Arc::new(Mutex::new(Vec::new())),
            bounded_pause,
            #[cfg(feature = "debug")]
            effect_trace: None,
        }
    }

    /// Pause the task manager.
    ///
    /// In-flight tasks continue to completion and hold their results.
    pub fn pause(&self) {
        self.pause_handle().pause();
    }

    /// Resume the task manager and drain queued actions.
    ///
    /// Returns queued actions from an unbounded manager for manual dispatch.
    /// Waiting bounded tasks deliver directly after resume.
    pub fn resume(&self) -> Vec<A> {
        self.pause_handle().resume()
    }

    /// Resume and deliver queued completions, preserving causal metadata.
    pub fn resume_and_send(&self) {
        self.pause_handle().resume_and_send();
    }

    #[cfg(feature = "debug")]
    pub(crate) fn set_effect_trace(&mut self, trace: Option<crate::observe::EffectTrace>) {
        self.effect_trace = trace;
    }

    #[cfg(feature = "debug")]
    fn trace_task(&self, key: &TaskKey) -> Option<crate::observe::TaskTrace> {
        let effect = self.effect_trace.as_ref()?;
        let id = effect.observer.task_started(effect.id, key.name())?;
        Some(crate::observe::TaskTrace {
            id,
            observer: effect.observer.clone(),
        })
    }

    /// Check if the task manager is paused.
    pub fn is_paused(&self) -> bool {
        self.bounded_pause.as_ref().map_or_else(
            || self.paused.load(Ordering::SeqCst),
            |pause| *pause.borrow(),
        )
    }

    /// Get a pause handle for this task manager.
    ///
    /// The handle can be used to pause/resume the task manager from elsewhere
    /// (e.g., from a debug layer) without needing mutable access.
    pub fn pause_handle(&self) -> TaskPauseHandle<A> {
        TaskPauseHandle {
            paused: self.paused.clone(),
            queued_actions: self.queued_actions.clone(),
            action_tx: self.action_tx.clone(),
            bounded_pause: self.bounded_pause.clone(),
        }
    }

    /// Remove finished tasks from the registry.
    ///
    /// This is called automatically by `spawn`, `is_running`, `len`, etc.
    /// You typically don't need to call this directly.
    pub fn cleanup(&mut self) {
        self.tasks.retain(|_, handle| !handle.is_finished());
    }

    /// Spawn a task, cancelling any existing task with the same key.
    ///
    /// The future should return an action that will be sent to the action channel
    /// when the task completes. If the task is cancelled before completion,
    /// no action is sent.
    ///
    /// # Example
    ///
    /// ```ignore
    /// tasks.spawn(TaskKey::new("weather"), async move {
    ///     match api::fetch_weather(lat, lon).await {
    ///         Ok(data) => Action::WeatherDidLoad(data),
    ///         Err(e) => Action::WeatherDidError(e.to_string()),
    ///     }
    /// });
    /// ```
    pub fn spawn<F>(&mut self, key: impl Into<TaskKey>, future: F) -> &mut Self
    where
        F: Future<Output = A> + Send + 'static,
    {
        self.spawn_inner(key.into(), future)
    }

    fn spawn_inner<F>(&mut self, key: TaskKey, future: F) -> &mut Self
    where
        F: Future<Output = A> + Send + 'static,
    {
        self.cleanup();
        self.cancel(&key);
        #[cfg(feature = "debug")]
        let parent = self.trace_task(&key);
        let delivery = self.pause_handle();
        #[cfg(test)]
        let before_delivery = self.before_delivery.clone().map(|hook| {
            let delivery = delivery.clone();
            move || hook(delivery.is_paused())
        });
        let completion = move |action| {
            #[cfg(test)]
            if let Some(hook) = before_delivery {
                hook();
            }
            RuntimeAction {
                action,
                #[cfg(feature = "debug")]
                parent,
            }
        };
        let TaskPauseHandle {
            action_tx,
            bounded_pause,
            paused,
            queued_actions,
        } = delivery;
        let handle: JoinHandle<()> = match (action_tx, bounded_pause) {
            (TaskSender::Runtime(tx), Some(pause)) => {
                let pause = pause.subscribe();
                self.spawner.spawn(async move {
                    let action = completion(future.await);
                    deliver_bounded(tx, pause, action).await;
                })
            }
            (action_tx, _) => self.spawner.spawn(async move {
                let action = completion(future.await);
                action_tx.deliver_unbounded(&paused, &queued_actions, action);
            }),
        };
        self.tasks.insert(key, handle.abort_handle());
        self
    }

    /// Spawn a task with debounce - waits for duration before executing.
    ///
    /// If called again with the same key before the duration expires,
    /// the previous task is cancelled and the timer resets.
    ///
    /// Useful for search-as-you-type, auto-save, and similar patterns.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Only executes if no new input for 200ms
    /// tasks.debounce(TaskKey::new("search"), Duration::from_millis(200), async move {
    ///     let results = backend.search(&query).await;
    ///     Action::DidSearch(results)
    /// });
    /// ```
    pub fn debounce<F>(
        &mut self,
        key: impl Into<TaskKey>,
        duration: Duration,
        future: F,
    ) -> &mut Self
    where
        F: Future<Output = A> + Send + 'static,
    {
        self.spawn_inner(key.into(), async move {
            tokio::time::sleep(duration).await;
            future.await
        })
    }

    /// Cancel a task by key.
    ///
    /// If no task exists with the given key, this is a no-op.
    pub fn cancel(&mut self, key: &TaskKey) {
        if let Some(handle) = self.tasks.remove(key) {
            handle.abort();
        }
    }

    /// Cancel all running tasks.
    ///
    /// Useful for cleanup on shutdown.
    pub fn cancel_all(&mut self) {
        #[cfg(feature = "debug")]
        self.set_effect_trace(None);
        for (_, handle) in self.tasks.drain() {
            handle.abort();
        }
    }

    /// Check if a task with the given key is currently running.
    ///
    /// Returns `false` if the task has finished or was never started.
    pub fn is_running(&self, key: &TaskKey) -> bool {
        self.tasks
            .get(key)
            .map(|handle| !handle.is_finished())
            .unwrap_or(false)
    }

    /// Get the number of currently running tasks.
    ///
    /// This counts only tasks that haven't finished yet.
    pub fn len(&self) -> usize {
        self.tasks
            .values()
            .filter(|handle| !handle.is_finished())
            .count()
    }

    /// Check if there are no running tasks.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Get the keys of all currently running tasks.
    ///
    /// Only includes tasks that haven't finished yet.
    pub fn running_keys(&self) -> impl Iterator<Item = &TaskKey> {
        self.tasks
            .iter()
            .filter(|(_, handle)| !handle.is_finished())
            .map(|(key, _)| key)
    }
}

impl<A> Drop for TaskManager<A> {
    fn drop(&mut self) {
        // Abort all running tasks on drop
        for (_, handle) in self.tasks.drain() {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Clone, Debug, PartialEq)]
    enum TestAction {
        Done(usize),
    }

    impl Action for TestAction {
        fn name(&self) -> &'static str {
            "Done"
        }
    }

    #[test]
    fn test_task_key() {
        let k1 = TaskKey::new("test");
        let k2 = TaskKey::from("test");
        let k3: TaskKey = "test".into();

        assert_eq!(k1, k2);
        assert_eq!(k2, k3);
        assert_eq!(k1.name(), "test");
    }

    async fn resume_during_completion(debounce: bool) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut tasks = TaskManager::new(tx);
        let pause = tasks.pause_handle();
        pause.pause();
        let (observed_tx, observed_rx) = tokio::sync::oneshot::channel();
        let observed_tx = Mutex::new(Some(observed_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        tasks.before_delivery = Some(Arc::new(move |paused| {
            observed_tx
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .send(paused)
                .unwrap();
            // Hold completion between observing pause and attempting delivery.
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        }));
        if debounce {
            tasks.debounce("race", Duration::ZERO, async { TestAction::Done(42) });
        } else {
            tasks.spawn("race", async { TestAction::Done(42) });
        }
        assert!(tokio::time::timeout(Duration::from_secs(2), observed_rx)
            .await
            .unwrap()
            .unwrap());
        assert!(pause.resume().is_empty());
        release_tx.send(()).unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap(),
            Some(TestAction::Done(42))
        );
        assert!(pause.resume().is_empty());
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn spawn_completion_rechecks_pause_after_resume() {
        resume_during_completion(false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn debounce_completion_rechecks_pause_after_resume() {
        resume_during_completion(true).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_spawn_sends_action() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut tasks = TaskManager::new(tx);

        tasks.spawn("test", async { TestAction::Done(42) });

        let action = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("timeout")
            .expect("channel closed");

        assert!(matches!(action, TestAction::Done(42)));
    }

    #[tokio::test(start_paused = true)]
    async fn test_spawn_cancels_previous() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut tasks = TaskManager::new(tx);

        let counter = Arc::new(AtomicUsize::new(0));

        // Spawn first task that takes a while
        let c1 = counter.clone();
        tasks.spawn("test", async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            c1.fetch_add(1, Ordering::SeqCst);
            TestAction::Done(1)
        });

        // Immediately spawn second task with same key
        let c2 = counter.clone();
        tasks.spawn("test", async move {
            c2.fetch_add(10, Ordering::SeqCst);
            TestAction::Done(2)
        });

        // Only second task should complete
        let action = tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .expect("timeout")
            .expect("channel closed");

        assert!(matches!(action, TestAction::Done(2)));
        assert_eq!(counter.load(Ordering::SeqCst), 10);
    }

    #[tokio::test(start_paused = true)]
    async fn test_debounce() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut tasks = TaskManager::new(tx);

        tasks.debounce("test", Duration::from_millis(50), async {
            TestAction::Done(1)
        });

        // Should not receive yet
        let result = tokio::time::timeout(Duration::from_millis(30), rx.recv()).await;
        assert!(result.is_err());

        // Should receive after debounce period
        let action = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("timeout")
            .expect("channel closed");

        assert!(matches!(action, TestAction::Done(1)));
    }

    #[tokio::test(start_paused = true)]
    async fn test_debounce_resets() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut tasks = TaskManager::new(tx);

        // First debounce
        tasks.debounce("test", Duration::from_millis(50), async {
            TestAction::Done(1)
        });

        // Wait a bit, then debounce again (should reset timer)
        tokio::time::sleep(Duration::from_millis(30)).await;
        tasks.debounce("test", Duration::from_millis(50), async {
            TestAction::Done(2)
        });

        // Should not receive first task
        let action = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("timeout")
            .expect("channel closed");

        // Should only get second task
        assert!(matches!(action, TestAction::Done(2)));
    }

    #[tokio::test(start_paused = true)]
    async fn test_cancel() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut tasks = TaskManager::new(tx);

        tasks.spawn("test", async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            TestAction::Done(1)
        });

        assert!(tasks.is_running(&TaskKey::new("test")));

        tasks.cancel(&TaskKey::new("test"));

        assert!(!tasks.is_running(&TaskKey::new("test")));

        // Should not receive action
        let result = tokio::time::timeout(Duration::from_millis(150), rx.recv()).await;
        assert!(result.is_err() || result.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_cancel_all() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut tasks = TaskManager::new(tx);

        tasks.spawn("a", async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            TestAction::Done(1)
        });
        tasks.spawn("b", async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            TestAction::Done(2)
        });

        assert_eq!(tasks.len(), 2);

        tasks.cancel_all();

        assert!(tasks.is_empty());
    }

    #[test]
    fn test_running_keys() {
        let (tx, _rx) = mpsc::unbounded_channel::<TestAction>();
        let tasks = TaskManager::new(tx);

        // Can't spawn without runtime, but can test the structure
        assert!(tasks.is_empty());
        assert_eq!(tasks.len(), 0);
    }

    #[test]
    fn test_pause_handle_basic() {
        let (tx, _rx) = mpsc::unbounded_channel::<TestAction>();
        let tasks = TaskManager::new(tx);
        let handle = tasks.pause_handle();

        assert!(!handle.is_paused());

        handle.pause();
        assert!(handle.is_paused());

        let queued = handle.resume();
        assert!(!handle.is_paused());
        assert!(queued.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn test_pause_queues_actions() {
        let (tx, mut rx) = mpsc::unbounded_channel::<TestAction>();
        let mut tasks = TaskManager::new(tx);
        let handle = tasks.pause_handle();

        // Pause before spawning
        handle.pause();

        // Spawn a task that completes immediately
        tasks.spawn("test", async { TestAction::Done(42) });

        // Wait a bit for the task to complete
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Channel should be empty (action was queued, not sent)
        assert!(rx.try_recv().is_err());

        // Resume and get queued actions
        let queued = handle.resume();
        assert_eq!(queued.len(), 1);
        assert!(matches!(queued[0], TestAction::Done(42)));
    }

    #[tokio::test]
    async fn test_pause_handle_clone() {
        let (tx, _rx) = mpsc::unbounded_channel::<TestAction>();
        let tasks = TaskManager::new(tx);
        let handle1 = tasks.pause_handle();
        let handle2 = handle1.clone();

        // Both handles share the same state
        handle1.pause();
        assert!(handle2.is_paused());

        handle2.resume();
        assert!(!handle1.is_paused());
    }

    #[tokio::test(start_paused = true)]
    async fn test_finished_tasks_cleaned_up() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut tasks = TaskManager::new(tx);

        // Spawn a task that completes immediately
        tasks.spawn("fast", async { TestAction::Done(1) });

        // Wait for it to complete
        let _ = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("timeout");

        // is_running should return false for completed task
        assert!(!tasks.is_running(&TaskKey::new("fast")));

        // len() should not count finished tasks
        assert_eq!(tasks.len(), 0);

        // Spawning a new task should trigger cleanup
        tasks.spawn("another", async { TestAction::Done(2) });

        // Old task should be removed from internal map after cleanup
        // (verified by the fact that len() now counts only the new task)
        // Wait for new task to complete
        let _ = tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .expect("timeout");

        assert_eq!(tasks.len(), 0);
    }

    #[tokio::test]
    async fn test_is_running_accurate_for_long_task() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (release, wait) = tokio::sync::oneshot::channel();
        let mut tasks = TaskManager::new(tx);

        tasks.spawn("slow", async move {
            wait.await.unwrap();
            TestAction::Done(1)
        });

        assert!(tasks.is_running(&TaskKey::new("slow")));
        assert_eq!(tasks.len(), 1);

        release.send(()).unwrap();
        let completion = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("task did not complete");
        assert!(matches!(completion, Some(TestAction::Done(1))));

        assert!(!tasks.is_running(&TaskKey::new("slow")));
        assert_eq!(tasks.len(), 0);
    }
}
