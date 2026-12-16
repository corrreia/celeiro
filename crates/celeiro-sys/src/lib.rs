//! SYS: celeiro's own API, for workers granted `sys` (dashboards, metrics).
//!
//! Served on two unix sockets, one refusing writes, wired into workerd as the
//! `env.SYS` binding. Every node serves it identically from S3, plus a
//! heartbeat that publishes this node's health and counters for the others,
//! and the collector that turns workerd's traces into those counters.

mod api;
mod heartbeat;
pub mod ids;
pub mod inventory;
pub mod otlp;
mod process;
pub mod telemetry;
pub mod unix_http;

pub use api::serve;
pub use heartbeat::{NodeReport, OtlpReport, Reports, fresh_reports, heartbeat, node_key, now_ms};
pub use telemetry::Telemetry;
