#[cfg(all(feature = "fake", not(debug_assertions)))]
compile_error!("feature `fake` is not allowed in release builds");

pub mod app;
pub mod infra;

pub use infra::shell::run;
