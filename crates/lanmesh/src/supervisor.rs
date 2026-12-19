//! Child-process runner with log capture and cooperative shutdown.

use std::{collections::VecDeque, process::Stdio, sync::Arc};

use lanmesh_proto::ProcState;
use serde::Serialize;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    process::Command,
    sync::{watch, RwLock},
};

const LOG_TAIL: usize = 60;

#[derive(Debug, Clone, Serialize)]
pub struct ProcStatus {
    pub state: ProcState,
    pub pid: Option<u32>,
    pub restarts: u32,
    pub message: String,
    pub command: String,
    pub log_tail: VecDeque<String>,
}

impl Default for ProcStatus {
    fn default() -> Self {
        Self {
            state: ProcState::Stopped,
            pid: None,
            restarts: 0,
            message: String::new(),
            command: String::new(),
            log_tail: VecDeque::new(),
        }
    }
}

pub type SharedStatus = Arc<RwLock<ProcStatus>>;

pub fn command(program: &std::path::Path, args: &[String]) -> Command {
    let mut c = Command::new(program);
    c.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    #[cfg(unix)]
    // SAFETY: only calls async-signal-safe `signal(2)` between fork and exec.
    unsafe {
        // Rust resets SIGPIPE to "terminate" in children. llama.cpp's rpc-server then dies
        // whenever a coordinator disconnects mid-write; ignoring it turns that into EPIPE.
        c.pre_exec(|| {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            Ok(())
        });
    }
    c
}

pub fn render(program: &std::path::Path, args: &[String]) -> String {
    std::iter::once(program.display().to_string())
        .chain(args.iter().map(|a| {
            if a.contains(' ') {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        }))
        .collect::<Vec<_>>()
        .join(" ")
}

fn pump<R: AsyncRead + Unpin + Send + 'static>(name: String, r: R, status: SharedStatus) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(r).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::debug!(target: "child", "[{name}] {line}");
            let mut s = status.write().await;
            if s.log_tail.len() >= LOG_TAIL {
                s.log_tail.pop_front();
            }
            s.log_tail.push_back(line);
        }
    });
}

pub enum Exit {
    /// Stop was requested; the child was killed.
    Stopped,
    /// The child exited (or failed to spawn) on its own.
    Exited(String),
}

/// Spawn `cmd` and wait until it exits or `stop` flips to true.
/// `on_spawn` runs right after a successful spawn (used to start health polling).
pub async fn run(
    name: &str,
    mut cmd: Command,
    rendered: String,
    status: &SharedStatus,
    stop: &mut watch::Receiver<bool>,
) -> Exit {
    {
        let mut s = status.write().await;
        s.state = ProcState::Starting;
        s.command = rendered;
        s.message = "starting".into();
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let msg =
                format!("failed to start {name}: {e}. Is llama.cpp installed in `llama_bin_dir`?");
            let mut s = status.write().await;
            s.state = ProcState::Failed;
            s.message = msg.clone();
            return Exit::Exited(msg);
        }
    };
    status.write().await.pid = child.id();
    if let Some(o) = child.stdout.take() {
        pump(name.to_owned(), o, status.clone());
    }
    if let Some(e) = child.stderr.take() {
        pump(name.to_owned(), e, status.clone());
    }
    let outcome = tokio::select! {
        r = child.wait() => {
            let msg = match r {
                Ok(st) => format!("{name} exited: {st}"),
                Err(e) => format!("{name} wait error: {e}"),
            };
            Exit::Exited(msg)
        }
        _ = wait_true(stop) => {
            let _ = child.kill().await;
            Exit::Stopped
        }
    };
    let mut s = status.write().await;
    s.pid = None;
    match &outcome {
        Exit::Stopped => {
            s.state = ProcState::Stopped;
            s.message = "stopped".into();
        }
        Exit::Exited(m) => {
            s.state = ProcState::Failed;
            s.message = m.clone();
        }
    }
    outcome
}

/// Resolves once the watch value is `true`.
pub async fn wait_true(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            // Sender dropped: treat as stop.
            return;
        }
    }
}

/// Sleep, returning early (true) if stop is requested.
pub async fn sleep_or_stop(d: std::time::Duration, stop: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(d) => false,
        _ = wait_true(stop) => true,
    }
}

/// Kill llama.cpp processes from `bin_dir` whose parent is gone (left behind when the
/// previous LanMesh was killed hard, e.g. Task Manager / `kill -9`). An orphaned
/// llama-server keeps its RPC connections open, and `ggml-rpc-server` only serves one
/// client at a time, so orphans would block every later plan.
pub fn reap_orphans(bin_dir: &std::path::Path) -> usize {
    use sysinfo::{ProcessesToUpdate, System};
    let Ok(dir) = std::fs::canonicalize(bin_dir) else {
        return 0;
    };
    let Ok(mut sys) = System::new() else { return 0 };
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let mut killed = 0;
    for (pid, p) in sys.processes() {
        let ours = p
            .exe()
            .and_then(|e| std::fs::canonicalize(e).ok())
            .is_some_and(|e| e.starts_with(&dir));
        if !ours {
            continue;
        }
        let orphan = match p.parent() {
            None => true,
            Some(pp) => pp.as_u32() == 1 || sys.process(pp).is_none(),
        };
        if orphan && p.kill() {
            tracing::warn!("killed orphaned {} (pid {pid})", p.name().to_string_lossy());
            killed += 1;
        }
    }
    killed
}
