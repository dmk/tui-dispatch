//! Run with `cargo bench --offline -p tui-dispatch-components --bench command_palette`.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    hint::black_box,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    time::Instant,
};

use tui_dispatch_components::CommandPalette;
use tui_dispatch_core::{testing::key, Command, CommandRegistry, DefaultBindingContext};

struct CountingAllocator;
static TRACK: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: all pointers and layouts are forwarded unchanged to System.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if TRACK.load(Relaxed) {
            ALLOCS.fetch_add(1, Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if TRACK.load(Relaxed) {
            ALLOCS.fetch_add(1, Relaxed);
        }
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

const SAMPLES: usize = 7;

fn measure(label: &str, iterations: usize, mut run: impl FnMut(usize)) {
    let mut samples = [0.0; SAMPLES];
    for i in 0..iterations {
        run(i);
    }
    for sample in &mut samples {
        let start = Instant::now();
        for i in 0..iterations {
            run(i);
        }
        *sample = start.elapsed().as_secs_f64() * 1e9 / iterations as f64;
    }
    // Count separately so allocation counter updates stay out of the latency samples.
    ALLOCS.store(0, Relaxed);
    TRACK.store(true, Relaxed);
    for i in 0..iterations {
        run(i);
    }
    TRACK.store(false, Relaxed);
    samples.sort_by(f64::total_cmp);
    println!(
        "{label:18} n={iterations:7} ns/op min={:10.1} median={:10.1} max={:10.1} allocs/op={:.2}",
        samples[0],
        samples[SAMPLES / 2],
        samples[SAMPLES - 1],
        ALLOCS.load(Relaxed) as f64 / iterations as f64,
    );
}

fn main() {
    for count in [32, 256, 1024] {
        println!("commands={count} samples={SAMPLES}");
        let mut registry = CommandRegistry::<usize, usize>::new();
        for index in 0..count {
            let category = ["Open", "Close", "Search", "Move"][index % 4];
            let command = Command::new(
                format!("view-{index:04}"),
                format!("{category} document {index:04}"),
                move |_| index,
            )
            .enabled(move |limit| index < *limit);
            let command = if index < 26 {
                command.keys([format!("ctrl+{}", char::from(b'a' + index as u8))])
            } else {
                command
            };
            registry.register(command).unwrap();
        }
        let state = count / 2;
        let shortcut = key("ctrl+i");
        measure("key lookup", 200_000, |_| {
            black_box(
                registry
                    .keybindings()
                    .get_command_ref(black_box(&shortcut), DefaultBindingContext),
            );
        });
        measure("invoke shortcut", 200_000, |_| {
            black_box(registry.invoke_key(black_box(&shortcut), black_box(&state)));
        });
        measure("generate help", 500, |_| {
            black_box(registry.help(black_box(&state)));
        });
        measure("open palette", 500, |_| {
            black_box(CommandPalette::from_registry(&registry, black_box(&state)));
        });
        let mut palette = CommandPalette::from_registry(&registry, &state);
        let queries = ["search", "open 00", "CTRL+i", "missing"];
        measure("warm search", 2_000, |index| {
            palette.search(black_box(queries[index % queries.len()]));
            black_box(palette.entries());
        });
    }
}
