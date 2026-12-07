//! R2 bucket bindings for workerd, backed by external object storage.

mod backend_err;
pub mod logic;
pub mod protocol;
pub mod server;

pub use server::{BUCKET_HEADER, serve};
