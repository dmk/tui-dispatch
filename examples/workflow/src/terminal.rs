use std::io;

use crossterm::{
    event::{DisableBracketedPaste, EnableBracketedPaste},
    execute,
};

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

    let app = App::new(Catalog::bundled()?, |runtime, _host| {
        #[cfg(feature = "observation")]
        if debug {
            return crate::debugger::attach(runtime, _host);
        }
        runtime
    });
    let _restore = RestoreTerminal;
    let mut terminal = ratatui::try_init()?;
    execute!(terminal.backend_mut(), EnableBracketedPaste)?;
    app.run(terminal, |_, _| {}).await?;
    Ok(())
}

struct RestoreTerminal;

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        ratatui::restore();
    }
}
