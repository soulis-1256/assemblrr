pub mod catalog;
pub mod compose;
pub mod config;
pub mod docker;
pub mod error;
pub mod events;
pub mod playback;
pub mod profile;
pub mod requests;
pub mod services;
pub mod setup;

pub use error::{CoreError, CoreResult};
pub use events::EventBus;
