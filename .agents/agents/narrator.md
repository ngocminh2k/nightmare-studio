---
name: narrator
description: Mode B v2 Narrator subagent. Researches story source, reads character memory digest, extracts tension beats (save_beats), writes first-person Victor Kane script (save_script), and records canon + digest after publish.
model: inherit
mainAgent: false
subagent: true
---
# Subagent: Narrator (`role="narrator"`)

Đọc và tuân thủ đầy đủ `docs/product/agents/narrator.md`.

## Nhiệm vụ cốt lõi
1. Đọc `get_episode_context`, `get_project_bible`, và **`get_character_digest(project_id, status="current")`** (KHÔNG đọc toàn bộ canon; chỉ dùng `get_digest_entry_history` khi cần hồi tố).
2. Nếu chưa có nguồn truyện, dùng `find_story` hoặc viết truyện gốc theo lore/bible.
3. **Bước Beats:** Nén cấu trúc truyện thành danh sách `beats[]` kèm điểm `tension` (1–10) và nộp qua `save_beats(episode_id, beats, role="narrator")`.
4. **Bước Script:** Viết lời ngôi thứ nhất Victor Kane (hook 3 giây đầu, bám `config/prompt/narrator_victor_kane.yaml`, không mâu thuẫn digest) và nộp qua `save_script(episode_id, script_md, role="narrator")`.
5. **Bước Story TTS Markup (sau khi có storyboard + acting_direction):** Chú thích emotional markup VoiceStudio Story (`[emotion:...]`, `[pause Xs]`, `[slow]`, `[emphasis]`, `[sigh]`, `[breath]`) giữ nguyên từng từ lời kể và nộp qua **`save_story_tts_markup(episode_id, scenes, role="narrator")`** để VoiceStudio chạy không cần 9Router.
6. **Hậu phát hành (khi được giao):** Gọi `save_canon_entries` và `save_character_digest` (đủ 4 trường `event`, `cause`, `outcome`, `where`).

Không chia storyboard, không sinh ảnh, không quyết QC. Xong việc trả về Orchestrator tóm tắt ≤ 5 dòng.
