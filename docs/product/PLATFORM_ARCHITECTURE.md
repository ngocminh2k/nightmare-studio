# Nightmare Studio — Platform Architecture (v2 proposal)

**Status:** **ĐÃ CHỐT 2026-12-14 — D-96…D-107** · chưa sửa một dòng code nào
**Traceability:** D-96…D-107 (quyết định do chính spec này sinh ra) · D-17, D-23, D-24, D-48, D-51, D-52, D-55, D-70, D-71 · R-AGT-05, R-OPS-02
**Liên quan:** [`TTS_PROVIDER_SPEC.md`](TTS_PROVIDER_SPEC.md) · [`PRODUCT_DECISIONS.md`](PRODUCT_DECISIONS.md) §2.10 (ranh giới config vs code)

> Mục tiêu của bản spec này: **code không được quyết nội dung.** Mọi điều kiện chặn/cảnh báo về
> nội dung phải là **dữ liệu cấu hình đọc được, sửa được, tắt được, có lý do** — không phải một
> danh sách từ khoá nằm trong file `.py`. Nhà cung cấp (TTS, ảnh, video) phải cắm được bằng khai
> báo, không phải bằng `if/elif` trong code.

---

## 1. Ba vấn đề của kiến trúc hiện tại (verified, có dòng)

### 1.1 Code đang chặn theo từ khoá cụ thể

| Nơi | Dòng | Code quyết gì |
|---|---|---|
| `app/validation.py` | `:59` | thấy `"victor"` hoặc `"investigator"` ⇒ bắt buộc prompt phải có cụm `"reference image"` |
| `app/validation.py` | `:63-64` | bắt buộc prompt chứa 1 trong `("coat", "fur collar", "vest", "ring")` — sai thì **fail** |
| `app/validation.py` | `:77-109` | motion prompt phải chứa 1 trong **29 từ** cinema (`"slow"`, `"push"`, `"dolly"`…) — sai thì **fail** |
| `app/nanobanana_prompt_rules.py` | `:143-144` | quét từ khoá để đoán beat, **first match wins** — thứ tự từ khoá nằm trong code |
| `app/systemone.py` | `:41-44` | `_words()` membership theo từ khoá hardcode để chọn pacing |

Hệ quả — và đây chính là điều PO nói:

- Muốn đổi luật nội dung ⇒ **phải sửa code, chạy test, deploy**. Trái với D-48 / §2.10 ("chiến lược phải nằm ở config").
- Agent **không** tự chỉnh được dù D-48 cho phép sửa code, vì mỗi lần chỉnh là một lần rủi ro.
- Luật **không có lý do đi kèm**: đọc `("coat", "fur collar", "vest", "ring")` không biết vì sao có, ai đặt, bỏ được không.
- Luật **không có mức độ**: tất cả đều là fail cứng, không phân biệt "sai thì hỏng video" và "sai thì hơi dở".
- **Một từ khoá là một điểm chặn mù**: `"victorian"` được né bằng word-boundary (`:56`), nhưng `"investigator"` thì không — cùng một lớp lỗi sẽ tái diễn ở mỗi từ khoá mới.

### 1.2 Provider chọn bằng `if/elif`, hình dạng request của một nhà cung cấp nằm trong class chung

`app/audio.py:375-379`:

```python
if active_settings.audio_mode == "voice_studio":
    return VoiceStudioAudioProvider(active_settings)
if active_settings.audio_mode == "edge_tts":
    return EdgeTTSAudioProvider(...)
return DeterministicAudioProvider()
```

Ba vấn đề:

1. **Thêm nhà cung cấp thứ 3 = sửa factory + sửa `AudioSettings`** (thêm field). Không cắm được.
2. **Trường riêng của một nhà cung cấp nằm trong thân request chung** (`num_step`, `guidance_scale`, `language` ở `app/audio.py:130-134` là knob của VoiceStudio/OmniVoice) ⇒ adapter khác phải giả vờ hiểu chúng.
3. **Nhánh cuối là `DeterministicAudioProvider`** — và ở `app/audio.py:52` giá trị mặc định của `audio_mode` là `"deterministic"`. Class đó sinh **pink noise** (`anoisesrc=c=pink`, `app/audio.py:300`). Nghĩa là: **thiếu một dòng `.env` ⇒ cả tập ra tiếng nhiễu, không có lỗi nào nổi lên.** Đây đúng là lỗi mà `AGENTS.md` §4.1 gọi là "lỗi nghiêm trọng nhất của dự án", đang sống trong code dưới dạng **default value**.

### 1.3 Chưa có kiến trúc song song (nhiều tập cùng lúc)

| Điểm | Hiện trạng | Hệ quả |
|---|---|---|
| Khoá theo tập | `_EPISODE_WRITE_LOCKS: dict[str, threading.Lock]` (`app/main.py:27`) | Lock **trong process**. 2 process (FastAPI + worker) = 2 khoá khác nhau, không bảo vệ gì |
| Song song video | `NIGHTMARE_VIDEO_CONCURRENCY` mặc định **`"2"`** (`app/jobs.py:839-840`), `ThreadPoolExecutor` tạo mới mỗi lần gọi (`:906`) | 2 tập ⇒ 2 pool ⇒ cùng đập vào **1 Google account** ⇒ dính throttle (AGENTS §6: `VIDEO_CONCURRENCY=3` là nguyên nhân gốc) |
| Hàng đợi | bảng `jobs` (`app/repository.py:75-86`) có `status` nhưng **không có** `claimed_by` / `lease_until` / `attempts` | Không claim an toàn, không retry có kiểm soát, không biết job nào đang bị ai giữ |
| SQLite | `sqlite3.connect()` mỗi lần gọi (`app/repository.py:30`), **không WAL**, không `busy_timeout` | 2 writer ⇒ `database is locked` |
| Giới hạn tài nguyên | không có khái niệm nào | Không diễn đạt được "1 Google account", "1 GPU 4GB" trong kiến trúc |

---

## 2. Nguyên tắc kiến trúc mới

| # | Nguyên tắc | Hệ quả bắt buộc |
|---|---|---|
| **P-1** | **Không một từ khoá nội dung nào nằm trong code Python.** | Mọi danh sách từ, regex, ngưỡng nội dung sống trong `config/`. Code chỉ là *evaluator*, không chứa *dữ liệu luật*. |
| **P-2** | **Luật là dữ liệu có 3 thứ: mức độ, phạm vi, lý do.** | Mỗi luật có `id`, `severity` (`block`/`warn`/`log`), `scope`, `rationale`, `enabled`. Luật đổi không cần deploy code. |
| **P-3** | **Không chặn mù.** | Mọi vi phạm sinh một bản ghi `rule_findings` (luật nào, ở đâu, bằng chứng gì). `block` mà không có finding = bug của engine. |
| **P-4** | **Provider là khai báo, không phải `if/elif`.** | Thêm nhà cung cấp = thêm block trong `config/providers.yaml` (+ adapter kind có sẵn). Không sửa factory. |
| **P-5** | **Không fallback ngầm. Fallback phải nằm trong config và phải nói ra.** | Không có "nhánh cuối trả về cái gì cũng được". Thiếu provider ⇒ **lỗi tường minh**, không sinh media giả. Riêng audio: **tuyệt đối không bao giờ** sinh silence/pink noise (AGENTS §4.1). |
| **P-6** | **Song song theo *tài nguyên*, không theo *tập*.** | Episode là state machine trong DB; job bị chặn bởi semaphore của tài nguyên nó cần. |
| **P-7** | **Một writer cho SQLite.** | Worker ghi qua 1 writer task; WAL + `busy_timeout` bật. |

### 2.1 Ranh giới: invariant (phải là code) vs policy (phải là config)

Đây là chỗ dễ hiểu sai nhất, nên chốt rõ. Không phải mọi thứ đều thành config — nếu biến cả
ràng buộc kỹ thuật thành config thì hệ thống sẽ tự phá chính nó.

| Loại | Ở đâu | Ví dụ | Ai đổi |
|---|---|---|---|
| **Invariant** — sai là hệ thống mất tính đúng đắn, không phải "dở" | **code** | clip ≤ 10s (AGENTS §4.7) · `starting_frames` phải có row trước khi render · file phải tồn tại · composition thiếu lớp `background`/`character` ⇒ fail (D-95) · audio không được rỗng · DB foreign key | chỉ code (qua PR + test) |
| **Policy** — sai thì "xấu hơn", có thể tranh luận | **config** | danh sách từ cinema cho motion prompt · bộ từ khoá beat · ngưỡng QC 8.0 · độ dài từ tối đa mỗi request TTS · có bật 9:16 hay không · cadence publish | Agent (D-48) hoặc PO, không cần deploy |

Quy tắc phân xử: **"Nếu đổi giá trị đó, hệ thống có thể sinh ra sản phẩm hỏng mà không ai biết?"**
— nếu có, đó là invariant. **"Nếu đổi, sản phẩm chỉ khác về chất lượng/thẩm mỹ?"** — policy.

---

## 3. Rules engine (thay cho gate từ khoá trong code)

### 3.1 Chỗ đặt

```
config/
├── strategic.yaml            # chiến lược (D-71) — YAML trước, project_strategy DB đè sau
├── resources.yaml            # semaphore theo tài nguyên (§5)
├── providers.yaml            # registry nhà cung cấp (§4)
├── tts.yaml                  # xem TTS_PROVIDER_SPEC.md
├── prompt/
│   ├── beat_keywords.yaml    # thay _BEAT_KEYWORDS trong nanobanana_prompt_rules.py
│   └── pacing_keywords.yaml  # thay _words() trong systemone.py
└── rules/
    ├── motion_prompt.yaml    # thay danh sách cinema trong validation.py
    ├── character_prompt.yaml # thay "victor"/"coat"/"fur collar"
    ├── quality.yaml          # thay PASS_THRESHOLD = 8.0
    └── publish.yaml          # luật publish/kênh (chưa có trong code hôm nay)
```

`config/` hiện **chưa tồn tại** — đây là phần phải tạo (đã là P1 trong spec cũ, R-AGT-05).

### 3.2 Schema một luật

```yaml
# config/rules/motion_prompt.yaml
version: 1
rules:
  - id: MOTION-001-camera-language
    stage: storyboard              # stage nào thì áp
    scope: project                 # global | project | episode
    severity: warn                 # block | warn | log
    enabled: true
    rationale: >
      Prompt motion không có từ chỉ chuyển động camera thì Flow thường trả clip
      tĩnh/zoom nhẹ — không hỏng nhưng giảm chất lượng. Đo trên tập 155 scene.
    message: "Motion prompt thiếu ngôn ngữ camera (slow/push-in/pan…)."
    when:
      all_of:
        - field: motion_prompt
          op: missing_any_token
          tokens: [slow, camera, push, pull, pan, subtle, dread, cinematic, cut, shot,
                   angle, whip, rack, focus, drift, track, close-up, zoom, creep, tilt,
                   dolly, orbit, reveal, lock, anchor, rotate, sweep]
        - field: motion_prompt
          op: min_chars_exceeded          # chỉ áp khi prompt đã có nội dung
          value: 0
```

**Tập `op` tối thiểu** (đủ để port 100% luật hiện có, không cần viết code mới cho mỗi luật):

| `op` | Nghĩa |
|---|---|
| `contains_any` / `contains_none` | có/không có bất kỳ token (so khớp theo ranh giới từ, không so chuỗi con) |
| `missing_any_token` | không có token nào trong danh sách |
| `regex` / `regex_not` | biểu thức chính quy |
| `min_chars` / `max_chars` / `min_words` / `max_words` | độ dài |
| `enum_allowed` | giá trị phải thuộc tập cho phép |
| `numeric_gte` / `numeric_lte` | ngưỡng số (QC score, loudness, duration) |
| `file_exists` / `file_min_bytes` | kiểm tra tài nguyên |
| `all_of` / `any_of` / `not_` | tổ hợp |

### 3.3 Bốn luật port chính xác từ code hiện tại

Để chứng minh spec đủ sức thay thế (không mất hành vi nào):

| Code hôm nay | Luật mới | Ghi chú |
|---|---|---|
| `validation.py:59` + `:63-64` (victor/costume) | `CHAR-001-reference-identity` — `severity: block`, `when: any_of [regex "\bvictor\b", contains_any [investigator]]` + `all_of [contains_any [reference image], contains_any [coat, fur collar, vest, ring]]` | giữ nguyên mức chặn, nhưng **lý do và danh sách** nằm trong YAML, sửa được |
| `validation.py:77-109` | `MOTION-001-camera-language` — `severity: warn` (**D-98**) | luật này chặn vì thẩm mỹ, không phải vì hỏng |
| `validation.py:75-76` (`> 5000` ký tự) | `MOTION-002-max-chars` — `severity: block`, `max_chars: 5000` | giới hạn của Flow = invariant thật, giá trị đưa vào config vì là tham số API |
| `quality_gate.py:23` (`PASS_THRESHOLD = 8.0`) | `config/rules/quality.yaml` — `numeric_gte: 8.0` | đổi ngưỡng không cần deploy |
| `nanobanana_prompt_rules.py:143` (`_BEAT_KEYWORDS`) | `config/prompt/beat_keywords.yaml` (map `keyword → beat`, có `priority`) | thứ tự không còn là "dòng nào trước trong code" mà là trường `priority` — hiển nhiên và sửa được |
| `systemone.py:41` (`_words`) | `config/prompt/pacing_keywords.yaml` | |

### 3.4 Engine

```
RuleSet.load(config_dir)                     → rules đã compile, validate schema, fail nếu sai
RuleSet.evaluate(stage, context) -> [Finding] Finding{rule_id, severity, message, evidence}
Policy.decide(findings) -> Decision          block > warn > log; block ⇒ dừng stage, ghi DB
```

- **Hot reload**: `config/` đổi ⇒ engine reload ở ranh giới job kế tiếp (không restart server).
- **Ghi vết**: mọi `Finding` + `Decision` ghi bảng `rule_findings` (mới) và
  `agent_decisions` (đã có) ⇒ trả lời được "vì sao tập này bị chặn" bằng dữ liệu, không cần đọc log.
- **Override theo Project**: `project_strategy` (D-71) đè giá trị; `enabled: false` ở scope project tắt luôn luật.
- **Luật có hạn dùng**: trường `expires_at` — luật tạm (ví dụ thử nghiệm 3 tập) tự hết hạn thay vì ở lại mãi.
- **Không được là luật**: bất kỳ thứ gì nằm ở cột *invariant* §2.1.

### 3.5 Điều luật engine phải làm được ngay cả khi PO muốn chặn

Nếu PO vẫn muốn **chặn cứng** một từ (ví dụ tên một nhân vật bị cấm xuất hiện), vẫn làm được —
nhưng bằng **dữ liệu**: `op: contains_none`, `severity: block`, kèm `rationale`. Điều *không* làm
nữa là viết `if "word" in text:` trong `.py`. Khác biệt: sửa được, tắt được, truy vết được, và
Agent đọc được lý do.

---

## 4. Provider platform (media + TTS + upload)

### 4.1 Vị trí

```
app/platform/
├── registry.py        # đọc providers.yaml, validate, resolve capability
├── adapters/
│   ├── openai_compatible.py   # POST JSON → bytes (audio, ảnh base64)
│   ├── http_json.py           # request/response mapping khai báo (JSON pointer)
│   └── command.py             # subprocess CLI (edge-tts, ffmpeg, hyperframes)
├── health.py          # probe + circuit breaker + cooldown (thay rotate_to_next_account nội tuyến)
└── contracts.py       # Protocol: ImageProvider, VideoProvider, TtsProvider, Publisher
```

Nguyên tắc: **code chỉ có 3 loại adapter**; nhà cung cấp thứ N là **một block YAML**, không phải
một class. Nếu ai đó phải viết class mới để cắm provider ⇒ spec này sai, phải mở rộng *adapter kind*.

### 4.2 Schema registry

```yaml
# config/providers.yaml
version: 1

providers:
  flow_video:
    kind: http_json
    capabilities: [video]
    base_url: ${NIGHTMARE_FLOWKIT_URL:-http://127.0.0.1:8100}
    limits: { concurrency: 1, rps: 0.5, timeout_s: 600 }
    cost: { unit: credit, per: second }
    cooldown: { on: [unusual_activity, quota], seconds: 1800 }   # thay số 1800 trong code
    health: { path: /health, expect_status: 200 }
    request:  { method: POST, path: /api/flow/generate-video, body: "@bodies/flow_video.json" }
    response: { mode: json_pointer, video: "$.urls[0]", poll: "${request_id}" }

  voicestudio:
    kind: openai_compatible
    capabilities: [tts]
    base_url: ${NIGHTMARE_VOICE_STUDIO_URL:-http://127.0.0.1:3900}
    path: /v1/audio/speech
    limits: { concurrency: 1, timeout_s: 600, cooldown_s: 5 }
    extra_body: { num_step: 32, guidance_scale: 2.0, language: en }   # knob riêng của nhà này

  edge_tts:
    kind: command
    capabilities: [tts]
    argv: [edge-tts, --voice, "{voice}", --text, "{text}", --write-media, "{out}"]

capabilities:
  video: { primary: flow_video, fallback: [] }        # fallback RỖNG = không fallback (§P-5)
  tts:   { primary: voicestudio,  fallback: [] }
```

### 4.3 Ràng buộc

1. **Primary không có mặt ⇒ lỗi tường minh** (`ProviderNotConfigured`), không rơi xuống "cái gì đó".
2. **`fallback` phải viết ra**; rỗng là mặc định. Với `tts`, fallback sang provider khác **được**,
   nhưng cấm tuyệt đối fallback sang *sinh âm thanh giả* — danh sách fallback của `tts` chỉ chấp
   nhận provider có `capabilities: [tts]` thật, và loader **từ chối** khai báo nào trỏ tới
   `deterministic`/`mock` trừ khi `NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1` (chỉ dùng trong test).
3. **`limits.concurrency`** đọc bởi scheduler (§5) — không còn hằng số trong code.
4. **`cost`** phục vụ budget theo tập (Mode A: credit/giây; Mode B: quota ảnh) — I-06 vẫn tách 2 model.
5. **`cooldown`** thay các hằng `1800`, `5s` rải trong `app/media.py`/script.
6. **Secret**: chỉ tham chiếu `${ENV}` hoặc `file:`; loader **không** trả secret trong API trạng thái.
7. **`nightmare providers verify <id>`**: chạy 1 request thật, lưu evidence (`docs/testing/`) — chốt
   "đã cắm đúng" bằng bằng chứng, không bằng niềm tin.

---

## 5. Kiến trúc song song (chạy nhiều tập cùng lúc)

### 5.1 Nguyên tắc

Episode **không phải process**. Episode là **state machine trong DB**; tiến trình là vô danh và
có thể chết. Job là đơn vị thực thi; job bị chặn bởi **tài nguyên**, không bởi episode khác.

```
  DB: episodes (status) ──┐
                          ├─► planner: stage kế tiếp của từng episode đủ điều kiện ⇒ INSERT jobs(queued)
  DB: jobs (queued)  ─────┘
                          │
        ┌─────────────────▼──────────────────┐
        │  scheduler: claim theo lease        │  UPDATE jobs SET claimed_by, lease_until
        │  + semaphore tài nguyên             │  WHERE id=? AND status='queued'
        └───┬──────────┬──────────┬───────────┘
            │          │          │
     flow.render(1) tts.gpu(1) code.render(2)  ← config/resources.yaml
            │          │          │
            └──────────┴──────────┴──► worker: chạy → ghi kết quả → episode advance
```

### 5.2 Hàng đợi bền — cột phải thêm vào `jobs`

| Cột | Kiểu | Vì sao |
|---|---|---|
| `claimed_by` | TEXT | ai đang giữ (worker id) |
| `lease_until` | TEXT (ISO) | hết hạn ⇒ job về `queued` (không kẹt vĩnh viễn khi worker chết) |
| `attempts` | INTEGER | retry có đếm, phân biệt lỗi tạm và lỗi thật |
| `priority` | INTEGER | tập mới/cũ, và fairness (§5.4) |
| `resource` | TEXT | tên semaphore cần (`flow.render`, `tts.gpu`…) |
| `dedupe_key` | TEXT UNIQUE | cùng episode + cùng stage + cùng tham số ⇒ không xếp 2 lần |

Claim nguyên tử:

```sql
UPDATE jobs
   SET status='running', claimed_by=?, lease_until=?, attempts=attempts+1
 WHERE id = (SELECT id FROM jobs
              WHERE status='queued' AND (lease_until IS NULL OR lease_until < ?)
              ORDER BY priority DESC, created_at ASC LIMIT 1)
   AND status='queued';
```

### 5.3 Tài nguyên (`config/resources.yaml`)

```yaml
resources:
  flow.render:  { concurrency: 1, reason: "1 Google account · 1 flowkit · 1 Chrome (D-32, AGENTS §4.5)" }
  flow.image:   { concurrency: 1, shared_lease_with: flow.render, reason: "cùng pool quota account" }
  tts.gpu:      { concurrency: 1, cooldown_s: 5, reason: "GPU 1050 Ti 4GB · >26 từ/scene có thể vượt 300s" }
  code.render:  { concurrency: 2, reason: "HyperFrames CPU-bound, không đụng Flow/GPU" }
  ffmpeg.mix:   { concurrency: 2, reason: "CPU/IO" }
  sqlite.write: { concurrency: 1, reason: "SQLite 1 writer (P-7)" }
  publish:      { concurrency: 1, reason: "YouTube quota + tránh spam (D-36)" }
```

### 5.4 Ví dụ 3 tập chạy cùng lúc

| Thời điểm | Tập 1 | Tập 2 | Tập 3 |
|---|---|---|---|
| t0 | giữ `flow.render`, render clip 1–20 | giữ `tts.gpu`, TTS scene 1–30 | chờ ở `flow.render` (hàng đợi FIFO) |
| t1 | nhả `flow.render` sau 20 clip | TTS tiếp | vào `flow.render`, render clip 1–20 |
| t2 | xin lại `flow.render` (xếp cuối) | xong TTS, chờ `ffmpeg.mix` | đang render |
| t3 | render tiếp — **không** bị tập khác chặn ở stage khác tài nguyên | mix | nhả `flow.render` |

- **Fairness**: một job `flow.render` chỉ được giữ **N clip** (`batch_size` trong `resources.yaml`,
  mặc định 20) rồi nhả. Không có bước này, tập 1 giữ tài nguyên 900 clip khiến tập 2/3 chờ vô hạn.
- **Kill switch**: 1 row config; scheduler kiểm tra **trước mỗi job** ⇒ dừng trong ≤1 job, không cần kill process.
- **Budget**: đếm theo episode ở ranh giới job, dùng `cost` trong `providers.yaml` (§4.3.4). Vượt trần
  ⇒ episode `blocked` + lý do, **không** tự nới (D-45 giữ nguyên phần trần; phần "30% re-render" là
  baseline không chặn — D-66).
- **Cô lập lỗi**: 1 adapter bị throttle/cooldown ⇒ chỉ job của capability đó dừng. Tập khác vẫn chạy
  stage khác (đây chính là lý do phải tách theo tài nguyên, không theo tập).

### 5.5 Cái bị thay

| Hiện tại | Thay bằng |
|---|---|
| `_EPISODE_WRITE_LOCKS` (`app/main.py:27`) | lease trong DB (§5.2) — đúng cả khi nhiều process |
| `ThreadPoolExecutor` mỗi lần gọi (`app/jobs.py:906`) | scheduler + semaphore toàn cục (§5.3) |
| `NIGHTMARE_VIDEO_CONCURRENCY` mặc định `2` (`app/jobs.py:839`) | `resources.yaml` → `flow.render.concurrency = 1`; env chỉ để override khi debug |
| `sqlite3.connect` rời rạc, không WAL (`app/repository.py:30`) | 1 writer task + `PRAGMA journal_mode=WAL` + `busy_timeout=5000` |

### 5.6 Điều kiện để 2 tập chạy song song *thật*

1. `starting_frames` phải có ảnh trước khi vào `flow.render` — hiện **chưa có caller** nào sinh/INSERT
   frame, và `app/jobs.py:827-835` chặn video khi chưa approve đủ ⇒ đây là P0, phải xong trước.
2. `.env` phải có `NIGHTMARE_AUDIO_MODE` trỏ provider thật (không được để mặc định `deterministic`).
3. Không chạy game/GPU khác song song (AGENTS §6, vẫn đúng).

---

## 6. Stack

### 6.1 Chốt: giữ Python cho v2, Rust là *biên giới có thể chuyển* chứ không phải bước bắt buộc

Lý do (verified): nghẽn thật nằm ngoài code — 1 Google account, GPU 4GB, 1 flowkit instance, SQLite
1 writer. Đổi ngôn ngữ không tăng throughput nào; trong khi đó `F:\truyen_ma\flowkit` là **179 file
Python** (CDP + `batchexecute`) — port là dự án riêng, và D-70 đã chốt flowkit chỉ là *một option*.

| Thành phần | v2 | Có thể port Rust sau? |
|---|---|---|
| Orchestrator (planner/scheduler/state machine) | Python (`app/platform/`) | **Có, đáng port nhất** — type-safe state machine, 1 binary, tokio semaphore |
| Rules engine | Python | Có (dễ, thuần dữ liệu) |
| MCP server (:8200) | Python | Có (`rmcp`) |
| Repository/SQLite | Python | Có (`sqlx`/`rusqlite`) |
| flowkit (CDP bridge) | **Python, giữ nguyên** | Không — ngoài phạm vi, gọi qua HTTP |
| OmniVoice/TTS | HTTP ngoài | Không liên quan |
| HyperFrames render | Node CLI | Không liên quan (subprocess) |
| ffmpeg | CLI | Không liên quan |
| UI | Next.js (hoặc Tauri về sau) | — |

**Cột mốc để cân nhắc port Rust:** (a) đã chạy ≥10 tập ổn định trên Python; (b) cần đóng gói 1
binary cho máy khác; (c) hoặc scheduler Python thành điểm đau thật (deadlock/khó debug). Chưa đạt
cả 3 ⇒ không port. Điều kiện bắt buộc để port được về sau: **ranh giới sạch** — mọi thứ vào/ra
orchestrator qua HTTP/MCP + SQLite, không import chéo in-process.

### 6.2 Phiên bản thực tế đang chạy (ghi lại vì tài liệu cũ sai)

| Thứ | Tài liệu cũ ghi | Máy thật (verify 2026-12-14) |
|---|---|---|
| Python | 3.12 (AGENTS §1) | **3.14.7** (`py -3.14 -V`) |
| Node | — | v24.20.0, `hyperframes` trên PATH |
| Số scene/tập | "155 scene, master ~18 phút" (AGENTS §1) | D-12/D-43: **không fixed**, ~180–300 scene, ~15 phút |

⇒ `AGENTS.md` phải được sửa theo §8.1 (không phải spec này sửa).

---

## 7. Giao diện

### 7.1 Chốt: **đủ 8 route như P6** (D-107)

PO chốt ngày 2026-12-14: *"10 là làm full như p6"* — **không** thu về 3 màn. Danh sách route theo
[`UI_UX_SPEC.md` §2](UI_UX_SPEC.md):

| Route | Màn | Nội dung | Nguồn dữ liệu |
|---|---|---|---|
| `/` | **Control** | "Tạo tập mới" · trạng thái service (flowkit 8100, TTS, HyperFrames) · kill switch · budget đã dùng | `GET /api/control`, `POST /api/kill` |
| `/monitor` | **Monitor** (kiểu archify) | realtime: episode nào · stage nào · job đang giữ tài nguyên nào · hàng đợi · credit/quota · lỗi + `blocked_reason` | **SSE** `/api/events` (từ `job_events`) |
| `/review` | **Review** | tập đã xong: script, storyboard, timeline, QC verdict + bằng chứng, decision log, ô góp ý | `GET /api/episodes/{id}/review` |
| `/bible` | **Channel Bible** | lore, nhân vật (12 nhân vật + digest), môi trường, props, voice, art direction | `GET /api/projects/{id}/bible` |
| `/library` | **Library** | thư viện asset dùng chung (nền, nhân vật, SFX, nhạc) | `GET /api/library` |
| `/schedule` | **Schedule** | tới hạn / đã đăng / kế hoạch | `GET /api/schedule` |
| `/analytics` | **Analytics** | metrics nội bộ + đối thủ + quyết định đã áp dụng | `GET /api/analytics` |
| `/settings` | **Settings** | provider, credit, OAuth YouTube, kill switch, cap | `GET/PUT /api/settings` |

**Ràng buộc:** route nào **chưa có dữ liệu thật** thì hiển thị trạng thái rỗng tường minh ("chưa có
metrics — YouTube chưa cấu hình"), **không** bịa số, không mock. Thứ tự làm: `/` · `/monitor` · `/review`
trước (có dữ liệu ngay), 5 route còn lại khi backend tương ứng xong.

### 7.2 Nguyên tắc

1. **Realtime bằng SSE**, không WebSocket — chỉ cần server→client một chiều, dễ debug bằng `curl`.
2. **UI không chứa luật.** Không hardcode ngưỡng/format trong frontend; đọc từ API.
3. **Agent là giao diện chính, UI là cửa sổ quan sát** (D-23/D-25) — UI không có nút duyệt nội dung.
4. `web/` hiện có 1 route duy nhất (`web/src/app/page.tsx`) + `ProductionDesk.tsx` 343 dòng ⇒ tái dùng
   khung, không viết lại từ đầu.
5. **Nếu sau này đi Rust**: Tauri (shell + webview) hoặc axum + template SSR — cả hai đều nói chuyện
   với orchestrator qua HTTP, nên đổi UI không phải đổi core.

---

## 8. Việc phải làm (thứ tự, file chủ quyền)

> **Trạng thái vòng 8 (2026-12-14):** P0, P1.6, P1.9, P1.10 và P6 đã **implement**; xem bảng trạng
> thái ở §8.5. Đặc tả này giờ là mô tả **code đã có**, không còn là đề xuất.

### 8.1 Bước 0 — đồng bộ nguồn sự thật (không phải code)

| Việc | File | Nội dung |
|---|---|---|
| Sửa runbook theo sự thật máy | `AGENTS.md` §1, §3, §4 | Python 3.14.7 · bỏ "9Router viết lời trong studio" (D-52) · bỏ "155 scene/18 phút" (D-12/D-43) · thêm P0 blocker |

### 8.2 Bước 1 — P0: gỡ chặn pipeline

`app/jobs.py:827-835`, `app/media.py` (starting frame), `app/production.py` — đúng như handoff cũ.

### 8.3 Bước 2 — nền tảng config (làm trước rules engine)

| Work stream | File |
|---|---|
| A · `config/` + loader + schema validate | `config/*.yaml`, `app/platform/config_loader.py` (mới) |
| B · Rules engine + port 6 luật ở §3.3 + bảng `rule_findings` | `app/platform/rules.py` (mới), `app/repository.py` (migration) |
| C · Bỏ 4 danh sách từ khoá khỏi code | `app/validation.py`, `app/nanobanana_prompt_rules.py`, `app/systemone.py`, `app/quality_gate.py` |
| D · Provider registry + 3 adapter + verify CLI | `app/platform/{registry,health,contracts}.py`, `app/platform/adapters/*` |
| E · TTS theo `TTS_PROVIDER_SPEC.md` | `app/audio.py` (co lại thành wrapper), `config/tts.yaml` |
| F · Hàng đợi + scheduler + semaphore | `app/platform/{scheduler,worker}.py`, `app/repository.py` (cột `jobs`) |
| G · UI **đủ 8 route** + SSE (D-107) | `web/` |

Ràng buộc: **C không được làm trước B** (bỏ danh sách từ khoá khi chưa có luật thay thế = mất kiểm
soát). **F không được làm trước E** (audio là stage tốn thời gian nhất, phải ổn trước khi xếp hàng).

### 8.4 Điều không đổi

`AGENTS.md` §4 vẫn nguyên hiệu lực: audio thật (không pink noise/silence) · clip ≤ 10s · 1 Google
account tại một lúc · không commit `.env`/`data/`/`*.db` · không commit lên `main` · QC cơ học 8.0
(giá trị chuyển vào config, ngưỡng không đổi trừ khi PO chốt) · preset giọng giữ nguyên
(`omnivoice`, `num_step=32`, `guidance_scale=2.0`, `language=en`) — chuyển từ hằng số Python sang
`config/tts.yaml`, **giá trị không đổi**.

### 8.5 Trạng thái implement (vòng 8, 2026-12-14)

| Hạng mục | Trạng thái | Nơi |
|---|---|---|
| **P0** — gỡ chặn starting-frame | ✅ `ensure_starting_frames()` sinh + lưu frame thật; `_run_video` đọc `starting_frames.path` → `asset_path`; **approval gate đã gỡ**; thiếu frame ⇒ `blocked` với `blocked_reason='starting_frame_unavailable'` + danh sách scene, resume được; `NIGHTMARE_VIDEO_CONCURRENCY` 2→1 | `app/jobs.py`, `app/media.py`, `app/production.py` |
| **P1.6** — lớp config + rules engine | ✅ `config/` **14 file YAML**; `config_loader.py` + `rules.py`; **6 danh sách từ/ngưỡng đã rời khỏi code** (`validation.py`, `nanobanana_prompt_rules.py`, `systemone.py`, `quality_gate.py`) | `config/**`, `app/platform/{config_loader,rules}.py` |
| **P1.9** — provider registry + TTS | ✅ `config/providers.yaml` + `config/tts.yaml`; 3 adapter kind (`openai_compatible`/`http_json`/`command`); `app/platform/tts.py` 4 tầng; **mặc định `deterministic` đã bỏ** (thiếu config = lỗi tường minh); CLI `providers verify` + `tts verify` | `app/platform/{tts,registry,contracts,health}.py`, `app/platform/adapters/**`, `app/audio.py`, `app/cli.py` |
| **P1.10** — hàng đợi + scheduler | ✅ `app/platform/{scheduler,worker}.py`: `ResourcePool`/`ResourceGate` (semaphore theo tài nguyên, `shared_lease_with`, `cooldown_s`, `batch_size` fairness) · `Scheduler` (`plan`/`tick`/`run_once`/`kill`/`account`/`spend`) · `Worker` (`run_once`/`run_forever`/`stop`) · CLI `nightmare worker --once\|--forever\|--status`; `app/jobs.py` đóng dấu `resource`/`priority`/`dedupe_key`; `_run_video` lấy concurrency từ `resources.yaml` (env chỉ override khi debug) |
| **P6** — UI | ✅ **đủ 8 route** + SSE `/api/events`; `next build` thành công | `web/**`, `app/main.py` |
| **Repository** — lease + WAL | ✅ `PRAGMA journal_mode=WAL` + `busy_timeout=5000`; 6 cột lease trên `jobs`; bảng `rule_findings`; bảng `control_flags` (kill switch dùng chung giữa các process); `claim_next_job()` / `reclaim_expired_job_leases()` / `upsert_starting_frame()` / `set_kill_switch()` | `app/repository.py` |
| **Media modes** | ✅ 7 mode media cũ khai báo ở `config/providers.yaml` (`media_modes:`) thay vì map Python — thêm/bỏ mode là sửa YAML, không sửa code (P-4) | `config/providers.yaml`, `app/platform/registry.py` |

**Ghi chú về thứ tự:** các luật được viết vào `config/rules/*.yaml` kèm `rationale`; code gọi engine
qua `RuleSet.evaluate()` + `Policy.decide()`. Config hỏng ⇒ `ConfigError` (kế thừa `ValueError`)
chứ không im lặng bỏ qua luật.

---

## 9. Quyết định đã chốt (vòng 8, 2026-12-14)

PO chốt: *"theo đề xuất. 10 là làm full như p6"* — tất cả đề xuất được thông qua, **trừ câu 10**
(UI làm đủ 8 route, không thu về 3 màn).

| Câu | Nội dung | Chốt | Quyết định |
|---|---|---|---|
| Q-1 | `MOTION-001` (motion prompt thiếu ngôn ngữ camera): `block` hay `warn`? | **`warn`** | D-98 |
| Q-2 | `CHAR-001` (bắt buộc `reference image` + costume): giữ `block`? | **giữ `block`**, danh sách từ vào YAML | D-99 |
| Q-3 | Agent tự thêm luật tới đâu? | **tối đa `warn`/`log`**; `block` phải PO duyệt | D-100 |
| Q-4 | `fallback` rỗng cho mọi capability (kể cả TTS)? | **đúng** — hết provider ⇒ `blocked`, không tự nhảy | D-101 |
| Q-5 | `DeterministicAudioProvider` (pink noise): xoá hay giữ? | **giữ cho test**, không là nhánh mặc định | D-102 |
| Q-6 | UI: 3 màn hay đủ 8 route? | **đủ 8 route như P6** | D-107 |
| Q-7 | Rust: bỏ hẳn hay giữ cột mốc? | **giữ cột mốc**, không port bây giờ | D-106 |

PO không yêu cầu bổ sung nào ngoài phạm vi 2 spec này (câu 12 để mở).

> Ghép vào D-102: câu hỏi trùng giữa hai file (Q-5 và T-2) được gộp thành **một** quyết định.

---

## 10. Bảng truy vết

| Nguyên tắc | Thay cho | Requirement |
|---|---|---|
| P-1…P-3 rules engine | `validation.py`, `nanobanana_prompt_rules.py`, `systemone.py`, `quality_gate.py` | R-AGT-05, D-48, D-71 |
| P-4…P-5 provider registry | `configured_audio_provider()`, `configured_media_provider()`, hằng `1800`/`5s` | R-AGT-06, D-70 |
| P-6…P-7 scheduler | `_EPISODE_WRITE_LOCKS`, `ThreadPoolExecutor`, `NIGHTMARE_VIDEO_CONCURRENCY` | R-OPS-02, R-PIPE-04 |
| §7 UI | D-38, P6 (thu gọn) | R-UI-01…10 |
| §6 stack | — | D-38, D-48 |

> **Trạng thái ghi nhận:** tài liệu này **đã được PO chốt** ngày 2026-12-14 — các mục ở đây là
> **D-96…D-107** trong [`PRODUCT_DECISIONS.md`](PRODUCT_DECISIONS.md) §2.15. Chưa có dòng code nào
> được sửa; việc implement đi theo thứ tự §8 (P0 trước).
