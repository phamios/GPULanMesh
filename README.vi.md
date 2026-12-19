# LanMesh — gộp CPU/RAM/GPU của cả mạng LAN thành một AI server

[English](README.md) | **Tiếng Việt**

LanMesh là **một file chạy duy nhất (Rust)** cài trên mọi máy trong mạng LAN. Các máy tự tìm thấy nhau,
cho mượn CPU / RAM / VRAM, cùng nhau chạy **một model lớn** (ví dụ DeepSeek V4 Flash, 284B MoE) mà
không máy nào chạy nổi một mình. Mọi máy đều phát ra API tương thích **OpenAI** và **Anthropic**, nên
**Claude Code CLI** và các app khác dùng trực tiếp được.

```
                    ┌───────────────────── LAN ─────────────────────────────────┐
 Claude Code ──►  ┌─┴──────────────────┐   UDP 47800 beacons (HMAC-signed)       │
 (bất kỳ máy)     │ lanmesh (XEON-SRV)  │◄──────────────────────┐                │
  /v1/messages    │ gateway :47811      │                       │                │
                  │ engine: llama-server│── tensors / activations (ggml RPC) ──┐ │
                  │  + GGUF 103 GB      │                       │              │ │
                  └─────────────────────┘                       │              │ │
                        ▲ route                ┌────────────────┴───┐  ┌───────▼─┴────────┐
                        │ (least-loaded)       │ lanmesh (PC-GPU)    │  │ lanmesh (PC-01..n)│
 app/OpenAI SDK ──► gateway của máy bất kỳ ──► │ rpc-server :50052 VRAM│  │ rpc-server :50052 │
                                               │ rpc-server :50053 RAM │  │ RAM + CPU         │
                                               └──────────────────────┘  └───────────────────┘
```

## Thành phần

| Thành phần | Vai trò |
|---|---|
| `lanmesh-proto` | Beacon UDP ký HMAC-SHA256 (tách cluster, chống giả mạo/replay), token xác thực giữa các node, so khớp tên/alias model (glob). |
| `lanmesh-anthropic` | Bộ dịch thuần (không I/O) **Anthropic Messages ⇄ OpenAI Chat**: system, ảnh, `tool_use`/`tool_result`, thinking ⇄ `reasoning_content`, `tool_choice`, máy trạng thái SSE streaming, đếm token. |
| `lanmesh` (binary) | **Discovery** (broadcast tới mọi interface + `static_peers`), **dò phần cứng** (NVIDIA `nvidia-smi`, AMD `rocm-smi`, Apple Metal, VRAM 64-bit qua registry Windows), **worker** (quản lý `rpc-server`), **engine** (đọc metadata GGUF → lập kế hoạch → chạy `llama-server` → health check → tự khởi động lại), **gateway** (OpenAI + Anthropic + REST quản lý + dashboard). |

### Engine phân tán hoạt động thế nào

1. **Đọc GGUF** (parser riêng): kiến trúc, số layer, số expert, tổng dung lượng mọi shard `-0000N-of-0000M`.
2. **Thu thập ứng viên**: các endpoint RPC mà peer đang chia sẻ, kèm ngân sách bộ nhớ (RAM trống − phần giữ lại, hoặc VRAM trống − phần giữ lại).
   Bỏ qua endpoint đã bị model khác trong mesh “thuê” (`rpc_in_use` trong beacon) và peer lệch phiên bản llama.cpp.
3. **Planner** chia layer theo thứ tự ưu tiên: GPU cục bộ → GPU từ xa → RAM của máy chủ → RAM từ xa.
   Dừng ngay khi đủ chỗ (ít máy = ít hop mạng mỗi token), tôn trọng `max_remote`, rồi tính ra `-ngl`.
   Thiếu bộ nhớ thì báo chính xác còn thiếu bao nhiêu.
4. **`llama-server --list-devices --rpc …`** để lấy đúng thứ tự thiết bị, sau đó ánh xạ thành `--tensor-split`.
5. Khởi chạy `llama-server` (có `--jinja` để tool calling hoạt động), poll `/health`. Nếu crash hoặc health check fail
   thì **lập kế hoạch lại theo mesh hiện tại** và khởi động lại với backoff.
6. Chỉ máy điều phối cần file GGUF. Các máy khác nhận phần tensor của mình qua LAN; `rpc-server -c` cache
   tensor xuống đĩa nên những lần load sau gần như không phải truyền lại.

### Hai chế độ chạy model (có thể dùng song song)
* `mode = "distributed"`: **một model lớn** trải trên nhiều máy (pipeline theo layer qua ggml RPC).
* `mode = "local"`: **bản sao** model nhỏ hơn chạy trọn trên một máy. Gateway tự **cân bằng tải** giữa
  các bản sao trên mesh (ưu tiên khớp tên, rồi máy ít request nhất, máy cục bộ được ưu tiên hơn).

Request gửi tới **gateway của máy nào cũng được**: router chuyển tiếp tối đa 1 hop tới node đang phục vụ
model đó (header `x-lanmesh-hop` cùng token peer HMAC để chống vòng lặp và chống giả mạo).

---

## Thực tế về DeepSeek V4 Flash trên máy chủ Xeon E-2124G / 16 GB

* DeepSeek V4 Flash: **284B tham số (MoE), ~13B active/token**. GGUF IQ3_XXS ≈ **103 GB**, Q2_K ≈ 96 GB, Q4_K_M ≈ 161 GB.
  Tôi không xác minh được bản “V4.1 flash 1214 Uncensored” cụ thể. LanMesh không phụ thuộc model: file GGUF nào
  mà bản llama.cpp đang dùng hỗ trợ (`general.architecture`, ví dụ `deepseek4`) đều chạy được.
* **Bộ nhớ là ràng buộc cứng**: cần khoảng **110 GB** cho trọng số và KV. Máy chủ góp ~12–13 GB, nên cần thêm khoảng
  **100 GB** từ máy khác, ví dụ 7–8 PC 16 GB (mỗi máy cho mượn ~12 GB), hoặc 4 PC 32 GB, hoặc ít máy hơn nếu có GPU.
  `lanmesh` báo chính xác thiếu bao nhiêu nếu chưa đủ.
* **Tốc độ sinh token (ước tính)**: MoE chỉ đọc khoảng 5 GB trọng số mỗi token, nhưng các node chạy nối tiếp theo pipeline.
  Với DDR4 kênh đôi cộng mạng 1 GbE, mức hợp lý là **~1–4 token/s**. Mỗi GPU tham gia đều tăng tốc rõ rệt.
* **Xử lý prompt là điểm nghẽn với Claude Code**: system prompt cộng định nghĩa tool của Claude Code khoảng 15–25k token.
  Một mesh chỉ có CPU có thể mất **vài phút cho lượt đầu**. Các lượt sau nhanh vì `llama-server` tái sử dụng
  cache tiền tố prompt. Khuyến nghị:
  * có ít nhất 1–2 GPU trong mesh (planner tự ưu tiên đặt layer lên GPU);
  * thử `extra_args = ["--cpu-moe"]` hoặc `["--n-cpu-moe", "N"]` khi có GPU: attention trên GPU, expert ở RAM;
  * mạng **2.5/10 GbE** giúp lần load đầu (~100 GB qua 1 GbE mất ~15 phút; sau đó đã có cache `-c`);
  * đặt GGUF trên SSD NVMe ở máy chủ.
* **Mọi máy phải dùng cùng bản build llama.cpp**. Installer ghi `llama/VERSION.txt`, và planner tự bỏ qua máy lệch phiên bản.
  Kiến trúc `deepseek4` có thể cần bản llama.cpp mới hơn bản stable.

---

## Cài đặt

### 0. Build
```bash
cargo build --release          # hoặc lấy artifact từ GitHub Actions (.github/workflows/release.yml)
cargo test                     # 18 unit test: dịch API, planner, GGUF, beacon, config
```
CI build sẵn `lanmesh.exe` (Windows MSVC), Linux và macOS kèm installer.

**Gói Windows build sẵn:** [`release/lanmesh-0.1.0-windows-x64.zip`](release/lanmesh-0.1.0-windows-x64.zip)
(`lanmesh.exe` + `install-windows.ps1` + ví dụ cấu hình). **Bấm đúp `lanmesh.exe`** để chạy thử: app tự tạo
`lanmesh.toml` cạnh file exe (nếu chưa có), chạy node và mở dashboard trên trình duyệt
(tương đương `lanmesh run -c lanmesh.toml --open`). Chép giá trị `secret` trong file đó sang mọi máy khác. Build lại trên Windows không cần Visual Studio
(cần Rust và `winget install MartinStorsjo.LLVM-MinGW.MSVCRT`):
```powershell
.\scripts\build-windows.ps1
```

### Gói cài sẵn (bấm đúp là chạy)
```bash
LANMESH_SECRET="chuoi-bi-mat" ./scripts/package.sh
```
Lệnh này tạo `dist/LanMesh-macOS.zip` (binary universal cho Apple Silicon và Intel, `Install LanMesh.command`, app `LanMesh Dashboard`)
và `dist/LanMesh-Windows.zip` (`lanmesh.exe`, `Install LanMesh (may chu Xeon).bat`, `Install LanMesh (may tram).bat`,
`Uninstall LanMesh.bat`). Secret và một bản llama.cpp cố định (`llama-tag.txt`) được gắn sẵn trong gói, nên mọi máy
vào cùng cluster và chạy cùng bản build. Thư mục `dist/` không được đưa vào git. Muốn build bản Windows trên Mac thì cần `brew install mingw-w64`.

### 1. Máy chủ Windows (Xeon) – điều phối
PowerShell (Administrator), trong thư mục chứa `lanmesh.exe` và `install-windows.ps1`:
```powershell
.\install-windows.ps1 -Coordinator -Secret "chuoi-bi-mat-chung" -LlamaTag b7500
```
Script sẽ: cài vào `C:\ProgramData\LanMesh`, tải llama.cpp (tự chọn bản CPU/CUDA/Vulkan), tạo `lanmesh.toml`,
mở firewall (chỉ `LocalSubnet`: UDP 47800, TCP 47811, TCP 50052–50060), đăng ký task chạy cùng Windows và khởi động.

Chép GGUF vào `C:\ProgramData\LanMesh\models\`, sửa `[[models]].path` (xem `examples/xeon-coordinator.toml`),
rồi restart task `LanMesh` hoặc bấm **Re-plan & restart** trên dashboard.

### 2. Các máy còn lại – cho mượn tài nguyên
```powershell
.\install-windows.ps1 -Secret "chuoi-bi-mat-chung" -LlamaTag b7500      # Windows
```
```bash
./install.sh --secret "chuoi-bi-mat-chung" --llama-tag b7500            # Linux / macOS
```
Máy có GPU sẽ tự được cấu hình 2 endpoint: VRAM (`:50052`) và RAM (`:50053`, `device = "CPU"`).
Người dùng máy có thể bật/tắt **“Chia sẻ tài nguyên máy này”** ngay trên dashboard.

### 3. Dashboard
`http://<ip-máy-bất-kỳ>:47811` hiển thị: tổng tài nguyên của mesh, các node, model, thanh phân bổ layer theo
từng máy, log `llama-server`/`rpc-server`, nút Start/Stop/Re-plan, và đoạn cấu hình Claude Code sẵn để copy.

---

## Dùng với Claude Code CLI

Trỏ Claude Code vào gateway của **bất kỳ** máy nào trong LAN:

```powershell
# PowerShell
$env:ANTHROPIC_BASE_URL="http://192.168.1.10:47811"
$env:ANTHROPIC_AUTH_TOKEN="lanmesh"          # hoặc api_key nếu bạn đặt trong lanmesh.toml
$env:ANTHROPIC_MODEL="deepseek-v4-flash"
$env:ANTHROPIC_SMALL_FAST_MODEL="deepseek-v4-flash"
$env:CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1"
$env:API_TIMEOUT_MS="3000000"                # mesh CPU: lượt đầu có thể lâu
claude
```
Hoặc để cố định, đặt khối `env` vào `~/.claude/settings.json`. Lệnh `lanmesh claude-env --url http://IP:47811 --shell json`
in sẵn đoạn này (`--shell bash|powershell|cmd` cho các shell khác).

Alias `"claude-*"` trong `[[models]]` đảm bảo mọi tên model Claude Code gửi lên (kể cả model nhỏ dùng để đặt
tiêu đề) đều vào DeepSeek. Muốn tách model nhỏ: chạy một bản `mode = "local"` nhỏ (ví dụ Qwen 7B trên một PC có GPU)
và đặt `ANTHROPIC_SMALL_FAST_MODEL` bằng id của nó.

**Đã kiểm chứng end-to-end** với Claude Code 2.1.353: request đi vào node B, được chuyển tiếp sang node A đang
chạy model; tool call được Claude Code thực thi, `tool_result` gửi ngược lại, và phiên kết thúc `success`.

## API

| Endpoint | Mô tả |
|---|---|
| `POST /v1/messages` | Anthropic Messages (stream / không stream, tools, thinking, ảnh) |
| `POST /v1/messages/count_tokens` | Đếm bằng tokenizer thật của `llama-server` (`/tokenize`), không được thì ước lượng |
| `POST /v1/chat/completions`, `/v1/completions`, `/v1/embeddings` | OpenAI, chuyển tiếp nguyên vẹn (kể cả SSE) |
| `GET /v1/models` | Mọi model trong mesh |
| `GET /api/status` | Trạng thái node, peers, workers, engines, kế hoạch phân bổ |
| `POST /api/sharing` `{"enabled":bool}` | Bật/tắt chia sẻ tài nguyên |
| `POST /api/models/{id}/start\|stop\|restart` · `GET /api/models/{id}/plan` | Điều khiển engine / chạy thử kế hoạch (dry-run) |

CLI: `lanmesh init [--coordinator]`, `run`, `detect`, `inspect <gguf>`, `status`, `claude-env`.

## Bảo mật
* Beacon được ký HMAC bằng `secret`; khác secret thì không nhìn thấy nhau. Gọi giữa các node dùng token HMAC.
* `api_key` (tuỳ chọn) bắt buộc client gửi `x-api-key` hoặc `Authorization: Bearer`. Truy cập từ localhost và từ peer luôn được phép.
* **`rpc-server` của llama.cpp không có xác thực**: chỉ chạy trong LAN tin cậy. Installer giới hạn firewall ở
  `LocalSubnet`; có thể đặt `sharing.rpc_bind` bằng IP LAN. Tuyệt đối không mở cổng 50052+ ra Internet.

## Xử lý sự cố
| Triệu chứng | Cách xử lý |
|---|---|
| Không thấy peer | Mạng đang để *Public* trên Windows → `Set-NetConnectionProfile -NetworkCategory Private`; router chặn broadcast → khai báo `static_peers`; kiểm tra `secret`/`cluster` và đồng hồ hệ thống (lệch quá 2 phút sẽ bị từ chối). |
| `NOT ENOUGH MEMORY` | Thêm máy, giảm `reserve_ram_mb`, dùng quant nhỏ hơn, giảm `ctx_size`/`kv_reserve_mb`. |
| `rpc-server` báo Failed | Bản llama.cpp không build kèm RPC (`-DGGML_RPC=ON`), hoặc `-d CPU` chưa được hỗ trợ ở bản cũ. Xem log trên dashboard. |
| Không tìm thấy `rpc-server` | Bản llama.cpp mới đổi tên thành `ggml-rpc-server`; LanMesh nhận cả hai tên trong `llama_bin_dir`. GPU Pascal (GTX 10xx, Quadro P-series) cần bản **CUDA 12**: CUDA 13 đã bỏ hỗ trợ. |
| Load timeout | Lần đầu truyền ~100 GB qua LAN; tăng `load_timeout_s`. |
| Claude Code timeout | Tăng `API_TIMEOUT_MS`; thêm GPU để xử lý prompt nhanh hơn. |

## Vì sao toàn bộ bằng Rust (không dùng Go)
Yêu cầu là “cài **1 app**”. Một binary Rust tĩnh, không cần runtime, bao gồm cả discovery, supervisor, planner,
gateway và dashboard nhúng sẵn, là cách phân phối gọn nhất cho Windows/Linux/macOS. Phần tính toán nặng giao cho
llama.cpp (C++, đã tối ưu SIMD/CUDA/Vulkan/Metal và có sẵn backend RPC). LanMesh là lớp điều phối an toàn bộ nhớ
xung quanh nó. Go cũng làm được phần mạng, nhưng thêm một ngôn ngữ chỉ làm tăng số file cần cài mà không có lợi ích gì.

## Hướng phát triển tiếp
* Đặt expert MoE theo từng máy bằng `--override-tensor` (planner theo expert thay vì theo layer).
* Speculative decoding: model nháp nhỏ chạy trên một máy GPU.
* Tray app trên Windows (bọc lại dashboard sẵn có).
* mDNS và tự đo băng thông/độ trễ giữa các node để chọn thứ tự pipeline.
