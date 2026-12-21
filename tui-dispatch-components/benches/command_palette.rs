//! Run with `cargo bench --offline -p tui-dispatch-components --bench command_palette`.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::RefCell,
    hint::black_box,
    rc::Rc,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    time::Instant,
};

use tui_dispatch_components::{CommandPalette, ComponentHost, Mounted, MountedCommandPalette};
use tui_dispatch_core::{
    testing::{key, RenderHarness},
    Action, Command, CommandRegistry, DefaultBindingContext, EventBus, EventKind,
    EventRoutingState, EventType, HandlerResponse, Keybindings, NumericComponentId,
};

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
        "{label:24} n={iterations:7} ns/op min={:10.1} median={:10.1} max={:10.1} allocs/op={:.2}",
        samples[0],
        samples[SAMPLES / 2],
        samples[SAMPLES - 1],
        ALLOCS.load(Relaxed) as f64 / iterations as f64,
    );
}

fn registry<S: 'static, A>(
    count: usize,
    limit: impl Fn(&S) -> usize + Copy + 'static,
    action: impl Fn(usize) -> A + Copy + 'static,
) -> CommandRegistry<S, A> {
    let mut registry = CommandRegistry::new();
    for index in 0..count {
        let category = ["Open", "Close", "Search", "Move"][index % 4];
        let command = Command::new(
            format!("view-{index:04}"),
            format!("{category} document {index:04}"),
            move |_| action(index),
        )
        .enabled(move |state| index < limit(state));
        let command = if index < 26 {
            command.keys([format!("ctrl+{}", char::from(b'a' + index as u8))])
        } else {
            command
        };
        registry.register(command).unwrap();
    }
    registry
}

fn main() {
    for count in [32, 256, 1024] {
        println!("commands={count} samples={SAMPLES}");
        let registry = registry(count, |limit: &usize| *limit, |index| index);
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
        measure_mounted(count);
        measure_palette_setup(count);
    }
}

const PALETTE: NumericComponentId = NumericComponentId(1);

struct State(usize);

impl EventRoutingState<NumericComponentId, DefaultBindingContext> for State {
    fn modal(&self) -> Option<NumericComponentId> {
        Some(PALETTE)
    }

    fn focused(&self) -> Option<NumericComponentId> {
        None
    }

    fn binding_context(&self, _: NumericComponentId) -> DefaultBindingContext {
        DefaultBindingContext
    }

    fn default_context(&self) -> DefaultBindingContext {
        DefaultBindingContext
    }
}

#[derive(Clone, Debug)]
struct Invoke;

impl Action for Invoke {
    fn name(&self) -> &'static str {
        "invoke"
    }
}

fn props(state: &State) -> &State {
    state
}

fn measure_mounted(count: usize) {
    let make_registry = || registry(count, |state: &State| state.0, |_| Invoke);
    let mut standalone = make_registry();
    let shared = Rc::new(RefCell::new(make_registry()));
    let host = ComponentHost::<State, Invoke, _, _>::new();
    let mount_registry = Rc::clone(&shared);
    let mounted = host.mount::<MountedCommandPalette<State, Invoke>, _>(
        move || MountedCommandPalette::new(Rc::clone(&mount_registry)),
        props,
    );
    let mut bus = EventBus::new();
    host.bind(&mut bus, PALETTE, mounted);
    let bindings = Keybindings::new();
    let state = State(count / 2);
    let mut route = |event: &EventKind| bus.handle_event(event, &state, &bindings);
    for input in ["o", "p", "e", "n"] {
        route(&EventKind::Key(key(input)));
    }

    let mut palette = CommandPalette::from_registry(&standalone, &state);
    palette.search("open");
    let edits = [
        EventKind::Key(key("space")),
        EventKind::Key(key("backspace")),
    ];
    measure("standalone input", 2_000, |i| {
        black_box(palette.handle_event(black_box(&edits[i % 2]), &state));
    });
    measure("mounted routed input", 2_000, |i| {
        black_box(route(black_box(&edits[i % 2])));
    });

    let mut terminal = RenderHarness::new(60, 8);
    measure("standalone draw", 500, |_| {
        black_box(terminal.render(|frame| palette.render(frame, frame.area())));
    });
    measure("mounted host draw", 500, |_| {
        black_box(terminal.render(|frame| host.render(mounted, frame, frame.area(), &state)));
    });

    let rebind = |registry: &mut CommandRegistry<State, Invoke>, i| {
        registry.rebind("view-0000", [["f1", "f2"][i % 2]]).unwrap();
    };
    measure("registry rebind", 500, |i| rebind(&mut standalone, i));
    let down = EventKind::Key(key("down"));
    measure("rebind + reopen + input", 500, |i| {
        rebind(&mut standalone, i);
        let mut palette = CommandPalette::from_registry(&standalone, &state);
        palette.search("open");
        black_box(palette.handle_event(&down, &state));
    });
    measure("rebind + mounted input", 500, |i| {
        rebind(&mut shared.borrow_mut(), i);
        black_box(route(&down));
    });
}

const FIELD: NumericComponentId = NumericComponentId(2);
const SHORTCUTS: NumericComponentId = NumericComponentId(3);
type Context = DefaultBindingContext;
type Bus = EventBus<SetupState, SetupAction, NumericComponentId, Context>;
type Host = ComponentHost<SetupState, SetupAction, NumericComponentId, Context>;
type Palette = Mounted<MountedCommandPalette<SetupState, SetupAction>>;
type Registry = CommandRegistry<SetupState, SetupAction>;

#[derive(Clone, Debug)]
enum SetupAction {
    Shortcut,
    Widget,
    Close,
}

impl Action for SetupAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Shortcut => "shortcut",
            Self::Widget => "widget",
            Self::Close => "close",
        }
    }
}

struct SetupState {
    enabled: usize,
    focused: NumericComponentId,
    open: bool,
}

impl EventRoutingState<NumericComponentId, Context> for SetupState {
    fn modal(&self) -> Option<NumericComponentId> {
        self.open.then_some(PALETTE)
    }

    fn focused(&self) -> Option<NumericComponentId> {
        Some(self.focused)
    }

    fn binding_context(&self, _: NumericComponentId) -> Context {
        DefaultBindingContext
    }

    fn default_context(&self) -> Context {
        DefaultBindingContext
    }
}

fn setup_field() -> (Host, Bus) {
    let host = Host::new();
    let mut bus = Bus::new();
    bus.register(FIELD, |_, _| HandlerResponse::action(SetupAction::Widget));
    bus.subscribe(FIELD, EventType::Key);
    (host, bus)
}

fn mount_manually(
    host: &Host,
    bus: &mut Bus,
    registry: Registry,
) -> (Palette, Rc<RefCell<Registry>>) {
    fn props(state: &SetupState) -> &SetupState {
        state
    }

    let registry = Rc::new(RefCell::new(registry));
    let for_palette = Rc::clone(&registry);
    let palette = host.mount::<MountedCommandPalette<SetupState, SetupAction>, _>(
        move || {
            MountedCommandPalette::new(Rc::clone(&for_palette)).with_close(|_| SetupAction::Close)
        },
        props,
    );
    host.bind(bus, PALETTE, palette);
    let for_shortcuts = Rc::clone(&registry);
    bus.register(SHORTCUTS, move |event, state| match event.kind {
        EventKind::Key(key) => for_shortcuts
            .borrow()
            .invoke_key(&key, state)
            .map_or_else(HandlerResponse::ignored, HandlerResponse::action),
        _ => HandlerResponse::ignored(),
    });
    (palette, registry)
}

fn measure_palette_setup(count: usize) {
    if count == 32 {
        measure("manual setup", 10_000, |_| {
            let (host, mut bus) = setup_field();
            black_box(mount_manually(&host, &mut bus, Registry::new()));
        });
        measure("helper setup", 10_000, |_| {
            let (host, mut bus) = setup_field();
            black_box(
                host.mount_command_palette(&mut bus, PALETTE, Registry::new(), |_| {
                    SetupAction::Close
                }),
            );
        });
    }

    let make_registry = || {
        registry(
            count,
            |state: &SetupState| state.enabled,
            |_| SetupAction::Shortcut,
        )
    };
    let (manual_host, mut manual_bus) = setup_field();
    let (manual_palette, manual) = mount_manually(&manual_host, &mut manual_bus, make_registry());
    let (helper_host, mut helper_bus) = setup_field();
    let (helper_palette, helper) =
        helper_host.mount_command_palette(&mut helper_bus, PALETTE, make_registry(), |_| {
            SetupAction::Close
        });
    let manual_rebind = |key: &str| manual.borrow_mut().rebind("view-0000", [key]).unwrap();
    let helper_rebind = |key: &str| helper.rebind("view-0000", [key]).unwrap();
    for (label, host, bus, palette, focused, rebind) in [
        (
            "manual",
            &manual_host,
            &mut manual_bus,
            manual_palette,
            SHORTCUTS,
            &manual_rebind as &dyn Fn(&str),
        ),
        (
            "helper",
            &helper_host,
            &mut helper_bus,
            helper_palette,
            FIELD,
            &helper_rebind,
        ),
    ] {
        let bindings = Keybindings::new();
        let closed = SetupState {
            enabled: count / 2,
            focused,
            open: false,
        };
        let open = SetupState {
            open: true,
            ..closed
        };
        for (operation, event) in [("shortcut", "ctrl+i"), ("fallback", "x")] {
            let input = EventKind::Key(key(event));
            measure(&format!("{label} {operation}"), 200_000, |_| {
                black_box(bus.handle_event(black_box(&input), &closed, &bindings));
            });
        }
        for input in ["o", "p", "e", "n"] {
            bus.handle_event(&EventKind::Key(key(input)), &open, &bindings);
        }
        let edits = [
            EventKind::Key(key("space")),
            EventKind::Key(key("backspace")),
        ];
        measure(&format!("{label} modal input"), 2_000, |i| {
            black_box(bus.handle_event(&edits[i % 2], &open, &bindings));
        });
        let mut terminal = RenderHarness::new(60, 8);
        let mut draw = || {
            black_box(terminal.render(|frame| host.render(palette, frame, frame.area(), &open)));
        };
        measure(&format!("{label} draw"), 500, |_| draw());
        measure(&format!("{label} rebind + draw"), 500, |i| {
            rebind(["f1", "f2"][i % 2]);
            draw();
        });
    }
}
