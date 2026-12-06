mod app;
pub mod commands;
pub mod logging;
pub mod menu;
mod platform;
pub mod session;
#[cfg(feature = "web")]
pub mod web;

pub use app::run;
