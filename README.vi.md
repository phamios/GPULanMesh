# LanMesh — gộp CPU/RAM/GPU của cả mạng LAN thành một AI server

[English](README.md) | **Tiếng Việt**

**Mới bắt đầu? Xem ngay [hướng dẫn cài đặt từng bước](#hướng-dẫn-cài-đặt-từng-bước).**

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

## Hướng dẫn cài đặt từng bước

Hướng dẫn này đi từ con số 0 đến lúc Claude Code chạy trên mesh trong mạng LAN của bạn. Phần 1–4 chỉ làm một lần;
phần 5–8 là thao tác hằng ngày. Cách cài nâng cao bằng dòng lệnh nằm ở phần
[Cài đặt bằng dòng lệnh](#cài-đặt-bằng-dòng-lệnh-tham-khảo) bên dưới.

### 1. Khái niệm cơ bản

| Thuật ngữ | Ý nghĩa |
|---|---|
| **Node** | Máy bất kỳ chạy LanMesh. Mỗi node có gateway ở cổng `47811`, gồm dashboard và API. |
| **Máy chủ (coordinator)** | Máy giữ file model GGUF và chạy `llama-server`. Trong hệ thống này là máy Windows Xeon. Máy chủ dùng **trực tiếp** CPU, RAM và GPU của chính nó, nên không "chia sẻ" chúng; công tắc chia sẻ trên máy chủ tắt là đúng thiết kế. |
| **Máy trạm (worker)** | Các máy còn lại. Chúng cho máy chủ mượn RAM / VRAM / CPU qua `ggml-rpc-server` của llama.cpp (cổng `50052+`). |
| **Secret của cluster** | Mật khẩu chung. Các node chỉ thấy nhau khi `secret` giống hệt nhau; secret cũng dùng để ký mọi giao tiếp giữa các node. |
| **Bản build llama.cpp** | LanMesh điều khiển llama.cpp. **Mọi máy phải chạy cùng một bản build** (ví dụ `b13494`): giao thức RPC thay đổi giữa các bản, và planner bỏ qua các node chạy bản khác. |

Yêu cầu mạng: mọi máy cùng mạng LAN / cùng subnet, cho phép UDP broadcast cổng `47800`,
mở TCP `47811` và `50052–50060` giữa các máy, và đồng hồ các máy lệch nhau không quá 2 phút.

### 2. Tạo bộ cài để gửi đi (làm một lần, trên máy Mac)

Bộ cài chứa sẵn secret của cluster và bản llama.cpp cố định, nên mọi máy vào cùng cluster và chạy cùng bản build.

```bash
# cần: Rust (rustup), Xcode Command Line Tools, và để build bản Windows: brew install mingw-w64
rustup target add aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-gnu
LANMESH_SECRET="chuoi-bi-mat-dai" LLAMA_TAG=b13494 ./scripts/package.sh
```

Kết quả nằm trong `dist/`. Thư mục này không được đưa vào git, nên secret không bao giờ lên repo:

| File | Nội dung |
|---|---|
| `dist/LanMesh-macOS.zip` | `LanMesh.app` (app trên thanh menu, chứa sẵn node và llama.cpp) + `HUONG-DAN.txt` |
| `dist/LanMesh-Windows.zip` | `lanmesh.exe`, `Install LanMesh (may chu Xeon).bat` (máy chủ), `Install LanMesh (may tram).bat` (máy trạm), `Uninstall LanMesh.bat`, `setup.ps1`, `install-windows.ps1`, `cluster-secret.txt`, `llama-tag.txt` |

Bỏ `LLAMA_TAG` thì script tự chọn bản llama.cpp mới nhất có đủ các file cần thiết.
**Giữ hai file zip như giữ mật khẩu**: ai có chúng đều vào được cluster. Gửi qua mạng LAN, USB hoặc thư mục chia sẻ riêng, đừng đăng link công khai.

### 3. Cài máy chủ Windows (máy Xeon)

1. Chép `LanMesh-Windows.zip` sang máy Xeon và **giải nén toàn bộ** (chuột phải → *Extract All…*; đừng chạy file nào ngay trong zip).
2. Nếu trước đó bạn đã chạy thử `lanmesh.exe` bằng cách bấm đúp, hãy đóng cửa sổ đó trước, vì nó đang giữ cổng `47811`.
3. Bấm đúp **`Install LanMesh (may chu Xeon).bat`**.
   * SmartScreen ("Windows protected your PC") → **More info** → **Run anyway**.
   * User Account Control → **Yes** (bộ cài cần quyền Administrator).
4. Bộ cài chạy trong một cửa sổ PowerShell và làm các việc sau:
   * cài vào `C:\ProgramData\LanMesh`;
   * tải bản llama.cpp đã cố định. Với card NVIDIA, nó lấy bản **CUDA 12** kèm CUDA runtime (~760 MB);
     chọn CUDA 12 là cố ý, vì CUDA 13 đã bỏ hỗ trợ GPU dòng Pascal như Quadro P1000 / GTX 10xx.
     Card AMD/Intel Arc dùng bản Vulkan, các máy còn lại dùng bản CPU;
   * tạo `C:\ProgramData\LanMesh\lanmesh.toml` với secret của bạn và một khối `[[models]]`;
   * mở firewall Windows **chỉ cho mạng nội bộ** (UDP 47800, TCP 47811, TCP 50052–50060);
   * đăng ký scheduled task **LanMesh** tự chạy khi bật máy (chạy dưới quyền SYSTEM, tự khởi động lại khi lỗi) và chạy nó ngay;
   * tạo shortcut **LanMesh Dashboard** trên Desktop và trong Start menu, rồi mở dashboard.
5. Đảm bảo mạng đang ở chế độ **Private**: *Settings → Network & internet → Wi-Fi/Ethernet → (mạng đang dùng) → Private network*.
   Ở chế độ *Public*, Windows chặn việc tìm máy và các luật firewall ở trên không có tác dụng.
6. Kiểm tra dashboard (`http://localhost:47811`): dòng của máy này phải hiện bản llama (ví dụ `b13494`), không được để trống.

Model được thêm ở [bước 6](#6-thêm-model-trên-máy-chủ).

### 4. Cài các máy còn lại (máy trạm)

**Máy trạm Windows**
1. Giải nén `LanMesh-Windows.zip`, bấm đúp **`Install LanMesh (may tram).bat`**, xử lý SmartScreen/UAC như trên.
2. Chuyển mạng sang **Private** (bước 3.5).
3. Máy có GPU sẽ tự chia sẻ hai endpoint: VRAM ở `:50052` và RAM hệ thống ở `:50053`.

**Máy Mac (macOS 13 Ventura trở lên)**
1. Giải nén `LanMesh-macOS.zip` và kéo **`LanMesh.app`** vào thư mục **Applications**.
2. Mở app. Lần đầu macOS sẽ chặn vì app chưa được Apple chứng nhận (notarize):
   * macOS 15 trở lên: *System Settings → Privacy & Security*, kéo xuống, bấm **Open Anyway**, rồi xác nhận.
   * macOS 13–14: chuột phải vào `LanMesh.app` → **Open** → **Open**.
   * Hoặc chạy trong Terminal: `xattr -dr com.apple.quarantine /Applications/LanMesh.app`
3. Khi macOS hỏi cho phép kết nối mạng đến hoặc tìm thiết bị trong mạng cục bộ, chọn **Allow**.
4. LanMesh chạy trên **thanh menu** (biểu tượng mạng lưới ở góc trên bên phải). Lần mở đầu tiên, app ghi secret của cluster,
   chạy node, bật *Mở cùng macOS* và mở dashboard. Menu gồm: trạng thái, số máy khác trong LAN, các model sẵn sàng,
   *Mở Dashboard*, *Sao chép lệnh dùng với Claude Code*, *Chia sẻ CPU/GPU của máy này* (bật/tắt), *Mở cùng macOS*,
   thư mục models, file cấu hình, log, *Khởi động lại node* và *Thoát*.
5. Mac chip Apple chia sẻ bộ nhớ hợp nhất qua Metal. Mac Intel dùng được mesh (gateway, Claude Code)
   nhưng không chia sẻ tài nguyên, vì llama.cpp không có bản dựng sẵn cho macOS Intel.
6. Dữ liệu nằm trong `~/.lanmesh` (cấu hình, models, log, node id). Nếu máy đã từng cài bằng
   `Install LanMesh.command`, app sẽ thay thế dịch vụ nền cũ và giữ nguyên cấu hình.

**Linux**
```bash
./scripts/install.sh --secret "chuoi-bi-mat-dai" --llama-tag b13494
```
Script cài vào `~/.lanmesh` và đăng ký một systemd user service.

### 5. Kiểm tra các máy đã thấy nhau

Mở dashboard trên một node bất kỳ (`http://<ip-của-node>:47811`):

* **Bảng Nodes**: có đủ mọi máy, tất cả cùng **một bản llama**. Máy trạm hiện các endpoint đang chia sẻ.
* **Workers** của từng node: trạng thái `running`. Nếu thấy `failed … program not found` nghĩa là máy đó chưa có llama.cpp (xem Xử lý sự cố).
* Trên Mac, menu hiện *Mạng LAN: N máy khác*.

Nếu thiếu máy nào, xem phần [Xử lý sự cố](#xử-lý-sự-cố): phần lớn là do mạng đang ở chế độ *Public*
hoặc secret khác nhau (khi đó log ghi `bad signature (different cluster secret?)`).

### 6. Thêm model trên máy chủ

1. **Bắt đầu bằng một model nhỏ** để kiểm tra mesh trong vài phút, ví dụ Qwen2.5 0.5B
   (`qwen2.5-0.5b-instruct-q4_k_m.gguf` trong repo Hugging Face `Qwen/Qwen2.5-0.5B-Instruct-GGUF`, ~380 MB).
2. Chép file `.gguf` vào `C:\ProgramData\LanMesh\models\` trên máy chủ. Với model chia nhiều phần (`-00001-of-00003.gguf` …),
   chép **đủ tất cả** các phần vào cùng thư mục.
3. Sửa `C:\ProgramData\LanMesh\lanmesh.toml` (mở Notepad bằng quyền Administrator), trỏ khối `[[models]]` tới file đó:
   ```toml
   [[models]]
   id = "qwen-test"
   path = "models/qwen2.5-0.5b-instruct-q4_k_m.gguf"   # model nhiều phần: trỏ tới file -00001-of-0000N
   mode = "distributed"
   aliases = ["qwen*", "claude-*"]   # "claude-*": mọi tên model Claude Code gửi lên đều vào đây
   ctx_size = 8192                   # dùng Claude Code thật thì cần >= 32768
   min_peers = 0                     # chờ đủ số máy này rồi mới lập kế hoạch
   ```
4. Khởi động lại LanMesh để nó đọc cấu hình mới (file cấu hình chỉ được đọc lúc khởi động).
   Trong **PowerShell chạy bằng quyền Administrator**: `Stop-ScheduledTask LanMesh; Start-ScheduledTask LanMesh`
   (hoặc *Task Scheduler → LanMesh → End*, rồi *Run*; hoặc khởi động lại máy). Trên Mac: menu → *Khởi động lại node*.
5. Thẻ model hiện **thanh phân bổ**: bao nhiêu layer nằm trên GPU của máy chủ, trên GPU của từng máy trạm, trên RAM.
   Trạng thái chuyển sang **ready** khi `llama-server` trả lời. Lần nạp đầu tiên của model lớn phải gửi tensor qua mạng LAN,
   có thể mất khá lâu (~15 phút cho 100 GB qua mạng 1 GbE); máy trạm lưu cache trên đĩa nên các lần sau nhanh hơn nhiều.
6. Với DeepSeek V4 Flash: tải một bản GGUF (IQ3_XXS ≈ 103 GB, Q2_K ≈ 96 GB), chép đủ các phần, đặt `id = "deepseek-v4-flash"`,
   `aliases = ["deepseek*", "claude-*"]`, `ctx_size = 32768`, và `min_peers` bằng số máy trạm bạn có.
   Hãy đọc phần [thực tế về DeepSeek V4 Flash](#thực-tế-về-deepseek-v4-flash-trên-máy-chủ-xeon-e-2124g--16-gb) trước:
   cả mesh cần khoảng **110 GB bộ nhớ trống**, và dashboard sẽ báo còn thiếu bao nhiêu.

### 7. Dùng với Claude Code

Trỏ Claude Code vào gateway của **bất kỳ** node nào; yêu cầu sẽ tự được chuyển tới máy chủ.

macOS / Linux (bash, zsh). Trên Mac, *menu LanMesh → Sao chép lệnh dùng với Claude Code* sẽ chép đúng đoạn này:
```bash
export ANTHROPIC_BASE_URL="http://127.0.0.1:47811"   # hoặc http://<ip-node-bất-kỳ>:47811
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
Muốn dùng lâu dài, thêm khối `env` vào `~/.claude/settings.json`; lệnh `lanmesh claude-env --shell json` in sẵn khối này.
App bất kỳ tương thích OpenAI đều dùng được với base URL `http://<ip-node>:47811/v1`.

### 8. Vận hành hằng ngày

| Việc cần làm | Windows | Mac |
|---|---|---|
| Mở dashboard | shortcut *LanMesh Dashboard* | menu → *Mở Dashboard* |
| Bật / tắt chia sẻ trên máy này | dashboard → *Chia sẻ tài nguyên máy này* | menu → *Chia sẻ CPU/GPU của máy này* |
| Dừng LanMesh | PowerShell Admin: `Stop-ScheduledTask LanMesh` | menu → *Thoát LanMesh* |
| Chạy LanMesh | tự chạy khi bật máy; hoặc `Start-ScheduledTask LanMesh` | mở `LanMesh.app` (cũng tự mở khi đăng nhập) |
| Đổi cấu hình | sửa `C:\ProgramData\LanMesh\lanmesh.toml`, rồi dừng + chạy lại task | menu → *Sửa cấu hình*, rồi *Khởi động lại node* |
| Xem log | trên dashboard (theo từng worker / engine) | menu → *Xem log* (`~/.lanmesh/lanmesh.log`) |
| Cập nhật | tạo bộ cài mới, chạy lại file `.bat` (cấu hình cũ được giữ) | thay `LanMesh.app` trong Applications |
| Gỡ cài đặt | `Uninstall LanMesh.bat`; sau đó xoá `C:\ProgramData\LanMesh` nếu muốn | thoát app, kéo `LanMesh.app` vào Thùng rác, xoá `~/.lanmesh` |

Khi đổi bản llama.cpp, phải cập nhật **tất cả** các máy.

---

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

## Cài đặt bằng dòng lệnh (tham khảo)

### 0. Build
```bash
cargo build --release          # hoặc lấy artifact từ GitHub Actions (.github/workflows/release.yml)
cargo test                     # 18 unit test: dịch API, planner, GGUF, beacon, config
```
CI build sẵn `lanmesh.exe` (Windows MSVC), Linux và macOS kèm installer.

**Gói Windows build sẵn:** [`release/lanmesh-0.1.0-windows-x64.zip`](release/lanmesh-0.1.0-windows-x64.zip)
(`lanmesh.exe` + `install-windows.ps1` + ví dụ cấu hình). **Bấm đúp `lanmesh.exe`** để chạy thử: app tự tạo
`lanmesh.toml` cạnh file exe (nếu chưa có), chạy node và mở dashboard trên trình duyệt
(tương đương `lanmesh run -c lanmesh.toml --open`). Chép giá trị `secret` trong file đó sang mọi máy khác.
**Chế độ này không tải llama.cpp**, nên máy chưa chia sẻ được CPU/GPU hay chạy model cho tới khi có llama.cpp trong thư mục
`llama` cạnh file exe; dùng thật thì hãy cài bằng bộ cài trong [hướng dẫn từng bước](#hướng-dẫn-cài-đặt-từng-bước). Build lại trên Windows không cần Visual Studio
(cần Rust và `winget install MartinStorsjo.LLVM-MinGW.MSVCRT`):
```powershell
.\scripts\build-windows.ps1
```

### Gói cài sẵn (bấm đúp là chạy)
```bash
LANMESH_SECRET="chuoi-bi-mat" ./scripts/package.sh
```
Lệnh này tạo `dist/LanMesh-macOS.zip` chứa **`LanMesh.app`**: app chạy trên thanh menu, có sẵn mọi thứ bên trong (binary universal, kèm llama.cpp, tự chạy node, tự khởi động lại khi node lỗi, mở cùng macOS; build riêng bằng `scripts/build-macos-app.sh`),
và `dist/LanMesh-Windows.zip` (`lanmesh.exe`, `Install LanMesh (may chu Xeon).bat`, `Install LanMesh (may tram).bat`,
`Uninstall LanMesh.bat`). Secret và một bản llama.cpp cố định (`llama-tag.txt`) được gắn sẵn trong gói, nên mọi máy
vào cùng cluster và chạy cùng bản build. Thư mục `dist/` không được đưa vào git. Muốn build bản Windows trên Mac thì cần `brew install mingw-w64`.

### 1. Máy chủ Windows (Xeon) – điều phối
PowerShell (Administrator), trong thư mục chứa `lanmesh.exe` và `install-windows.ps1`:
```powershell
.\install-windows.ps1 -Coordinator -Secret "chuoi-bi-mat-chung" -LlamaTag b13494
```
Script sẽ: cài vào `C:\ProgramData\LanMesh`, tải llama.cpp (tự chọn bản CPU/CUDA/Vulkan), tạo `lanmesh.toml`,
mở firewall (chỉ `LocalSubnet`: UDP 47800, TCP 47811, TCP 50052–50060), đăng ký task chạy cùng Windows và khởi động.

Chép GGUF vào `C:\ProgramData\LanMesh\models\`, sửa `[[models]].path` (xem `examples/xeon-coordinator.toml`),
rồi khởi động lại task `LanMesh` (`Stop-ScheduledTask LanMesh; Start-ScheduledTask LanMesh`): cấu hình chỉ được đọc lúc khởi động.

### 2. Các máy còn lại – cho mượn tài nguyên
```powershell
.\install-windows.ps1 -Secret "chuoi-bi-mat-chung" -LlamaTag b13494     # Windows
```
```bash
./install.sh --secret "chuoi-bi-mat-chung" --llama-tag b13494           # Linux / macOS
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
| Worker báo `failed … program not found`, cột llama trống | Máy đó chưa có llama.cpp. Nguyên nhân hay gặp: chạy `lanmesh.exe` bằng cách bấm đúp, chế độ này không tải llama.cpp. Đóng nó lại và chạy file `.bat` trong bộ cài. |
| Log ghi `bad signature (different cluster secret?)` | Máy đó dùng `secret` khác. Sửa `secret` trong `lanmesh.toml` của máy đó (hoặc cài lại từ bộ cài; trên Mac, mở `LanMesh.app` là secret trong gói được áp dụng), rồi khởi động lại LanMesh. |
| `binding 0.0.0.0:47811: Address already in use` | LanMesh đã chạy sẵn trên máy (ví dụ dịch vụ nền cộng thêm `lanmesh.exe` bấm đúp). Chỉ giữ một cái. |
| Máy chủ hiện *chia sẻ* tắt | Đúng thiết kế: máy chủ dùng trực tiếp CPU/RAM/GPU của nó cho `llama-server`; chia sẻ chỉ là cho máy chủ *khác* mượn. |
| Sửa `lanmesh.toml` mà không thấy thay đổi | Cấu hình chỉ được đọc lúc khởi động: khởi động lại LanMesh (`Stop-ScheduledTask LanMesh; Start-ScheduledTask LanMesh`, hoặc *Khởi động lại node* trên Mac). Nút *Re-plan & restart* chỉ lập lại kế hoạch cho model hiện có. |
| macOS: "LanMesh can't be opened" / "not verified" | *System Settings → Privacy & Security → Open Anyway*, hoặc `xattr -dr com.apple.quarantine /Applications/LanMesh.app`. |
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
* Tray app trên Windows giống `LanMesh.app` của macOS.
* mDNS và tự đo băng thông/độ trễ giữa các node để chọn thứ tự pipeline.
