// SPDX-License-Identifier: 0BSD
//! Outside HTTPS and `podssh` reachability prober, multi-vantage comparator,
//! dual-clock heartbeat evaluator, and stateful alert sinks.

#![forbid(unsafe_code)]

pub mod config;
pub mod http_probe;
pub mod runner;
pub mod sinks;
pub mod smtp;
pub mod ssh_probe;

#[cfg(test)]
mod test_servers;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_audit;
#[cfg(test)]
mod tests_extra;

pub use config::{
    AlertSinksConfig, GitHubIssueSinkConfig, HeartbeatTargetConfig, HttpsTargetConfig, PeerVantageConfig,
    PersistedNodeClock, PodsshTargetConfig, ProbeConfig, ProbeStateFile, SmtpSinkConfig, WebhookSinkConfig,
};
pub use http_probe::{HttpClient, probe_https_target, redact_url};
pub use podstat_schema as schema;
pub use runner::{run_probe_cycle, run_probe_cycle_with_env};
pub use sinks::{deliver_transition, deliver_transition_with_env};
pub use smtp::{send_smtp_mail, send_smtp_mail_with_env};
pub use ssh_probe::probe_podssh_target;
