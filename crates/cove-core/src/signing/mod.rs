//! Signed commits (E20.4 to E20.7).
mod keys;
pub(crate) mod openpgp;
mod settings;
mod verify;
pub use keys::*;
pub use settings::*;
pub use verify::*;
#[cfg(test)]
mod openpgp_tests;
