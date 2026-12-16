# Nightmare Studio — TTS Provider Spec

**Status:** **ĐÃ CHỐT 2026-12-14** — **D-103**, **D-104** (kèm D-96, D-101, D-102) · chưa sửa code
**Mục tiêu:** TTS là **provider cắm được** — bất kỳ endpoint nào (OpenAI-compatible, REST riêng,
CLI local, dịch vụ cloud) đều cắm được bằng **khai báo YAML**, không sửa Python.
**Traceability:** AGENTS §4.1 (không bao giờ silence/pink noise), §4.4 (giữ preset giọng) · D-48, D-70 ·
[`PLATFORM_ARCHITECTURE.md`](PLATFORM_ARCHITECTURE.md) §4 (provider platform)

---

## 1. Hiện trạng (verified)

| Điều | Dòng | Vấn đề |
|---|---|---|
| `AudioProvider` Protocol (`generate_speech`, `generate_continuous_speech`) | `app/audio.py` (~L21-45) | Hợp đồng đã đúng hướng — **giữ**, chỉ cần adapter hoá |
| `AudioSettings` gộp mọi thứ: URL, voice, model, `num_step`, `guidance_scale`, `language`, format, timeout | `app/audio.py:48-76` | Trường **riêng của OmniVoice** nằm trong settings chung ⇒ provider khác buộc phải "giả vờ hiểu" |
| Chọn provider bằng `if/elif` | `app/audio.py:375-379` | Thêm nhà thứ 3 = sửa code |
| Endpoint đóng cứng `/v1/audio/speech` | `app/audio.py:136` | Không cắm được endpoint khác path |
| Nhánh cuối `DeterministicAudioProvider` | `app/audio.py:379` | Sinh **pink noise** (`anoisesrc=c=pink`, `:300`) |
| `audio_mode` mặc định `"deterministic"` | `app/audio.py:52` | **Thiếu 1 dòng `.env` ⇒ cả tập ra nhiễu, không báo lỗi.** Vi phạm AGENTS §4.1 |
| Giới hạn 26 từ/scene + cooldown 5s nằm trong script | `scripts/regenerate-mrkane-warm-voiceover.py` | Không đổi được theo provider |
| Warm DSP chain nằm trong script | cùng file | Đúng theo AGENTS §4.4 nhưng không tái dùng được cho provider khác |

**Kết luận:** hợp đồng `generate_speech(text, out, voice, speed)` là đúng; cái sai là **cách chọn
và cách mô tả nhà cung cấp**.

---

## 2. Kiến trúc 4 tầng

```
  caller (jobs.py / script)
        │  TtsRequest{ text, voice_id, speed, language, format, out_path }
        ▼
  ┌──────────────────────────────────────────────────────────────┐
  │ 1. VoiceRegistry   — đọc config/tts.yaml: voice → (adapter,   │
  │                      params, dsp, limits)                    │
  ├──────────────────────────────────────────────────────────────┤
  │ 2. Chunker         — cắt text ≤ max_words_per_request của     │
  │                      adapter, cắt ở ranh giới câu/mệnh đề     │
  ├──────────────────────────────────────────────────────────────┤
  │ 3. Adapter         — CHỈ làm I/O: text+params → bytes/url/file │
  │                      (openai_compatible | http_json | command) │
  ├──────────────────────────────────────────────────────────────┤
  │ 4. PostProcessor   — DSP chain khai báo + loudnorm + verify     │
  │                      (audio rỗng/quá ngắn ⇒ LỖI, không cứu)    │
  └──────────────────────────────────────────────────────────────┘
```

**Ranh giới bắt buộc:**

- Adapter **không** biết gì về scene, EDL, DSP, chunking. Nó nhận text + params, trả bytes/url/file.
- DSP **không** biết provider nào sinh ra audio — chạy y hệt cho mọi provider.
- Giọng (`voice_id`) là **khái niệm của config**, không phải của code. Code không chứa chuỗi `"mrkane"`.

---

## 3. `config/tts.yaml`

```yaml
version: 1

# ── Providers: chỉ là I/O ────────────────────────────────────────────────
adapters:
  voicestudio_local:
    kind: openai_compatible
    base_url: ${NIGHTMARE_VOICE_STUDIO_URL:-http://127.0.0.1:3900}
    path: /v1/audio/speech
    method: POST
    auth: none                       # máy local, không auth
    timeout_s: 600                   # GPU 4GB: request có thể vượt 300s (AGENTS §6)
    limits: { concurrency: 1, cooldown_s: 5 }
    # knob riêng của OmniVoice — nằm ở đây, KHÔNG nằm trong code chung
    extra_body:
      num_step: 32                   # preset chất lượng (route mặc định là 16)
      guidance_scale: 2.0
      language: en
    response: { mode: binary }       # trả thẳng bytes audio

  openai_tts:
    kind: openai_compatible
    base_url: https://api.openai.com/v1
    path: /audio/speech
    method: POST
    auth: { type: bearer, token: ${NIGHTMARE_OPENAI_API_KEY} }
    timeout_s: 120
    limits: { concurrency: 2, rps: 1 }
    response: { mode: binary }

  elevenlabs:
    kind: http_json
    base_url: https://api.elevenlabs.io/v1
    path: /text-to-speech/{voice_id}
    method: POST
    auth: { type: header, name: xi-api-key, value: ${ELEVENLABS_API_KEY} }
    timeout_s: 120
    body:
      text: "{text}"
      model_id: "{model}"
      voice_settings: { stability: 0.4, similarity_boost: 0.8 }
    response: { mode: binary }       # ElevenLabs trả bytes; xem §5.2 nếu trả JSON base64

  local_piper:
    kind: command
    argv: [piper, --model, "{model_path}", --output_file, "{out}"]
    stdin: "{text}"
    timeout_s: 120
    limits: { concurrency: 1 }
    response: { mode: file, path: "{out}" }

  edge_tts_cli:
    kind: command
    argv: [edge-tts, --voice, "{voice}", --text, "{text}", --write-media, "{out}"]
    timeout_s: 120

# ── Voices: giọng là tổ hợp (adapter + params + dsp) ─────────────────────
voices:
  mrkane:
    adapter: voicestudio_local
    params:
      voice: mrkane
      model: omnivoice
      format: mp3
      speed: 1.0
    dsp: warm_broadcast_v1
    limits:
      max_words_per_request: 26      # đo trên GPU 4GB: >26 từ ⇒ dễ vượt 300s
      pause_between_requests_s: 5
    cache: true

  en_gb_ryan:                        # ví dụ giọng cloud
    adapter: edge_tts_cli
    params: { voice: en-GB-RyanNeural }
    dsp: none
    limits: { max_words_per_request: 400 }   # cloud không bị giới hạn VRAM

# ── DSP: chuỗi xử lý khai báo, chạy sau khi có audio ─────────────────────
dsp_chains:
  warm_broadcast_v1:
    # giá trị lấy nguyên từ scripts/regenerate-mrkane-warm-voiceover.py — AGENTS §4.4
    filters: [highpass=f=70, lowpass=f=12000, equalizer=f=180:t=q:w=1.0:g=1.5,
              equalizer=f=3200:t=q:w=1.2:g=-1.5, acompressor=threshold=-18dB:ratio=2.5:attack=15:release=200,
              loudnorm=I=-16:TP=-1.5:LRA=11, aresample=48000]
    target_lufs: -16
    sample_rate: 48000
  none:
    filters: []
```

**Bất biến của loader:**

1. `voices.*.adapter` phải tồn tại trong `adapters` ⇒ sai thì fail lúc load, không fail giữa tập.
2. `voices.*.dsp` phải tồn tại trong `dsp_chains`.
3. Không có `voices.default` ⇒ caller **bắt buộc** truyền `voice_id`; không có fallback ngầm.
4. Không được khai báo adapter `synthetic`/`mock`/`deterministic` để làm **nhánh mặc định**. Chỉ bật
   được bằng `NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1`, dành riêng cho test (`AGENTS` §4.1).
5. `.env` **không** còn chứa preset giọng. Giá trị vẫn giữ nguyên
   (`mrkane`/`omnivoice`/`num_step=32`/`guidance_scale=2.0`/`language=en`), chỉ chuyển chỗ khai báo.

---

## 4. Ba adapter kind

### 4.1 `openai_compatible`

Dùng cho mọi endpoint nhận `POST` JSON `{ model, input, voice, response_format, speed }` và trả
bytes audio. Đây là hình dạng phổ biến nhất (VoiceStudio, OpenAI, LM Studio, nhiều gateway).

| Trường | Bắt buộc | Ghi chú |
|---|---|---|
| `base_url`, `path`, `method` | ✓ | cắm bất kỳ endpoint/path |
| `auth` | — | `none` · `{type: bearer, token}` · `{type: header, name, value}` |
| `extra_body` | — | merge vào body — đây là chỗ chứa knob riêng (`num_step`, `guidance_scale`) |
| `body_map` | — | khi tên field khác chuẩn: `{input: "{text}", voice: "{voice}" …}` |
| `response.mode` | ✓ | `binary` (mặc định) |
| `limits` | — | `concurrency`, `rps`, `cooldown_s`, `timeout_s` |

### 4.2 `http_json`

Cho endpoint trả JSON có audio base64 hoặc trả một **url** để tải tiếp. Khai báo bằng JSON pointer:

```yaml
  some_service:
    kind: http_json
    base_url: https://api.example.com
    path: /v1/tts
    auth: { type: bearer, token: ${SOME_KEY} }
    body: { text: "{text}", voice: "{voice}", speed: "{speed}" }
    response:
      mode: json_pointer
      audio: $.data.audio_base64
      encoding: base64            # | url  → tải tiếp bằng GET
```

Nếu endpoint là **bất đồng bộ** (submit → job_id → poll), khai báo:

```yaml
    async:
      submit:   { path: /v1/tts/jobs, response_id: $.job_id }
      poll:     { path: /v1/tts/jobs/{job_id}, done_when: $.status == "done",
                  audio: $.result.audio_url, interval_s: 2, timeout_s: 600 }
```

Đây là đường bắt buộc cho dịch vụ có queue (TTS dài, GPU provider…) — không phải làm polling trong
code Python nữa.

### 4.3 `command`

Cho CLI local. `argv` là danh sách tham số, có placeholder; `stdin` (tuỳ chọn) để truyền text.

Placeholder hỗ trợ: `{text}` `{voice}` `{speed}` `{model}` `{format}` `{out}`. Mọi placeholder được
**escape theo argv** (không nối chuỗi shell) — text truyện kinh dị có dấu nháy, `$`, `%` nên không
được ghép vào một dòng lệnh.

---

## 5. Hợp đồng I/O của adapter

### 5.1 Đầu vào

```python
@dataclass(frozen=True)
class TtsRequest:
    text: str
    voice_id: str
    out_path: Path
    speed: float = 1.0
    language: str | None = None
    fmt: str = "mp3"          # mp3 | wav | flac
```

### 5.2 Đầu ra

| `response.mode` | Hành vi |
|---|---|
| `binary` | ghi nguyên bytes vào `out_path` |
| `json_pointer` + `encoding: base64` | decode base64 → ghi file |
| `json_pointer` + `encoding: url` | GET url → ghi file (có auth nếu cùng host) |
| `file` | adapter tự ghi ra `{out}`; studio kiểm tra tồn tại |

**Kiểm tra bắt buộc sau mọi adapter** (bất biến, không phải policy):

1. File tồn tại và `size > 1000` bytes.
2. Giải mã được bằng `ffprobe`; duration > 0.3s.
3. Duration nằm trong khoảng hợp lý so với số từ (`0.15s`–`1.2s` mỗi từ) — lệch nhiều ⇒ cảnh báo
   `TTS-001-duration-implausible`.
4. Nếu là silence (RMS ≈ 0 hoặc `astats` peak < -60 dBFS) ⇒ **LỖI NGAY**, không đi tiếp.
   Đây là chốt chặn trực tiếp cho lỗi pink noise/silence của AGENTS §4.1.

---

## 6. Chunking & giới hạn theo provider

| Việc | Ai quyết |
|---|---|
| Cắt text thành khúc ≤ `max_words_per_request` | `Chunker`, dùng giá trị của **voice config** (không phải hằng số) |
| Cắt ở đâu | ranh giới câu (`. ! ?`), rồi mệnh đề (`, ; —`), **không** cắt giữa từ |
| Nghỉ giữa 2 request | `pause_between_requests_s` của voice (omnivoice: 5s — AGENTS §6) |
| Câu dài hơn giới hạn mà không cắt được | đẩy về bước `resegment-narration` (đã có), **không** cắt mù trong TTS |

Quan hệ với `slow_buildmaster`/EDL: chunking của TTS là để **không timeout**, không phải để khớp
timeline. Khớp timeline vẫn do `build-master-voiceover-sync.py` (atempo + apad). Hai việc tách nhau —
hiện tại đang lẫn trong một script.

---

## 7. Cache & chi phí

```yaml
cache:
  enabled: true
  key: [sha256(text), voice_id, params_hash]
  dir: data/tts-cache
```

- Cùng text + cùng voice + cùng params ⇒ dùng lại file, **không gọi provider** (tiết kiệm cả credit
  cloud lẫn thời gian GPU).
- Đổi `dsp` **không** làm mất cache thô (DSP chạy sau, trên bản raw).
- Cache ghi `hit/miss` để Review hiển thị chi phí thật của tập.

---

## 8. Lỗi — phân loại và hành vi

| Loại | Dấu hiệu | Hành vi |
|---|---|---|
| `unavailable` | không kết nối được endpoint, DNS, timeout | retry có backoff (3 lần), rồi episode `blocked` với `blocked_reason='tts_unavailable'` — **resume được** |
| `throttled` | HTTP 429 / `unusual_activity` | áp `cooldown_s` của adapter, xếp job lại cuối hàng (không chiếm `tts.gpu`) |
| `invalid_input` | HTTP 400 về text/voice | fail job **ngay**, không retry — báo rõ text/voice nào sai |
| `bad_output` | rỗng / silence / decode lỗi | fail job, ghi `rule_findings` `TTS-002-empty-audio` |
| `quota` | 402/403 quota | episode `blocked` với `tts_quota_exceeded`, chờ hồi (giống D-60) |

**Không bao giờ:** sinh file thay thế, chuyển sang provider khác mà chưa khai báo trong `fallback`,
hoặc để job "thành công" với audio 0 giây.

---

## 9. Verify một provider trước khi dùng thật

```bash
nightmare tts verify mrkane            # 1 câu ngắn, ghi data/tts-verify/mrkane.wav
nightmare tts verify mrkane --long     # 1 đoạn > max_words_per_request để test chunking
```

In ra: endpoint đã gọi · thời gian · size · duration · loudness (`ffprobe`/`astats`) · cache path.
Bằng chứng lưu `docs/testing/` — cùng nguyên tắc "verified bằng chạy thật" đã dùng cho HyperFrames
(D-93).

---

## 10. Test matrix (TDD, theo `CODING_STANDARDS.md` §1)

| # | Test | Kỳ vọng |
|---|---|---|
| 1 | Loader: voice trỏ adapter không tồn tại | fail lúc load, message nêu tên voice + adapter |
| 2 | Loader: khai báo `synthetic` làm provider chính | từ chối, trừ khi `NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1` |
| 3 | `openai_compatible` với `extra_body` | body gửi đi có `num_step=32`, `guidance_scale=2.0` |
| 4 | `http_json` base64 | decode đúng, file khớp checksum |
| 5 | `http_json` async poll | poll đúng `interval_s`, không vượt `timeout_s` |
| 6 | `command` với text chứa `"` `$` `%` | không shell-injection, argv đúng |
| 7 | Adapter trả silence | raise `bad_output`, **không** ghi file đích |
| 8 | Duration 0.1s | lỗi |
| 9 | Chunker: 40 từ, giới hạn 26 | 2 khúc, cắt ở dấu câu, không cắt giữa từ |
| 10 | Cache hit | provider **không** được gọi (assert bằng fake adapter đếm call) |
| 11 | Đổi voice sang adapter thứ 2 | cùng interface, DSP vẫn chạy |
| 12 | VoiceStudio thật | audio ra khớp hành vi hiện tại (regression) |

Coverage ≥ 80% cho `app/platform/tts*` (theo chuẩn repo).

---

## 11. Migration — không đổi hành vi

| Bước | Việc | Rủi ro |
|---|---|---|
| 1 | Thêm `config/tts.yaml` với `mrkane → voicestudio_local` **đúng giá trị hiện tại** | Không — chưa ai đọc file |
| 2 | Viết `openai_compatible` adapter + test với fake server | Không |
| 3 | `VoiceStudioAudioProvider` co lại thành wrapper gọi adapter (giữ class, giữ chữ ký) | Thấp — test cũ phải xanh |
| 4 | Cache bật cho `mrkane` | Thấp — chỉ tiết kiệm thời gian |
| 5 | **Xoá nhánh mặc định `deterministic`**; thiếu config ⇒ lỗi tường minh | **Đây là thay đổi hành vi có chủ đích** — chính là nội dung AGENTS §4.1 |
| 6 | Chuyển DSP chain từ `scripts/regenerate-mrkane-warm-voiceover.py` sang `dsp_chains.warm_broadcast_v1` | Trung bình — phải **so waveform/loudness** trước-sau, sai số 0 |
| 7 | Thêm adapter thứ 2 (cloud hoặc CLI) chứng minh cắm được | Không |

**Điểm không được làm:** bỏ `num_step`/`guidance_scale` khỏi request VoiceStudio (chất lượng tụt —
route mặc định 16 bước thay vì 32); đổi `speed` mặc định; đổi DSP mà không đo lại.

---

## 12. Câu hỏi — đã chốt (2026-12-14)

| ID | Câu hỏi | Chốt | Quyết định |
|---|---|---|---|
| T-1 | `NIGHTMARE_AUDIO_MODE` hiện mặc định `deterministic` (pink noise) — bỏ mặc định, thiếu config = lỗi? | **Bỏ mặc định.** Thiếu cấu hình ⇒ lỗi tường minh | D-102 |
| T-2 | `DeterministicAudioProvider` giữ lại cho test hay xoá hẳn? | **Giữ**, chỉ bật bằng `NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1` *(trùng Q-5 — gộp một quyết định)* | D-102 |
| T-3 | Có cần nhiều giọng trong cùng một tập (D-14) ngay v2 không? | **Chưa** — v2 một giọng/tập; nhiều giọng là P3 (R-AUD-01) | D-103 |
| T-4 | Cache TTS đặt trong `data/` (không commit)? | **Đúng** — `data/tts-cache/` | D-104 |
| T-5 | `max_words_per_request: 26` giữ cho `mrkane` hay nâng? | **Giữ 26** (đo trên GPU 4GB); nâng sau khi đo lại — giá trị trong config nên không cần sửa code | D-104 |

> Ruột của spec này (kiến trúc 4 tầng, 3 adapter kind, `config/tts.yaml`, cache, phân loại lỗi,
> test matrix) **giữ nguyên như đã viết** — chỉ 5 câu hỏi ở trên được chốt thành quyết định.
