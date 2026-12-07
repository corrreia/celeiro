//! R2 bucket bindings for workerd, backed by external object storage.

pub mod backend;
pub mod logic;
pub mod protocol;
pub mod s3;
pub mod server;

pub use s3::S3Backend;
pub use server::{BUCKET_HEADER, serve};
