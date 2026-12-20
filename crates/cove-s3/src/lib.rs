//! S3-compatible object storage for ferabido-cove (M47, E14.16): a pure Rust client with Signature
//! Version 4 and the [`ObjectStore`](cove_core::attachments::ObjectStore) implementation over it. See
//! `docs/dev/storage.md`.

mod client;
mod sign;
mod store;

pub use client::{Head, Listed, S3Client, S3Config, S3Error};
pub use store::S3ObjectStore;
