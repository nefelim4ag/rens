//! Everything k8r does that is not drawing: clusters, resources, actions and settings.

pub mod cluster;
pub mod details;
pub mod error;
pub mod files;
pub mod format;
pub mod json;
pub mod kinds;
pub mod kubeconfig;
pub mod model;
pub mod shell_env;
pub mod state;
pub mod theme;
pub mod watch;

pub use error::{Error, Result};
