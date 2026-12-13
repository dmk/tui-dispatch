//! Item 02: equivalent legacy workloads, plus initial checked-registration costs.
#![allow(unexpected_cfgs)]
#[path = "retrospective_support/allocations.rs"]
mod allocations;
mod retrospective_support;
use crossterm::event::KeyEvent;
use retrospective_support::{emit, SAMPLES};
use serde_json::json;
use std::{hint::black_box, time::Instant};
#[cfg(not(retrospective_legacy_keybindings))]
use tui_dispatch_core::ConflictPolicy;
use tui_dispatch_core::{BindingContext, Keybindings};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Context(u8);
const CONTEXTS: [Context; 8] = [
    Context(0),
    Context(1),
    Context(2),
    Context(3),
    Context(4),
    Context(5),
    Context(6),
    Context(7),
];
impl BindingContext for Context {
    fn name(&self) -> &'static str {
        ["a", "b", "c", "d", "e", "f", "g", "h"][self.0 as usize]
    }
    fn from_name(name: &str) -> Option<Self> {
        CONTEXTS.iter().copied().find(|c| c.name() == name)
    }
    fn all() -> &'static [Self] {
        &CONTEXTS
    }
}
fn key(i: usize) -> String {
    // 65 base keys × 8 modifier combinations, all accepted by both parsers.
    let base = match i % 65 {
        n @ 0..=25 => char::from(b'a' + n as u8).to_string(),
        n @ 26..=35 => char::from(b'0' + (n - 26) as u8).to_string(),
        n @ 36..=47 => format!("f{}", n - 35),
        n => [
            "up", "down", "left", "right", "home", "end", "pageup", "pagedown", "insert", "delete",
            "enter", "esc", "[", "]", ",", ".", "space",
        ][n - 48]
            .into(),
    };
    let prefix = [
        "",
        "ctrl+",
        "alt+",
        "ctrl+alt+",
        "shift+",
        "ctrl+shift+",
        "alt+shift+",
        "ctrl+alt+shift+",
    ][i / 65];
    format!("{prefix}{base}")
}
fn event(i: usize) -> KeyEvent {
    tui_dispatch_core::parse_key_string(&key(i)).unwrap()
}
fn fixture(n: usize, contexts: usize, collisions: bool) -> Keybindings<Context> {
    let mut bindings = Keybindings::new();
    for i in 0..n {
        let keys = vec![key(if collisions { i % 8 } else { i })];
        bindings.add_global(format!("global-{i:04}"), keys.clone());
        for context in CONTEXTS.iter().take(contexts) {
            bindings.add(*context, format!("local-{i:04}"), keys.clone());
        }
    }
    bindings
}
fn main() {
    for contexts in [1, 8] {
        for n in [16, 128, 512] {
            for collisions in [false, true] {
                let fixture = fixture(n, contexts, collisions);
                let query = event(0);
                let suffix = format!("contexts={contexts},collisions={collisions}");
                // Warm the OnceLock before measuring the hot path.
                assert!(fixture.get_command_ref(&query, Context(0)).is_some());
                for sample in 0..=SAMPLES {
                    allocations::start();
                    let start = Instant::now();
                    for _ in 0..262_144 {
                        black_box(
                            fixture.get_command_ref(black_box(&query), black_box(Context(0))),
                        );
                    }
                    let elapsed = start.elapsed().as_nanos();
                    let (allocs, bytes) = allocations::stop();
                    assert_eq!(
                        (allocs, bytes),
                        (0, 0),
                        "cached borrowed lookup must not allocate"
                    );
                    emit(
                        &format!("lookup,{suffix}"),
                        n,
                        sample,
                        elapsed,
                        262_144,
                        json!({"allocs":allocs,"bytes":bytes}),
                    );
                }
                for sample in 0..=SAMPLES {
                    // A fresh fixture has no compiled cache; registration/setup is excluded.
                    let cold = self::fixture(n, contexts, collisions);
                    allocations::start();
                    let start = Instant::now();
                    black_box(cold.get_command_ref(&query, Context(0)));
                    let elapsed = start.elapsed().as_nanos();
                    let (allocs, bytes) = allocations::stop();
                    emit(
                        &format!("cold_compile,{suffix}"),
                        n,
                        sample,
                        elapsed,
                        1,
                        json!({"allocs":allocs,"bytes":bytes}),
                    );
                }
                #[cfg(not(retrospective_legacy_keybindings))]
                for sample in 0..=SAMPLES {
                    allocations::start();
                    let start = Instant::now();
                    let result = black_box(fixture.validate());
                    let elapsed = start.elapsed().as_nanos();
                    let (allocs, bytes) = allocations::stop();
                    assert_eq!(result.is_err(), collisions);
                    emit(
                        &format!("validate,{suffix}"),
                        n,
                        sample,
                        elapsed,
                        1,
                        json!({"allocs":allocs,"bytes":bytes}),
                    );
                }
            }
            // Equivalent unchecked registration, with all caller-owned strings prepared.
            for sample in 0..=SAMPLES {
                let entries: Vec<_> = (0..n)
                    .map(|i| (format!("command-{i:04}"), vec![key(i)]))
                    .collect();
                let mut bindings = Keybindings::<Context>::new();
                allocations::start();
                let start = Instant::now();
                for (command, keys) in entries {
                    bindings.add_global(command, keys);
                }
                let elapsed = start.elapsed().as_nanos();
                let (allocs, bytes) = allocations::stop();
                emit(
                    &format!("register_unchecked,contexts={contexts}"),
                    n,
                    sample,
                    elapsed,
                    n,
                    json!({"allocs":allocs,"bytes":bytes}),
                );
                black_box(bindings);
            }
            #[cfg(not(retrospective_legacy_keybindings))]
            for operation in ["register_checked", "replace_checked", "reject_checked"] {
                for sample in 0..=SAMPLES {
                    let mut bindings = fixture(n, contexts, false);
                    let incoming = key(if operation == "register_checked" {
                        n
                    } else {
                        0
                    });
                    allocations::start();
                    let start = Instant::now();
                    let result = bindings.try_add_global(
                        "new",
                        [incoming],
                        if operation == "replace_checked" {
                            ConflictPolicy::Replace
                        } else {
                            ConflictPolicy::Reject
                        },
                    );
                    let elapsed = start.elapsed().as_nanos();
                    let (allocs, bytes) = allocations::stop();
                    assert_eq!(result.is_err(), operation == "reject_checked");
                    emit(
                        &format!("{operation},contexts={contexts}"),
                        n,
                        sample,
                        elapsed,
                        1,
                        json!({"allocs":allocs,"bytes":bytes}),
                    );
                }
            }
        }
    }
}
