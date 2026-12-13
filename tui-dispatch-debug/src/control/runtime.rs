use super::*;
use crate::debug::{DebugLayer, DebugState};
use serde::de::DeserializeOwned;
use std::marker::PhantomData;
use tui_dispatch_core::{runtime::DebugAdapter, Action, ActionParams, EventKind, RenderContext};

/// Debug layer with typed socket injection/restoration enabled for state `S`.
/// Socket replies acknowledge validated queue admission; state changes occur at
/// the next runtime boundary. Use snapshots to observe the applied state.
pub struct ControlledDebugLayer<S, A: Action> {
    layer: DebugLayer<A>,
    shared: Arc<RemoteShared>,
    pending_pause: Option<bool>,
    _state: PhantomData<fn() -> S>,
}

fn decode<S: DeserializeOwned, A: DeserializeOwned>(
    command: DebugCommand,
) -> io::Result<ProcessingCommand<S, A>> {
    Ok(match command {
        DebugCommand::PauseProcessing => ProcessingCommand::PauseProcessing,
        DebugCommand::ResumeProcessing => ProcessingCommand::ResumeProcessing,
        DebugCommand::Step => ProcessingCommand::Step,
        DebugCommand::Inject(value) => ProcessingCommand::Inject(serde_json::from_value(value)?),
        DebugCommand::Restore { state, policy } => ProcessingCommand::Restore {
            state: serde_json::from_value(state)?,
            policy,
        },
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a processing command",
            ))
        }
    })
}

impl<A: Action + ActionParams> DebugLayer<A> {
    /// Attach typed controls to a collector. `S` must match the runtime's state
    /// type. Actions and restored state are validated before socket acceptance.
    /// Custom RuntimeStore implementations must support `restore_state`.
    pub fn with_processing_controls<S: DebugState + DeserializeOwned + 'static>(
        self,
        collector: DebugCollector,
    ) -> ControlledDebugLayer<S, A>
    where
        A: DeserializeOwned,
    {
        let layer = self.with_remote_debug(collector.clone());
        let shared = collector
            .remote()
            .expect("attached remote controls")
            .clone();
        shared.state.lock().unwrap().validator =
            Some(|command| decode::<S, A>(command.clone()).map(|_| ()));
        ControlledDebugLayer {
            layer,
            shared,
            pending_pause: None,
            _state: PhantomData,
        }
    }
}

impl<S, A> DebugAdapter<S, A> for ControlledDebugLayer<S, A>
where
    S: DebugState + DeserializeOwned + 'static,
    A: Action + ActionParams + DeserializeOwned,
{
    fn render(
        &mut self,
        frame: &mut ratatui::Frame,
        state: &S,
        ctx: RenderContext,
        render: &mut dyn FnMut(&mut ratatui::Frame, ratatui::layout::Rect, &S, RenderContext),
    ) {
        <DebugLayer<A> as DebugAdapter<S, A>>::render(&mut self.layer, frame, state, ctx, render);
    }
    fn handle_event(
        &mut self,
        event: &EventKind,
        state: &S,
        tx: &tui_dispatch_core::RuntimeActionSender<A>,
    ) -> Option<bool> {
        <DebugLayer<A> as DebugAdapter<S, A>>::handle_event(&mut self.layer, event, state, tx)
    }
    fn handle_event_outcome(
        &mut self,
        event: &EventKind,
        state: &S,
        tx: &tui_dispatch_core::RuntimeActionSender<A>,
    ) -> Option<tui_dispatch_core::EventOutcome<A>> {
        <DebugLayer<A> as DebugAdapter<S, A>>::handle_event_outcome(
            &mut self.layer,
            event,
            state,
            tx,
        )
    }
    fn log_action(&mut self, action: &A) {
        <DebugLayer<A> as DebugAdapter<S, A>>::log_action(&mut self.layer, action);
    }
    fn is_enabled(&self) -> bool {
        <DebugLayer<A> as DebugAdapter<S, A>>::is_enabled(&self.layer)
    }
    fn control_notify(&self) -> Option<Arc<Notify>> {
        Some(self.shared.notify.clone())
    }
    fn process_controls(&mut self, tx: &tui_dispatch_core::RuntimeActionSender<A>) -> bool {
        let _ = tx;
        self.layer.processing_control_redraw()
    }
    fn processing_paused(&self) -> bool {
        false // Typed controls use the runtime's gate.
    }
    fn discard_pending(&mut self) {
        self.layer.take_queued_actions();
    }
    fn processing_command_applied(&mut self, result: Result<(), &'static str>) {
        let mut state = self.shared.state.lock().unwrap();
        state.last_error = result.err().map(str::to_owned);
        if let Some(paused) = self.pending_pause.take() {
            state.paused = paused;
        }
    }
    fn take_processing_command(&mut self) -> Option<ProcessingCommand<S, A>> {
        let command = {
            let mut state = self.shared.state.lock().unwrap();
            let command = state.commands.pop_front();
            if !state.commands.is_empty() {
                self.shared.notify.notify_one();
            }
            command
        }?;
        self.pending_pause = match &command {
            DebugCommand::PauseProcessing | DebugCommand::Step => Some(true),
            DebugCommand::ResumeProcessing => Some(false),
            _ => None,
        };
        decode(command).ok()
    }
    #[cfg(feature = "tasks")]
    fn with_task_manager(mut self, tasks: &tui_dispatch_core::tasks::TaskManager<A>) -> Self {
        self.layer = self.layer.with_task_manager(tasks);
        self
    }
    #[cfg(feature = "subscriptions")]
    fn with_subscriptions(
        mut self,
        subs: &tui_dispatch_core::subscriptions::Subscriptions<A>,
    ) -> Self {
        self.layer = self.layer.with_subscriptions(subs);
        self
    }
    #[cfg(feature = "tasks")]
    fn reset_task_manager(&mut self, tasks: &tui_dispatch_core::tasks::TaskManager<A>) {
        <DebugLayer<A> as DebugAdapter<S, A>>::reset_task_manager(&mut self.layer, tasks);
    }
    #[cfg(feature = "subscriptions")]
    fn reset_subscriptions(&mut self, subs: &tui_dispatch_core::subscriptions::Subscriptions<A>) {
        <DebugLayer<A> as DebugAdapter<S, A>>::reset_subscriptions(&mut self.layer, subs);
    }
}
