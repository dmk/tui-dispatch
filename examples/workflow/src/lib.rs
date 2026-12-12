//! Crate Scout, an offline terminal browser for Rust crates.

mod app;
mod backend;
#[cfg(feature = "observation")]
mod debugger;
mod state;
mod terminal;
mod ui;

#[cfg(any(test, feature = "scenario"))]
#[path = "../scenario/mod.rs"]
pub mod scenario;

pub use terminal::{run, run_with_debug};
