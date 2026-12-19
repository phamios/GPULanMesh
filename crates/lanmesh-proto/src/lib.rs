//! Wire protocol shared by every LanMesh node.
//!
//! Nodes announce themselves with a signed UDP [`Beacon`] (JSON) on the LAN.
//! The beacon carries everything a coordinator needs to plan a distributed
//! model: hardware capabilities, the llama.cpp RPC endpoints the node shares,
//! and the models the node currently serves through its gateway.

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

pub const PROTOCOL_VERSION: u32 = 1;
pub const DISCOVERY_PORT: u16 = 47800;
pub const DEFAULT_API_PORT: u16 = 47811;
pub const DEFAULT_RPC_PORT: u16 = 50052;

/// Set on requests forwarded node -> node so the receiver serves locally (no loops).
pub const HOP_HEADER: &str = "x-lanmesh-hop";
/// Inter-node auth token header (derived from the cluster secret).
pub const PEER_AUTH_HEADER: &str = "x-lanmesh-peer";

/// Beacons older than this are rejected (replay protection, also tolerates clock skew).
pub const MAX_BEACON_SKEW_MS: u64 = 120_000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Apple,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GpuInfo {
    pub name: String,
    pub vendor: GpuVendor,
    pub vram_total_mb: u64,
    pub vram_free_mb: u64,
    /// Apple Silicon / iGPU: VRAM is carved out of system RAM.
    #[serde(default)]
    pub unified_memory: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Capabilities {
    pub os: String,
    pub arch: String,
    pub cpu_brand: String,
    pub cpu_cores: usize,
    pub cpu_threads: usize,
    pub ram_total_mb: u64,
    pub ram_available_mb: u64,
    pub gpus: Vec<GpuInfo>,
}

impl Capabilities {
    pub fn total_vram_mb(&self) -> u64 {
        self.gpus
            .iter()
            .filter(|g| !g.unified_memory)
            .map(|g| g.vram_total_mb)
            .sum()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProcState {
    Stopped,
    Starting,
    Running,
    Failed,
}

/// A llama.cpp `rpc-server` instance a node shares with the mesh.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcEndpoint {
    pub port: u16,
    /// Value passed to `rpc-server -d` ("" = backend default).
    pub device: String,
    /// True when this endpoint is backed by a GPU (VRAM), false for system RAM.
    pub gpu: bool,
    pub state: ProcState,
    /// Memory the owner allows a coordinator to use, MiB.
    pub budget_mb: u64,
}

/// A model served by a node's gateway (either solo or distributed over RPC peers).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServedModel {
    pub id: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub ready: bool,
    pub active_requests: u32,
    pub ctx_size: u32,
    /// "ip:port" of RPC endpoints leased by this model (other planners must skip them).
    #[serde(default)]
    pub rpc_in_use: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Beacon {
    pub proto: u32,
    pub cluster: String,
    pub node_id: String,
    pub name: String,
    pub version: String,
    pub api_port: u16,
    pub sharing: bool,
    pub rpc: Vec<RpcEndpoint>,
    pub models: Vec<ServedModel>,
    pub caps: Capabilities,
    pub cpu_load_pct: f32,
    /// llama.cpp build tag (e.g. "b7500"). RPC peers must match the coordinator's build.
    #[serde(default)]
    pub llama_version: String,
    pub ts_ms: u64,
    #[serde(default)]
    pub sig: String,
}

type HmacSha256 = Hmac<Sha256>;

fn mac(secret: &str, parts: &[&[u8]]) -> String {
    let mut m = <HmacSha256 as KeyInit>::new_from_slice(secret.as_bytes())
        .expect("hmac accepts any key length");
    for p in parts {
        m.update(p);
    }
    hex::encode(m.finalize().into_bytes())
}

impl Beacon {
    fn signing_bytes(&self) -> Vec<u8> {
        let mut c = self.clone();
        c.sig.clear();
        serde_json::to_vec(&c).expect("beacon serializes")
    }

    pub fn sign(&mut self, secret: &str) {
        self.sig = mac(secret, &[b"beacon\0", &self.signing_bytes()]);
    }

    /// Verifies the signature and freshness. Constant-time compare is not
    /// critical here (LAN discovery), but we still avoid early-exit compare.
    pub fn verify(&self, secret: &str, now_ms: u64) -> Result<(), &'static str> {
        if self.proto != PROTOCOL_VERSION {
            return Err("protocol version mismatch");
        }
        if now_ms.abs_diff(self.ts_ms) > MAX_BEACON_SKEW_MS {
            return Err("stale beacon (check clocks)");
        }
        let expect = mac(secret, &[b"beacon\0", &self.signing_bytes()]);
        if !ct_eq(expect.as_bytes(), self.sig.as_bytes()) {
            return Err("bad signature (different cluster secret?)");
        }
        Ok(())
    }

    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("beacon serializes")
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        serde_json::from_slice(buf).ok()
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Token nodes put in [`PEER_AUTH_HEADER`] when calling each other.
pub fn peer_token(secret: &str, cluster: &str) -> String {
    mac(secret, &[b"peer\0", cluster.as_bytes()])
}

pub fn verify_peer_token(secret: &str, cluster: &str, token: &str) -> bool {
    ct_eq(peer_token(secret, cluster).as_bytes(), token.as_bytes())
}

/// Minimal glob: `*` matches any run of characters, `?` one character. Case-insensitive.
pub fn glob_match(pattern: &str, s: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = s.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

impl ServedModel {
    /// Exact id match beats alias match; returns a rank (lower = better) when matched.
    pub fn match_rank(&self, requested: &str) -> Option<u8> {
        if self.id.eq_ignore_ascii_case(requested) {
            return Some(0);
        }
        if self
            .aliases
            .iter()
            .any(|a| !a.contains(['*', '?']) && a.eq_ignore_ascii_case(requested))
        {
            return Some(1);
        }
        if self
            .aliases
            .iter()
            .any(|a| a.contains(['*', '?']) && glob_match(a, requested))
        {
            return Some(if self.aliases.iter().any(|a| a == "*") {
                3
            } else {
                2
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn beacon() -> Beacon {
        Beacon {
            proto: PROTOCOL_VERSION,
            cluster: "home".into(),
            node_id: "n1".into(),
            name: "xeon".into(),
            version: "0.1.0".into(),
            api_port: DEFAULT_API_PORT,
            sharing: true,
            rpc: vec![],
            models: vec![],
            caps: Capabilities::default(),
            cpu_load_pct: 0.0,
            llama_version: "b7500".into(),
            ts_ms: 1_000_000,
            sig: String::new(),
        }
    }

    #[test]
    fn sign_verify_roundtrip() {
        let mut b = beacon();
        b.sign("s3cret");
        let decoded = Beacon::decode(&b.encode()).unwrap();
        assert!(decoded.verify("s3cret", 1_000_500).is_ok());
        assert!(decoded.verify("other", 1_000_500).is_err());
        assert!(decoded
            .verify("s3cret", 1_000_000 + MAX_BEACON_SKEW_MS + 1)
            .is_err());
        let mut tampered = decoded.clone();
        tampered.sharing = false;
        assert!(tampered.verify("s3cret", 1_000_500).is_err());
    }

    #[test]
    fn globbing() {
        assert!(glob_match("claude-*", "claude-sonnet-4-5-20250929"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("deepseek-?4*", "deepseek-v4-flash"));
        assert!(!glob_match("claude-*", "gpt-4o"));
    }

    #[test]
    fn model_ranking() {
        let m = ServedModel {
            id: "deepseek-v4-flash".into(),
            aliases: vec!["ds".into(), "claude-*".into()],
            ready: true,
            active_requests: 0,
            ctx_size: 0,
            rpc_in_use: vec![],
        };
        assert_eq!(m.match_rank("DeepSeek-V4-Flash"), Some(0));
        assert_eq!(m.match_rank("ds"), Some(1));
        assert_eq!(m.match_rank("claude-haiku-4-5"), Some(2));
        assert_eq!(m.match_rank("gpt"), None);
    }
}
