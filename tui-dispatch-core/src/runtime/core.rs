//! Core runtime helpers for tui-dispatch apps.
//!
//! These helpers wrap the common event/action/render loop while keeping
//! the same behavior as the manual wiring shown in the examples.

use std::marker::PhantomData;
use std::time::Duration;
use std::{fmt, io};

use ratatui::backend::Backend;
use ratatui::layout::Rect;
use ratatui::{Frame, Terminal};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::SendError;
use tokio_util::sync::CancellationToken;

#[cfg(any(feature = "subscriptions", feature = "tasks"))]
use crate::action_channel::ActionPermit;
use crate::action_channel::{ActionChannel, ActionReceiver, ActionSendError, ActionSender};
use crate::bus::{process_raw_event, spawn_event_poller, EventOutcome, RawEvent};
use crate::event::EventKind;
use crate::store::{
    DispatchError, Middleware, NoEffect, Reducer, ReducerResult, Store, StoreWithMiddleware,
};
use crate::Action;

#[cfg(feature = "subscriptions")]
use crate::subscriptions::Subscriptions;
#[cfg(feature = "tasks")]
use crate::tasks::TaskManager;

type EventSourceFactory =
    dyn FnMut(mpsc::UnboundedSender<RawEvent>, CancellationToken) -> tokio::task::JoinHandle<()>;

/// Policy for replacing runtime state at a debugger boundary.
#[cfg(feature = "debug")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RestorePolicy {
    /// Drop queued actions and cancel tasks and subscriptions. Raw events still
    /// in the input channel are routed against the restored state. Existing
    /// action senders become disconnected; obtain a fresh sender after restoring.
    DiscardPendingAndCancelTasks,
}

/// Typed processing controls, applied between complete dispatch transactions.
#[cfg(feature = "debug")]
#[derive(Debug, Clone)]
pub enum ProcessingCommand<S, A> {
    PauseProcessing,
    ResumeProcessing,
    /// Permit one queued root dispatch (including middleware and effects).
    /// An empty queue consumes the request immediately.
    Step,
    Inject(A),
    Restore {
        state: S,
        policy: RestorePolicy,
    },
}

/// Configuration for the event poller.
#[derive(Debug, Clone, Copy)]
pub struct PollerConfig {
    /// Timeout passed to each `crossterm::event::poll` call.
    pub poll_timeout: Duration,
    /// Sleep between poll cycles.
    pub loop_sleep: Duration,
}

impl Default for PollerConfig {
    fn default() -> Self {
        Self {
            poll_timeout: Duration::from_millis(10),
            loop_sleep: Duration::from_millis(16),
        }
    }
}

/// Context passed to render closures.
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct RenderContext {
    /// Whether a debug overlay or remote processing pause owns app input focus.
    pub debug_enabled: bool,
}

impl RenderContext {
    /// Create a render context with the current debug-overlay state.
    pub const fn new(debug_enabled: bool) -> Self {
        Self { debug_enabled }
    }

    /// Whether the app should treat input focus as active.
    pub fn is_focused(self) -> bool {
        !self.debug_enabled
    }
}

/// Policy applied by runtimes when `try_dispatch` returns a [`DispatchError`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum DispatchErrorPolicy {
    /// Keep running without forcing a render.
    Continue,
    /// Keep running and force a render pass.
    ///
    /// The runtime does not persist or log the error automatically;
    /// capture visibility in your error handler closure if needed.
    Render,
    /// Stop the runtime loop gracefully.
    #[default]
    Stop,
}

fn apply_dispatch_error_policy(
    handler: &mut dyn FnMut(&DispatchError) -> DispatchErrorPolicy,
    error: DispatchError,
    should_render: &mut bool,
) -> bool {
    match handler(&error) {
        DispatchErrorPolicy::Continue => false,
        DispatchErrorPolicy::Render => {
            *should_render = true;
            false
        }
        DispatchErrorPolicy::Stop => true,
    }
}

#[cfg(feature = "debug")]
pub trait DebugAdapter<S, A>: 'static {
    fn render(
        &mut self,
        frame: &mut Frame,
        state: &S,
        render_ctx: RenderContext,
        render_fn: &mut dyn FnMut(&mut Frame, Rect, &S, RenderContext),
    );

    fn handle_event(
        &mut self,
        event: &EventKind,
        state: &S,
        action_tx: &RuntimeActionSender<A>,
    ) -> Option<bool>;

    /// Return actions for the runtime to admit using its event delivery policy.
    fn handle_event_outcome(
        &mut self,
        event: &EventKind,
        state: &S,
        action_tx: &RuntimeActionSender<A>,
    ) -> Option<EventOutcome<A>> {
        self.handle_event(event, state, action_tx)
            .map(|needs_render| EventOutcome {
                actions: Vec::new(),
                needs_render,
            })
    }

    fn log_action(&mut self, action: &A);
    fn is_enabled(&self) -> bool;

    /// Optional out-of-band debugger wakeups, including while actions are paused.
    fn control_notify(&self) -> Option<std::sync::Arc<tokio::sync::Notify>> {
        None
    }

    /// Apply pending debugger requests at a dispatch boundary. Return true to redraw.
    fn process_controls(&mut self, _action_tx: &RuntimeActionSender<A>) -> bool {
        false
    }

    /// Drain typed runtime requests from an optional debugger transport.
    fn take_processing_command(&mut self) -> Option<ProcessingCommand<S, A>> {
        None
    }

    /// Report the result of the last transport request at its runtime boundary.
    fn processing_command_applied(&mut self, _result: Result<(), &'static str>) {}

    /// Drop adapter-local pending input after successful restoration.
    fn discard_pending(&mut self) {}

    /// Refresh async manager handles after restoration invalidates old work.
    #[cfg(feature = "tasks")]
    fn reset_task_manager(&mut self, _tasks: &TaskManager<A>) {}
    #[cfg(feature = "subscriptions")]
    fn reset_subscriptions(&mut self, _subscriptions: &Subscriptions<A>) {}

    /// Keep root actions queued while debugger processing is paused.
    fn processing_paused(&self) -> bool {
        false
    }

    #[cfg(feature = "tasks")]
    fn with_task_manager(self, _tasks: &TaskManager<A>) -> Self
    where
        Self: Sized,
    {
        self
    }

    #[cfg(feature = "subscriptions")]
    fn with_subscriptions(self, _subscriptions: &Subscriptions<A>) -> Self
    where
        Self: Sized,
    {
        self
    }
}

pub(crate) fn draw_frame<S: 'static, A, B, F>(
    shell: &mut RuntimeShell<S, A>,
    state: &S,
    terminal: &mut Terminal<B>,
    mut render: F,
) -> io::Result<()>
where
    A: Action,
    B: Backend,
    B::Error: Send + Sync + 'static,
    F: FnMut(&mut Frame, Rect, &S, RenderContext),
{
    let render_ctx = shell.render_ctx();
    terminal
        .draw(|frame| {
            #[cfg(feature = "debug")]
            if let Some(debug) = shell.debug.as_mut() {
                let mut rf =
                    |f: &mut Frame, area: Rect, s: &S, ctx: RenderContext| render(f, area, s, ctx);
                debug.render(frame, state, render_ctx, &mut rf);
            } else {
                render(frame, frame.area(), state, render_ctx);
            }
            #[cfg(not(feature = "debug"))]
            {
                render(frame, frame.area(), state, render_ctx);
            }
        })
        .map_err(io::Error::other)?;
    shell.should_render = false;
    Ok(())
}

pub(crate) struct RuntimeAction<A> {
    pub(crate) action: A,
    #[cfg(feature = "debug")]
    pub(crate) parent: Option<crate::observe::TaskTrace>,
}

/// Cloneable sender for the runtime's root action queue.
///
/// External actions and task completions enter the same FIFO. Clones become
/// disconnected if the runtime is dropped, debugger restoration replaces
/// the queue, or a run with configured capacity ends.
pub struct RuntimeActionSender<A>(ActionSender<RuntimeAction<A>>);

impl<A> fmt::Debug for RuntimeActionSender<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeActionSender")
            .field("bounded", &self.is_bounded())
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl<A> Clone for RuntimeActionSender<A> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<A> RuntimeActionSender<A> {
    /// Enqueue without waiting. Returns the action on a full or closed queue.
    pub fn try_send(&self, action: A) -> Result<(), ActionSendError<A>> {
        self.0
            .try_send(RuntimeAction::plain(action))
            .map_err(|error| match error {
                ActionSendError::Full(root) => ActionSendError::Full(root.action),
                ActionSendError::Closed(root) => ActionSendError::Closed(root.action),
            })
    }

    /// Enqueue, waiting for capacity if needed. Use from a separate producer task.
    /// If the receiver closes, the error contains the original action.
    /// Cancelling this future drops the unsent action.
    pub async fn send(&self, action: A) -> Result<(), SendError<A>> {
        self.0
            .send(RuntimeAction::plain(action))
            .await
            .map_err(|error| SendError(error.0.action))
    }

    /// Enqueue, waiting for capacity if needed.
    #[deprecated(note = "use send(action).await instead")]
    pub async fn send_async(&self, action: A) -> Result<(), SendError<A>> {
        self.send(action).await
    }

    /// Whether the runtime has a fixed action capacity.
    pub fn is_bounded(&self) -> bool {
        matches!(self.0, ActionSender::Bounded(_))
    }

    #[cfg(any(feature = "subscriptions", feature = "tasks"))]
    pub(crate) async fn reserve(&self) -> Result<ActionPermit<'_, RuntimeAction<A>>, ()> {
        self.0.reserve().await
    }

    #[cfg(feature = "tasks")]
    pub(crate) fn send_completion(&self, action: RuntimeAction<A>) {
        debug_assert!(!self.is_bounded());
        let _ = self.0.try_send(action);
    }

    /// Check whether the receiver has disconnected.
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    /// Wait until the receiver disconnects.
    pub async fn closed(&self) {
        self.0.closed().await;
    }

    /// Check whether two senders feed the same runtime queue.
    pub fn same_channel(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }
}

impl<A> RuntimeAction<A> {
    pub(crate) fn plain(action: A) -> Self {
        Self {
            action,
            #[cfg(feature = "debug")]
            parent: None,
        }
    }
}

pub(crate) struct RuntimeShell<S, A: Action> {
    pub(crate) action_tx: RuntimeActionSender<A>,
    pub(crate) action_rx: ActionReceiver<RuntimeAction<A>>,
    event_action_prefix: usize,
    action_capacity: Option<usize>,
    event_send_error: Option<Box<dyn FnMut(ActionSendError<A>)>>,
    pub(crate) poller_config: PollerConfig,
    event_source: Option<Box<EventSourceFactory>>,
    #[cfg(test)]
    poller_probe: Option<mpsc::UnboundedSender<(CancellationToken, tokio::task::AbortHandle)>>,
    #[cfg(feature = "debug")]
    pub(crate) debug: Option<Box<dyn DebugAdapter<S, A>>>,
    pub(crate) dispatch_error_handler: Box<dyn FnMut(&DispatchError) -> DispatchErrorPolicy>,
    pub(crate) should_render: bool,
    #[cfg(feature = "debug")]
    processing_paused: bool,
    #[cfg(feature = "debug")]
    step_pending: bool,
    _state: PhantomData<S>,
}

impl<S: 'static, A: Action> RuntimeShell<S, A> {
    pub(crate) fn new() -> Self {
        let (action_tx, action_rx) = ActionChannel::unbounded();
        Self {
            action_tx: RuntimeActionSender(action_tx),
            action_rx,
            event_action_prefix: 0,
            action_capacity: None,
            event_send_error: None,
            poller_config: PollerConfig::default(),
            event_source: None,
            #[cfg(test)]
            poller_probe: None,
            #[cfg(feature = "debug")]
            debug: None,
            dispatch_error_handler: Box::new(|_| DispatchErrorPolicy::Stop),
            should_render: true,
            #[cfg(feature = "debug")]
            processing_paused: false,
            #[cfg(feature = "debug")]
            step_pending: false,
            _state: PhantomData,
        }
    }

    fn reset_action_queue(&mut self, capacity: Option<usize>) {
        let (tx, rx) = match capacity {
            Some(capacity) => ActionChannel::bounded(capacity),
            None => ActionChannel::unbounded(),
        };
        self.action_tx = RuntimeActionSender(tx);
        self.action_rx = rx;
        self.event_action_prefix = 0;
        self.action_capacity = capacity;
    }

    pub(crate) fn render_ctx(&self) -> RenderContext {
        RenderContext::new({
            #[cfg(feature = "debug")]
            {
                self.debug.as_ref().is_some_and(|d| d.is_enabled())
            }
            #[cfg(not(feature = "debug"))]
            {
                false
            }
        })
    }

    #[allow(unused_variables)]
    fn debug_intercept_event(&mut self, event: &EventKind, state: &S) -> Option<EventOutcome<A>> {
        #[cfg(feature = "debug")]
        if let Some(debug) = self.debug.as_mut() {
            return debug.handle_event_outcome(event, state, &self.action_tx);
        }
        None
    }

    #[allow(unused_variables)]
    pub(crate) fn debug_log_action(&mut self, action: &A) {
        #[cfg(feature = "debug")]
        if let Some(debug) = self.debug.as_mut() {
            debug.log_action(action);
        }
    }

    pub(crate) fn debug_notifications(&self) -> Option<std::sync::Arc<tokio::sync::Notify>> {
        #[cfg(feature = "debug")]
        if let Some(debug) = &self.debug {
            return debug.control_notify();
        }
        None
    }

    pub(crate) fn process_debug_controls(&mut self) {
        #[cfg(feature = "debug")]
        if let Some(debug) = &mut self.debug {
            self.should_render |= debug.process_controls(&self.action_tx);
        }
    }

    pub(crate) fn debug_processing_paused(&self) -> bool {
        #[cfg(feature = "debug")]
        {
            !self.step_pending
                && (self.processing_paused
                    || self
                        .debug
                        .as_ref()
                        .is_some_and(|debug| debug.processing_paused()))
        }
        #[cfg(not(feature = "debug"))]
        false
    }

    pub(crate) fn begin_action(&mut self) {
        self.event_action_prefix = self.event_action_prefix.saturating_sub(1);
        #[cfg(feature = "debug")]
        {
            self.step_pending = false;
        }
    }

    pub(super) async fn next_work(
        &mut self,
        events: &mut mpsc::UnboundedReceiver<RawEvent>,
        debug_notifications: &Option<std::sync::Arc<tokio::sync::Notify>>,
    ) -> RuntimeWork<A> {
        let paused = self.debug_processing_paused();
        // Keep debugger keys available during a pause. Once a step is granted,
        // dispatch its queued root before admitting input again.
        let can_route = paused || self.event_action_prefix == 0;
        #[cfg(feature = "debug")]
        let can_route = can_route && !self.step_pending;

        tokio::select! {
            _ = wait_debug_control(debug_notifications), if debug_notifications.is_some() => RuntimeWork::Control,
            Some(event) = events.recv(), if can_route => RuntimeWork::Event(event),
            Some(action) = self.action_rx.recv(), if !paused => RuntimeWork::Action(action),
            else => RuntimeWork::Closed,
        }
    }

    fn enqueue_outcome(&mut self, outcome: EventOutcome<A>) -> io::Result<()> {
        if outcome.needs_render {
            self.should_render = true;
        }
        for action in outcome.actions {
            if let Err(error) = self.action_tx.try_send(action) {
                if let Some(handler) = &mut self.event_send_error {
                    handler(error);
                } else {
                    let (kind, action) = match error {
                        ActionSendError::Full(action) => (io::ErrorKind::WouldBlock, action),
                        ActionSendError::Closed(action) => (io::ErrorKind::BrokenPipe, action),
                    };
                    return Err(io::Error::new(
                        kind,
                        format!("could not enqueue event action {}", action.name()),
                    ));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn spawn_poller(
        &mut self,
    ) -> (
        mpsc::UnboundedReceiver<RawEvent>,
        CancellationToken,
        tokio::task::JoinHandle<()>,
    ) {
        let (event_tx, event_rx) = mpsc::unbounded_channel::<RawEvent>();
        let cancel_token = CancellationToken::new();
        let handle = if let Some(source) = &mut self.event_source {
            source(event_tx, cancel_token.clone())
        } else {
            spawn_event_poller(
                event_tx,
                self.poller_config.poll_timeout,
                self.poller_config.loop_sleep,
                cancel_token.clone(),
            )
        };
        #[cfg(test)]
        if let Some(probe) = &self.poller_probe {
            let _ = probe.send((cancel_token.clone(), handle.abort_handle()));
        }
        (event_rx, cancel_token, handle)
    }

    pub(crate) fn apply_error_policy(&mut self, error: DispatchError) -> bool {
        apply_dispatch_error_policy(
            self.dispatch_error_handler.as_mut(),
            error,
            &mut self.should_render,
        )
    }

    pub(crate) fn process_event<FMap, R>(
        &mut self,
        raw_event: RawEvent,
        state: &S,
        map: FMap,
    ) -> io::Result<()>
    where
        FMap: FnOnce(&EventKind, &S) -> R,
        R: Into<EventOutcome<A>>,
    {
        let event = process_raw_event(raw_event);
        let outcome = if let Some(outcome) = self.debug_intercept_event(&event, state) {
            self.should_render = outcome.needs_render;
            outcome
        } else {
            map(&event, state).into()
        };
        let admission = self.enqueue_outcome(outcome);
        // Only this loop consumes actions. This FIFO prefix includes every root
        // admitted by this event, including actions sent by a debug interceptor.
        // Later sends cannot extend it, so a busy producer cannot hold up input
        // by keeping the queue nonempty.
        self.event_action_prefix = self.action_rx.len();
        admission
    }
}

pub(super) enum RuntimeWork<A> {
    Control,
    Event(RawEvent),
    Action(RuntimeAction<A>),
    Closed,
}

async fn wait_debug_control(notify: &Option<std::sync::Arc<tokio::sync::Notify>>) {
    if let Some(notify) = notify {
        notify.notified().await;
    } else {
        std::future::pending::<()>().await;
    }
}

/// Store interface used by [`Runtime`].
pub trait RuntimeStore<S, A: Action, E = NoEffect> {
    /// Dispatch an action and return state changes plus effects.
    fn dispatch(&mut self, action: A) -> ReducerResult<E>;
    /// Dispatch an action and return state changes plus effects.
    ///
    /// Default behavior wraps [`Self::dispatch`] in `Ok(...)`.
    fn try_dispatch(&mut self, action: A) -> Result<ReducerResult<E>, DispatchError> {
        Ok(self.dispatch(action))
    }
    /// Set managed completion ancestry for the next root dispatch.
    #[cfg(feature = "debug")]
    fn set_dispatch_parent(&mut self, _parent: Option<crate::observe::TaskTrace>) {}

    /// Drain observer contexts aligned with the returned flattened effect list.
    #[cfg(feature = "debug")]
    fn take_effect_traces(&mut self) -> Vec<(usize, crate::observe::EffectTrace)> {
        Vec::new()
    }

    /// Replace state for debugger restoration. Custom stores opt in explicitly.
    #[cfg(feature = "debug")]
    fn restore_state(&mut self, _state: S) -> Result<(), &'static str> {
        Err("store does not support state restoration")
    }

    /// Get the current state.
    fn state(&self) -> &S;
}

impl<S, A: Action, E> RuntimeStore<S, A, E> for Store<S, A, E> {
    fn dispatch(&mut self, action: A) -> ReducerResult<E> {
        Store::dispatch(self, action)
    }

    #[cfg(feature = "debug")]
    fn set_dispatch_parent(&mut self, parent: Option<crate::observe::TaskTrace>) {
        self.dispatch_parent = parent;
    }

    #[cfg(feature = "debug")]
    fn take_effect_traces(&mut self) -> Vec<(usize, crate::observe::EffectTrace)> {
        Store::take_effect_traces(self)
    }

    #[cfg(feature = "debug")]
    fn restore_state(&mut self, state: S) -> Result<(), &'static str> {
        self.restore_debug_state(state);
        Ok(())
    }

    fn state(&self) -> &S {
        Store::state(self)
    }
}

impl<S, A: Action, E, M: Middleware<S, A>> RuntimeStore<S, A, E>
    for StoreWithMiddleware<S, A, E, M>
{
    fn dispatch(&mut self, action: A) -> ReducerResult<E> {
        StoreWithMiddleware::dispatch(self, action)
    }

    fn try_dispatch(&mut self, action: A) -> Result<ReducerResult<E>, DispatchError> {
        StoreWithMiddleware::try_dispatch(self, action)
    }

    #[cfg(feature = "debug")]
    fn set_dispatch_parent(&mut self, parent: Option<crate::observe::TaskTrace>) {
        StoreWithMiddleware::set_dispatch_parent(self, parent);
    }

    #[cfg(feature = "debug")]
    fn take_effect_traces(&mut self) -> Vec<(usize, crate::observe::EffectTrace)> {
        StoreWithMiddleware::take_effect_traces(self)
    }

    #[cfg(feature = "debug")]
    fn restore_state(&mut self, state: S) -> Result<(), &'static str> {
        self.restore_debug_state(state);
        Ok(())
    }

    fn state(&self) -> &S {
        StoreWithMiddleware::state(self)
    }
}

/// Direct event routing mode.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Direct;

/// Runtime helper for store-driven applications.
///
/// While processing is active, each input event's admitted actions finish their
/// synchronous dispatches before the next event is routed. Actions keep their
/// FIFO order with other producers. The loop continues without waiting for async
/// effects to complete.
pub struct Runtime<S, A: Action, E = NoEffect, Routing = Direct, St = Store<S, A, E>>
where
    St: RuntimeStore<S, A, E>,
{
    pub(crate) store: St,
    pub(crate) shell: RuntimeShell<S, A>,
    pub(crate) routing: Routing,
    #[cfg(feature = "tasks")]
    pub(crate) tasks: TaskManager<A>,
    #[cfg(feature = "subscriptions")]
    pub(crate) subscriptions: Subscriptions<A>,
    pub(crate) action_broadcast: tokio::sync::broadcast::Sender<String>,
    pub(crate) _effect: PhantomData<E>,
}

// Borrow the runtime for a run so every exit, including future cancellation,
// cancels its owned work while leaving the runtime available to the caller.
pub(crate) struct RuntimeRunGuard<'a, S: 'static, A: Action, E, Routing, St>
where
    St: RuntimeStore<S, A, E>,
{
    pub(crate) runtime: &'a mut Runtime<S, A, E, Routing, St>,
    pub(crate) cancel_token: CancellationToken,
    pub(crate) event_task: tokio::task::JoinHandle<()>,
}

impl<S: 'static, A: Action, E, Routing, St> Drop for RuntimeRunGuard<'_, S, A, E, Routing, St>
where
    St: RuntimeStore<S, A, E>,
{
    fn drop(&mut self) {
        self.runtime.finish_run(self.cancel_token.clone());
        self.event_task.abort();
    }
}

impl<S: 'static, A: Action, E> Runtime<S, A, E, Direct, Store<S, A, E>> {
    /// Create a runtime from state + reducer.
    pub fn new(state: S, reducer: Reducer<S, A, E>) -> Self {
        Self::from_store(Store::new(state, reducer))
    }
}

impl<S: 'static, A: Action, E, St: RuntimeStore<S, A, E>> Runtime<S, A, E, Direct, St> {
    /// Create a runtime from an existing store.
    pub fn from_store(store: St) -> Self {
        Self::from_store_with_routing(store, Direct)
    }
}

impl<S: 'static, A: Action, E, Routing, St> Runtime<S, A, E, Routing, St>
where
    St: RuntimeStore<S, A, E>,
{
    pub(crate) fn from_store_with_routing(store: St, routing: Routing) -> Self {
        let shell = RuntimeShell::new();
        let (action_broadcast, _) = tokio::sync::broadcast::channel(64);

        #[cfg(feature = "tasks")]
        let tasks = TaskManager::for_runtime(shell.action_tx.clone());
        #[cfg(feature = "subscriptions")]
        let subscriptions = Subscriptions::for_runtime(shell.action_tx.clone());

        Self {
            store,
            shell,
            routing,
            #[cfg(feature = "tasks")]
            tasks,
            #[cfg(feature = "subscriptions")]
            subscriptions,
            action_broadcast,
            _effect: PhantomData,
        }
    }

    /// Attach a debug layer.
    #[cfg(feature = "debug")]
    pub fn with_debug<D>(mut self, debug: D) -> Self
    where
        D: DebugAdapter<S, A>,
    {
        let debug = {
            let debug = debug;
            #[cfg(feature = "tasks")]
            let debug = debug.with_task_manager(&self.tasks);
            #[cfg(feature = "subscriptions")]
            let debug = debug.with_subscriptions(&self.subscriptions);
            debug
        };
        self.shell.debug = Some(Box::new(debug));
        self
    }

    /// Configure event polling behavior.
    pub fn with_event_poller(mut self, config: PollerConfig) -> Self {
        self.shell.poller_config = config;
        self
    }

    /// Set the maximum number of queued root actions, including managed completions.
    /// Configure before enqueuing actions or starting producers. This replaces the
    /// action channel, invalidating any previously cloned senders.
    ///
    /// # Panics
    /// Panics if capacity is zero, exceeds Tokio's semaphore limit, or the runtime
    /// already has pending actions or registered work.
    pub fn with_action_capacity(mut self, capacity: usize) -> Self {
        #[cfg(feature = "tasks")]
        assert!(
            self.tasks.is_empty(),
            "configure action capacity before spawning tasks"
        );
        #[cfg(feature = "subscriptions")]
        assert!(
            self.subscriptions.is_empty(),
            "configure action capacity before subscribing"
        );
        self.shell.action_rx.close();
        assert!(
            self.shell.action_rx.len() == 0,
            "configure action capacity before enqueueing actions"
        );
        self.reset_action_queue(Some(capacity));
        self
    }

    /// Handle each event action rejected by a full or closed queue and keep running.
    /// Event actions are offered in order. Previously admitted actions stay
    /// queued for dispatch. The handler owns each rejected action.
    /// Without a handler, the first rejection ends the run with an I/O error.
    pub fn with_event_send_error_handler(
        mut self,
        handler: impl FnMut(ActionSendError<A>) + 'static,
    ) -> Self {
        self.shell.event_send_error = Some(Box::new(handler));
        self
    }

    /// Replace terminal polling with an application-provided event source.
    ///
    /// The factory is called once per run. It must spawn and return the task
    /// that sends raw events into the supplied channel. The runtime cancels
    /// the token and aborts that task on every exit, including errors and
    /// cancellation. No terminal poller is started when a source is supplied.
    /// Closing the event channel disables input; queued actions and async work
    /// continue until the quit predicate or dispatch error policy stops the run.
    pub fn with_event_source<F>(mut self, source: F) -> Self
    where
        F: FnMut(mpsc::UnboundedSender<RawEvent>, CancellationToken) -> tokio::task::JoinHandle<()>
            + 'static,
    {
        self.shell.event_source = Some(Box::new(source));
        self
    }

    /// Configure handling for recoverable dispatch errors.
    ///
    /// The handler receives each [`DispatchError`] and selects a
    /// [`DispatchErrorPolicy`]. Runtimes do not log or store errors by default;
    /// do that inside this closure when needed.
    pub fn with_dispatch_error_handler<F>(mut self, handler: F) -> Self
    where
        F: FnMut(&DispatchError) -> DispatchErrorPolicy + 'static,
    {
        self.shell.dispatch_error_handler = Box::new(handler);
        self
    }

    /// Subscribe to action name broadcasts.
    pub fn subscribe_actions(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.action_broadcast.subscribe()
    }

    /// Enqueue without waiting. Returns the action on a full or closed queue.
    pub fn enqueue(&self, action: A) -> Result<(), ActionSendError<A>> {
        self.shell.action_tx.try_send(action)
    }

    /// Clone the action sender.
    pub fn action_tx(&self) -> RuntimeActionSender<A> {
        self.shell.action_tx.clone()
    }

    /// Access the owned store, for observer installation or custom configuration.
    pub fn store_mut(&mut self) -> &mut St {
        &mut self.store
    }

    /// Access the current state.
    pub fn state(&self) -> &S {
        self.store.state()
    }

    /// Draw on the next loop iteration, for example after updating UI metadata
    /// kept outside the store.
    pub fn request_render(&mut self) {
        self.shell.should_render = true;
    }

    /// Access the task manager.
    #[cfg(feature = "tasks")]
    pub fn tasks(&mut self) -> &mut TaskManager<A> {
        &mut self.tasks
    }

    /// Access subscriptions.
    #[cfg(feature = "subscriptions")]
    pub fn subscriptions(&mut self) -> &mut Subscriptions<A> {
        &mut self.subscriptions
    }

    #[cfg(all(feature = "tasks", feature = "subscriptions"))]
    pub(crate) fn effect_context(&mut self) -> EffectContext<'_, A> {
        EffectContext {
            action_tx: &self.shell.action_tx,
            tasks: &mut self.tasks,
            subscriptions: &mut self.subscriptions,
        }
    }

    #[cfg(all(feature = "tasks", not(feature = "subscriptions")))]
    pub(crate) fn effect_context(&mut self) -> EffectContext<'_, A> {
        EffectContext {
            action_tx: &self.shell.action_tx,
            tasks: &mut self.tasks,
        }
    }

    #[cfg(all(not(feature = "tasks"), feature = "subscriptions"))]
    pub(crate) fn effect_context(&mut self) -> EffectContext<'_, A> {
        EffectContext {
            action_tx: &self.shell.action_tx,
            subscriptions: &mut self.subscriptions,
        }
    }

    #[cfg(all(not(feature = "tasks"), not(feature = "subscriptions")))]
    pub(crate) fn effect_context(&mut self) -> EffectContext<'_, A> {
        EffectContext {
            action_tx: &self.shell.action_tx,
        }
    }

    /// Apply a typed debugger request at a dispatch boundary.
    /// Step permits one root transaction on the next loop iteration and then
    /// keeps processing paused. While paused, input still reaches the debugger
    /// and unconsumed events map against the current state. Their actions and
    /// other producers' actions queue up to the configured capacity. Restore
    /// drops those queued actions. Raw events awaiting routing use the new state.
    #[cfg(feature = "debug")]
    pub fn debug_command(&mut self, command: ProcessingCommand<S, A>) -> Result<(), &'static str> {
        match command {
            ProcessingCommand::PauseProcessing => {
                self.shell.processing_paused = true;
                self.shell.step_pending = false;
            }
            ProcessingCommand::ResumeProcessing => {
                self.shell.processing_paused = false;
                self.shell.step_pending = false;
            }
            ProcessingCommand::Step => {
                self.shell.processing_paused = true;
                self.shell.step_pending = self.pending_action_count() > 0;
            }
            ProcessingCommand::Inject(action) => {
                self.enqueue(action).map_err(|error| match error {
                    ActionSendError::Full(_) => "runtime action queue is full",
                    ActionSendError::Closed(_) => "runtime action queue is closed",
                })?
            }
            ProcessingCommand::Restore {
                state,
                policy: RestorePolicy::DiscardPendingAndCancelTasks,
            } => {
                self.store.restore_state(state)?;
                self.cleanup(CancellationToken::new());
                if let Some(debug) = &mut self.shell.debug {
                    debug.discard_pending();
                }
                // Disconnect all old producers, including completions racing with
                // cancellation. New work belongs to the restored state's queue.
                self.reset_action_queue(self.shell.action_capacity);
            }
        }
        self.shell.should_render = true;
        Ok(())
    }

    /// Number of root actions awaiting processing (excluding manager-local queues).
    pub fn pending_action_count(&self) -> usize {
        self.shell.action_rx.len()
    }

    pub(crate) fn process_debug_controls(&mut self) {
        self.shell.process_debug_controls();
        #[cfg(feature = "debug")]
        for _ in 0..64 {
            if self.shell.step_pending {
                break;
            }
            let Some(command) = self
                .shell
                .debug
                .as_mut()
                .and_then(|debug| debug.take_processing_command())
            else {
                break;
            };
            let result = self.debug_command(command);
            if let Some(debug) = &mut self.shell.debug {
                debug.processing_command_applied(result);
            }
        }
    }

    fn broadcast_action(&self, action: &A) {
        if self.action_broadcast.receiver_count() > 0 {
            let _ = self.action_broadcast.send(action.name().to_string());
        }
    }

    fn reset_action_queue(&mut self, capacity: Option<usize>) {
        self.shell.reset_action_queue(capacity);
        #[cfg(feature = "debug")]
        {
            self.shell.step_pending = false;
        }
        #[cfg(feature = "tasks")]
        {
            self.tasks = TaskManager::for_runtime(self.shell.action_tx.clone());
            #[cfg(feature = "debug")]
            if let Some(debug) = &mut self.shell.debug {
                debug.reset_task_manager(&self.tasks);
            }
        }
        #[cfg(feature = "subscriptions")]
        {
            self.subscriptions = Subscriptions::for_runtime(self.shell.action_tx.clone());
            #[cfg(feature = "debug")]
            if let Some(debug) = &mut self.shell.debug {
                debug.reset_subscriptions(&self.subscriptions);
            }
        }
    }

    pub(crate) fn finish_run(&mut self, cancel_token: CancellationToken) {
        self.cleanup(cancel_token);
        if self.shell.action_capacity.is_some() {
            self.reset_action_queue(self.shell.action_capacity);
        }
    }

    fn cleanup(&mut self, cancel_token: CancellationToken) {
        cancel_token.cancel();
        #[cfg(feature = "subscriptions")]
        self.subscriptions.cancel_all();
        #[cfg(feature = "tasks")]
        self.tasks.cancel_all();
    }

    pub(crate) fn dispatch_and_handle_effects(
        &mut self,
        action: A,
        handle_effect: &mut impl FnMut(E, &mut EffectContext<A>),
    ) -> bool {
        self.broadcast_action(&action);
        let result = self.store.try_dispatch(action);
        #[cfg(feature = "debug")]
        #[allow(unused_variables, unused_mut)]
        let mut traces = self.store.take_effect_traces().into_iter().peekable();
        match result {
            Ok(result) => {
                if result.has_effects() {
                    #[allow(unused_variables)]
                    #[cfg_attr(
                        not(all(feature = "debug", feature = "tasks")),
                        allow(clippy::unused_enumerate_index)
                    )]
                    for (effect_index, effect) in result.effects.into_iter().enumerate() {
                        #[cfg(all(feature = "debug", feature = "tasks"))]
                        let trace = if traces
                            .peek()
                            .is_some_and(|(index, _)| *index == effect_index)
                        {
                            traces.next().map(|(_, trace)| trace)
                        } else {
                            None
                        };
                        #[cfg(all(feature = "debug", feature = "tasks"))]
                        self.tasks.set_effect_trace(trace);
                        let mut ctx = self.effect_context();
                        handle_effect(effect, &mut ctx);
                    }
                }
                self.shell.should_render = result.changed;
                false
            }
            Err(error) => self.shell.apply_error_policy(error),
        }
    }
}

impl<S: 'static, A: Action, Routing, St> Runtime<S, A, NoEffect, Routing, St>
where
    St: RuntimeStore<S, A, NoEffect>,
{
    pub(crate) fn dispatch_action(&mut self, action: A) -> bool {
        self.broadcast_action(&action);
        match self.store.try_dispatch(action) {
            Ok(result) => {
                self.shell.should_render = result.changed;
                false
            }
            Err(error) => self.shell.apply_error_policy(error),
        }
    }
}

impl<S: 'static, A: Action, St> Runtime<S, A, NoEffect, Direct, St>
where
    St: RuntimeStore<S, A, NoEffect>,
{
    /// Run the event/action loop until quit.
    pub async fn run<B, FRender, FEvent, FQuit, R>(
        &mut self,
        terminal: &mut Terminal<B>,
        mut render: FRender,
        mut map_event: FEvent,
        mut should_quit: FQuit,
    ) -> io::Result<()>
    where
        B: Backend,
        B::Error: Send + Sync + 'static,
        FRender: FnMut(&mut Frame, Rect, &S, RenderContext),
        FEvent: FnMut(&EventKind, &S) -> R,
        R: Into<EventOutcome<A>>,
        FQuit: FnMut(&A) -> bool,
    {
        let (mut event_rx, cancel_token, event_task) = self.shell.spawn_poller();
        let guard = RuntimeRunGuard {
            runtime: self,
            cancel_token,
            event_task,
        };
        let runtime = &mut *guard.runtime;
        let debug_notifications = runtime.shell.debug_notifications();

        loop {
            runtime.process_debug_controls();
            if runtime.shell.should_render {
                draw_frame(
                    &mut runtime.shell,
                    runtime.store.state(),
                    terminal,
                    &mut render,
                )?;
            }

            match runtime
                .shell
                .next_work(&mut event_rx, &debug_notifications)
                .await
            {
                RuntimeWork::Control => {}
                RuntimeWork::Event(raw_event) => {
                    runtime.shell.process_event(
                        raw_event,
                        runtime.store.state(),
                        &mut map_event,
                    )?;
                }

                RuntimeWork::Action(action) => {
                    #[cfg(feature = "debug")]
                    runtime.store.set_dispatch_parent(action.parent);
                    runtime.shell.begin_action();
                    let action = action.action;
                    if should_quit(&action) {
                        break;
                    }
                    runtime.shell.debug_log_action(&action);
                    if runtime.dispatch_action(action) {
                        break;
                    }
                }

                RuntimeWork::Closed => break,
            }
        }

        Ok(())
    }
}

impl<S: 'static, A: Action, E, St> Runtime<S, A, E, Direct, St>
where
    St: RuntimeStore<S, A, E>,
{
    /// Run the event/action loop until quit, handling emitted effects at the
    /// run boundary.
    pub async fn run_with_effects<B, FRender, FEvent, FQuit, FEffect, R>(
        &mut self,
        terminal: &mut Terminal<B>,
        mut render: FRender,
        mut map_event: FEvent,
        mut should_quit: FQuit,
        mut handle_effect: FEffect,
    ) -> io::Result<()>
    where
        B: Backend,
        B::Error: Send + Sync + 'static,
        FRender: FnMut(&mut Frame, Rect, &S, RenderContext),
        FEvent: FnMut(&EventKind, &S) -> R,
        R: Into<EventOutcome<A>>,
        FQuit: FnMut(&A) -> bool,
        FEffect: FnMut(E, &mut EffectContext<A>),
    {
        let (mut event_rx, cancel_token, event_task) = self.shell.spawn_poller();
        let guard = RuntimeRunGuard {
            runtime: self,
            cancel_token,
            event_task,
        };
        let runtime = &mut *guard.runtime;
        let debug_notifications = runtime.shell.debug_notifications();

        loop {
            runtime.process_debug_controls();
            if runtime.shell.should_render {
                draw_frame(
                    &mut runtime.shell,
                    runtime.store.state(),
                    terminal,
                    &mut render,
                )?;
            }

            match runtime
                .shell
                .next_work(&mut event_rx, &debug_notifications)
                .await
            {
                RuntimeWork::Control => {}
                RuntimeWork::Event(raw_event) => {
                    runtime.shell.process_event(
                        raw_event,
                        runtime.store.state(),
                        &mut map_event,
                    )?;
                }

                RuntimeWork::Action(action) => {
                    #[cfg(feature = "debug")]
                    runtime.store.set_dispatch_parent(action.parent);
                    runtime.shell.begin_action();
                    let action = action.action;
                    if should_quit(&action) {
                        break;
                    }
                    runtime.shell.debug_log_action(&action);
                    if runtime.dispatch_and_handle_effects(action, &mut handle_effect) {
                        break;
                    }
                }

                RuntimeWork::Closed => break,
            }
        }

        Ok(())
    }
}

/// Context passed to effect handlers.
pub struct EffectContext<'a, A: Action> {
    action_tx: &'a RuntimeActionSender<A>,
    #[cfg(feature = "tasks")]
    tasks: &'a mut TaskManager<A>,
    #[cfg(feature = "subscriptions")]
    subscriptions: &'a mut Subscriptions<A>,
}

impl<'a, A: Action> EffectContext<'a, A> {
    /// Enqueue without waiting. Returns the action on a full or closed queue.
    pub fn emit(&self, action: A) -> Result<(), ActionSendError<A>> {
        self.action_tx.try_send(action)
    }

    /// Access the action sender.
    pub fn action_tx(&self) -> &RuntimeActionSender<A> {
        self.action_tx
    }

    /// Access the task manager.
    #[cfg(feature = "tasks")]
    pub fn tasks(&mut self) -> &mut TaskManager<A> {
        self.tasks
    }

    /// Access subscriptions.
    #[cfg(feature = "subscriptions")]
    pub fn subscriptions(&mut self) -> &mut Subscriptions<A> {
        self.subscriptions
    }
}

// The effect scope must end even when a handler panics and the caller catches it.
#[cfg(all(feature = "debug", feature = "tasks"))]
impl<A: Action> Drop for EffectContext<'_, A> {
    fn drop(&mut self) {
        self.tasks.set_effect_trace(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::DispatchLimits;
    use std::collections::VecDeque;

    #[derive(Clone, Debug)]
    enum TestAction {
        Increment,
    }

    impl Action for TestAction {
        fn name(&self) -> &'static str {
            match self {
                TestAction::Increment => "Increment",
            }
        }
    }

    #[derive(Default)]
    struct TestState {
        count: usize,
    }

    fn reducer(state: &mut TestState, _action: TestAction) -> ReducerResult {
        state.count += 1;
        ReducerResult::changed()
    }

    fn effect_reducer(state: &mut TestState, _action: TestAction) -> ReducerResult<()> {
        state.count += 1;
        ReducerResult::changed()
    }

    struct LoopMiddleware;

    impl Middleware<TestState, TestAction> for LoopMiddleware {
        fn before(&mut self, _action: &TestAction, _state: &TestState) -> bool {
            true
        }

        fn after(
            &mut self,
            _action: &TestAction,
            _state_changed: bool,
            _state: &TestState,
        ) -> Vec<TestAction> {
            vec![TestAction::Increment]
        }
    }

    struct MockStore<E> {
        state: TestState,
        queued_results: VecDeque<Result<ReducerResult<E>, DispatchError>>,
    }

    impl<E> MockStore<E> {
        fn from_results(
            results: impl IntoIterator<Item = Result<ReducerResult<E>, DispatchError>>,
        ) -> Self {
            Self {
                state: TestState::default(),
                queued_results: results.into_iter().collect(),
            }
        }
    }

    impl<E> RuntimeStore<TestState, TestAction, E> for MockStore<E> {
        fn dispatch(&mut self, _action: TestAction) -> ReducerResult<E> {
            ReducerResult::unchanged()
        }

        fn try_dispatch(&mut self, _action: TestAction) -> Result<ReducerResult<E>, DispatchError> {
            self.queued_results
                .pop_front()
                .expect("test configured with at least one dispatch result")
        }

        fn state(&self) -> &TestState {
            &self.state
        }
    }

    fn test_error() -> DispatchError {
        DispatchError::DepthExceeded {
            max_depth: 1,
            action: "Increment",
        }
    }

    async fn assert_poller_stopped(
        mut probe: mpsc::UnboundedReceiver<(CancellationToken, tokio::task::AbortHandle)>,
    ) {
        let (token, handle) = probe.recv().await.unwrap();
        assert!(token.is_cancelled());
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !handle.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("event poller must exit even when the runtime stays alive");
    }

    fn runtime_with_poller_probe() -> (
        Runtime<TestState, TestAction>,
        mpsc::UnboundedReceiver<(CancellationToken, tokio::task::AbortHandle)>,
    ) {
        let mut runtime = Runtime::new(TestState::default(), reducer);
        runtime.shell.poller_config.loop_sleep = std::time::Duration::from_secs(3600);
        let (tx, rx) = mpsc::unbounded_channel();
        runtime.shell.poller_probe = Some(tx);
        (runtime, rx)
    }

    #[tokio::test]
    async fn cancelling_run_stops_event_poller() {
        use std::{
            future::{poll_fn, Future},
            task::Poll,
        };
        let (mut runtime, probe) = runtime_with_poller_probe();
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(20, 5)).unwrap();
        {
            let mut running = Box::pin(runtime.run(
                &mut terminal,
                |_, _, _, _| {},
                |_, _| EventOutcome::ignored(),
                |_| false,
            ));
            poll_fn(|cx| {
                assert!(running.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        assert_poller_stopped(probe).await;
    }

    #[tokio::test]
    async fn render_error_stops_event_poller() {
        struct BrokenWriter;
        impl std::io::Write for BrokenWriter {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            }
        }
        let (mut runtime, probe) = runtime_with_poller_probe();
        let mut terminal = Terminal::with_options(
            ratatui::backend::CrosstermBackend::new(BrokenWriter),
            ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 20, 5)),
            },
        )
        .unwrap();
        assert!(runtime
            .run(
                &mut terminal,
                |_, _, _, _| {},
                |_, _| EventOutcome::ignored(),
                |_| false,
            )
            .await
            .is_err());
        assert_poller_stopped(probe).await;
    }

    #[test]
    fn runtime_continue_policy_keeps_running_without_render() {
        let store: MockStore<NoEffect> = MockStore::from_results([Err(test_error())]);
        let mut runtime = Runtime::from_store(store)
            .with_dispatch_error_handler(|_| DispatchErrorPolicy::Continue);
        runtime.shell.should_render = false;

        let should_stop = runtime.dispatch_action(TestAction::Increment);

        assert!(!should_stop);
        assert!(!runtime.shell.should_render);
    }

    #[test]
    fn runtime_render_policy_forces_render() {
        let store: MockStore<NoEffect> = MockStore::from_results([Err(test_error())]);
        let mut runtime =
            Runtime::from_store(store).with_dispatch_error_handler(|_| DispatchErrorPolicy::Render);
        runtime.shell.should_render = false;

        let should_stop = runtime.dispatch_action(TestAction::Increment);

        assert!(!should_stop);
        assert!(runtime.shell.should_render);
    }

    #[test]
    fn runtime_stop_policy_breaks_loop() {
        let store: MockStore<NoEffect> = MockStore::from_results([Err(test_error())]);
        let mut runtime =
            Runtime::from_store(store).with_dispatch_error_handler(|_| DispatchErrorPolicy::Stop);
        runtime.shell.should_render = false;

        let should_stop = runtime.dispatch_action(TestAction::Increment);

        assert!(should_stop);
        assert!(!runtime.shell.should_render);
    }

    #[test]
    fn runtime_effect_continue_policy_keeps_running_without_render() {
        let store: MockStore<()> = MockStore::from_results([Err(test_error())]);
        let mut runtime = Runtime::from_store(store)
            .with_dispatch_error_handler(|_| DispatchErrorPolicy::Continue);
        runtime.shell.should_render = false;

        let should_stop =
            runtime.dispatch_and_handle_effects(TestAction::Increment, &mut |_effect, _ctx| {});

        assert!(!should_stop);
        assert!(!runtime.shell.should_render);
    }

    #[test]
    fn runtime_effect_render_policy_forces_render() {
        let store: MockStore<()> = MockStore::from_results([Err(test_error())]);
        let mut runtime =
            Runtime::from_store(store).with_dispatch_error_handler(|_| DispatchErrorPolicy::Render);
        runtime.shell.should_render = false;

        let should_stop =
            runtime.dispatch_and_handle_effects(TestAction::Increment, &mut |_effect, _ctx| {});

        assert!(!should_stop);
        assert!(runtime.shell.should_render);
    }

    #[test]
    fn runtime_effect_stop_policy_breaks_loop() {
        let store: MockStore<()> = MockStore::from_results([Err(test_error())]);
        let mut runtime =
            Runtime::from_store(store).with_dispatch_error_handler(|_| DispatchErrorPolicy::Stop);
        runtime.shell.should_render = false;

        let should_stop =
            runtime.dispatch_and_handle_effects(TestAction::Increment, &mut |_effect, _ctx| {});

        assert!(should_stop);
        assert!(!runtime.shell.should_render);
    }

    #[test]
    fn runtime_uses_try_dispatch_for_middleware_overflow() {
        let store = StoreWithMiddleware::new(TestState::default(), reducer, LoopMiddleware)
            .with_dispatch_limits(DispatchLimits {
                max_depth: 1,
                max_actions: 100,
            });
        let mut runtime =
            Runtime::from_store(store).with_dispatch_error_handler(|_| DispatchErrorPolicy::Stop);
        runtime.shell.should_render = false;

        let should_stop = runtime.dispatch_action(TestAction::Increment);

        assert!(should_stop);
        assert_eq!(runtime.state().count, 1);
    }

    #[test]
    fn runtime_effect_uses_try_dispatch_for_middleware_overflow() {
        let store = StoreWithMiddleware::new(TestState::default(), effect_reducer, LoopMiddleware)
            .with_dispatch_limits(DispatchLimits {
                max_depth: 1,
                max_actions: 100,
            });
        let mut runtime =
            Runtime::from_store(store).with_dispatch_error_handler(|_| DispatchErrorPolicy::Stop);
        runtime.shell.should_render = false;

        let should_stop =
            runtime.dispatch_and_handle_effects(TestAction::Increment, &mut |_effect, _ctx| {});

        assert!(should_stop);
        assert_eq!(runtime.state().count, 1);
    }
}
