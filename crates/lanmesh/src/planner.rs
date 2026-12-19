//! Layer placement planner.
//!
//! llama.cpp splits a model by *layers*: `-ngl N` offloads the last N layers to
//! devices (local GPUs + RPC endpoints) in proportion to `--tensor-split`; the
//! remaining layers run on the host CPU. The planner decides who participates
//! and how many layers each one holds, preferring (in order):
//!
//! 1. local GPUs            – fastest, no network
//! 2. remote GPUs           – fast compute, one hop
//! 3. host RAM (CPU)        – no network hop
//! 4. remote RAM (RPC CPU)  – capacity of last resort
//!
//! Fewer participants = fewer network hops per token, so the greedy fill stops
//! as soon as the model fits.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    LocalGpu,
    RemoteGpu,
    Host,
    RemoteCpu,
}

#[derive(Debug, Clone, Serialize)]
pub struct Participant {
    /// "ip:port" for RPC endpoints, local GPU index name for local GPUs.
    pub key: String,
    pub label: String,
    pub kind: Kind,
    pub budget_mb: u64,
}

#[derive(Debug, Clone)]
pub struct PlanInput {
    pub model_mb: u64,
    pub layers: u32,
    pub kv_reserve_mb: u64,
    pub host_budget_mb: u64,
    pub local_gpus: Vec<Participant>,
    pub remotes: Vec<Participant>,
    pub max_remote: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Assignment {
    pub key: String,
    pub label: String,
    pub kind: Kind,
    pub layers: u32,
    pub mem_mb: u64,
    pub budget_mb: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub feasible: bool,
    pub summary: String,
    pub need_mb: u64,
    pub capacity_mb: u64,
    pub per_layer_mb: f64,
    pub layers: u32,
    pub host_layers: u32,
    /// Value for `-ngl`.
    pub ngl: u32,
    /// Every participant that holds at least one layer, host included.
    pub assignments: Vec<Assignment>,
    /// RPC endpoints (ip:port) to pass to `--rpc`, in assignment order.
    pub rpc: Vec<String>,
}

/// Safety margin on weights (non-layer tensors, alignment, compute buffers).
const WEIGHT_OVERHEAD: f64 = 1.04;

pub fn plan(input: &PlanInput) -> Plan {
    let layers = input.layers.max(1);
    let need = input.model_mb as f64 * WEIGHT_OVERHEAD + input.kv_reserve_mb as f64;
    let per_layer = need / layers as f64;
    let cap = |budget: u64| -> u32 { (budget as f64 / per_layer).floor().max(0.0) as u32 };

    let mut remaining = layers;
    let mut out: Vec<Assignment> = Vec::new();
    let take = |p: &Participant, remaining: &mut u32, out: &mut Vec<Assignment>| {
        if *remaining == 0 {
            return;
        }
        let n = cap(p.budget_mb).min(*remaining);
        if n == 0 {
            return;
        }
        *remaining -= n;
        out.push(Assignment {
            key: p.key.clone(),
            label: p.label.clone(),
            kind: p.kind,
            layers: n,
            mem_mb: (n as f64 * per_layer).ceil() as u64,
            budget_mb: p.budget_mb,
        });
    };

    for g in &input.local_gpus {
        take(g, &mut remaining, &mut out);
    }

    let mut remote_gpus: Vec<&Participant> = input
        .remotes
        .iter()
        .filter(|p| p.kind == Kind::RemoteGpu)
        .collect();
    let mut remote_cpus: Vec<&Participant> = input
        .remotes
        .iter()
        .filter(|p| p.kind == Kind::RemoteCpu)
        .collect();
    remote_gpus.sort_by_key(|p| std::cmp::Reverse(p.budget_mb));
    remote_cpus.sort_by_key(|p| std::cmp::Reverse(p.budget_mb));

    let mut used_remote = 0usize;
    for g in remote_gpus {
        if used_remote >= input.max_remote {
            break;
        }
        let before = out.len();
        take(g, &mut remaining, &mut out);
        used_remote += out.len() - before;
    }

    let host = Participant {
        key: "host".into(),
        label: "this machine (CPU/RAM)".into(),
        kind: Kind::Host,
        budget_mb: input.host_budget_mb,
    };
    take(&host, &mut remaining, &mut out);

    for c in remote_cpus {
        if used_remote >= input.max_remote {
            break;
        }
        let before = out.len();
        take(c, &mut remaining, &mut out);
        used_remote += out.len() - before;
    }

    let capacity_mb: u64 = input.local_gpus.iter().map(|p| p.budget_mb).sum::<u64>()
        + input.remotes.iter().map(|p| p.budget_mb).sum::<u64>()
        + input.host_budget_mb;
    let host_layers = out
        .iter()
        .filter(|a| a.kind == Kind::Host)
        .map(|a| a.layers)
        .sum::<u32>();
    let feasible = remaining == 0;
    // ngl > layers also offloads the output layer; 999 = "everything".
    let ngl = if host_layers == 0 {
        999
    } else {
        layers - host_layers - remaining
    };
    let rpc = out
        .iter()
        .filter(|a| matches!(a.kind, Kind::RemoteGpu | Kind::RemoteCpu))
        .map(|a| a.key.clone())
        .collect();
    let summary = if feasible {
        format!(
            "{} layers over {} participant(s): {}",
            layers,
            out.len(),
            out.iter()
                .map(|a| format!("{}={}L", a.label, a.layers))
                .collect::<Vec<_>>()
                .join(", ")
        )
    } else {
        format!(
            "NOT ENOUGH MEMORY: need ≈{:.0} MiB, mesh offers {} MiB ({} of {} layers placed). Add machines, use a smaller quant, or lower ctx_size.",
            need,
            capacity_mb,
            layers - remaining,
            layers
        )
    };
    Plan {
        feasible,
        summary,
        need_mb: need.ceil() as u64,
        capacity_mb,
        per_layer_mb: per_layer,
        layers,
        host_layers,
        ngl,
        assignments: out,
        rpc,
    }
}

/// Map a plan onto llama.cpp's device order (from `--list-devices`) as `--tensor-split`.
/// `devices` are device descriptions in order; a device matches an assignment when its
/// description contains the assignment key (RPC "ip:port") or equals a local GPU key.
pub fn tensor_split(plan: &Plan, devices: &[String]) -> Option<String> {
    if devices.is_empty() {
        return None;
    }
    let parts: Vec<u32> = devices
        .iter()
        .map(|d| {
            plan.assignments
                .iter()
                .filter(|a| a.kind != Kind::Host)
                .find(|a| device_matches(d, &a.key))
                .map(|a| a.layers)
                .unwrap_or(0)
        })
        .collect();
    let assigned: u32 = plan
        .assignments
        .iter()
        .filter(|a| a.kind != Kind::Host)
        .map(|a| a.layers)
        .sum();
    // Every offloaded layer must land on a known device, otherwise let llama.cpp decide.
    (parts.iter().sum::<u32>() == assigned && assigned > 0).then(|| {
        parts
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    })
}

/// RPC keys ("ip:port") match anywhere in the device line; local keys match the device name.
fn device_matches(device_line: &str, key: &str) -> bool {
    if key.contains(':') {
        device_line.contains(key)
    } else {
        device_line.split(':').next().map(str::trim) == Some(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(key: &str, kind: Kind, mb: u64) -> Participant {
        Participant {
            key: key.into(),
            label: key.into(),
            kind,
            budget_mb: mb,
        }
    }

    /// The target setup: DeepSeek V4 Flash IQ3 (~103 GB) coordinated by a 16 GB Xeon.
    #[test]
    fn deepseek_on_lan_of_16gb_boxes() {
        let input = PlanInput {
            model_mb: 103 * 1024,
            layers: 61,
            kv_reserve_mb: 4096,
            host_budget_mb: 12 * 1024,
            local_gpus: vec![],
            remotes: vec![
                p("10.0.0.2:50052", Kind::RemoteGpu, 11 * 1024),
                p("10.0.0.3:50052", Kind::RemoteCpu, 13 * 1024),
                p("10.0.0.4:50052", Kind::RemoteCpu, 13 * 1024),
                p("10.0.0.5:50052", Kind::RemoteCpu, 13 * 1024),
                p("10.0.0.6:50052", Kind::RemoteCpu, 13 * 1024),
                p("10.0.0.7:50052", Kind::RemoteCpu, 13 * 1024),
                p("10.0.0.8:50052", Kind::RemoteCpu, 13 * 1024),
                p("10.0.0.9:50052", Kind::RemoteCpu, 13 * 1024),
                p("10.0.0.10:50052", Kind::RemoteCpu, 13 * 1024),
            ],
            max_remote: 16,
        };
        let plan = plan(&input);
        assert!(plan.feasible, "{}", plan.summary);
        assert_eq!(plan.assignments.iter().map(|a| a.layers).sum::<u32>(), 61);
        // GPU first, then host, then CPUs.
        assert_eq!(plan.assignments[0].kind, Kind::RemoteGpu);
        assert_eq!(plan.assignments[1].kind, Kind::Host);
        assert_eq!(plan.ngl, 61 - plan.host_layers);
        // No participant exceeds its budget.
        assert!(plan.assignments.iter().all(|a| a.mem_mb <= a.budget_mb));
        // Not every node is needed — planner stops when it fits.
        assert!(plan.rpc.len() < input.remotes.len() + 1);
    }

    #[test]
    fn infeasible_reports_shortage() {
        let input = PlanInput {
            model_mb: 103 * 1024,
            layers: 61,
            kv_reserve_mb: 4096,
            host_budget_mb: 12 * 1024,
            local_gpus: vec![],
            remotes: vec![p("10.0.0.2:50052", Kind::RemoteCpu, 13 * 1024)],
            max_remote: 16,
        };
        let plan = plan(&input);
        assert!(!plan.feasible);
        assert!(plan.summary.contains("NOT ENOUGH MEMORY"));
    }

    #[test]
    fn all_on_gpu_uses_ngl_999_and_split() {
        let input = PlanInput {
            model_mb: 8000,
            layers: 32,
            kv_reserve_mb: 1000,
            host_budget_mb: 8000,
            local_gpus: vec![p("CUDA0", Kind::LocalGpu, 6000)],
            remotes: vec![p("10.0.0.2:50052", Kind::RemoteGpu, 6000)],
            max_remote: 4,
        };
        let pl = plan(&input);
        assert!(pl.feasible);
        assert_eq!(pl.ngl, 999);
        let devs = vec![
            "CUDA0: NVIDIA GeForce RTX 3060".to_string(),
            "RPC0: RPC[10.0.0.2:50052]".to_string(),
            "RPC1: RPC[10.0.0.99:50052]".to_string(),
        ];
        let split = tensor_split(&pl, &devs).unwrap();
        let v: Vec<u32> = split.split(',').map(|s| s.parse().unwrap()).collect();
        assert_eq!(v.iter().sum::<u32>(), 32);
        assert_eq!(v[2], 0);
    }

    #[test]
    fn max_remote_is_respected() {
        let input = PlanInput {
            model_mb: 50_000,
            layers: 40,
            kv_reserve_mb: 0,
            host_budget_mb: 0,
            local_gpus: vec![],
            remotes: (0..10)
                .map(|i| p(&format!("10.0.0.{i}:1"), Kind::RemoteCpu, 6000))
                .collect(),
            max_remote: 3,
        };
        let pl = plan(&input);
        assert!(!pl.feasible);
        assert_eq!(pl.rpc.len(), 3);
    }
}
