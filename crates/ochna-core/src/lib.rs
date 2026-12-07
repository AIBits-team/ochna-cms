//! Shared foundation for all Ochna crates: configuration, the error type and
//! the dynamic [`Value`] type used for record data and field defaults.

pub mod config;
pub mod error;
pub mod value;

pub use config::Config;
pub use error::{Error, Result};
pub use value::Value;
