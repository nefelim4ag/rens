//! Everything k8r does that is not drawing: clusters, resources, actions and settings.

pub mod error;
pub mod format;
pub mod json;
pub mod kinds;
pub mod model;
pub mod theme;

pub use error::{Error, Result};
