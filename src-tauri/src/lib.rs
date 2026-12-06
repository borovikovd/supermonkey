#[cfg(all(feature = "fake", not(debug_assertions)))]
compile_error!("feature `fake` is not allowed in release builds");
#[cfg(all(feature = "web", not(debug_assertions)))]
compile_error!("feature `web` is not allowed in release builds");

pub mod db;
pub mod engine;
pub mod gmail;
pub mod host;
pub mod mime;
pub mod model;
#[cfg(feature = "fake")]
pub mod testkit;

pub use host::run;
