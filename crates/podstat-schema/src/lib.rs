// SPDX-License-Identifier: 0BSD
//! Versioned wire, telemetry, hostinfo, benchmark, and prober schemas for `podstat`.

pub mod bench;
pub mod hostinfo;
pub mod prober;
pub mod telemetry;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCHEMA_SNAPSHOT_V1: &str = "podstat.snapshot.v1";
pub const SCHEMA_HEARTBEAT_V1: &str = "podstat.heartbeat.v1";
pub const SCHEMA_INFO_V1: &str = "podstat.info.v1";
pub const SCHEMA_BENCH_V1: &str = "podstat.bench.v1";
pub const SCHEMA_PROBE_V1: &str = "podstat.probe.v1";
pub const SCHEMA_WIRE_V1: &str = "podstat.wire.v1";

/// Versioned envelope used by streams, local control sockets, and future fleet hubs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub schema: String,
    pub version: u16,
    pub node_id: String,
    pub seq: u64,
    pub ts_ms: i64,
    pub payload: T,
}

impl<T> Envelope<T> {
    pub fn new(schema: impl Into<String>, node_id: impl Into<String>, seq: u64, ts_ms: i64, payload: T) -> Self {
        Self { schema: schema.into(), version: 1, node_id: node_id.into(), seq, ts_ms, payload }
    }
}

/// Per-collector execution status (explicitly distinguishes unavailable from error).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CollectorStatus {
    Ok,
    Unavailable { reason: String },
    Error { message: String },
}

/// Static node identity sent once on hub handshake or capability change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeDetails {
    pub node_id: String,
    pub hostname: String,
    pub os: String,
    pub kernel: String,
    pub arch: String,
    pub physical_cores: u32,
    pub logical_cores: u32,
    pub mem_total_bytes: u64,
    pub boot_time_s: i64,
    pub agent_version: String,
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

/// Bidirectional wire message contract for future fleet hub addons (push or pull).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireMessage {
    Hello(NodeDetails),
    Frame(Box<telemetry::TelemetryFrame>),
    Heartbeat(prober::HeartbeatV1),
    RollupBatch(Vec<prober::MetricRollupRow>),
    Ack { seq: u64 },
    Command(HubCommand),
    CommandResult(HubCommandResult),
}

/// On-demand control request sent from a fleet hub or local control client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubCommand {
    pub id: String,
    pub action: String,
    #[serde(default)]
    pub args: BTreeMap<String, serde_json::Value>,
}

/// Response to a `HubCommand`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubCommandResult {
    pub id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_and_wire_message_roundtrip() {
        let details = NodeDetails {
            node_id: "node-a".into(),
            hostname: "node-a".into(),
            os: "Debian 13".into(),
            kernel: "6.12.118".into(),
            arch: "x86_64".into(),
            physical_cores: 2,
            logical_cores: 4,
            mem_total_bytes: 4 * 1024 * 1024 * 1024,
            boot_time_s: 1_700_000_000,
            agent_version: "0.1.0-beta.1".into(),
            capabilities: vec!["net".into(), "cpu".into(), "psi".into()],
            labels: BTreeMap::new(),
        };
        let msg = Envelope::new(SCHEMA_WIRE_V1, "node-a", 1, 1_700_000_010_000, WireMessage::Hello(details));
        let json = serde_json::to_string(&msg).expect("serialize envelope");
        let parsed: Envelope<WireMessage> = serde_json::from_str(&json).expect("deserialize envelope");
        assert_eq!(parsed, msg);
    }
}
