//! KV namespace bindings for workerd, backed by external object storage.

mod keys;
mod server;

pub use server::{NAMESPACE_HEADER, serve};
