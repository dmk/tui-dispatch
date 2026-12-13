//! Runtime helpers: core loops plus event-bus routing.

mod bus;
mod core;
#[cfg(feature = "testing-time")]
pub(crate) use self::core::draw_frame;
#[cfg(any(feature = "subscriptions", feature = "tasks"))]
pub(crate) use self::core::RuntimeAction;

#[doc(hidden)]
pub use self::bus::EventBusRouting;
#[cfg(feature = "debug")]
pub use self::core::DebugAdapter;
pub use self::core::{
    Direct, DispatchErrorPolicy, EffectContext, PollerConfig, RenderContext, Runtime,
    RuntimeActionSender, RuntimeStore,
};

#[cfg(feature = "debug")]
pub use self::core::{ProcessingCommand, RestorePolicy};

/// A synchronous admission failure carrying the original action.
pub use tokio::sync::mpsc::error::TrySendError as ActionSendError;
