//! Run a terminal counter with an F12 overlay and an optional Unix socket.

use std::io;

use clap::Parser;
use crossterm::event::{KeyCode, KeyEventKind};
use ratatui::widgets::Paragraph;
use serde::{Deserialize, Serialize};
use tui_dispatch::{debug::DebugLayer, DebugState, EventKind, ReducerResult, Runtime};

#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use tui_dispatch::{
    observe::{DebugCollector, DebugRuntimeExt},
    transport::DebugServer,
};

#[derive(Parser)]
#[command(about = "Run a terminal counter with an F12 debugger overlay")]
struct Args {
    /// Serve snapshots on a new socket inside a private directory.
    #[cfg(unix)]
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Enable processing controls for clients of this socket.
    #[cfg(unix)]
    #[arg(long, requires = "socket")]
    controls: bool,
}

#[derive(Default, DebugState, Serialize, Deserialize)]
struct State {
    count: i32,
}

#[derive(tui_dispatch::Action, Clone, Debug, Serialize, Deserialize)]
enum Action {
    Add(i32),
    Quit,
}

fn reduce(state: &mut State, action: Action) -> ReducerResult {
    if let Action::Add(amount) = action {
        let count = state.count.saturating_add(amount);
        if count != state.count {
            state.count = count;
            return ReducerResult::changed();
        }
    }
    ReducerResult::unchanged()
}

fn map_event(event: &EventKind, _: &State) -> Option<Action> {
    let EventKind::Key(key) = event else {
        return None;
    };
    if key.kind == KeyEventKind::Release {
        return None;
    }
    match key.code {
        KeyCode::Up => Some(Action::Add(1)),
        KeyCode::Down => Some(Action::Add(-1)),
        KeyCode::Char('q') => Some(Action::Quit),
        _ => None,
    }
}

#[cfg(unix)]
async fn serve(path: &Path, controls: bool) -> io::Result<(Runtime<State, Action>, DebugServer)> {
    let state = State::default();
    let collector = DebugCollector::new(serde_json::json!(&state), 64);
    let runtime = Runtime::new(state, reduce).with_observer(collector.observer());
    let overlay = DebugLayer::simple();
    let runtime = if controls {
        runtime.with_debug(overlay.with_processing_controls::<State>(collector.clone()))
    } else {
        runtime.with_debug(overlay)
    };
    let server = DebugServer::bind(path, collector).await?;
    Ok((runtime, server))
}

async fn run(mut runtime: Runtime<State, Action>) -> io::Result<()> {
    let result = match ratatui::try_init() {
        Ok(mut terminal) => {
            runtime
                .run(
                    &mut terminal,
                    |frame, area, state, _| {
                        frame.render_widget(
                            Paragraph::new(format!(
                                "Count: {}\n↑/↓ change count  F12 debug  q quit",
                                state.count
                            )),
                            area,
                        );
                    },
                    map_event,
                    |action| matches!(action, Action::Quit),
                )
                .await
        }
        Err(error) => Err(error),
    };
    ratatui::restore();
    result
}

#[tokio::main]
async fn main() -> io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_variables))]
    let args = Args::parse();
    #[cfg(unix)]
    if let Some(path) = args.socket {
        let (runtime, server) = serve(&path, args.controls).await?;
        let result = run(runtime).await;
        let shutdown = server.shutdown().await;
        return result.and(shutdown);
    }

    run(Runtime::new(State::default(), reduce).with_debug(DebugLayer::simple())).await
}

#[cfg(all(test, unix))]
#[path = "support/socket_tests.rs"]
mod socket_tests;
#[cfg(all(test, unix))]
mod support;
