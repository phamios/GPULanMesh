//! Model engine: owns one `llama-server` process, plans its placement over the
//! mesh, (re)starts it, and reports readiness/load to the router.

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Weak,
    },
    time::Duration,
};

use lanmesh_proto::{ProcState, ServedModel};
use serde::Serialize;
use tokio::sync::{watch, Mutex, RwLock};

use crate::{
    config::{ModelConfig, ModelMode},
    gguf::{self, GgufInfo},
    node::{now_ms, Node},
    planner::{self, Kind, Participant, Plan, PlanInput},
    supervisor::{self, Exit, SharedStatus},
};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Stopped,
    WaitingForPeers,
    Planning,
    Loading,
    Ready,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineStatus {
    pub phase: Phase,
    pub message: String,
    pub since_ms: u64,
    pub plan: Option<Plan>,
    pub gguf: Option<GgufInfo>,
    pub devices: Vec<String>,
    pub tensor_split: Option<String>,
}

pub struct Engine {
    pub cfg: ModelConfig,
    pub bin: PathBuf,
    pub port: u16,
    pub active: Arc<AtomicU32>,
    pub status: RwLock<EngineStatus>,
    pub proc: SharedStatus,
    stop_tx: Mutex<Option<watch::Sender<bool>>>,
}

/// Decrements the active-request counter when the response (incl. stream) ends.
pub struct ActiveGuard(Arc<AtomicU32>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or(18080)
}

impl Engine {
    pub fn new(cfg: ModelConfig, bin: PathBuf) -> Arc<Self> {
        let port = if cfg.internal_port > 0 {
            cfg.internal_port
        } else {
            free_port()
        };
        Arc::new(Self {
            cfg,
            bin,
            port,
            active: Arc::new(AtomicU32::new(0)),
            status: RwLock::new(EngineStatus {
                phase: Phase::Stopped,
                message: "stopped".into(),
                since_ms: now_ms(),
                plan: None,
                gguf: None,
                devices: vec![],
                tensor_split: None,
            }),
            proc: Arc::new(RwLock::new(Default::default())),
            stop_tx: Mutex::new(None),
        })
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn acquire(&self) -> ActiveGuard {
        self.active.fetch_add(1, Ordering::Relaxed);
        ActiveGuard(self.active.clone())
    }

    pub async fn phase(&self) -> Phase {
        self.status.read().await.phase
    }

    pub async fn served(&self) -> ServedModel {
        let st = self.status.read().await;
        let leased = matches!(st.phase, Phase::Loading | Phase::Ready);
        ServedModel {
            id: self.cfg.id.clone(),
            aliases: self.cfg.aliases.clone(),
            ready: st.phase == Phase::Ready,
            active_requests: self.active.load(Ordering::Relaxed),
            ctx_size: self.cfg.ctx_size,
            rpc_in_use: if leased {
                st.plan.as_ref().map(|p| p.rpc.clone()).unwrap_or_default()
            } else {
                vec![]
            },
        }
    }

    async fn set(&self, phase: Phase, msg: impl Into<String>) {
        let msg = msg.into();
        let mut s = self.status.write().await;
        if s.phase != phase || s.message != msg {
            tracing::info!("[{}] {:?}: {}", self.cfg.id, phase, msg);
        }
        s.phase = phase;
        s.message = msg;
        s.since_ms = now_ms();
    }

    pub async fn start(self: &Arc<Self>, node: &Arc<Node>) {
        let mut g = self.stop_tx.lock().await;
        if g.is_some() {
            return;
        }
        let (tx, rx) = watch::channel(false);
        *g = Some(tx);
        tokio::spawn(run_engine(self.clone(), Arc::downgrade(node), rx));
    }

    pub async fn stop(&self) {
        if let Some(tx) = self.stop_tx.lock().await.take() {
            let _ = tx.send(true);
        }
        self.set(Phase::Stopped, "stopped").await;
    }

    pub async fn restart(self: &Arc<Self>, node: &Arc<Node>) {
        self.stop().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        self.start(node).await;
    }

    /// Plan without starting (dashboard "dry run").
    pub async fn dry_plan(&self, node: &Node) -> anyhow::Result<(GgufInfo, Plan)> {
        let path = self.cfg.path.clone();
        let info = tokio::task::spawn_blocking(move || gguf::inspect(&path)).await??;
        let local = local_devices(&self.bin, &[]).await;
        let plan = make_plan(self, node, &info, &local).await;
        Ok((info, plan))
    }
}

/// Parse `llama-server --list-devices` lines: `  CUDA0: NVIDIA GeForce RTX 3060 (12288 MiB, 11500 MiB free)`.
pub fn parse_devices(out: &str) -> Vec<(String, u64)> {
    out.lines()
        .filter_map(|l| {
            let l = l.trim();
            let (name, _) = l.split_once(':')?;
            if name.contains(' ') || name.eq_ignore_ascii_case("cpu") || name.is_empty() {
                return None;
            }
            let open = l.rfind('(')?;
            let inner = l[open + 1..].trim_end_matches(')');
            let mib = |i: usize| {
                inner
                    .split(',')
                    .nth(i)
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0)
            };
            // Accelerator-only entries (e.g. `BLAS: Accelerate (0 MiB, 0 MiB free)`) hold no
            // layers and are not part of the --tensor-split order.
            if mib(0) == 0 {
                return None;
            }
            Some((l.to_owned(), mib(1)))
        })
        .collect()
}

/// Ask llama.cpp which devices it sees (local GPUs + the given RPC servers), in split order.
async fn local_devices(bin: &std::path::Path, rpc: &[String]) -> Option<Vec<(String, u64)>> {
    // Order matters: llama.cpp handles `--list-devices` as soon as it is parsed,
    // so `--rpc` must come first or the RPC devices are not registered yet.
    let mut args = Vec::new();
    if !rpc.is_empty() {
        args.push("--rpc".to_string());
        args.push(rpc.join(","));
    }
    args.push("--list-devices".to_string());
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(&args)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    // An unreachable or busy RPC server can stall device probing: give up (and kill it) after 30 s.
    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .ok()?
        .ok()?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Some(parse_devices(&text))
}

async fn make_plan(
    e: &Engine,
    node: &Node,
    info: &GgufInfo,
    local: &Option<Vec<(String, u64)>>,
) -> Plan {
    let caps = node.caps.read().await.clone();
    let reserve_vram = node.cfg.sharing.reserve_vram_mb;
    let mut host_budget = caps
        .ram_available_mb
        .saturating_sub(node.cfg.sharing.reserve_ram_mb);

    let mut local_gpus: Vec<Participant> = Vec::new();
    if e.cfg.use_local_gpus {
        match local {
            Some(devs) => {
                for (line, free) in devs.iter().filter(|(l, _)| !l.contains("RPC")) {
                    let name = line.split(':').next().unwrap_or_default().trim().to_owned();
                    let mut budget = free.saturating_sub(reserve_vram);
                    // Metal on Apple Silicon: GPU memory *is* host RAM.
                    if name.to_lowercase().starts_with("metal") || name.starts_with("MTL") {
                        budget = budget.min(host_budget);
                        host_budget = host_budget.saturating_sub(budget);
                    }
                    local_gpus.push(Participant {
                        label: format!("local {name}"),
                        key: name,
                        kind: Kind::LocalGpu,
                        budget_mb: budget,
                    });
                }
            }
            None => {
                for (i, g) in caps
                    .gpus
                    .iter()
                    .enumerate()
                    .filter(|(_, g)| !g.unified_memory)
                {
                    local_gpus.push(Participant {
                        key: format!("GPU{i}"),
                        label: format!("local {}", g.name),
                        kind: Kind::LocalGpu,
                        budget_mb: g.vram_free_mb.saturating_sub(reserve_vram),
                    });
                }
            }
        }
    }
    let remotes = match e.cfg.mode {
        ModelMode::Distributed => node.rpc_candidates(&e.cfg.id).await,
        ModelMode::Local => vec![],
    };
    planner::plan(&PlanInput {
        model_mb: info.total_mb(),
        // Unknown architectures: assume ~1 GiB per layer granularity.
        layers: info
            .layers
            .unwrap_or_else(|| (info.total_mb() / 1024).clamp(16, 128) as u32),
        kv_reserve_mb: e.cfg.kv_reserve_mb,
        host_budget_mb: host_budget,
        local_gpus,
        remotes,
        max_remote: e.cfg.max_remote,
    })
}

fn server_args(e: &Engine, plan: &Plan, split: &Option<String>) -> Vec<String> {
    let c = &e.cfg;
    let mut a: Vec<String> = vec![
        "-m".into(),
        c.path.display().to_string(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        e.port.to_string(),
        "--alias".into(),
        c.id.clone(),
        "-c".into(),
        c.ctx_size.to_string(),
        "-np".into(),
        c.parallel.max(1).to_string(),
        "--jinja".into(),
        "-ngl".into(),
        plan.ngl.to_string(),
    ];
    if !plan.rpc.is_empty() {
        a.push("--rpc".into());
        a.push(plan.rpc.join(","));
    }
    if let Some(s) = split {
        a.push("--tensor-split".into());
        a.push(s.clone());
    }
    if c.threads > 0 {
        a.push("-t".into());
        a.push(c.threads.to_string());
    }
    a.extend(c.extra_args.iter().cloned());
    a
}

async fn health(http: &reqwest::Client, base: &str) -> bool {
    matches!(
        http.get(format!("{base}/health")).timeout(Duration::from_secs(3)).send().await,
        Ok(r) if r.status().is_success()
    )
}

async fn run_engine(e: Arc<Engine>, node: Weak<Node>, mut stop: watch::Receiver<bool>) {
    let mut backoff = Duration::from_secs(5);
    loop {
        if *stop.borrow() {
            return;
        }
        let Some(n) = node.upgrade() else { return };

        // 1. Inspect GGUF.
        e.set(Phase::Planning, "reading GGUF metadata").await;
        let path = e.cfg.path.clone();
        let info = match tokio::task::spawn_blocking(move || gguf::inspect(&path)).await {
            Ok(Ok(i)) => i,
            Ok(Err(err)) => {
                e.set(Phase::Failed, format!("{err:#}")).await;
                drop(n);
                if supervisor::sleep_or_stop(Duration::from_secs(30), &mut stop).await {
                    return;
                }
                continue;
            }
            Err(err) => {
                e.set(Phase::Failed, err.to_string()).await;
                return;
            }
        };
        e.status.write().await.gguf = Some(info.clone());

        // 2. Wait for peers (distributed only).
        if e.cfg.mode == ModelMode::Distributed && e.cfg.min_peers > 0 {
            loop {
                let have = n.sharing_peer_count().await;
                if have >= e.cfg.min_peers {
                    break;
                }
                e.set(
                    Phase::WaitingForPeers,
                    format!("{have}/{} sharing peers visible", e.cfg.min_peers),
                )
                .await;
                if supervisor::sleep_or_stop(Duration::from_secs(2), &mut stop).await {
                    return;
                }
            }
            // Let late beacons arrive so the plan sees the whole mesh.
            if supervisor::sleep_or_stop(Duration::from_secs(3), &mut stop).await {
                return;
            }
        }

        // 3. Plan.
        e.set(Phase::Planning, "probing devices").await;
        let local = local_devices(&e.bin, &[]).await;
        let plan = make_plan(&e, &n, &info, &local).await;
        e.status.write().await.plan = Some(plan.clone());
        if !plan.feasible {
            e.set(Phase::Failed, plan.summary.clone()).await;
            drop(n);
            // Peers may join later: re-plan periodically.
            if supervisor::sleep_or_stop(Duration::from_secs(20), &mut stop).await {
                return;
            }
            continue;
        }

        // 4. Device order with the chosen RPC servers -> tensor split.
        let devices = local_devices(&e.bin, &plan.rpc).await.unwrap_or_default();
        let lines: Vec<String> = devices.iter().map(|(l, _)| l.clone()).collect();
        let split = planner::tensor_split(&plan, &lines);
        {
            let mut s = e.status.write().await;
            s.devices = lines;
            s.tensor_split = split.clone();
        }

        // 5. Launch.
        let args = server_args(&e, &plan, &split);
        e.set(Phase::Loading, format!("loading — {}", plan.summary))
            .await;
        let http = n.http.clone();
        drop(n);
        let base = e.base_url();
        let timeout = Duration::from_secs(e.cfg.load_timeout_s);
        // Per-launch kill switch: user stop OR watcher-detected failure.
        let (kill_tx, mut kill_rx) = watch::channel(false);
        let kill_tx = Arc::new(kill_tx);
        let forward = {
            let kill_tx = kill_tx.clone();
            let mut user_stop = stop.clone();
            tokio::spawn(async move {
                supervisor::wait_true(&mut user_stop).await;
                let _ = kill_tx.send(true);
            })
        };
        let watcher = {
            let e = e.clone();
            let kill_tx = kill_tx.clone();
            tokio::spawn(async move {
                let t0 = std::time::Instant::now();
                loop {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if e.proc.read().await.state == ProcState::Failed {
                        return;
                    }
                    if health(&http, &base).await {
                        e.set(Phase::Ready, "serving").await;
                        break;
                    }
                    if t0.elapsed() > timeout {
                        e.set(Phase::Failed, "load timeout (raise load_timeout_s; first load sends tensors over the LAN)").await;
                        let _ = kill_tx.send(true);
                        return;
                    }
                }
                // Liveness while ready.
                let mut misses = 0;
                loop {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    if health(&http, &base).await {
                        misses = 0;
                    } else {
                        misses += 1;
                        if misses >= 3 {
                            e.set(Phase::Failed, "health check failing; restarting")
                                .await;
                            let _ = kill_tx.send(true);
                            return;
                        }
                    }
                }
            })
        };
        let started = std::time::Instant::now();
        let exit = supervisor::run(
            &format!("llama-server:{}", e.cfg.id),
            supervisor::command(&e.bin, &args),
            supervisor::render(&e.bin, &args),
            &e.proc,
            &mut kill_rx,
        )
        .await;
        watcher.abort();
        forward.abort();
        if *stop.borrow() {
            return;
        }
        let msg = match exit {
            Exit::Stopped => e.status.read().await.message.clone(),
            Exit::Exited(msg) => msg,
        };
        let tail: Vec<String> = {
            let p = e.proc.read().await;
            p.log_tail
                .iter()
                .skip(p.log_tail.len().saturating_sub(6))
                .cloned()
                .collect()
        };
        e.set(Phase::Failed, format!("{msg}\n{}", tail.join("\n")))
            .await;
        if started.elapsed() > Duration::from_secs(300) {
            backoff = Duration::from_secs(5);
        }
        e.proc.write().await.restarts += 1;
        // Crash -> re-plan and relaunch (the mesh may have changed).
        if supervisor::sleep_or_stop(backoff, &mut stop).await {
            return;
        }
        backoff = (backoff * 2).min(Duration::from_secs(120));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_list_devices() {
        // Real output of llama.cpp b13494 on an M1 Pro.
        let mac = "Available devices:\n  MTL0: Apple M1 Pro (10922 MiB, 10922 MiB free)\n  BLAS: Accelerate (0 MiB, 0 MiB free)\n";
        let d = parse_devices(mac);
        assert_eq!(d.len(), 1);
        assert!(d[0].0.starts_with("MTL0:"));
        // Real output with `--rpc 192.168.1.149:50052 --list-devices`.
        let rpc = format!("{mac}  RPC0: 192.168.1.149:50052 (10922 MiB, 10922 MiB free)\n");
        let d = parse_devices(&rpc);
        assert_eq!(d.len(), 2);
        assert!(d[1].0.contains("192.168.1.149:50052"));
        let out = "ggml_cuda_init: found 1 CUDA devices:\nAvailable devices:\n  CUDA0: NVIDIA GeForce RTX 3060 (12288 MiB, 11500 MiB free)\n  RPC0: 192.168.1.5:50052 (16000 MiB, 15000 MiB free)\n";
        let d = parse_devices(out);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].1, 11500);
        assert!(d[1].0.contains("192.168.1.5:50052"));
    }
}
