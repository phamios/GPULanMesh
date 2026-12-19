use std::{net::SocketAddr, path::PathBuf};

use anyhow::{Context, Result};
use lanmesh_proto::{DEFAULT_API_PORT, DEFAULT_RPC_PORT};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Display name; defaults to the hostname.
    #[serde(default)]
    pub node_name: String,
    /// Nodes only see beacons from the same cluster name *and* secret.
    #[serde(default = "d_cluster")]
    pub cluster: String,
    /// Shared secret: signs beacons and authenticates node->node calls.
    pub secret: String,
    /// Gateway (OpenAI + Anthropic API + dashboard) listen address.
    #[serde(default = "d_api_listen")]
    pub api_listen: SocketAddr,
    /// Optional key clients (Claude Code, apps) must send. Empty = open on the LAN.
    #[serde(default)]
    pub api_key: String,
    /// Folder that holds llama.cpp binaries (`llama-server`, `rpc-server`).
    #[serde(default = "d_bin_dir")]
    pub llama_bin_dir: PathBuf,
    /// Extra unicast peers for networks that block UDP broadcast (IP or IP:port).
    #[serde(default)]
    pub static_peers: Vec<String>,
    #[serde(default = "d_beacon_ms")]
    pub beacon_interval_ms: u64,
    #[serde(default)]
    pub sharing: SharingConfig,
    /// Manual GPU description when auto-detection can't see it (e.g. AMD on Windows).
    #[serde(default)]
    pub gpu_override: Vec<GpuOverride>,
    #[serde(default)]
    pub models: Vec<ModelConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharingConfig {
    /// Share this machine's CPU/RAM/GPU with the mesh through llama.cpp RPC.
    #[serde(default = "d_true")]
    pub enabled: bool,
    /// RAM kept for the OS and your own apps, MiB.
    #[serde(default = "d_reserve_ram")]
    pub reserve_ram_mb: u64,
    /// VRAM kept free on every GPU, MiB.
    #[serde(default = "d_reserve_vram")]
    pub reserve_vram_mb: u64,
    /// Hard cap on shared memory per endpoint, MiB (0 = no cap).
    #[serde(default)]
    pub max_share_mb: u64,
    /// IP address rpc-server binds to. Use your LAN IP to avoid exposing it elsewhere.
    #[serde(default = "d_rpc_host")]
    pub rpc_bind: String,
    #[serde(default = "d_rpc")]
    pub rpc: Vec<RpcInstance>,
}

impl Default for SharingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_ram_mb: d_reserve_ram(),
            reserve_vram_mb: d_reserve_vram(),
            max_share_mb: 0,
            rpc_bind: d_rpc_host(),
            rpc: d_rpc(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcInstance {
    pub port: u16,
    /// Passed to `rpc-server -d`. "" = backend default (GPU if the build has one).
    /// Use "CPU" for a RAM-only endpoint next to a GPU one.
    #[serde(default)]
    pub device: String,
    /// CPU threads for this rpc-server (0 = llama.cpp default).
    #[serde(default)]
    pub threads: u32,
    /// Keep received tensors on local disk (`-c`): reloads skip the network transfer.
    #[serde(default = "d_true")]
    pub cache: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuOverride {
    pub name: String,
    pub vram_mb: u64,
    #[serde(default = "d_vendor")]
    pub vendor: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelMode {
    /// Split the model across this machine + RPC peers (one big model).
    Distributed,
    /// Run the whole model on this machine only (a replica the mesh load-balances).
    Local,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    pub id: String,
    /// GGUF path. For split files give the `-00001-of-0000N.gguf` part.
    pub path: PathBuf,
    #[serde(default = "d_mode")]
    pub mode: ModelMode,
    /// Names clients may use. Globs allowed: "claude-*" lets Claude Code's model names land here.
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default = "d_ctx")]
    pub ctx_size: u32,
    /// Concurrent request slots (`-np`).
    #[serde(default = "d_parallel")]
    pub parallel: u32,
    #[serde(default = "d_true")]
    pub auto_start: bool,
    /// Wait until this many remote sharing nodes are visible before auto-start.
    #[serde(default)]
    pub min_peers: usize,
    /// Use this machine's own GPU(s) directly.
    #[serde(default = "d_true")]
    pub use_local_gpus: bool,
    /// Memory for KV cache + compute buffers, MiB (spread across participants).
    #[serde(default = "d_kv")]
    pub kv_reserve_mb: u64,
    /// Max remote RPC endpoints to use (more = more network hops per token).
    #[serde(default = "d_max_remote")]
    pub max_remote: usize,
    /// CPU threads for llama-server (0 = auto).
    #[serde(default)]
    pub threads: u32,
    /// Seconds to wait for the model to load (tensors cross the LAN on first load).
    #[serde(default = "d_load_timeout")]
    pub load_timeout_s: u64,
    /// Raw extra llama-server args, e.g. ["--cpu-moe"] or ["-ot", "exps=CPU"].
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Internal port for llama-server (0 = auto).
    #[serde(default)]
    pub internal_port: u16,
}

fn d_cluster() -> String {
    "lanmesh".into()
}
fn d_api_listen() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], DEFAULT_API_PORT))
}
fn d_bin_dir() -> PathBuf {
    PathBuf::from("llama")
}
fn d_beacon_ms() -> u64 {
    2000
}
fn d_true() -> bool {
    true
}
fn d_reserve_ram() -> u64 {
    3072
}
fn d_reserve_vram() -> u64 {
    512
}
fn d_rpc_host() -> String {
    "0.0.0.0".into()
}
fn d_rpc() -> Vec<RpcInstance> {
    vec![RpcInstance {
        port: DEFAULT_RPC_PORT,
        device: String::new(),
        threads: 0,
        cache: true,
    }]
}
fn d_vendor() -> String {
    "other".into()
}
fn d_mode() -> ModelMode {
    ModelMode::Distributed
}
fn d_ctx() -> u32 {
    32768
}
fn d_parallel() -> u32 {
    1
}
fn d_kv() -> u64 {
    4096
}
fn d_max_remote() -> usize {
    16
}
fn d_load_timeout() -> u64 {
    3600
}

impl Config {
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading {} (run `lanmesh init` first)", path.display()))?;
        // Windows editors (and PowerShell 5.1's `-Encoding utf8`) may prepend a BOM.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let mut cfg: Config =
            toml::from_str(text).with_context(|| format!("parsing {}", path.display()))?;
        if cfg.node_name.is_empty() {
            cfg.node_name = sysinfo::System::host_name().unwrap_or_else(|_| "node".into());
        }
        // Relative paths are relative to the config file, so the app folder is portable.
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let base = abs.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        if cfg.llama_bin_dir.is_relative() {
            cfg.llama_bin_dir = base.join(&cfg.llama_bin_dir);
        }
        for m in &mut cfg.models {
            if m.path.is_relative() {
                m.path = base.join(&m.path);
            }
        }
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.secret.len() >= 8,
            "`secret` must be at least 8 characters"
        );
        let mut ids = std::collections::HashSet::new();
        for m in &self.models {
            anyhow::ensure!(
                ids.insert(m.id.to_lowercase()),
                "duplicate model id `{}`",
                m.id
            );
        }
        let mut ports = std::collections::HashSet::new();
        for r in &self.sharing.rpc {
            anyhow::ensure!(ports.insert(r.port), "duplicate rpc port {}", r.port);
        }
        Ok(())
    }

    pub fn bin(&self, name: &str) -> PathBuf {
        self.bin_any(&[name])
    }

    /// First of `names` found in `llama_bin_dir`; otherwise the first name, resolved via PATH.
    /// Lets one config work across llama.cpp builds that renamed a tool
    /// (`rpc-server` became `ggml-rpc-server`).
    pub fn bin_any(&self, names: &[&str]) -> PathBuf {
        let exe = |n: &str| {
            if cfg!(windows) {
                format!("{n}.exe")
            } else {
                n.to_owned()
            }
        };
        names
            .iter()
            .map(|n| self.llama_bin_dir.join(exe(n)))
            .find(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from(exe(names[0])))
    }
}

/// Starter config tailored to the detected hardware.
pub fn template(caps: &lanmesh_proto::Capabilities, with_model: bool) -> String {
    let secret = uuid::Uuid::new_v4().simple().to_string();
    let has_gpu = caps.gpus.iter().any(|g| !g.unified_memory);
    let rpc = if has_gpu {
        format!(
            r#"# GPU endpoint (VRAM)
[[sharing.rpc]]
port = {p}
device = ""        # backend default = GPU for CUDA/Vulkan/Metal builds
cache = true

# Also share system RAM through a second, CPU-only endpoint.
[[sharing.rpc]]
port = {p2}
device = "CPU"
cache = true
"#,
            p = DEFAULT_RPC_PORT,
            p2 = DEFAULT_RPC_PORT + 1
        )
    } else {
        format!(
            r#"[[sharing.rpc]]
port = {p}
device = ""        # CPU build -> shares system RAM + CPU cores
cache = true
"#,
            p = DEFAULT_RPC_PORT
        )
    };
    let model = if with_model {
        r#"
# A model this machine coordinates. Only the coordinator needs the GGUF file:
# the other machines receive their slice of tensors over the LAN.
[[models]]
id = "deepseek-v4-flash"
path = "models/DeepSeek-V4-Flash-UD-IQ3_XXS-00001-of-00003.gguf"
mode = "distributed"
aliases = ["deepseek*", "claude-*"]   # Claude Code model names map here
ctx_size = 32768
parallel = 1
auto_start = true
min_peers = 0
use_local_gpus = true
kv_reserve_mb = 4096
max_remote = 16
# MoE tip: keep attention on GPUs, expert tensors in RAM:
# extra_args = ["--cpu-moe"]
extra_args = []
"#
    } else {
        r#"
# This node only shares resources. To coordinate a model, add a [[models]] block
# (see config.example.toml).
"#
    };
    format!(
        r#"# LanMesh node configuration
node_name = ""                 # empty = hostname
cluster = "lanmesh"
secret = "{secret}"   # COPY THIS SAME VALUE TO EVERY MACHINE
api_listen = "0.0.0.0:{api}"
api_key = ""                    # set to require a key from Claude Code / apps
llama_bin_dir = "llama"
static_peers = []               # e.g. ["192.168.1.10"] if UDP broadcast is blocked
beacon_interval_ms = 2000

[sharing]
enabled = true
reserve_ram_mb = 3072
reserve_vram_mb = 512
max_share_mb = 0
rpc_bind = "0.0.0.0"

{rpc}{model}"#,
        api = DEFAULT_API_PORT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lanmesh_proto::{Capabilities, GpuInfo, GpuVendor};

    fn parse(s: &str) -> Config {
        let c: Config = toml::from_str(s).expect("config parses");
        c.validate().expect("config validates");
        c
    }

    #[test]
    fn examples_parse() {
        let x = parse(include_str!("../../../examples/xeon-coordinator.toml"));
        assert_eq!(x.models[0].mode, ModelMode::Distributed);
        assert!(!x.sharing.enabled);
        let g = parse(include_str!("../../../examples/worker-gpu.toml"));
        assert_eq!(g.sharing.rpc.len(), 2);
        parse(include_str!("../../../examples/worker-cpu.toml"));
    }

    #[test]
    fn templates_parse() {
        let mut caps = Capabilities::default();
        parse(&template(&caps, true));
        caps.gpus.push(GpuInfo {
            name: "RTX".into(),
            vendor: GpuVendor::Nvidia,
            vram_total_mb: 8192,
            vram_free_mb: 8000,
            unified_memory: false,
        });
        let c = parse(&template(&caps, false));
        assert_eq!(c.sharing.rpc[1].device, "CPU");
    }
}
