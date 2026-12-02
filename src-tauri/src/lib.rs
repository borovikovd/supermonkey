#[cfg(all(feature = "fake", not(debug_assertions)))]
compile_error!("feature `fake` is not allowed in release builds");

pub mod impl_;
pub mod spec;

pub use impl_::shell::run;
