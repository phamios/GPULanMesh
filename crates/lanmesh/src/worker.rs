//! Resource sharing: supervises llama.cpp `rpc-server` instances on this machine.

use std::{path::PathBuf, sync::Arc, time::Duration};

use lanmesh_proto::{Capabilities, ProcState, RpcEndpoint};
use tokio::sync::{watch, Mutex, RwLock};

use crate::{
    config::{RpcInstance, SharingConfig},
    supervisor::{self, Exit, SharedStatus},
};

pub struct Worker {
    pub inst: RpcInstance,
    pub status: SharedStatus,
    stop: Mutex<Option<watch::Sender<bool>>>,
}

pub struct Workers {
    pub workers: Vec<Arc<Worker>>,
    bin: PathBuf,
    bind: String,
}

impl Workers {
    pub fn new(cfg: &SharingConfig, bin: PathBuf) -> Self {
        Self {
            workers: cfg
                .rpc
                .iter()
                .map(|i| {
                    Arc::new(Worker {
                        inst: i.clone(),
                        status: Arc::new(RwLock::new(Default::default())),
                        stop: Mutex::new(None),
                    })
                })
                .collect(),
            bin,
            bind: cfg.rpc_bind.clone(),
        }
    }

    pub async fn set_enabled(&self, on: bool) {
        for w in &self.workers {
            let mut guard = w.stop.lock().await;
            match (on, guard.is_some()) {
                (true, false) => {
                    let (tx, rx) = watch::channel(false);
                    *guard = Some(tx);
                    tokio::spawn(run_worker(
                        w.clone(),
                        self.bin.clone(),
                        self.bind.clone(),
                        rx,
                    ));
                }
                (false, true) => {
                    if let Some(tx) = guard.take() {
                        let _ = tx.send(true);
                    }
                }
                _ => {}
            }
        }
    }

    /// Endpoints to advertise (running ones only), with the memory we allow peers to use.
    pub async fn endpoints(
        &self,
        caps: &Capabilities,
        sharing: &SharingConfig,
    ) -> Vec<RpcEndpoint> {
        let cpu_eps = self
            .workers
            .iter()
            .filter(|w| is_cpu(&w.inst, caps))
            .count()
            .max(1) as u64;
        let mut out = Vec::new();
        for w in &self.workers {
            let state = w.status.read().await.state;
            let gpu = !is_cpu(&w.inst, caps);
            let ram = caps.ram_available_mb.saturating_sub(sharing.reserve_ram_mb);
            let mut budget = if gpu {
                match caps.gpus.iter().find(|g| !g.unified_memory) {
                    Some(g) => g.vram_free_mb.saturating_sub(sharing.reserve_vram_mb),
                    // Apple Silicon: Metal working set, bounded by what RAM is actually free.
                    None => caps
                        .gpus
                        .iter()
                        .map(|g| g.vram_free_mb)
                        .max()
                        .unwrap_or(0)
                        .min(ram),
                }
            } else {
                ram / cpu_eps
            };
            if sharing.max_share_mb > 0 {
                budget = budget.min(sharing.max_share_mb);
            }
            out.push(RpcEndpoint {
                port: w.inst.port,
                device: w.inst.device.clone(),
                gpu,
                state,
                budget_mb: budget,
            });
        }
        out
    }
}

fn is_cpu(inst: &RpcInstance, caps: &Capabilities) -> bool {
    if inst.device.eq_ignore_ascii_case("cpu") {
        return true;
    }
    if !inst.device.is_empty() {
        return false; // explicit GPU device name (CUDA0, Vulkan0, ...)
    }
    caps.gpus.is_empty()
}

fn rpc_args(inst: &RpcInstance, bind: &str) -> Vec<String> {
    let mut a = vec![
        "-H".into(),
        bind.to_owned(),
        "-p".into(),
        inst.port.to_string(),
    ];
    if !inst.device.is_empty() {
        a.push("-d".into());
        a.push(inst.device.clone());
    }
    if inst.threads > 0 {
        a.push("-t".into());
        a.push(inst.threads.to_string());
    }
    if inst.cache {
        a.push("-c".into());
    }
    a
}

async fn run_worker(w: Arc<Worker>, bin: PathBuf, bind: String, mut stop: watch::Receiver<bool>) {
    let args = rpc_args(&w.inst, &bind);
    let mut backoff = Duration::from_secs(2);
    loop {
        let name = format!("rpc-server:{}", w.inst.port);
        let started = std::time::Instant::now();
        // rpc-server has no readiness signal; it is usable as soon as it is listening.
        let status = w.status.clone();
        let mark_running = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(800)).await;
            let mut s = status.write().await;
            if s.state == ProcState::Starting {
                s.state = ProcState::Running;
                s.message = "sharing".into();
            }
        });
        let exit = supervisor::run(
            &name,
            supervisor::command(&bin, &args),
            supervisor::render(&bin, &args),
            &w.status,
            &mut stop,
        )
        .await;
        mark_running.abort();
        match exit {
            Exit::Stopped => return,
            Exit::Exited(msg) => {
                tracing::warn!("{msg}; restarting in {backoff:?}");
                if started.elapsed() > Duration::from_secs(60) {
                    backoff = Duration::from_secs(2);
                }
                w.status.write().await.restarts += 1;
                if supervisor::sleep_or_stop(backoff, &mut stop).await {
                    w.status.write().await.state = ProcState::Stopped;
                    return;
                }
                backoff = (backoff * 2).min(Duration::from_secs(60));
            }
        }
    }
}
