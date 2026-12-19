# LanMesh — pool every CPU, RAM stick and GPU on your LAN into one AI server

**English** | [Tiếng Việt](README.vi.md)

LanMesh is **a single Rust binary** you install on every machine in a LAN. The machines discover each other,
lend out their CPU / RAM / VRAM, and together run **one large model** (e.g. DeepSeek V4 Flash, a 284B MoE) that no
single machine could hold. Every node exposes **OpenAI- and Anthropic-compatible APIs**, so **Claude Code CLI**
and any other app can use the mesh directly.

```
                    ┌───────────────────── LAN ─────────────────────────────────┐
 Claude Code ──►  ┌─┴──────────────────┐   UDP 47800 beacons (HMAC-signed)       │
 (any machine)    │ lanmesh (XEON-SRV)  │◄──────────────────────┐                │
  /v1/messages    │ gateway :47811      │                       │                │
                  │ engine: llama-server│── tensors / activations (ggml RPC) ──┐ │
                  │  + 103 GB GGUF      │                       │              │ │
                  └─────────────────────┘                       │              │ │
                        ▲ route                ┌────────────────┴───┐  ┌───────▼─┴────────┐
                        │ (least-loaded)       │ lanmesh (PC-GPU)    │  │ lanmesh (PC-01..n)│
 app/OpenAI SDK ──► gateway on any node ─────► │ rpc-server :50052 VRAM│  │ rpc-server :50052 │
                                               │ rpc-server :50053 RAM │  │ RAM + CPU         │
                                               └──────────────────────┘  └───────────────────┘
```

## Components

| Component | Role |
|---|---|
| `lanmesh-proto` | HMAC-SHA256-signed UDP beacons (cluster isolation, anti-spoofing, replay window), node-to-node auth token, model name/alias matching (globs). |
| `lanmesh-anthropic` | Pure, I/O-free **Anthropic Messages ⇄ OpenAI Chat** translator: system prompts, images, `tool_use`/`tool_result`, thinking ⇄ `reasoning_content`, `tool_choice`, an SSE streaming state machine, token counting. |
| `lanmesh` (binary) | **Discovery** (broadcast to every interface + `static_peers`), **hardware probing** (NVIDIA `nvidia-smi`, AMD `rocm-smi`, Apple Metal, 64-bit VRAM from the Windows registry), **workers** (supervised `rpc-server`), **engines** (GGUF metadata → plan → `llama-server` → health checks → self-healing restarts), **gateway** (OpenAI + Anthropic + management REST + embedded dashboard). |

### How the distributed engine works

1. **Read the GGUF** (built-in parser): architecture, layer count, expert count, and total size across all `-0000N-of-0000M` shards.
2. **Collect candidates**: RPC endpoints that peers are sharing, each with a memory budget (free RAM minus reserve, or free VRAM minus reserve).
   Endpoints already leased by another model in the mesh (`rpc_in_use` in beacons) and peers on a different llama.cpp build are skipped.
3. **The planner** places layers by priority: local GPUs → remote GPUs → host RAM → remote RAM.
   It stops as soon as the model fits (fewer machines = fewer network hops per token), respects `max_remote`, and computes `-ngl`.
   If memory is short, it reports exactly how much is missing.
4. **`llama-server --list-devices --rpc …`** gives the real device order, which is mapped to `--tensor-split`.
5. `llama-server` is launched (with `--jinja`, so tool calling works) and `/health` is polled. On a crash or a failing health check,
   the engine **re-plans against the current mesh** and restarts with backoff.
6. Only the coordinator needs the GGUF file. Other machines receive their tensor slice over the LAN; `rpc-server -c` caches
   tensors on disk, so later reloads skip most of the transfer.

### Two model modes (usable side by side)
* `mode = "distributed"`: **one big model** spread across machines (layer pipeline over ggml RPC).
* `mode = "local"`: a smaller model running entirely on one machine as a **replica**. The gateway **load-balances**
  across replicas in the mesh (best name match first, then fewest active requests; local beats remote on ties).

Requests can go to **any node's gateway**: the router forwards at most one hop to a node that serves the model
(the `x-lanmesh-hop` header plus an HMAC peer token prevent loops and spoofing).

---

## Reality check: DeepSeek V4 Flash with a Xeon E-2124G / 16 GB coordinator

* DeepSeek V4 Flash: **284B parameters (MoE), ~13B active per token**. GGUF IQ3_XXS ≈ **103 GB**, Q2_K ≈ 96 GB, Q4_K_M ≈ 161 GB.
  The exact "V4.1 flash 1214 Uncensored" variant could not be verified. LanMesh is model-agnostic: any GGUF your llama.cpp
  build supports (`general.architecture`, e.g. `deepseek4`) will run.
* **Memory is the hard limit**: you need about **110 GB** for weights plus KV cache. The coordinator contributes ~12–13 GB, so roughly
  **100 GB** must come from other machines, e.g. 7–8 PCs with 16 GB each (~12 GB shared per PC), 4 PCs with 32 GB, or fewer with GPUs.
  `lanmesh` tells you the exact shortfall.
* **Generation speed (estimate)**: the MoE reads only ~5 GB of weights per token, but nodes run in sequence as a pipeline.
  With dual-channel DDR4 and 1 GbE, expect **~1–4 tokens/s**. Every GPU you add helps noticeably.
* **Prompt processing is the bottleneck for Claude Code**: its system prompt plus tool definitions are ~15–25k tokens.
  A CPU-only mesh can take **several minutes on the first turn**. Later turns are fast because `llama-server` reuses
  the cached prompt prefix. Recommendations:
  * put at least 1–2 GPUs in the mesh (the planner places layers on GPUs first);
  * with GPUs, try `extra_args = ["--cpu-moe"]` or `["--n-cpu-moe", "N"]` to keep attention on GPUs and experts in RAM;
  * **2.5/10 GbE** speeds up the first load (~100 GB over 1 GbE takes ~15 minutes; after that the `-c` cache kicks in);
  * keep the GGUF on an NVMe SSD on the coordinator.
* **Every machine must run the same llama.cpp build**. The installers write `llama/VERSION.txt`, and the planner skips mismatched nodes.
  The `deepseek4` architecture may require a llama.cpp build newer than the stable release.

---

## Installation

### 0. Build
```bash
cargo build --release          # or download the GitHub Actions artifacts (.github/workflows/release.yml)
cargo test                     # 18 unit tests: API translation, planner, GGUF, beacons, config
```
CI builds `lanmesh.exe` (Windows MSVC), Linux and macOS binaries, each bundled with its installer.

**Prebuilt Windows package:** [`release/lanmesh-0.1.0-windows-x64.zip`](release/lanmesh-0.1.0-windows-x64.zip)
(`lanmesh.exe` + `install-windows.ps1` + examples). **Double-click `lanmesh.exe`** to try it: it creates
`lanmesh.toml` next to the exe (if missing), starts the node and opens the dashboard in your browser
(the same as `lanmesh run -c lanmesh.toml --open`). Copy that file's `secret` to every other machine. To rebuild it on Windows without Visual Studio
(needs Rust and `winget install MartinStorsjo.LLVM-MinGW.MSVCRT`):
```powershell
.\scripts\build-windows.ps1
```

### Ready-to-send packages (double-click installers)
```bash
LANMESH_SECRET="your-cluster-secret" ./scripts/package.sh
```
Produces `dist/LanMesh-macOS.zip` (universal Apple Silicon + Intel binary, `Install LanMesh.command`, a `LanMesh Dashboard` app)
and `dist/LanMesh-Windows.zip` (`lanmesh.exe`, `Install LanMesh (may chu Xeon).bat` for the coordinator,
`Install LanMesh (may tram).bat` for workers, `Uninstall LanMesh.bat`). The secret and one pinned llama.cpp build
(`llama-tag.txt`) are baked into the package, so every machine joins the same cluster on the same build. `dist/` is git-ignored.
Cross-compiling the Windows binary on macOS needs `brew install mingw-w64` (see `.cargo/config.toml`).

### 1. Windows server (Xeon) — coordinator
From an Administrator PowerShell, in the folder containing `lanmesh.exe` and `install-windows.ps1`:
```powershell
.\install-windows.ps1 -Coordinator -Secret "shared-secret" -LlamaTag b7500
```
The script installs into `C:\ProgramData\LanMesh`, downloads llama.cpp (picks the CPU/CUDA/Vulkan build automatically),
writes `lanmesh.toml`, opens the firewall for the local subnet only (UDP 47800, TCP 47811, TCP 50052–50060),
and registers and starts a startup task.

Copy the GGUF into `C:\ProgramData\LanMesh\models\`, set `[[models]].path` (see `examples/xeon-coordinator.toml`),
then restart the `LanMesh` task or click **Re-plan & restart** on the dashboard.

### 2. Every other machine — share resources
```powershell
.\install-windows.ps1 -Secret "shared-secret" -LlamaTag b7500      # Windows
```
```bash
./install.sh --secret "shared-secret" --llama-tag b7500            # Linux / macOS
```
Machines with a GPU get two endpoints automatically: VRAM (`:50052`) and RAM (`:50053`, `device = "CPU"`).
Whoever is using a machine can toggle **"Share this machine's resources"** from the dashboard.

### 3. Dashboard
`http://<any-node-ip>:47811` shows total mesh resources, nodes, models, a per-machine layer placement bar,
`llama-server`/`rpc-server` logs, Start/Stop/Re-plan buttons, and a ready-to-copy Claude Code snippet.

---

## Using it with Claude Code CLI

Point Claude Code at the gateway of **any** machine on the LAN:

```bash
export ANTHROPIC_BASE_URL="http://192.168.1.10:47811"
export ANTHROPIC_AUTH_TOKEN="lanmesh"          # or your api_key from lanmesh.toml
export ANTHROPIC_MODEL="deepseek-v4-flash"
export ANTHROPIC_SMALL_FAST_MODEL="deepseek-v4-flash"
export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1"
export API_TIMEOUT_MS="3000000"                # CPU meshes can be slow on the first turn
claude
```
To make it permanent, put an `env` block in `~/.claude/settings.json`. `lanmesh claude-env --url http://IP:47811 --shell json`
prints it for you (`--shell bash|powershell|cmd` for other shells).

The `"claude-*"` alias in `[[models]]` routes every model name Claude Code sends (including the small model it uses for
titles) to DeepSeek. To split them, run a small `mode = "local"` replica (e.g. Qwen 7B on a GPU PC) and set
`ANTHROPIC_SMALL_FAST_MODEL` to its id.

**Verified end to end** with Claude Code 2.1.353: a request entered node B, was forwarded to node A (running the model),
Claude Code executed the returned tool call, sent back the `tool_result`, and the session finished with `success`.

## API

| Endpoint | Description |
|---|---|
| `POST /v1/messages` | Anthropic Messages (streaming / non-streaming, tools, thinking, images) |
| `POST /v1/messages/count_tokens` | Uses the real `llama-server` tokenizer (`/tokenize`), falls back to an estimate |
| `POST /v1/chat/completions`, `/v1/completions`, `/v1/embeddings` | OpenAI, passed through unchanged (including SSE) |
| `GET /v1/models` | Every model in the mesh |
| `GET /api/status` | Node, peers, workers, engines, placement plan |
| `POST /api/sharing` `{"enabled":bool}` | Turn resource sharing on or off |
| `POST /api/models/{id}/start\|stop\|restart` · `GET /api/models/{id}/plan` | Control an engine / dry-run a plan |

CLI: `lanmesh init [--coordinator]`, `run`, `detect`, `inspect <gguf>`, `status`, `claude-env`.

## Security
* Beacons are HMAC-signed with `secret`; nodes with a different secret cannot see each other. Node-to-node calls use an HMAC token.
* `api_key` (optional) requires clients to send `x-api-key` or `Authorization: Bearer`. Localhost and authenticated peers are always allowed.
* **llama.cpp's `rpc-server` has no authentication**: run it only on a trusted LAN. The installers restrict the firewall to
  `LocalSubnet`; you can also set `sharing.rpc_bind` to the machine's LAN IP. Never expose ports 50052+ to the Internet.

## Troubleshooting
| Symptom | Fix |
|---|---|
| Peers don't show up | Windows network marked *Public* → `Set-NetConnectionProfile -NetworkCategory Private`; router blocks broadcast → use `static_peers`; check `secret`/`cluster` and system clocks (beacons more than 2 minutes off are rejected). |
| `NOT ENOUGH MEMORY` | Add machines, lower `reserve_ram_mb`, use a smaller quant, reduce `ctx_size`/`kv_reserve_mb`. |
| `rpc-server` shows Failed | llama.cpp built without RPC (`-DGGML_RPC=ON`), or `-d CPU` not supported by an older build. Check the dashboard log. |
| `rpc-server` not found | Newer llama.cpp builds name it `ggml-rpc-server`; LanMesh accepts either name in `llama_bin_dir`. On Pascal GPUs (GTX 10xx, Quadro P-series) use the **CUDA 12** build: CUDA 13 dropped them. |
| Load timeout | The first load sends ~100 GB over the LAN; raise `load_timeout_s`. |
| Claude Code times out | Raise `API_TIMEOUT_MS`; add GPUs to speed up prompt processing. |

## Why all Rust (no Go)
The requirement was "install **one app**". A single static Rust binary with no runtime that bundles discovery, supervision,
planning, the gateway and the dashboard is the simplest thing to ship on Windows, Linux and macOS. The heavy compute stays in
llama.cpp (C++, with SIMD/CUDA/Vulkan/Metal and a built-in RPC backend); LanMesh is the memory-safe orchestration layer around it.
Go could handle the networking just as well, but a second language would only add more files to install, with no benefit.

## Roadmap
* Per-machine MoE expert placement via `--override-tensor` (plan by expert, not just by layer).
* Speculative decoding with a small draft model on a GPU machine.
* A Windows tray app (wrapping the existing dashboard).
* mDNS, plus measured bandwidth/latency between nodes to choose the pipeline order.
