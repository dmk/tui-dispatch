use std::{collections::VecDeque, io, time::Duration};

use ratatui::{backend::TestBackend, buffer::Buffer, layout::Rect, Frame, Terminal};
use tokio_util::sync::CancellationToken;

use crate::{
    runtime::{draw_frame, Direct, EventBusRouting},
    Action, ActionSendError, BindingContext, ComponentId, EffectContext, EventBus, EventContext,
    EventKind, EventOutcome, EventRoutingState, NoEffect, RawEvent, RenderContext, Runtime,
    RuntimeStore, Store,
};

type EffectHandler<A, E> = dyn FnMut(E, &mut EffectContext<A>);
type RouteEvent<S, A, E, Routing, St> =
    Box<dyn FnMut(&mut Runtime<S, A, E, Routing, St>, RawEvent) -> io::Result<()>>;
type Draw<S, A, E, Routing, St> = Box<
    dyn FnMut(&mut Runtime<S, A, E, Routing, St>, &mut Terminal<TestBackend>) -> io::Result<()>,
>;
type AfterRender<S, A, E, Routing, St> = Box<dyn FnMut(&mut Runtime<S, A, E, Routing, St>)>;

/// A harness that owns an EventBus runtime.
pub type RoutedRuntimeTestHarness<S, A, E, Id, Ctx, St = Store<S, A, E>> =
    RuntimeTestHarness<S, A, E, St, EventBusRouting<S, A, Id, Ctx>>;

/// Drive a direct or EventBus runtime with a test terminal and scripted events.
///
/// Uses the runtime's event normalization, debug interception, store/middleware
/// dispatch, effect handling, error policy, and rendering. Queued actions are
/// processed before the next injected event, making scripted input deterministic.
/// `take_actions` records dequeued root actions (including quit/cancelled actions),
/// not middleware-injected actions.
///
/// Requires `testing-time` and a current-thread Tokio runtime. Use
/// `#[tokio::test(start_paused = true)]` for virtual time. Only work spawned through
/// the runtime's task/subscription managers is tracked; externally spawned work
/// must be synchronized by the test before settling the harness.
///
/// Pending I/O, sleeping tasks, and paused completion queues count as idle.
/// A perpetually runnable task or action cycle fails after a bounded number of
/// steps instead of hanging the test. Dropping/stopping the harness cancels work.
pub struct RuntimeTestHarness<
    S: 'static,
    A: Action,
    E = NoEffect,
    St = Store<S, A, E>,
    Routing = Direct,
> where
    St: RuntimeStore<S, A, E>,
{
    runtime: Runtime<S, A, E, Routing, St>,
    events: VecDeque<RawEvent>,
    actions: Vec<A>,
    route_event: RouteEvent<S, A, E, Routing, St>,
    handle_effect: Box<EffectHandler<A, E>>,
    draw: Draw<S, A, E, Routing, St>,
    after_render: Vec<AfterRender<S, A, E, Routing, St>>,
    should_quit: Box<dyn FnMut(&A) -> bool>,
    terminal: Terminal<TestBackend>,
    stopped: bool,
}

impl<S: 'static, A: Action, E, St: RuntimeStore<S, A, E>, Routing>
    RuntimeTestHarness<S, A, E, St, Routing>
{
    /// Own an existing direct or EventBus runtime, preserving its routing,
    /// store, middleware and async managers. The harness injects its own events.
    pub fn from_runtime(runtime: Runtime<S, A, E, Routing, St>) -> Self
    where
        Self: From<Runtime<S, A, E, Routing, St>>,
    {
        Self::from(runtime)
    }

    fn new(
        runtime: Runtime<S, A, E, Routing, St>,
        route_event: impl FnMut(&mut Runtime<S, A, E, Routing, St>, RawEvent) -> io::Result<()>
            + 'static,
    ) -> Self {
        Self {
            runtime,
            events: VecDeque::new(),
            actions: Vec::new(),
            route_event: Box::new(route_event),
            handle_effect: Box::new(|_, _| {
                panic!("configure with_effect_handler for emitted effects")
            }),
            draw: Box::new(|runtime, terminal| {
                draw_frame(
                    &mut runtime.shell,
                    runtime.store.state(),
                    terminal,
                    |_, _, _, _| {},
                )
            }),
            after_render: Vec::new(),
            should_quit: Box::new(|_| false),
            terminal: Terminal::new(TestBackend::new(80, 24)).expect("test terminal"),
            stopped: false,
        }
    }

    /// Handle effects using the runtime's real effect context.
    pub fn with_effect_handler(
        mut self,
        handler: impl FnMut(E, &mut EffectContext<A>) + 'static,
    ) -> Self {
        self.handle_effect = Box::new(handler);
        self
    }

    /// Render dirty frames to the in-memory terminal.
    pub fn with_render(
        mut self,
        mut render: impl FnMut(&mut Frame, Rect, &S, RenderContext) + 'static,
    ) -> Self {
        self.draw = Box::new(move |runtime, terminal| {
            draw_frame(
                &mut runtime.shell,
                runtime.store.state(),
                terminal,
                &mut render,
            )
        });
        self
    }

    /// Stop before dispatching actions matched by this predicate, just like the runtime.
    pub fn with_quit_predicate(mut self, predicate: impl FnMut(&A) -> bool + 'static) -> Self {
        self.should_quit = Box::new(predicate);
        self
    }

    /// Set the in-memory terminal size and request a redraw.
    pub fn with_size(mut self, width: u16, height: u16) -> Self {
        self.terminal.backend_mut().resize(width, height);
        self.terminal
            .resize(Rect::new(0, 0, width, height))
            .expect("resize test terminal");
        self.runtime.shell.should_render = true;
        self
    }

    /// Queue a raw terminal event for the production event pipeline.
    pub fn inject(&mut self, event: RawEvent) {
        assert!(!self.stopped, "runtime harness has stopped");
        self.events.push_back(event);
    }

    /// Queue a key press using the same notation as [`super::key`].
    pub fn press(&mut self, key: &str) {
        self.inject(RawEvent::Key(super::key(key)));
    }

    /// Queue an action without bypassing middleware or effects.
    ///
    /// Panics if the queue is full or the harness has stopped.
    pub fn enqueue(&self, action: A) {
        self.try_enqueue(action).expect("enqueue harness action");
    }

    /// Queue an action without waiting. Returns the action if the queue is
    /// full or the harness has stopped.
    pub fn try_enqueue(&self, action: A) -> Result<(), ActionSendError<A>> {
        if self.stopped {
            return Err(ActionSendError::Closed(action));
        }
        self.runtime.enqueue(action)
    }

    /// Apply a debugger request and settle the permitted work.
    #[cfg(feature = "debug")]
    pub async fn debug_command(
        &mut self,
        command: crate::runtime::ProcessingCommand<S, A>,
    ) -> Result<(), &'static str> {
        assert!(!self.stopped, "runtime harness has stopped");
        self.runtime.debug_command(command)?;
        self.run_until_idle().await;
        Ok(())
    }

    #[cfg(feature = "debug")]
    pub fn pending_action_count(&self) -> usize {
        self.runtime.pending_action_count()
    }

    /// Access the current state.
    pub fn state(&self) -> &S {
        self.runtime.state()
    }

    /// Access the owned runtime, e.g. to pause tasks or configure subscriptions.
    pub fn runtime_mut(&mut self) -> &mut Runtime<S, A, E, Routing, St> {
        &mut self.runtime
    }

    /// Drain root actions in processing order.
    pub fn take_actions(&mut self) -> Vec<A> {
        std::mem::take(&mut self.actions)
    }

    /// Inspect the last rendered frame.
    pub fn buffer(&self) -> &Buffer {
        self.terminal.backend().buffer()
    }

    /// Whether a quit action or dispatch error policy stopped processing.
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Count unfinished tasks; completed actions waiting in a paused queue are excluded.
    #[cfg(feature = "tasks")]
    pub fn active_task_count(&self) -> usize {
        self.runtime.tasks.len()
    }

    fn has_runnable(&self) -> bool {
        #[cfg(feature = "tasks")]
        if self.runtime.tasks.spawner.has_runnable() {
            return true;
        }
        #[cfg(feature = "subscriptions")]
        if self.runtime.subscriptions.spawner.has_runnable() {
            return true;
        }
        false
    }

    /// Settle queued events/actions and runnable managed work without advancing time.
    ///
    /// Panics on rendering failure or after 10,000 steps without becoming idle.
    pub async fn run_until_idle(&mut self) {
        assert_eq!(
            tokio::runtime::Handle::current().runtime_flavor(),
            tokio::runtime::RuntimeFlavor::CurrentThread,
            "RuntimeTestHarness requires a current-thread Tokio runtime"
        );
        for _ in 0..10_000 {
            if self.stopped {
                return;
            }
            self.runtime.process_debug_controls();
            if self.runtime.shell.should_render {
                (self.draw)(&mut self.runtime, &mut self.terminal).expect("render test terminal");
                for hook in &mut self.after_render {
                    hook(&mut self.runtime);
                }
            }
            if let Some(action) = (!self.runtime.shell.debug_processing_paused())
                .then(|| self.runtime.shell.action_rx.try_recv().ok())
                .flatten()
            {
                self.runtime.shell.begin_action();
                #[cfg(feature = "debug")]
                self.runtime.store.set_dispatch_parent(action.parent);
                let action = action.action;
                self.actions.push(action.clone());
                if (self.should_quit)(&action) {
                    self.stop();
                    return;
                }
                self.runtime.shell.debug_log_action(&action);
                if self
                    .runtime
                    .dispatch_and_handle_effects(action, &mut self.handle_effect)
                {
                    self.stop();
                    return;
                }
                continue;
            }
            if let Some(event) = self.events.pop_front() {
                if let RawEvent::Resize(width, height) = &event {
                    self.terminal.backend_mut().resize(*width, *height);
                    self.terminal
                        .resize(Rect::new(0, 0, *width, *height))
                        .expect("resize test terminal");
                }
                (self.route_event)(&mut self.runtime, event)
                    .expect("enqueue harness event actions");
                continue;
            }
            // Keeping this driver runnable prevents Tokio's paused clock from
            // auto-advancing to a sleeping task's next deadline.
            tokio::task::yield_now().await;
            if (self.runtime.shell.debug_processing_paused()
                || self.runtime.pending_action_count() == 0)
                && self.events.is_empty()
                && !self.has_runnable()
            {
                return;
            }
        }
        panic!("runtime did not become idle after 10,000 steps");
    }

    /// Settle current work, advance Tokio's clock, then settle newly runnable work.
    /// The caller must pause Tokio time first.
    pub async fn advance(&mut self, duration: Duration) {
        self.run_until_idle().await;
        tokio::time::advance(duration).await;
        self.run_until_idle().await;
    }

    fn stop(&mut self) {
        self.stopped = true;
        self.runtime.finish_run(CancellationToken::new());
    }
}

impl<S: 'static, A: Action, E, St: RuntimeStore<S, A, E>> From<Runtime<S, A, E, Direct, St>>
    for RuntimeTestHarness<S, A, E, St>
{
    fn from(runtime: Runtime<S, A, E, Direct, St>) -> Self {
        Self::new(runtime, |runtime, event| {
            runtime
                .shell
                .process_event(event, runtime.store.state(), |_, _| EventOutcome::ignored())
        })
    }
}

impl<S: 'static, A: Action, E, St: RuntimeStore<S, A, E>> RuntimeTestHarness<S, A, E, St> {
    /// Configure the same event mapper accepted by `Runtime::run_with_effects`.
    pub fn with_event_mapper<F, R>(mut self, mut mapper: F) -> Self
    where
        F: FnMut(&EventKind, &S) -> R + 'static,
        R: Into<EventOutcome<A>>,
    {
        self.route_event = Box::new(move |runtime, event| {
            runtime
                .shell
                .process_event(event, runtime.store.state(), &mut mapper)
        });
        self
    }
}

impl<S, A, E, St, Id, Ctx> From<Runtime<S, A, E, EventBusRouting<S, A, Id, Ctx>, St>>
    for RuntimeTestHarness<S, A, E, St, EventBusRouting<S, A, Id, Ctx>>
where
    S: 'static + EventRoutingState<Id, Ctx>,
    A: Action,
    St: RuntimeStore<S, A, E>,
    Id: ComponentId + 'static,
    Ctx: BindingContext + 'static,
{
    fn from(runtime: Runtime<S, A, E, EventBusRouting<S, A, Id, Ctx>, St>) -> Self {
        Self::new(runtime, |runtime, event| runtime.process_bus_event(event))
    }
}

impl<S, A, E, St, Id, Ctx> RuntimeTestHarness<S, A, E, St, EventBusRouting<S, A, Id, Ctx>>
where
    S: 'static + EventRoutingState<Id, Ctx>,
    A: Action,
    St: RuntimeStore<S, A, E>,
    Id: ComponentId + 'static,
    Ctx: BindingContext + 'static,
{
    /// Draw with the EventBus routing context used by the production loop.
    pub fn with_routed_render(
        mut self,
        mut render: impl FnMut(&mut Frame, Rect, &S, RenderContext, &mut EventContext<Id>) + 'static,
    ) -> Self {
        self.draw =
            Box::new(move |runtime, terminal| runtime.draw_bus_frame(terminal, &mut render));
        self
    }

    /// Run a hook after each dirty frame, before routing further input.
    /// Multiple hooks run in registration order.
    pub fn with_after_render(
        mut self,
        mut hook: impl FnMut(&mut EventBus<S, A, Id, Ctx>, &S) + 'static,
    ) -> Self {
        self.after_render
            .push(Box::new(move |runtime| runtime.after_bus_render(&mut hook)));
        self
    }
}

impl<S: 'static, A: Action, E, St: RuntimeStore<S, A, E>, Routing> Drop
    for RuntimeTestHarness<S, A, E, St, Routing>
{
    fn drop(&mut self) {
        self.stop();
    }
}
