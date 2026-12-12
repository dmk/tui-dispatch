use std::{cell::RefCell, io, rc::Rc};

use crossterm::{
    event::{DisableBracketedPaste, EnableBracketedPaste},
    execute,
};
use tokio::sync::mpsc;
use tui_dispatch::{spawn_event_poller, PollerConfig};

use crate::{app::App, backend::Catalog};

/// Run the offline browser in the current terminal.
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    run_in_terminal(false).await
}

/// Run with the interactive F12 debugger available.
pub async fn run_with_debug() -> Result<(), Box<dyn std::error::Error>> {
    run_in_terminal(true).await
}

async fn run_in_terminal(debug: bool) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(not(feature = "observation"))]
    if debug {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--debug requires the observation build feature",
        )
        .into());
    }

    let (polled, mut input) = mpsc::unbounded_channel();
    let runtime_input = Rc::new(RefCell::new(None));
    let app = App::new(Catalog::bundled()?, |runtime, _host| {
        #[cfg(feature = "observation")]
        let runtime = if debug {
            crate::debugger::attach(runtime, _host)
        } else {
            runtime
        };
        let runtime_input = Rc::clone(&runtime_input);
        runtime.with_event_source(move |tx, stop| {
            runtime_input.replace(Some(tx));
            let config = PollerConfig::default();
            spawn_event_poller(polled.clone(), config.poll_timeout, config.loop_sleep, stop)
        })
    });
    let _restore = RestoreTerminal;
    let mut terminal = ratatui::try_init()?;
    execute!(terminal.backend_mut(), EnableBracketedPaste)?;
    let running = tokio::task::unconstrained(app.run(terminal, |_, _| {}));
    tokio::pin!(running);
    loop {
        // The terminal poller can supply a burst (such as typing and hitting
        // Enter). Let the routed loop settle each event and its actions before
        // the next event reads the search field's controlled text or selection.
        tokio::select! {
            biased;
            result = &mut running => return Ok(result?),
            Some(event) = input.recv() => {
                runtime_input.borrow().as_ref().expect("event source started")
                    .send(event)
                    .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "event loop ended"))?;
            }
        }
    }
}

struct RestoreTerminal;

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        ratatui::restore();
    }
}
