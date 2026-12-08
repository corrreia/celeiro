//! SYS: celeiro's own API, for workers granted `sys` (dashboards, metrics).
//!
//! Served on two unix sockets, one refusing writes, wired into workerd as the
//! `env.SYS` binding. Every node serves it identically from S3, plus a
//! heartbeat that publishes this node's health and counters for the others.

mod api;
mod heartbeat;

pub use api::serve;
pub use heartbeat::{NodeReport, heartbeat};
