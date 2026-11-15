//! Runtime helpers: core loops plus event-bus routing.

mod bus;
mod core;
#[cfg(feature = "testing-time")]
pub(crate) use self::core::draw_frame;

#[doc(hidden)]
pub use self::bus::EventBusRouting;
#[cfg(feature = "debug")]
pub use self::core::DebugAdapter;
pub use self::core::{
    Direct, DispatchErrorPolicy, EffectContext, PollerConfig, RenderContext, Runtime, RuntimeStore,
};

#[cfg(all(feature = "debug", feature = "tasks"))]
pub(crate) use self::core::RuntimeAction;

#[cfg(feature = "debug")]
pub use self::core::{ProcessingCommand, RestorePolicy};
