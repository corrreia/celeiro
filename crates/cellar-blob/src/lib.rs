//! Object storage for binding data (R2 buckets, KV namespaces). One trait,
//! one implementation per store: S3 today, Azure Blob later.

mod backend;
mod s3;

pub use backend::*;
pub use s3::S3Backend;
