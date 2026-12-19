//! Shared node state: config, hardware, peers, workers and engines.

use std::{
    collections::HashMap,
    net::IpAddr,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use lanmesh_proto::{peer_token, Beacon, Capabilities, ProcState, ServedModel, PROTOCOL_VERSION};
use serde::Serialize;
use tokio::sync::{Mutex, RwLock};

use crate::{config::Config, engine::Engine, hw::HwProbe, planner, worker::Workers};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize)]
pub struct Peer {
    pub beacon: Beacon,
    pub ip: IpAddr,
    #[serde(skip)]
    pub last_seen: Instant,
    pub age_ms: u64,
}

impl Peer {
    pub fn api_base(&self) -> String {
        format!(
            "http://{}",
            std::net::SocketAddr::new(self.ip, self.beacon.api_port)
        )
    }
}

pub struct Node {
    pub cfg: Config,
    pub node_id: String,
    pub caps: RwLock<Capabilities>,
    pub cpu_load: RwLock<f32>,
    pub sharing: AtomicBool,
    pub peers: RwLock<HashMap<String, Peer>>,
    pub workers: Workers,
    pub engines: Vec<Arc<Engine>>,
    pub http: reqwest::Client,
    pub peer_token: String,
    pub started: Instant,
    pub probe: Mutex<HwProbe>,
    /// llama.cpp build tag from `<llama_bin_dir>/VERSION.txt` (written by the installers).
    pub llama_version: String,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Stable node id persisted next to the config file.
pub fn load_node_id(config_path: &Path) -> String {
    let p = config_path.with_file_name(".lanmesh-node-id");
    if let Ok(s) = std::fs::read_to_string(&p) {
        let s = s.trim().to_owned();
        if !s.is_empty() {
            return s;
        }
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let _ = std::fs::write(&p, &id);
    id
}

impl Node {
    pub fn new(cfg: Config, node_id: String) -> Arc<Self> {
        let mut probe = HwProbe::new(cfg.gpu_override.clone());
        let caps = probe.detect();
        let workers = Workers::new(
            &cfg.sharing,
            cfg.bin_any(&["rpc-server", "ggml-rpc-server"]),
        );
        let engines = cfg
            .models
            .iter()
            .map(|m| Engine::new(m.clone(), cfg.bin("llama-server")))
            .collect();
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .expect("http client");
        let llama_version = std::fs::read_to_string(cfg.llama_bin_dir.join("VERSION.txt"))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        Arc::new(Self {
            llama_version,
            peer_token: peer_token(&cfg.secret, &cfg.cluster),
            sharing: AtomicBool::new(cfg.sharing.enabled),
            node_id,
            caps: RwLock::new(caps),
            cpu_load: RwLock::new(0.0),
            peers: RwLock::new(HashMap::new()),
            workers,
            engines,
            http,
            started: Instant::now(),
            probe: Mutex::new(probe),
            cfg,
        })
    }

    pub fn sharing(&self) -> bool {
        self.sharing.load(Ordering::Relaxed)
    }

    pub async fn set_sharing(&self, on: bool) {
        self.sharing.store(on, Ordering::Relaxed);
        self.workers.set_enabled(on).await;
    }

    pub async fn served_models(&self) -> Vec<ServedModel> {
        let mut v = Vec::new();
        for e in &self.engines {
            v.push(e.served().await);
        }
        v
    }

    pub async fn beacon(&self) -> Beacon {
        let caps = self.caps.read().await.clone();
        let rpc = if self.sharing() {
            self.workers
                .endpoints(&caps, &self.cfg.sharing)
                .await
                .into_iter()
                .filter(|e| e.state == ProcState::Running)
                .collect()
        } else {
            vec![]
        };
        let mut b = Beacon {
            proto: PROTOCOL_VERSION,
            cluster: self.cfg.cluster.clone(),
            node_id: self.node_id.clone(),
            name: self.cfg.node_name.clone(),
            version: VERSION.into(),
            api_port: self.cfg.api_listen.port(),
            sharing: self.sharing(),
            rpc,
            models: self.served_models().await,
            caps,
            cpu_load_pct: *self.cpu_load.read().await,
            llama_version: self.llama_version.clone(),
            ts_ms: now_ms(),
            sig: String::new(),
        };
        b.sign(&self.cfg.secret);
        b
    }

    pub async fn peers_snapshot(&self) -> Vec<Peer> {
        let mut v: Vec<Peer> = self
            .peers
            .read()
            .await
            .values()
            .cloned()
            .map(|mut p| {
                p.age_ms = p.last_seen.elapsed().as_millis() as u64;
                p
            })
            .collect();
        v.sort_by(|a, b| a.beacon.name.cmp(&b.beacon.name));
        v
    }

    /// RPC endpoints on other machines that a planner may lease for `model_id`.
    /// Endpoints already leased by *another* model anywhere in the mesh are skipped.
    pub async fn rpc_candidates(&self, model_id: &str) -> Vec<planner::Participant> {
        let peers = self.peers_snapshot().await;
        let mut leased: Vec<String> = Vec::new();
        for p in &peers {
            for m in &p.beacon.models {
                leased.extend(m.rpc_in_use.iter().cloned());
            }
        }
        for e in &self.engines {
            if !e.cfg.id.eq_ignore_ascii_case(model_id) {
                leased.extend(e.served().await.rpc_in_use);
            }
        }
        let mut out = Vec::new();
        for p in peers {
            // Mismatched llama.cpp builds speak incompatible RPC protocols: skip them.
            if !self.llama_version.is_empty()
                && !p.beacon.llama_version.is_empty()
                && p.beacon.llama_version != self.llama_version
            {
                tracing::warn!(
                    "skipping {}: llama.cpp {} != coordinator {}",
                    p.beacon.name,
                    p.beacon.llama_version,
                    self.llama_version
                );
                continue;
            }
            for ep in &p.beacon.rpc {
                if ep.state != ProcState::Running || ep.budget_mb == 0 {
                    continue;
                }
                let key = std::net::SocketAddr::new(p.ip, ep.port).to_string();
                if leased.contains(&key) {
                    continue;
                }
                let kind = if ep.gpu {
                    planner::Kind::RemoteGpu
                } else {
                    planner::Kind::RemoteCpu
                };
                let dev = if ep.device.is_empty() {
                    if ep.gpu {
                        "GPU"
                    } else {
                        "CPU"
                    }
                } else {
                    &ep.device
                };
                out.push(planner::Participant {
                    label: format!("{} {dev}", p.beacon.name),
                    key,
                    kind,
                    budget_mb: ep.budget_mb,
                });
            }
        }
        out
    }

    pub async fn sharing_peer_count(&self) -> usize {
        self.peers
            .read()
            .await
            .values()
            .filter(|p| !p.beacon.rpc.is_empty())
            .count()
    }
}
