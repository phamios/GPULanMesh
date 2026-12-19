//! LanMesh — pool CPUs, RAM and GPUs of every machine on a LAN into one local AI
//! service, exposed as OpenAI- and Anthropic-compatible APIs (Claude Code ready).

mod config;
mod discovery;
mod engine;
mod gateway;
mod gguf;
mod hw;
mod node;
mod planner;
mod supervisor;
mod worker;

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "lanmesh",
    version,
    about = "Distributed LAN inference mesh for llama.cpp models"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Write a starter lanmesh.toml tuned to this machine.
    Init {
        #[arg(short, long, default_value = "lanmesh.toml")]
        config: PathBuf,
        /// Include a [[models]] block (this machine will coordinate a model).
        #[arg(long)]
        coordinator: bool,
        #[arg(long)]
        force: bool,
    },
    /// Run the node: discovery, resource sharing, model engines, gateway + dashboard.
    Run {
        #[arg(short, long, default_value = "lanmesh.toml")]
        config: PathBuf,
    },
    /// Print detected hardware.
    Detect,
    /// Read GGUF metadata (architecture, layers, experts, size).
    Inspect { gguf: PathBuf },
    /// Show the status of a running node.
    Status {
        #[arg(long, default_value = "http://127.0.0.1:47811")]
        url: String,
    },
    /// Print environment variables that point Claude Code at the mesh.
    ClaudeEnv {
        #[arg(long, default_value = "http://127.0.0.1:47811")]
        url: String,
        #[arg(long, value_enum, default_value_t = Shell::default_for_os())]
        shell: Shell,
        /// Model name to request (any alias configured in the mesh).
        #[arg(long, default_value = "deepseek-v4-flash")]
        model: String,
        #[arg(long, default_value = "lanmesh")]
        key: String,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Shell {
    Bash,
    Powershell,
    Cmd,
    Json,
}

impl Shell {
    fn default_for_os() -> Self {
        if cfg!(windows) {
            Shell::Powershell
        } else {
            Shell::Bash
        }
    }
}

/// Look for the config in the given path, then next to the executable.
fn resolve_config(p: &Path) -> PathBuf {
    if p.exists() || p.is_absolute() {
        return p.to_path_buf();
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    {
        let c = dir.join(p);
        if c.exists() {
            return c;
        }
    }
    p.to_path_buf()
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "lanmesh=info,tower_http=warn".into()),
        )
        .with_target(false)
        .init();

    match Cli::parse().cmd {
        Cmd::Init {
            config,
            coordinator,
            force,
        } => {
            if config.exists() && !force {
                anyhow::bail!("{} exists (use --force to overwrite)", config.display());
            }
            let caps = hw::HwProbe::new(vec![]).detect();
            std::fs::write(&config, config::template(&caps, coordinator))?;
            println!("wrote {}", config.display());
            println!(
                "→ copy the same `secret` to every machine, then: lanmesh run -c {}",
                config.display()
            );
        }
        Cmd::Detect => {
            let caps = hw::HwProbe::new(vec![]).detect();
            println!("{}", serde_json::to_string_pretty(&caps)?);
        }
        Cmd::Inspect { gguf } => {
            let info = gguf::inspect(&gguf)?;
            println!("{}", serde_json::to_string_pretty(&info)?);
            println!("≈ {} MiB weights", info.total_mb());
        }
        Cmd::Status { url } => {
            let v: serde_json::Value = reqwest::get(format!("{url}/api/status"))
                .await?
                .json()
                .await?;
            print_status(&v);
        }
        Cmd::ClaudeEnv {
            url,
            shell,
            model,
            key,
        } => print_claude_env(&url, shell, &model, &key),
        Cmd::Run { config } => run(resolve_config(&config)).await?,
    }
    Ok(())
}

async fn run(config_path: PathBuf) -> Result<()> {
    let cfg = config::Config::load(&config_path)?;
    let node_id = node::load_node_id(&config_path);
    let listen: SocketAddr = cfg.api_listen;
    let node = node::Node::new(cfg, node_id);
    {
        let c = node.caps.read().await;
        tracing::info!(
            "LanMesh {} — node `{}` ({}), {} cores/{} threads, {} MiB RAM, GPUs: [{}]",
            node::VERSION,
            node.cfg.node_name,
            node.node_id,
            c.cpu_cores,
            c.cpu_threads,
            c.ram_total_mb,
            c.gpus
                .iter()
                .map(|g| format!("{} {} MiB", g.name, g.vram_total_mb))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    tokio::spawn(discovery::hw_refresh(node.clone()));
    {
        let node = node.clone();
        tokio::spawn(async move {
            if let Err(e) = discovery::run(node).await {
                tracing::error!(
                    "discovery failed: {e:#} — use `static_peers` if UDP {} is blocked",
                    lanmesh_proto::DISCOVERY_PORT
                );
            }
        });
    }
    if node.sharing() {
        node.workers.set_enabled(true).await;
    }
    for e in &node.engines {
        if e.cfg.auto_start {
            e.start(&node).await;
        }
    }

    let app = gateway::router(node.clone());
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding {listen}"))?;
    let ips = discovery::local_ipv4s();
    tracing::info!(
        "dashboard + API on http://{}:{}",
        ips.first()
            .map(|i| i.to_string())
            .unwrap_or("127.0.0.1".into()),
        listen.port()
    );

    let shutdown_node = node.clone();
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("shutting down…");
        for e in &shutdown_node.engines {
            e.stop().await;
        }
        shutdown_node.workers.set_enabled(false).await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    })
    .await?;
    Ok(())
}

fn print_status(v: &serde_json::Value) {
    let n = &v["node"];
    println!(
        "node {} ({}) cluster={} sharing={} ips={}",
        n["name"].as_str().unwrap_or("?"),
        n["version"].as_str().unwrap_or("?"),
        n["cluster"].as_str().unwrap_or("?"),
        n["sharing"],
        n["ips"]
    );
    for w in v["workers"].as_array().into_iter().flatten() {
        println!(
            "  rpc :{} device={:?} state={} budget={} MiB",
            w["port"],
            w["device"].as_str().unwrap_or(""),
            w["state"],
            w["budget_mb"]
        );
    }
    for e in v["engines"].as_array().into_iter().flatten() {
        println!(
            "  model {} [{}] {}",
            e["id"].as_str().unwrap_or("?"),
            e["status"]["phase"].as_str().unwrap_or("?"),
            e["status"]["message"].as_str().unwrap_or("")
        );
    }
    println!("peers:");
    for p in v["peers"].as_array().into_iter().flatten() {
        let b = &p["beacon"];
        println!(
            "  {:<16} {:<15} {:>3} thr {:>7} MiB RAM  gpus={} rpc={} models={}",
            b["name"].as_str().unwrap_or("?"),
            p["ip"].as_str().unwrap_or("?"),
            b["caps"]["cpu_threads"],
            b["caps"]["ram_total_mb"],
            b["caps"]["gpus"].as_array().map(|a| a.len()).unwrap_or(0),
            b["rpc"].as_array().map(|a| a.len()).unwrap_or(0),
            b["models"]
                .as_array()
                .map(|a| a
                    .iter()
                    .filter_map(|m| m["id"].as_str())
                    .collect::<Vec<_>>()
                    .join(","))
                .unwrap_or_default()
        );
    }
}

fn print_claude_env(url: &str, shell: Shell, model: &str, key: &str) {
    let vars = [
        ("ANTHROPIC_BASE_URL", url),
        ("ANTHROPIC_AUTH_TOKEN", key),
        ("ANTHROPIC_MODEL", model),
        ("ANTHROPIC_SMALL_FAST_MODEL", model),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ("API_TIMEOUT_MS", "3000000"),
    ];
    match shell {
        Shell::Bash => vars
            .iter()
            .for_each(|(k, v)| println!("export {k}=\"{v}\"")),
        Shell::Powershell => vars.iter().for_each(|(k, v)| println!("$env:{k}=\"{v}\"")),
        Shell::Cmd => vars.iter().for_each(|(k, v)| println!("set {k}={v}")),
        Shell::Json => {
            let env: serde_json::Map<String, serde_json::Value> = vars
                .iter()
                .map(|(k, v)| (k.to_string(), serde_json::Value::String(v.to_string())))
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({"env": env})).unwrap()
            );
        }
    }
}
