# LanMesh — pool every CPU, RAM stick and GPU on your LAN into one AI server

**English** | [Tiếng Việt](README.vi.md)

**New here? Jump to the [step-by-step setup guide](#step-by-step-setup-guide).**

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

## Step-by-step setup guide

This guide takes you from zero to Claude Code running on your own LAN mesh. Sections 1–4 are done once;
sections 5–8 are the day-to-day part. Advanced, command-line installation is described further down under
[Installation reference](#installation-reference-command-line).

### 1. Concepts in two minutes

| Term | Meaning |
|---|---|
| **Node** | Any machine running LanMesh. Every node has a gateway on port `47811` with the dashboard and the API. |
| **Coordinator** | The node that holds the GGUF model file and runs `llama-server`. In this setup: the Windows Xeon. It uses its **own** CPU, RAM and GPU directly, so it does not "share" them; its sharing switch is off by design. |
| **Worker** | Any other node. It lends its RAM / VRAM / CPU to the coordinator through llama.cpp's `ggml-rpc-server` (ports `50052+`). |
| **Cluster secret** | A shared password. Nodes only see each other when their `secret` is identical. It also signs all node-to-node traffic. |
| **llama.cpp build** | LanMesh drives llama.cpp. **Every machine must run the same build** (e.g. `b13494`): the RPC protocol changes between builds, and the planner ignores nodes on a different one. |

Network requirements: all machines on the same LAN / subnet, UDP broadcast allowed on port `47800`,
TCP `47811` and `50052–50060` open between machines, and system clocks within 2 minutes of each other.

### 2. Build the ready-to-send packages (once, on a Mac)

The packages carry your cluster secret and the pinned llama.cpp build, so every machine joins the same cluster on the same build.

```bash
# prerequisites: Rust (rustup), Xcode Command Line Tools, and for the Windows build: brew install mingw-w64
rustup target add aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-gnu
LANMESH_SECRET="choose-a-long-secret" LLAMA_TAG=b13494 ./scripts/package.sh
```

Output (in `dist/`, which is git-ignored so the secret never reaches the repository):

| File | Contents |
|---|---|
| `dist/LanMesh-macOS.zip` | `LanMesh.app` (menu bar app with the node and llama.cpp inside) + `HUONG-DAN.txt` |
| `dist/LanMesh-Windows.zip` | `lanmesh.exe`, `Install LanMesh (may chu Xeon).bat` (coordinator), `Install LanMesh (may tram).bat` (worker), `Uninstall LanMesh.bat`, `setup.ps1`, `install-windows.ps1`, `cluster-secret.txt`, `llama-tag.txt` |

Leave `LLAMA_TAG` out to pin the newest llama.cpp release that has every needed binary.
**Treat both zips like a password**: anyone who has them can join your cluster. Send them over the LAN, a USB stick or a private share, never a public link.

### 3. Install the Windows coordinator (the Xeon)

1. Copy `LanMesh-Windows.zip` to the Xeon and **extract all files** (right-click → *Extract All…*; do not run anything from inside the zip).
2. If you tried `lanmesh.exe` on its own before (double-click mode), close that window first. It would hold port `47811`.
3. Double-click **`Install LanMesh (may chu Xeon).bat`**.
   * SmartScreen ("Windows protected your PC") → **More info** → **Run anyway**.
   * User Account Control → **Yes** (the installer needs Administrator rights).
4. The installer, in a PowerShell window:
   * installs to `C:\ProgramData\LanMesh`;
   * downloads the pinned llama.cpp build. With an NVIDIA card it takes the **CUDA 12** build plus the CUDA runtime (~760 MB);
     CUDA 12 is chosen on purpose because CUDA 13 dropped Pascal GPUs such as the Quadro P1000 / GTX 10xx.
     AMD/Intel Arc get the Vulkan build, everything else the CPU build;
   * writes `C:\ProgramData\LanMesh\lanmesh.toml` with your secret and a `[[models]]` block;
   * opens the Windows firewall for the **local subnet only** (UDP 47800, TCP 47811, TCP 50052–50060);
   * registers a scheduled task **LanMesh** that starts at boot (as SYSTEM, restarts on failure) and starts it now;
   * creates a **LanMesh Dashboard** shortcut on the Desktop and in the Start menu, and opens the dashboard.
5. Make sure the network is **Private**: *Settings → Network & internet → Wi-Fi/Ethernet → (your network) → Private network*.
   On a *Public* network Windows blocks discovery and the firewall rules do not apply.
6. Check the dashboard (`http://localhost:47811`): the node row must show the llama build (e.g. `b13494`), not an empty value.

The model is added in [step 6](#6-add-a-model-on-the-coordinator).

### 4. Install the other machines (workers)

**Windows worker**
1. Extract `LanMesh-Windows.zip`, double-click **`Install LanMesh (may tram).bat`**, accept SmartScreen/UAC as above.
2. Set the network to **Private** (step 3.5).
3. With a GPU, the worker shares two endpoints automatically: VRAM on `:50052` and system RAM on `:50053`.

**Mac (macOS 13 Ventura or later)**
1. Unzip `LanMesh-macOS.zip` and drag **`LanMesh.app`** into **Applications**.
2. Open it. The first time macOS blocks it because the app is not notarized by Apple:
   * macOS 15+: *System Settings → Privacy & Security*, scroll down, click **Open Anyway**, then confirm.
   * macOS 13–14: right-click `LanMesh.app` → **Open** → **Open**.
   * Or, in Terminal: `xattr -dr com.apple.quarantine /Applications/LanMesh.app`
3. When macOS asks about incoming connections or finding devices on the local network, click **Allow**.
4. LanMesh lives in the **menu bar** (a mesh icon, top right). On first launch it applies the cluster secret, starts the node,
   turns on *Open at login* and opens the dashboard. The menu offers: status, number of LAN peers, ready models,
   *Open Dashboard*, *Copy Claude Code command*, *Share this machine's CPU/GPU* (on/off), *Open at login*, the models folder,
   the config file, the log, *Restart node* and *Quit*.
5. Apple Silicon Macs share their unified memory through Metal. Intel Macs can use the mesh (gateway, Claude Code)
   but do not share resources, because llama.cpp publishes no Intel macOS build.
6. Data lives in `~/.lanmesh` (config, models, log, node id). If the machine was installed earlier with
   `Install LanMesh.command`, the app takes over that background service and keeps its configuration.

**Linux**
```bash
./scripts/install.sh --secret "choose-a-long-secret" --llama-tag b13494
```
It installs to `~/.lanmesh` and registers a systemd user service.

### 5. Check that the machines see each other

Open the dashboard on any node (`http://<node-ip>:47811`):

* **Nodes table**: every machine listed, all with the **same llama build**. Workers show their shared endpoints.
* **Workers** of each node: state `running`. `failed … program not found` means llama.cpp is missing on that machine (see Troubleshooting).
* On a Mac, the menu shows *LAN: N other machines*.

If a machine is missing, go through [Troubleshooting](#troubleshooting): nine times out of ten it is a *Public* network
or a different secret (the log then says `bad signature (different cluster secret?)`).

### 6. Add a model on the coordinator

1. **Start with a small test model** to validate the mesh in minutes, e.g. Qwen2.5 0.5B
   (`qwen2.5-0.5b-instruct-q4_k_m.gguf` from the Hugging Face repo `Qwen/Qwen2.5-0.5B-Instruct-GGUF`, ~380 MB).
2. Copy the `.gguf` file into `C:\ProgramData\LanMesh\models\` on the coordinator. For split models (`-00001-of-00003.gguf` …)
   copy **all** parts into the same folder.
3. Edit `C:\ProgramData\LanMesh\lanmesh.toml` (Notepad as Administrator) and point the `[[models]]` block at the file:
   ```toml
   [[models]]
   id = "qwen-test"
   path = "models/qwen2.5-0.5b-instruct-q4_k_m.gguf"   # for split models: the -00001-of-0000N file
   mode = "distributed"
   aliases = ["qwen*", "claude-*"]   # "claude-*" sends every model name Claude Code uses here
   ctx_size = 8192                   # Claude Code needs >= 32768 for real work
   min_peers = 0                     # wait for this many peers before planning
   ```
4. Restart LanMesh so it reads the new configuration (the config file is only read at startup).
   In an **Administrator PowerShell**: `Stop-ScheduledTask LanMesh; Start-ScheduledTask LanMesh`
   (or *Task Scheduler → LanMesh → End*, then *Run*; or simply reboot). On a Mac: menu → *Restart node*.
5. The model card shows the **placement bar**: how many layers go to the local GPU, to each worker's GPU, to RAM.
   The status turns **ready** when `llama-server` answers. The first load of a big model sends its tensors over the LAN,
   which can take a long time (~15 minutes for 100 GB on 1 GbE); workers cache them on disk for the next loads.
6. For DeepSeek V4 Flash: download a GGUF quant (IQ3_XXS ≈ 103 GB, Q2_K ≈ 96 GB), copy all parts, set `id = "deepseek-v4-flash"`,
   `aliases = ["deepseek*", "claude-*"]`, `ctx_size = 32768`, and `min_peers` to the number of workers you expect.
   Read the [reality check](#reality-check-deepseek-v4-flash-with-a-xeon-e-2124g--16-gb-coordinator) first:
   the mesh needs about **110 GB of free memory in total**, and the dashboard tells you how much is missing.

### 7. Use it from Claude Code

Point Claude Code at the gateway of **any** node; requests are forwarded to the coordinator automatically.

macOS / Linux (bash, zsh). On a Mac, *LanMesh menu → Copy Claude Code command* puts exactly this on the clipboard:
```bash
export ANTHROPIC_BASE_URL="http://127.0.0.1:47811"   # or http://<any-node-ip>:47811
export ANTHROPIC_AUTH_TOKEN="lanmesh"
export ANTHROPIC_MODEL="deepseek-v4-flash"
export ANTHROPIC_SMALL_FAST_MODEL="deepseek-v4-flash"
export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1"
export API_TIMEOUT_MS="3000000"
claude
```
Windows (PowerShell):
```powershell
$env:ANTHROPIC_BASE_URL="http://127.0.0.1:47811"
$env:ANTHROPIC_AUTH_TOKEN="lanmesh"
$env:ANTHROPIC_MODEL="deepseek-v4-flash"
$env:ANTHROPIC_SMALL_FAST_MODEL="deepseek-v4-flash"
$env:CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1"
$env:API_TIMEOUT_MS="3000000"
claude
```
To make it permanent, add an `env` block to `~/.claude/settings.json`; `lanmesh claude-env --shell json` prints it.
Any OpenAI-compatible app can use `http://<node-ip>:47811/v1` as its base URL.

### 8. Day-to-day operations

| Task | Windows | Mac |
|---|---|---|
| Dashboard | *LanMesh Dashboard* shortcut | menu → *Open Dashboard* |
| Stop / start sharing on this machine | dashboard → *Share this machine's resources* | menu → *Share this machine's CPU/GPU* |
| Stop LanMesh | Admin PowerShell: `Stop-ScheduledTask LanMesh` | menu → *Quit LanMesh* |
| Start LanMesh | starts at boot; or `Start-ScheduledTask LanMesh` | open `LanMesh.app` (also at login) |
| Change configuration | edit `C:\ProgramData\LanMesh\lanmesh.toml`, then stop + start the task | menu → *Edit config*, then *Restart node* |
| Logs | dashboard (per worker / engine) | menu → *View log* (`~/.lanmesh/lanmesh.log`) |
| Update | build new packages, run the `.bat` again (the existing config is kept) | replace `LanMesh.app` in Applications |
| Uninstall | `Uninstall LanMesh.bat`; then delete `C:\ProgramData\LanMesh` if you want | quit, move `LanMesh.app` to the Trash, delete `~/.lanmesh` |

When you change the llama.cpp build, update **every** machine.

---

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

## Installation reference (command line)

### 0. Build
```bash
cargo build --release          # or download the GitHub Actions artifacts (.github/workflows/release.yml)
cargo test                     # 18 unit tests: API translation, planner, GGUF, beacons, config
```
CI builds `lanmesh.exe` (Windows MSVC), Linux and macOS binaries, each bundled with its installer.

**Prebuilt Windows package:** [`release/lanmesh-0.1.0-windows-x64.zip`](release/lanmesh-0.1.0-windows-x64.zip)
(`lanmesh.exe` + `install-windows.ps1` + examples). **Double-click `lanmesh.exe`** to try it: it creates
`lanmesh.toml` next to the exe (if missing), starts the node and opens the dashboard in your browser
(the same as `lanmesh run -c lanmesh.toml --open`). Copy that file's `secret` to every other machine.
**This mode does not download llama.cpp**, so the machine cannot share its CPU/GPU or run a model until llama.cpp is in the
`llama` folder next to the exe; for real use, install with the packages from the [setup guide](#step-by-step-setup-guide). To rebuild it on Windows without Visual Studio
(needs Rust and `winget install MartinStorsjo.LLVM-MinGW.MSVCRT`):
```powershell
.\scripts\build-windows.ps1
```

### Ready-to-send packages (double-click installers)
```bash
LANMESH_SECRET="your-cluster-secret" ./scripts/package.sh
```
Produces `dist/LanMesh-macOS.zip` with **`LanMesh.app`**: a self-contained menu bar app (universal binary, llama.cpp bundled, runs the node, restarts it if it crashes, opens at login; build it alone with `scripts/build-macos-app.sh`),
and `dist/LanMesh-Windows.zip` (`lanmesh.exe`, `Install LanMesh (may chu Xeon).bat` for the coordinator,
`Install LanMesh (may tram).bat` for workers, `Uninstall LanMesh.bat`). The secret and one pinned llama.cpp build
(`llama-tag.txt`) are baked into the package, so every machine joins the same cluster on the same build. `dist/` is git-ignored.
Cross-compiling the Windows binary on macOS needs `brew install mingw-w64` (see `.cargo/config.toml`).

### 1. Windows server (Xeon) — coordinator
From an Administrator PowerShell, in the folder containing `lanmesh.exe` and `install-windows.ps1`:
```powershell
.\install-windows.ps1 -Coordinator -Secret "shared-secret" -LlamaTag b13494
```
The script installs into `C:\ProgramData\LanMesh`, downloads llama.cpp (picks the CPU/CUDA/Vulkan build automatically),
writes `lanmesh.toml`, opens the firewall for the local subnet only (UDP 47800, TCP 47811, TCP 50052–50060),
and registers and starts a startup task.

Copy the GGUF into `C:\ProgramData\LanMesh\models\`, set `[[models]].path` (see `examples/xeon-coordinator.toml`),
then restart the `LanMesh` task (`Stop-ScheduledTask LanMesh; Start-ScheduledTask LanMesh`): the config is read at startup.

### 2. Every other machine — share resources
```powershell
.\install-windows.ps1 -Secret "shared-secret" -LlamaTag b13494     # Windows
```
```bash
./install.sh --secret "shared-secret" --llama-tag b13494           # Linux / macOS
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
| A worker shows `failed … program not found`, the llama column is empty | llama.cpp is not installed on that machine. Typical cause: `lanmesh.exe` was started by double-click, which does not download llama.cpp. Close it and run the `.bat` installer from the package. |
| Log says `bad signature (different cluster secret?)` | That machine has another `secret`. Fix `secret` in its `lanmesh.toml` (or reinstall from the package; on a Mac, opening `LanMesh.app` applies the packaged secret), then restart LanMesh. |
| `binding 0.0.0.0:47811: Address already in use` | LanMesh is already running on that machine (e.g. the service plus a double-clicked `lanmesh.exe`). Keep only one. |
| The coordinator's *sharing* is off | Expected: the coordinator uses its own CPU/RAM/GPU directly for `llama-server`; sharing only lends resources to *another* coordinator. |
| Edited `lanmesh.toml` but nothing changed | The config is read at startup: restart LanMesh (`Stop-ScheduledTask LanMesh; Start-ScheduledTask LanMesh`, or *Restart node* on a Mac). *Re-plan & restart* only re-plans the existing model. |
| macOS: "LanMesh can't be opened" / "not verified" | *System Settings → Privacy & Security → Open Anyway*, or `xattr -dr com.apple.quarantine /Applications/LanMesh.app`. |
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
* A Windows tray app like the macOS `LanMesh.app`.
* mDNS, plus measured bandwidth/latency between nodes to choose the pipeline order.
