//! Drive the production EventBus loop on a test terminal with controlled replies.

use std::{
    cell::RefCell,
    future::{poll_fn, Future},
    io,
    pin::Pin,
    rc::Rc,
    task::Poll,
    time::Duration,
};

use ratatui::{backend::TestBackend, Terminal};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tui_dispatch::{parse_key_string, RawEvent, ResourceRequestId, RuntimeActionSender};

#[cfg(feature = "observation")]
use tui_dispatch::observe::{DebugCollector, DebugRuntimeExt};

mod backend;
#[cfg(test)]
mod tests;

use self::backend::ScriptedBackend;
use crate::{
    app::{App, Registry},
    state::{Action, State},
};

#[derive(Clone, Deserialize)]
pub struct Scenario {
    pub steps: Vec<Step>,
    #[serde(default)]
    pub observe: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Search(String),
    Press(String),
    Paste(String),
    Complete {
        request: u64,
        #[serde(default)]
        items: Vec<String>,
        #[serde(default = "first_page")]
        pages: usize,
        error: Option<String>,
    },
    NextPage(bool),
    OpenDetails(String),
    Back(bool),
    Refresh(bool),
    Cancel(bool),
    Rebind {
        command: String,
        keys: Vec<String>,
    },
}

fn first_page() -> usize {
    1
}

#[derive(Clone, Default, Serialize)]
pub struct Snapshot {
    query: String,
    page: usize,
    pages: usize,
    screen: &'static str,
    palette_open: bool,
    selected: Option<String>,
    items: Vec<String>,
    loading: bool,
    error: Option<String>,
    cancelled_requests: Vec<u64>,
}

impl Snapshot {
    fn rendered(state: &State) -> Self {
        Self {
            query: state.query.clone(),
            page: state.page,
            pages: state.pages,
            screen: state.screen.name(),
            palette_open: state.palette_open,
            selected: state.selected.clone(),
            items: state.items().iter().map(|item| item.name.clone()).collect(),
            loading: state.results.is_loading(),
            error: state.results.error().cloned(),
            cancelled_requests: Vec::new(),
        }
    }
}

#[derive(Serialize)]
pub struct Report {
    pub states: Vec<Snapshot>,
    pub observed_dispatches: u64,
}

pub async fn run(scenario: Scenario) -> io::Result<Report> {
    let mut session = Session::start(80, 20, scenario.observe).await?;
    let mut states = Vec::with_capacity(scenario.steps.len());
    for step in scenario.steps {
        session.step(step).await?;
        states.push(session.snapshot());
    }
    let observed_dispatches = session.observed_dispatches();
    session.finish().await?;
    Ok(Report {
        states,
        observed_dispatches,
    })
}

#[derive(Default)]
struct Drawn {
    state: Snapshot,
    request: Option<ResourceRequestId>,
    frames: usize,
    #[cfg(test)]
    buffer: Option<ratatui::buffer::Buffer>,
}

/// A scripted run on Tokio's current-thread runtime. Each step ends after the
/// runtime drains ready input and actions and any superseded task has stopped.
pub struct Session {
    backend: ScriptedBackend,
    registry: Registry,
    events: mpsc::UnboundedSender<RawEvent>,
    actions: RuntimeActionSender<Action>,
    drawn: Rc<RefCell<Drawn>>,
    runtime: Pin<Box<dyn Future<Output = io::Result<()>>>>,
    #[cfg(feature = "observation")]
    collector: Option<DebugCollector>,
    width: u16,
    height: u16,
}

impl Session {
    pub async fn start(width: u16, height: u16, observe: bool) -> io::Result<Self> {
        if tokio::runtime::Handle::current().runtime_flavor()
            != tokio::runtime::RuntimeFlavor::CurrentThread
        {
            return Err(invalid("scripted runs need a current-thread Tokio runtime"));
        }
        #[cfg(not(feature = "observation"))]
        if observe {
            return Err(invalid(
                "observation requires the observation build feature",
            ));
        }
        #[cfg(feature = "observation")]
        let collector = observe
            .then(|| {
                serde_json::to_value(State::default()).map(|state| DebugCollector::new(state, 64))
            })
            .transpose()?;
        let backend = ScriptedBackend::default();
        let source = Rc::new(RefCell::new(None));
        let app = App::new(backend.clone(), |runtime, _| {
            let events = Rc::clone(&source);
            let runtime = runtime.with_event_source(move |tx, stop| {
                events.replace(Some(tx));
                tokio::spawn(async move { stop.cancelled().await })
            });
            #[cfg(feature = "observation")]
            let runtime = if let Some(collector) = &collector {
                runtime.with_observer(collector.observer())
            } else {
                runtime
            };
            runtime
        });
        let registry = Rc::clone(&app.registry);
        let actions = app.action_tx();
        let drawn = Rc::new(RefCell::new(Drawn::default()));
        let capture = Rc::clone(&drawn);
        let terminal =
            Terminal::new(TestBackend::new(width, height)).expect("infallible test terminal");
        let mut runtime = Box::pin(tokio::task::unconstrained(app.run(
            terminal,
            move |_frame, state| {
                let mut drawn = capture.borrow_mut();
                drawn.state = Snapshot::rendered(state);
                drawn.request = state.results.pending_request();
                drawn.frames += 1;
                #[cfg(test)]
                {
                    drawn.buffer = Some(_frame.buffer_mut().clone());
                }
            },
        )));
        drain_ready(runtime.as_mut()).await?;
        let events = source
            .take()
            .expect("the injected source starts on the first poll");
        Ok(Self {
            backend,
            registry,
            events,
            actions,
            drawn,
            runtime,
            #[cfg(feature = "observation")]
            collector,
            width,
            height,
        })
    }

    pub async fn step(&mut self, step: Step) -> io::Result<()> {
        let previous = self.drawn.borrow().request;
        match step {
            Step::Search(query) => self.send(Action::Submit(query))?,
            Step::Press(key) => {
                let key = parse_key_string(&key).ok_or_else(|| invalid("invalid scenario key"))?;
                self.input(RawEvent::Key(key))?;
            }
            Step::Paste(text) => self.input(RawEvent::Paste(text))?,
            Step::Complete {
                request,
                items,
                pages,
                error,
            } => {
                let reply = error.map_or_else(
                    || self.backend.fixture_page(request, items, pages).map(Ok),
                    |error| Ok(Err(error)),
                )?;
                if let Some(late) = self.backend.deliver(request, reply).await? {
                    self.send(late)?;
                }
            }
            Step::NextPage(true) => self.send(Action::ChangePage(1))?,
            Step::OpenDetails(name) => self.send(Action::OpenDetails(name))?,
            Step::Back(true) | Step::Cancel(true) => self.send(Action::Back)?,
            Step::Refresh(true) => self.send(Action::Refresh)?,
            Step::Rebind { command, keys } => {
                self.registry
                    .borrow_mut()
                    .rebind(&command, keys)
                    .map_err(|error| invalid(error.to_string()))?;
                self.input(RawEvent::Resize(self.width, self.height))?;
            }
            Step::NextPage(false)
            | Step::Back(false)
            | Step::Cancel(false)
            | Step::Refresh(false) => {}
        }
        drain_ready(self.runtime.as_mut()).await?;
        let current = self.drawn.borrow().request;
        if let Some(previous) = previous.filter(|previous| Some(*previous) != current) {
            self.backend.wait_for_cancel(previous).await?;
        }
        Ok(())
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut state = self.drawn.borrow().state.clone();
        state.cancelled_requests = self.backend.cancelled_requests();
        state
    }

    pub fn observed_dispatches(&self) -> u64 {
        #[cfg(feature = "observation")]
        if let Some(collector) = &self.collector {
            return collector
                .records()
                .last()
                .map_or(0, |record| record.sequence);
        }
        0
    }

    pub fn frames(&self) -> usize {
        self.drawn.borrow().frames
    }

    /// Leave the real event loop parked while measuring idle behavior.
    pub async fn idle(&mut self, duration: Duration) -> io::Result<()> {
        tokio::select! {
            biased;
            result = &mut self.runtime => result.and_then(|()| Err(ended())),
            _ = tokio::time::sleep(duration) => Ok(()),
        }
    }

    pub async fn finish(mut self) -> io::Result<()> {
        self.send(Action::Quit)?;
        self.runtime.as_mut().await
    }

    fn send(&self, action: Action) -> io::Result<()> {
        self.actions.send(action).map_err(|_| ended())
    }

    fn input(&self, event: RawEvent) -> io::Result<()> {
        self.events.send(event).map_err(|_| ended())
    }
}

async fn drain_ready(mut runtime: Pin<&mut dyn Future<Output = io::Result<()>>>) -> io::Result<()> {
    // The injected raw sender writes directly to the runtime's queue. The loop is
    // unconstrained so Pending means both queues were drained, not a cooperative
    // yield. The backend separately acknowledges completion or destruction.
    match poll_fn(|cx| Poll::Ready(runtime.as_mut().poll(cx))).await {
        Poll::Pending => Ok(()),
        Poll::Ready(result) => result.and_then(|()| Err(ended())),
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn ended() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the scenario event loop ended")
}
