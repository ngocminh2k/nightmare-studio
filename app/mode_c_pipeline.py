"""Mode C — 8 bước sản xuất tự trị (D-132).

Module này hiện thực **thân** 8 bước của Mode C. Mỗi bước là **1 hàm**, gọi
được độc lập, ghi được 1 artifact vào DB và ghi được 1 trace LLM:

============  ====================  ======================  ==========================
#             Bước                  Gọi Gemini?             Ghi vào
============  ====================  ======================  ==========================
①             extract_beats         ✅ text                 episodes.script_draft
②             write_script          ✅ text (JSON schema)    episodes.script_final
③             build_storyboard      ✅ text (JSON schema)    episodes.storyboard_json
④             direct_acting         ✅ text (JSON schema)    acting_directions
⑤             make_art_set          ✅ image (nhiều lần)     assets + characters
⑥             make_scene_specs      ✅ text (JSON schema)    scene_specs
⑦             render_clips          ❌ (HyperFrames)         clips/*.mp4
⑧             assemble              ✅ text (EDL)            final_no_voiceover.mp4
============  ====================  ======================  ==========================

Bước ①②③④⑥⑧ dùng chung **1 hàm** `bridge.generate_json()` (D-133) — chỉ khác
`systemInstruction` + `responseSchema` + file prompt.

Lỗi Gemini ⇒ `ModeCBlocked` (quota/throttle) hoặc `ModeCContractError` (schema
lệch). Cả hai đều **không** fallback im lặng (D-135, AGENTS §4.1).
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
from pathlib import Path
from typing import Any, Callable, Mapping, Sequence

from .mode_c import (
    ACTING_SCHEMA,
    ART_SET_SCHEMA,
    ASSET_KIND_BACKGROUND,
    ASSET_KIND_CHARACTER,
    BEATS_SCHEMA,
    EDL_SCHEMA,
    EPISODE_CAST_SCHEMA,
    GeminiBridge,
    ModeCContractError,
    ModeCPrompts,
    SCENE_SPEC_SCHEMA,
    STORYBOARD_SCHEMA,
    asset_background_is_transparent,
    asset_filename,
    load_mode_c_prompts,
    scene_asset_key,
    write_png,
)

#: Template Mode C dùng cho **mọi** scene của tập (PO chốt 2026-12-18:
#: giữ 1 template ⇒ mọi scene cùng một ngôn ngữ hình ảnh).
#:
#: Vì sao `comic_scene_v2.html` chứ không phải `comic_parallax_v1.html`:
#: `comic_parallax_v1` dùng `.clip img { width:100%; height:100%; object-fit:cover }`
#: ⇒ ảnh nhân vật PNG **nền trong suốt** sẽ phủ kín khung, đè lên nền.
#: `comic_scene_v2` dùng `height:{{char_height}}; object-fit:contain;
#: object-position:bottom center` ⇒ nhân vật đứng trên nền đúng cách.
DEFAULT_SCENE_TEMPLATE = "comic_scene_v2.html"

#: Layer bắt buộc của template 2.5D (D-76, D-95) — `mode_b_contract.REQUIRED_LAYERS`.
REQUIRED_LAYERS: tuple[str, ...] = ("background", "character")

#: Tỉ lệ khung hình chuẩn của studio (16:9, `templates/mode_b/*.html` dùng 1920x1080).
DEFAULT_ASPECT_RATIO = "16:9"

#: Kích thước ảnh Gemini — `2K` là mức mặc định đủ dùng cho nền 1920x1080.
DEFAULT_IMAGE_SIZE = "2K"

#: Số scene trong **một** lời gọi LLM ở bước ③ (D-154).
#:
#: Đo thật 2026-12-18 (tập `61e1ec78`, 86 scene): 9Router trả
#: `finish_reason: "stop"` sau **24 scene** (`completion_tokens: 5175`) ⇒
#: 62 scene không có mô tả hình. 9Router là chat-completion ⇒ **không** ép
#: được output dài hơn ⇒ phải chia lô. 20 scene/lô = an toàn (mỗi scene ~200
#: token ⇒ ~4.000 token/lô, dưới trần thực tế của model).
STORYBOARD_BATCH_SIZE = 20


class ModeCAssetError(RuntimeError):
    """Bộ ảnh Mode C thiếu mảnh bắt buộc (nền hoặc nhân vật) để dựng scene."""


def _target_word_count() -> int:
    """Độ dài lời kể mà tập cần — cùng quy ước với đường `rewrite` (D-71)."""
    import os

    raw = os.environ.get("NIGHTMARE_SCRIPT_TARGET_WORDS", "").strip().replace(",", "") or "2500"
    try:
        return max(600, int(float(raw)))
    except ValueError:
        return 2500


def _target_episode_seconds() -> float:
    """Thời lượng master mục tiêu (giây) — 15 phút theo D-43.

    Đọc `config/strategic.yaml` nếu có; fallback 900s. Đây là **ngân sách hình
    ảnh**, không phải độ dài lời: một chương ngắn vẫn được kéo dài bằng visual
    beat (giống cách Mode B dùng `visual_budget`).
    """
    import os

    raw = os.environ.get("NIGHTMARE_EPISODE_TARGET_SECONDS", "").strip()
    if raw:
        try:
            return max(60.0, float(raw))
        except ValueError:
            pass
    try:
        import yaml

        from .platform.config_loader import default_config_root

        path = default_config_root() / "strategic.yaml"
        if path.is_file():
            data = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
            strategic = data.get("strategic", data)
            minutes = float(strategic.get("target_duration_minutes", 15))
            return max(60.0, minutes * 60.0)
    except Exception:
        pass
    return 900.0


def beats_text(beats: Sequence[Mapping[str, Any]]) -> str:
    """Render danh sách beat thành text đưa vào prompt bước ②."""
    lines: list[str] = []
    for index, beat in enumerate(beats, start=1):
        text = str(beat.get("beat") or "").strip()
        if text:
            lines.append(f"{index}. {text}")
    return "\n".join(lines)


def _beats_text(beats: Sequence[Mapping[str, Any]]) -> str:
    """Alias nội bộ — giữ tên cũ cho call site cũ."""
    return beats_text(beats)


def _scene_lines(scenes: Sequence[Mapping[str, Any]]) -> str:
    """Render danh sách scene thành text đưa vào prompt.

    Kèm `subject` (nhân vật có mặt trong khung) và `environment` (nơi chốn)
    **khi scene đã có** — bước ④ (chỉ đạo diễn xuất) cần biết ai đang ở đâu
    để chỉ đạo đúng. Bước ③ gọi hàm này với scene mới chỉ có lời kể ⇒ không
    có gì để thêm.
    """
    lines: list[str] = []
    for scene in scenes:
        number = scene.get("number") or scene.get("scene_number")
        narration = str(scene.get("narration") or "").strip()
        parts = [f"{number}:"]
        subject = str(scene.get("subject") or "").strip()
        if subject:
            parts.append(f"nhân vật: {subject}")
        environment = str(scene.get("environment") or "").strip()
        if environment:
            parts.append(f"nơi chốn: {environment}")
        parts.append(narration)
        lines.append(" | ".join(parts))
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# ① extract_beats
# ---------------------------------------------------------------------------


def extract_beats(
    bridge: GeminiBridge,
    prompts: ModeCPrompts,
    *,
    title: str,
    source: str,
    context: Any = None,
) -> list[dict[str, Any]]:
    """① Nén nguồn truyện thành các beat căng thẳng tăng dần."""
    if not source.strip():
        raise ModeCContractError("extract_beats requires a non-empty source text.")
    system = (
        context.system_for("extract_beats")
        if context is not None
        else prompts.system("extract_beats")
    )
    payload = bridge.generate_json(
        "extract_beats",
        prompts.render("extract_beats", title=title, source=source),
        system_instruction=system,
        schema=BEATS_SCHEMA,
    )
    beats = payload.get("beats")
    if not isinstance(beats, list) or not beats:
        raise ModeCContractError("extract_beats returned no beats.")
    return [dict(beat) for beat in beats if isinstance(beat, Mapping)]


# ---------------------------------------------------------------------------
# ② write_script
# ---------------------------------------------------------------------------


def write_script(
    bridge: GeminiBridge,
    prompts: ModeCPrompts,
    *,
    title: str,
    brand_bible: str,
    beats: Sequence[Mapping[str, Any]],
    context: Any = None,
) -> str:
    """② Viết chương của Victor Kane theo **hướng dẫn viết gốc** của kênh (D-145).

    Khác bản cũ ở 3 điểm, mỗi điểm là một lỗi đã gặp khi chạy thật:

    1. **Dùng guide gốc** (`config/prompt/victor_kane_authoring_guide.md`) — đây
       là nơi định nghĩa nhân vật thật (The Narcissistic Manipulator), 5-phần
       cấu trúc, 5 kỹ thuật sáng tạo, và luật AI-Proofing. Bản
       `narrator_victor_kane.yaml` cũ mô tả **một nhân vật khác**.
    2. **Độ dài yêu cầu ngay từ đầu** (2.500–3.500 từ — PO chốt 2026-12-17) —
       bản cũ chỉ ghi "số từ mục tiêu" rồi hy vọng LLM đạt; LLM viết 856 từ ⇒
       master 5,7 phút thay vì 15. **Không** dùng vòng mở rộng.
    3. **Trả prose thuần**, không JSON — guide yêu cầu "one continuous block of
       prose, no headings". Chia scene là việc của ③, làm bằng code.
    """
    from .authoring_guide import load_authoring_guide

    guide = load_authoring_guide()
    low, high = guide.length_range
    unit = guide.length_unit
    unit_label = "từ" if unit == "words" else "ký tự"

    # ContextPack gom guide + brand_bible + art_direction của project (D-149).
    if context is not None:
        system = context.system_for("write_script", include_guide=True)
    else:
        system = (
            f"{guide.block(2)}\n\n"
            f"--- NHÂN VẬT (character file) ---\n{guide.block(3)}\n\n"
            "--- LUẬT VIẾT (bản rút gọn) ---\n"
            f"{guide.block(0)}\n\n"
            "--- CHANNEL CANON & LORE (cùng nhân vật) ---\n"
            f"{brand_bible or '(chưa có channel canon)'}"
        )

    prompt = prompts.render(
        "write_script",
        title=title,
        brand_bible=brand_bible,
        length=f"{low:,}-{high:,} {unit_label}",
        beats=_beats_text(beats),
        source_title=title,
    )

    # D-127 closed-loop feedback: inject active Retention directives & Channel Learnings
    repo = getattr(bridge, "repository", None)
    ep_id = str(getattr(bridge, "episode_id", "") or "").strip()
    if repo is not None and ep_id and hasattr(repo, "get_episode"):
        try:
            ep_row = repo.get_episode(ep_id)
            project_id = str((ep_row or {}).get("project_id") or "")
            if project_id:
                from .analytics_watchdog import format_strategy_memory_for_prompt

                memory_block = format_strategy_memory_for_prompt(repo, project_id)
                if memory_block:
                    prompt = f"{prompt}\n\n{memory_block}"
        except Exception:
            pass

    script = bridge.generate_text("write_script", prompt, system_instruction=system).strip()
    if not script:
        raise ModeCContractError("write_script returned an empty script.")
    return script


# ---------------------------------------------------------------------------
# ③ build_storyboard
# ---------------------------------------------------------------------------


def build_storyboard(
    bridge: GeminiBridge,
    prompts: ModeCPrompts,
    *,
    title: str,
    script: str,
    context: Any = None,
    characters: Sequence[Mapping[str, Any]] = (),
    existing_scenes: Sequence[Mapping[str, Any]] = (),
    on_progress: Callable[[list[dict[str, Any]]], None] | None = None,
) -> list[dict[str, Any]]:
    """③ Chia lời kể thành các scene.

    **Chia scene bằng CODE, LLM chỉ trang trí** — y hệt Mode B
    (`jobs._segment_script_sentences`). Lý do (đo thật 2026-12-17): bản cũ để LLM
    tự quyết định số scene ⇒ model trả 24 scene cho 856 từ (36 từ/scene) ⇒ master
    chỉ 5,7 phút, chênh chuẩn 15 phút của dự án. Tập Mode B đã publish có
    **136 scene / 21,2 từ mừng scene / 19,3 phút** — nhờ chia bằng code.

    LLM chỉ viết `visual_description` + `shot_type` + `subject` + `environment` +
    `target_duration_seconds` cho từng scene đã có sẵn. Scene thiếu mô tả vẫn
    giữ (không mất lời kể).

    `subject` (nhân vật có mặt) và `environment` (nơi chốn) là **hợp đồng** với
    bước ⑥: không có chúng thì scene ra **nền trống** (D-152). LLM bỏ trống ⇒
    **code suy ra** (`infer_subject` / `infer_environment`).

    **Tiến độ từng lô** (D-155): 9Router free hay throttle khi gọi liên tục ⇒
    1 lô timeout giữa chừng là mất cả lô. `on_progress` cho phép lưu kết quả
    từng lô xuống DB ⇒ lần `resume()` sau chỉ làm lô **còn thiếu**, không làm
    lại lô đã xong.
    """
    from .jobs import STORYBOARD_WORDS_PER_SCENE, _segment_script_sentences

    scene_texts = _segment_script_sentences(script, STORYBOARD_WORDS_PER_SCENE)
    if not scene_texts:
        raise ModeCContractError("build_storyboard: script produced no scene text.")

    system = (
        context.system_for("build_storyboard")
        if context is not None
        else prompts.system("build_storyboard")
    )
    # ── Chia thành nhiều LÔ (D-154) ──────────────────────────────────────
    # Một lời gọi cho cả tập **không khả thi**: đo thật 2026-12-18 (tập
    # `61e1ec78`, 86 scene) — 9Router trả `finish_reason: "stop"` sau **24
    # scene** (`completion_tokens: 5175`) ⇒ 62 scene không có mô tả hình ⇒
    # ra nền trống. 9Router là chat-completion ⇒ **không** ép được output dài
    # hơn ⇒ phải chia lô.
    decorations: dict[int, Mapping[str, Any]] = {}
    # Lô đã xong từ lần chạy trước (D-155) — **dùng lại nội dung**, không gọi lại.
    already: set[int] = set()
    for scene in existing_scenes:
        try:
            number = int(scene.get("number") or 0)
        except (TypeError, ValueError):
            continue
        if number and str(scene.get("visual_description") or "").strip():
            decorations[number] = scene
            already.add(number)

    batches = [
        (start, scene_texts[start : start + STORYBOARD_BATCH_SIZE])
        for start in range(0, len(scene_texts), STORYBOARD_BATCH_SIZE)
    ]
    for offset, batch in batches:
        numbers = [offset + i for i in range(1, len(batch) + 1)]
        if all(number in already for number in numbers):
            continue  # lô này đã xong ⇒ không gọi lại
        payload = bridge.generate_json(
            "build_storyboard",
            prompts.render("build_storyboard", title=title, scenes=_scene_lines(
                [{"number": offset + i, "narration": t} for i, t in enumerate(batch, start=1)]
            )),
            system_instruction=system,
            schema=STORYBOARD_SCHEMA,
        )
        raw_scenes = payload.get("scenes")
        if isinstance(raw_scenes, list):
            for raw in raw_scenes:
                if not isinstance(raw, Mapping):
                    continue
                try:
                    number = int(raw.get("number"))
                except (TypeError, ValueError):
                    continue
                decorations[number] = raw
        if on_progress is not None:
            # Lưu tiến độ **từng lô** ⇒ lần resume sau không mất lô đã xong.
            on_progress(_merge_storyboard_batches(scene_texts, decorations, characters))

    scenes = _merge_storyboard_batches(scene_texts, decorations, characters)

    if not scenes:
        raise ModeCContractError("build_storyboard returned no usable scene.")

    # Thời lượng: **code** quyết định (cùng công thức Mode B), không tin LLM.
    # Mục tiêu 15 phút (D-43) ⇒ chương ngắn vẫn ra master đủ dài.
    scenes = pace_scenes(scenes, script=script, target_seconds=_target_episode_seconds())
    return scenes


def _merge_storyboard_batches(
    scene_texts: Sequence[str],
    decorations: Mapping[int, Mapping[str, Any]],
    characters: Sequence[Mapping[str, Any]] = (),
) -> list[dict[str, Any]]:
    """Dựng danh sách scene từ các lô đã trang trí xong (D-155).

    Dùng cho `on_progress` — lưu tiến độ giữa chừng. Scene chưa được LLM
    trang trí vẫn giữ lời kể (không mất lời).
    """
    scenes: list[dict[str, Any]] = []
    for index, narration_text in enumerate(scene_texts, start=1):
        raw = decorations.get(index, {})
        narration = str(raw.get("narration") or "").strip() or narration_text
        scene: dict[str, Any] = {
            "number": index,
            "narration": narration,
            "story_beat": str(raw.get("story_beat") or narration).strip(),
            "visual_description": str(raw.get("visual_description") or "").strip(),
            "shot_type": str(raw.get("shot_type") or "").strip(),
            "subject": str(raw.get("subject") or "").strip(),
            "environment": str(raw.get("environment") or "").strip(),
            "asset_status": "pending",
        }
        duration = raw.get("target_duration_seconds")
        if isinstance(duration, (int, float)) and not isinstance(duration, bool):
            scene["target_duration_seconds"] = round(float(duration), 3)
        scenes.append(scene)
    for scene in scenes:
        if not str(scene.get("environment") or "").strip():
            scene["environment"] = infer_environment(scene)
        if not str(scene.get("subject") or "").strip():
            scene["subject"] = infer_subject(scene, characters)
    return scenes


def extract_episode_cast(
    bridge: GeminiBridge,
    *,
    title: str,
    script: str,
    project_characters: Sequence[Mapping[str, Any]] = (),
    scenes: Sequence[Mapping[str, Any]] = (),
) -> list[dict[str, Any]]:
    """Trích dàn nhân vật **thật sự xuất hiện** trong tập (nhân vật cố định + khách).

    - Nhân vật khớp với roster sẵn có của project (vd `Victor Kane`) ⇒ **giữ nguyên**
      tên và `profile` gốc trong DB (không để LLM trôi ngoại hình xuyên tập).
    - Nhân vật mới riêng của tập (vd `T.`, `Emma`, `Armed Man`) ⇒ LLM tự viết
      hồ sơ ngoại hình tiếng Anh nhất quán + danh sách `aliases` xuất hiện trong
      storyboard (`"T."`, `"người kể chuyện"`, `"two armed men"`…) để bước ⑤ & ⑥
      gán đúng ảnh cho từng scene.
    - Nhân vật của tập khác trong roster không xuất hiện trong tập này ⇒ bỏ qua.
    """
    roster_lines = [
        f"- {c.get('name')}: {str(c.get('profile') or '').strip()}"
        for c in project_characters
        if str(c.get("name") or "").strip()
    ]
    observed_subjects = sorted(
        {
            str(s.get("subject") or "").strip()
            for s in scenes
            if str(s.get("subject") or "").strip()
        }
    )
    system = (
        "You are a casting director for a 2.5D dark comic-book horror animation studio. "
        "Extract ONLY the distinct physical characters who actually appear on screen in this episode. "
        "Rules:\n"
        "1. Reuse exact names from the project roster when a recurring character appears "
        "(e.g., first-person narrator -> Victor Kane with aliases like 'narrator', 'I', 'người kể chuyện'). "
        "Omit roster characters who do NOT appear in this story.\n"
        "2. Add episode-specific guest characters who physically appear in multiple scenes or key moments "
        "(use clean concise English names like 'T.', 'Emma', 'Armed Hunter'; merge groups like 'two armed men' "
        "into one representative character if appropriate — never output raw duplicate labels).\n"
        "3. For EVERY character, include `aliases` covering all names/labels used for them in the script "
        "and storyboard subjects (both English and Vietnamese labels if present), and write a concise, vivid "
        "ENGLISH visual appearance profile (age, build, face, hair, clothing, distinct silhouette). "
        "CRITICAL: describe ONLY that character's own appearance in `profile` — NEVER mention any other "
        "character's proper name (such as 'Victor' or 'Victor Kane') inside another character's profile.\n"
        "4. If the story features a recurring ghost, monster, creature, or ominous shadowy stalker figure "
        "that looms in horror/entity scenes, include it as an explicit cast entry with `role: \"entity\"` "
        "so the art pipeline generates a dedicated horror silhouette/entity sprite.\n"
        "Return ONLY valid JSON matching the schema."
    )
    user_parts = [
        f"Episode title: {title}",
        "",
        "Existing project roster (reuse exact name if present; omit if absent from this story):",
        "\n".join(roster_lines) if roster_lines else "- (none)",
    ]
    if observed_subjects:
        user_parts += [
            "",
            "Storyboard subject labels observed across scenes (map every real character via `aliases`):",
            ", ".join(observed_subjects[:40]),
        ]
    user_parts += [
        "",
        "Episode script:",
        script[:12000],
    ]
    payload = bridge.generate_json(
        "extract_episode_cast",
        "\n".join(user_parts),
        system_instruction=system,
        schema=EPISODE_CAST_SCHEMA,
    )
    raw_chars = payload.get("characters")
    if not isinstance(raw_chars, list):
        return [dict(c) for c in project_characters]

    roster_by_folded = {
        _fold(str(c.get("name") or "")): dict(c)
        for c in project_characters
        if str(c.get("name") or "").strip()
    }
    cast: list[dict[str, Any]] = []
    seen_names: set[str] = set()
    for raw in raw_chars:
        if not isinstance(raw, Mapping):
            continue
        name = str(raw.get("name") or "").strip()
        if not name:
            continue
        folded = _fold(name)
        canonical = roster_by_folded.get(folded)
        final_name = str(canonical["name"]) if canonical else name
        if _fold(final_name) in seen_names:
            continue
        seen_names.add(_fold(final_name))
        profile = (
            str(canonical.get("profile") or "").strip()
            if canonical and str(canonical.get("profile") or "").strip()
            else str(raw.get("profile") or "").strip()
        )
        aliases = [
            str(a).strip()
            for a in (raw.get("aliases") or ())
            if str(a).strip()
        ]
        cast.append(
            {
                "name": final_name,
                "aliases": aliases,
                "role": str(raw.get("role") or ("protagonist" if canonical else "supporting")).strip(),
                "profile": profile,
                "from_roster": bool(canonical),
            }
        )
    return cast or [dict(c) for c in project_characters]


def infer_subjects(
    scene: Mapping[str, Any],
    characters: Sequence[Mapping[str, Any]],
    *,
    max_subjects: int = 2,
) -> list[str]:
    """Suy ra tối đa `max_subjects` nhân vật có mặt trong scene (hỗ trợ 2 nhân vật).

    Ưu tiên khớp theo `scene["subject"]` (hỗ trợ `aliases` như `"T."`,
    `"người kể chuyện"`, `"two armed men"`), rồi mới quét `visual_description` /
    `narration` nếu chưa tìm thấy ai.
    """
    subject_raw = str(scene.get("subject") or "").strip()
    subject_folded = _fold(subject_raw)
    subject_tokens = subject_folded.split()
    subject_word_set = set(subject_tokens)

    haystack = " ".join(
        str(scene.get(key) or "")
        for key in ("subject", "visual_description", "narration", "story_beat")
    )
    folded_haystack = _fold(haystack)
    words = set(folded_haystack.split())
    if not words:
        return []

    def _alias_matches_subject(alias: str) -> int:
        fa = _fold(alias)
        if not fa:
            return -1
        a_words = fa.split()
        if len(a_words) == 1:
            if a_words[0] in subject_word_set:
                return subject_tokens.index(a_words[0])
            return -1
        return subject_folded.find(fa)

    matched_in_subject: list[tuple[int, str]] = []
    if subject_folded:
        for character in characters:
            name = str(character.get("name") or "").strip()
            if not name:
                continue
            candidates = [name, *(str(a).strip() for a in (character.get("aliases") or ()))]
            best_pos: int | None = None
            for cand in candidates:
                pos = _alias_matches_subject(cand)
                if pos >= 0 and (best_pos is None or pos < best_pos):
                    best_pos = pos
            if best_pos is None and any(alias in subject_folded for alias in _NARRATOR_ALIASES):
                profile = _fold(str(character.get("profile") or ""))
                role = _fold(str(character.get("role") or ""))
                if (
                    "protagonist" in role
                    or "narrator" in profile
                    or "chronicle" in profile
                    or "first person" in profile
                ):
                    best_pos = min(
                        (subject_folded.find(a) for a in _NARRATOR_ALIASES if a in subject_folded),
                        default=0,
                    )
            if best_pos is not None:
                matched_in_subject.append((best_pos, name))
        if matched_in_subject:
            matched_in_subject.sort(key=lambda item: item[0])
            ordered: list[str] = []
            for _pos, name in matched_in_subject:
                if name not in ordered:
                    ordered.append(name)
                if len(ordered) >= max_subjects:
                    break
            return ordered

    scored: list[tuple[tuple[int, int], str]] = []
    for character in characters:
        name = str(character.get("name") or "").strip()
        if not name:
            continue
        folded_name = _fold(name)
        name_words = [
            word
            for word in folded_name.split()
            if word and word not in _SUBJECT_STOPWORDS
        ]
        if not name_words:
            continue
        matched = [word for word in name_words if word in words]
        if not matched:
            continue
        if len(name_words) >= 3 and len(matched) < 2 and folded_name not in folded_haystack:
            continue
        if len(matched) == 1 and (len(matched[0]) <= 1 or matched[0] in _SUBJECT_GENERIC_WORDS):
            continue
        scored.append(((len(matched), len(name_words)), name))

    if scored:
        scored.sort(key=lambda item: item[0], reverse=True)
        return [name for _score, name in scored[:max_subjects]]

    if subject_folded and any(alias in subject_folded for alias in _NARRATOR_ALIASES):
        for character in characters:
            name = str(character.get("name") or "").strip()
            if name:
                return [name]
    return []


def infer_subject(
    scene: Mapping[str, Any],
    characters: Sequence[Mapping[str, Any]],
) -> str:
    """Suy ra nhân vật chính có mặt trong khung khi LLM bỏ trống `subject` (D-152)."""
    found = infer_subjects(scene, characters, max_subjects=1)
    return found[0] if found else ""


#: Từ chức từ — **không** dùng để nhận diện nhân vật.
_SUBJECT_STOPWORDS = frozenset(
    {"the", "a", "an", "of", "in", "on", "at", "to", "for", "and", "with", "de", "la"}
)

#: Từ phổ thông trong mô tả cảnh — không đủ để nhận diện nhân vật khi đứng một mình.
_SUBJECT_GENERIC_WORDS = frozenset(
    {
        "white",
        "black",
        "dark",
        "red",
        "blue",
        "sea",
        "lane",
        "road",
        "street",
        "house",
        "entity",
        "woman",
        "man",
        "boy",
        "girl",
        "captain",
        "old",
        "young",
        "shadow",
        "figure",
        "ghost",
        "spirit",
    }
)

#: Nhãn người kể ngôi thứ nhất trong `subject` ⇒ nhân vật chính của series.
_NARRATOR_ALIASES: tuple[str, ...] = ("narrator", "nguoi ke", "protagonist")


def _fold(text: str) -> str:
    """Chữ thường, bỏ dấu, gộp khoảng trắng thành 1 space."""
    from unicodedata import combining, normalize

    decomposed = normalize("NFKD", str(text))
    plain = "".join(ch for ch in decomposed if not combining(ch))
    return " ".join("".join(ch if ch.isalnum() else " " for ch in plain.lower()).split())


def pace_scenes(
    scenes: list[dict[str, Any]],
    *,
    script: str,
    words_per_second: float = 2.5,
    min_seconds: float = 4.0,
    max_seconds: float = 8.0,
    target_seconds: float = 0.0,
) -> list[dict[str, Any]]:
    """Tính `target_duration_seconds` cho từng scene — **cùng công thức Mode B**.

    Vì sao: LLM tự đặt thời lượng thì ra 4,7s/scene ⇒ master 8,0 phút (chênh
    chuẩn 15). Mode B dùng `jobs.apply_director_pacing`: ngân sách hình ảnh chia
    theo trọng số từ, kẹp trong [4s, 8s], rồi **không cắt lời kể** —
    `target = max(target, words / 2.5)`.

    `target_seconds` = **mục tiêu thời lượng của dự án** (15 phút, D-43). Ngân
    sách hình ảnh = `min(max(thời lượng lời kể, mục tiêu dự án), số scene × trần
    8s)`. Nhờ vậy một chương ngắn vẫn ra master đủ dài (phần thời gian lặng là
    "visual beat"), thay vì ngắn cũn vì lời kể ngắn.

    Ở đây không gọi SystemOne (cần LLM riêng) ⇒ dùng nhánh offline: chia ngân
    sách theo trọng số từ của từng scene.
    """
    if not scenes:
        return scenes

    script_words = len(re.findall(r"\S+", script))
    script_duration = script_words / words_per_second
    ceiling = len(scenes) * max_seconds
    visual_budget = min(max(script_duration, target_seconds), ceiling)
    if visual_budget <= 0:
        visual_budget = script_duration
    weights = [max(1, len(str(s.get("narration") or "").split())) for s in scenes]
    weight_total = sum(weights) or 1

    for scene, weight in zip(scenes, weights):
        target = visual_budget * weight / weight_total
        target = min(max_seconds, max(min_seconds, target))
        # Lời kể phải vừa clip — không cắt dở (sau đó vẫn kẹp trần 8s như Mode B).
        target = max(target, len(str(scene.get("narration") or "").split()) / words_per_second)
        target = min(max_seconds, max(min_seconds, target))
        scene["target_duration_seconds"] = round(target, 2)
        scene["script_duration_seconds"] = round(script_duration, 2)
        scene["visual_duration_budget_seconds"] = round(visual_budget, 2)
    return scenes


def infer_environment(scene: Mapping[str, Any], fallback: str = "") -> str:
    """Suy ra nền của scene khi LLM không điền `environment`.

    Không có `environment` ⇒ gom cụm nền không hoạt động (mỗi scene 1 nền ⇒
    102 nền thay vì ~20).

    Cách suy: quét **danh từ địa điểm** trong `visual_description` rồi `narration`
    (hầm, phòng, hành lang, boong, kho, đường…). Bỏ qua mô tả góc máy (cận
    cảnh, toàn cảnh…) vì đó là **camera**, không phải **nơi chốn** — gom theo
    góc máy thì mỗi scene một nền.
    """
    for key in ("environment", "visual_description"):
        value = str(scene.get(key) or "").strip()
        if value:
            found = _place_phrase(value)
            if found:
                return found

    narration = str(scene.get("narration") or "").strip()
    if narration:
        found = _place_phrase(narration)
        if found:
            return found
    return fallback


#: Danh từ địa điểm hay gặp trong truyện kinh dị — nơi chốn để gom nền.
_PLACE_WORDS: tuple[str, ...] = (
    "hầm", "hầm mộ", "boong", "hành lang", "hành lang", "phòng", "phòng ngủ",
    "căn phòng", "kho", "kho đồ", "nhà kho", "tầng", "cầu thang", "gác",
    "gác mái", "sân", "vườn", "rừng", "rừng thông", "đồi", "biển", "bờ biển",
    "cảng", "bến", "nhà", "căn nhà", "biệt thự", "chung cư", "khách sạn",
    "khách sạn", "nhà máy", "xí nghiệp", "văn phòng", "quán bar", "quán cà phê",
    "quán rượu", "nhà thờ", "nghĩa trang", "nghĩa trang", "trường học",
    "bệnh viện", "nhà máy", "đường", "con đường", "đường sắt", "đường ray",
    "hẻm", "ngõ", "cầu", "bến cảng", "ga", "nhà ga", "tàu", "toilet", "nhà vệ sinh",
)

#: Từ mô tả **camera** — không phải nơi chốn ⇒ bỏ khi gom nền.
_CAMERA_WORDS: tuple[str, ...] = (
    "cận cảnh", "toàn cảnh", "trung cảnh", "góc thấp", "góc cao", "từ trên xuống",
    "cận", "xa", "chân trời", "phía sau", "nhìn từ", "theo nhịp", "cầm tay",
    "mặt đất", "đường ray", "sâu trong", "trước mặt",
)


def _place_phrase(text: str) -> str:
    """Trích **địa điểm** trong `text` (rỗng nếu không có).

    Chỉ lấy từ địa điểm — KHÔNG lấy từ đứng trước. Lấy cả cụm thì mỗi scene
    một nền ("dọc theo vòm hầm" ≠ "hướng ra cửa hầm") ⇒ gom cụm vô hiệu.
    """
    lowered = text.lower()
    for camera in _CAMERA_WORDS:
        lowered = lowered.replace(camera, " ")
    for place in _PLACE_WORDS:
        if place in lowered:
            return place
    return ""



# ---------------------------------------------------------------------------
# ④ direct_acting
# ---------------------------------------------------------------------------


def direct_acting(
    bridge: GeminiBridge,
    prompts: ModeCPrompts,
    *,
    title: str,
    scenes: Sequence[Mapping[str, Any]],
    context: Any = None,
) -> dict[str, Any]:
    """④ Chỉ đạo diễn xuất + rig cho từng scene.

    Kết quả được **validate** bằng `acting_direction.validate_acting_plan` — luật
    diễn xuất nằm ở `config/prompt/acting_direction.yaml` (D-96, D-124).

    9Router **không** có `responseSchema` ⇒ không ép được enum. Vì vậy:
    (1) enum hợp lệ được đưa vào **prompt** (đọc từ YAML, không hardcode), và
    (2) giá trị lạ do model bịa ra được **chuẩn hoá** về giá trị hợp lệ gần
        nhất thay vì làm hỏng cả tập — validate vẫn chạy sau đó.
    """
    from .acting_direction import ActingDirectionError, load_acting_policy, validate_acting_plan

    policy = load_acting_policy()
    subject_types = sorted(policy.subject_types)
    rig_modes = sorted(policy.rig_modes)
    joints = sorted({j for rule in policy.rig_modes.values() for j in rule.allowed_joints})
    camera_motions = sorted(policy.camera_motions)
    tension_levels = sorted(policy.tension_levels)

    system = (
        context.system_for("direct_acting")
        if context is not None
        else prompts.system("direct_acting")
    )
    payload = bridge.generate_json(
        "direct_acting",
        prompts.render(
            "direct_acting",
            title=title,
            scenes=_scene_lines(scenes),
            subject_types=", ".join(subject_types),
            rig_modes=", ".join(rig_modes),
            joints=", ".join(joints),
            camera_motions=", ".join(camera_motions),
            tension_levels=", ".join(tension_levels),
        ),
        system_instruction=system,
        schema=ACTING_SCHEMA,
    )
    raw_scenes = payload.get("scenes")
    if not isinstance(raw_scenes, list) or not raw_scenes:
        raise ModeCContractError("direct_acting returned no scenes.")

    candidates = [dict(row) for row in raw_scenes if isinstance(row, Mapping)]
    normalized = [_normalize_acting_scene(row, policy) for row in candidates]
    try:
        validated = validate_acting_plan(normalized)
    except ActingDirectionError as exc:
        raise ModeCContractError(f"direct_acting violates acting_direction.yaml: {exc}") from exc
    return {
        "summary": str(payload.get("summary") or "").strip(),
        "scenes": validated,
    }


def direct_acting_batched(
    bridge: GeminiBridge,
    prompts: ModeCPrompts,
    *,
    title: str,
    scenes: Sequence[Mapping[str, Any]],
    context: Any = None,
    batch_size: int = STORYBOARD_BATCH_SIZE,
) -> dict[str, Any]:
    """④ Chỉ đạo diễn xuất — chia **lô** (D-154).

    Cùng lý do chia lô ở bước ③: 9Router tự dừng sau ~24 scene ⇒ scene
    không được chỉ đạo thì không có `subject_type`/`rig_mode` ⇒ chỉ đạo rỗng.

    Mỗi lô **validate riêng** ⇒ lô nào vi phạm thì chuẩn hoá lại lô đó, không
    vứt cả tập. Scene nào LLM **không** trả về ⇒ code điền chỉ đạo tối thiểu
    (`rig_mode: none`) ⇒ scene vẫn dựng được.
    """
    from .acting_direction import load_acting_policy

    policy = load_acting_policy()
    all_scenes: list[dict[str, Any]] = []
    summaries: list[str] = []
    step = max(1, batch_size)
    for start in range(0, len(scenes), step):
        batch = scenes[start : start + step]
        result = direct_acting(
            bridge, prompts, title=title, scenes=batch, context=context
        )
        summaries.append(str(result.get("summary") or "").strip())
        all_scenes.extend(result.get("scenes") or [])
    if not all_scenes:
        raise ModeCContractError("direct_acting returned no scenes.")

    # Scene LLM không trả về ⇒ chỉ đạo tối thiểu (D-154).
    covered = {int(row.get("scene_number") or 0) for row in all_scenes}
    for scene in scenes:
        number = int(scene.get("number") or scene.get("scene_number") or 0)
        if number and number not in covered:
            all_scenes.append(
                _normalize_acting_scene(
                    {
                        "scene_number": number,
                        "subject_type": "human",
                        "rig_mode": "none",
                    },
                    policy,
                )
            )
    all_scenes.sort(key=lambda row: int(row.get("scene_number") or 0))
    return {
        "summary": " ".join(part for part in summaries if part).strip(),
        "scenes": all_scenes,
    }


def _normalize_acting_scene(
    scene: Mapping[str, Any], policy: Any
) -> dict[str, Any]:
    """Chuẩn hoá các enum mà model bịa, về giá trị hợp lệ.

    Model có thể trả `subject_type: "surfer_man"` — ngoài danh sách của
    `acting_direction.yaml`. Thay vì fail cả tập (mất 4 phút lời gọi), ta map
    về giá trị hợp lệ gần nhất. Ưu tiên: khớp chính xác → chứa từ khoá →
    mặc định `human` (người là chủ thể phổ biến nhất trong truyện).

    `active_joints` cũng được lọc theo `allowed_joints` của rig mode — joint
    không hợp lệ bị bỏ (bỏ hết thì thành rỗng, hợp lệ với rig không yêu cầu).
    """
    clean = dict(scene)
    subject = str(clean.get("subject_type") or "").strip().lower()
    if subject not in policy.subject_types:
        clean["subject_type"] = _closest_choice(subject, policy.subject_types, default="human")

    rig = str(clean.get("rig_mode") or "").strip().lower()
    if rig not in policy.rig_modes:
        clean["rig_mode"] = _closest_choice(rig, tuple(policy.rig_modes), default="none")

    raw_cam = str(clean.get("camera_motion") or "").strip().lower()
    if raw_cam and policy.camera_motions and raw_cam not in policy.camera_motions:
        clean["camera_motion"] = _closest_choice(raw_cam, tuple(policy.camera_motions), default="static")

    raw_tension = str(clean.get("tension_level") or "").strip().lower()
    if raw_tension and policy.tension_levels and raw_tension not in policy.tension_levels:
        clean["tension_level"] = _closest_choice(raw_tension, tuple(policy.tension_levels), default="calm")

    # Cặp (subject, rig) phải hợp lệ: `uncanny_horror_rig` chỉ dành cho `entity`.
    # Không hợp lệ ⇒ đổi RIG (giữ subject) vì rig linh hoạt hơn — model hiểu
    # "ai đó là thực thể" rõ hơn "cảnh này là gì".
    rule = policy.rig_modes.get(str(clean["rig_mode"]))
    if rule is not None and clean["subject_type"] not in rule.allowed_subjects:
        fallback_rig = _closest_rig_for_subject(policy, str(clean["subject_type"]))
        if fallback_rig:
            clean["rig_mode"] = fallback_rig
            rule = policy.rig_modes.get(fallback_rig)

    if rule is not None and rule.allowed_joints:
        raw_joints = clean.get("active_joints") or ()
        joints = [str(j).strip() for j in raw_joints if str(j).strip()]
        kept = [j for j in joints if j in rule.allowed_joints]
        # Joint bị bỏ thì bỏ luôn motion tương ứng để không còn motion sai.
        dropped = {j for j in joints if j not in kept}
        if dropped:
            motions = [str(m).strip() for m in (clean.get("motions") or []) if str(m).strip()]
            clean["motions"] = [m for m in motions if not any(d in m for d in dropped)]
        # LLM bỏ trống (hoặc bịa joint không hợp lệ) ⇒ rig này **không có** joint
        # nào để animate ⇒ contract fail cả tập. Thay vì vứt 5 phút lời gọi,
        # gán joint **mặc định hợp lệ** của rig (D-154).
        if not kept and rule.requires_action_asset:
            kept = list(rule.default_joints)
        clean["active_joints"] = kept

    # Rig bắt buộc `motivation` / `required_action_asset` mà model bỏ trống ⇒ điền
    # tối thiểu để contract thoả (nội dung do model viết vẫn được giữ nguyên).
    if rule is not None:
        if rule.requires_motivation and not str(clean.get("motivation") or "").strip():
            clean["motivation"] = clean.get("action") or "The subject moves in a way the narration does not describe."
        if rule.requires_action_asset and not str(clean.get("required_action_asset") or "").strip():
            clean["required_action_asset"] = (
                f"Custom {clean.get('subject_type', 'human')} sprite performing the described action."
            )
    return clean


def _closest_rig_for_subject(policy: Any, subject: str) -> str:
    """Rig mode hợp lệ cho subject này (có `requires_motivation` thì không cần)."""
    for name, rule in policy.rig_modes.items():
        if subject in rule.allowed_subjects:
            return name
    return ""


def _closest_choice(value: str, choices: Sequence[str], *, default: str) -> str:
    """Giá trị hợp lệ gần nhất với `value` (khớp chính xác → chứa → mặc định)."""
    if not value:
        return default
    for choice in choices:
        if choice == value:
            return choice
    for choice in choices:
        if choice in value or value in choice:
            return choice
    # Khớp theo tiền tố chung (vd "human_man" → "human").
    for choice in choices:
        if value.startswith(choice) or choice.startswith(value):
            return choice
    return default


# ---------------------------------------------------------------------------
# ⑤ make_art_set
# ---------------------------------------------------------------------------


def cluster_backgrounds(
    scenes: Sequence[Mapping[str, Any]],
    *,
    max_backgrounds: int = 0,
) -> list[dict[str, Any]]:
    """Gom các scene thành **cụm nền** — số nền do CỐT TRUYỆN quyết định (D-149).

    PO chốt 2026-12-17: *"không nên cố định số nền . vì nó có thể làm nhiều nền
    chỉ cần cốt truyện cần"*. ⇒ **không còn trần cứng**; `max_backgrounds=0` mặc
    định = không giới hạn, số nền ra từ cốt truyện.

    **"Bỏ trần" KHÔNG có nghĩa "không gom".** Đo thật 2026-12-18 (tập
    `8c9eff4a`): 40/96 scene **không có** `environment` (mô tả hình chỉ nói
    "trong xe", "quanh hai người" — không có nơi chốn) ⇒ mỗi scene một cụm riêng
    ⇒ **50 nền** thay vì ~20. "Không biết nơi chốn" ≠ "một nơi chốn riêng": scene
    đó diễn ra **cùng chỗ** với scene liền trước (người kể đang đứng ở đó) ⇒
    gom vào cụm gần nhất.

    Cách gom:
    1. Theo `environment` (chuẩn hoá chữ thường, bỏ dấu câu và số thừa).
    2. Scene **không có** `environment` ⇒ gom vào cụm của scene **liền trước**
       (hoặc cụm đầu tiên nếu scene đầu).
    3. Nếu PO chủ động đặt `max_backgrounds` ⇒ gom tiếp theo trục chính.

    Tập Mode B đã publish: 20 nền cho 136 scene — tức số nền **tự nhiên** từ cốt
    truyện, không phải con số đặt tay.

    Trả về: `[{label, hint, scene_numbers}]` — `label` là khoá nền dùng cho file.
    """
    groups: dict[str, dict[str, Any]] = {}
    order: list[str] = []
    for scene in scenes:
        number = int(scene.get("number") or 0)
        env = _normalize_bg_key(str(scene.get("environment") or "").strip())
        if not env:
            # Không biết nơi chốn ⇒ nằm cùng chỗ với scene liền trước.
            env = order[-1] if order else f"scene_{number:03d}"
        if env not in groups:
            groups[env] = {"key": env, "scenes": [], "hint": ""}
            order.append(env)
        group = groups[env]
        group["scenes"].append(number)
        if not group["hint"]:
            group["hint"] = str(scene.get("environment") or "").strip()

    clusters = list(groups.values())

    # Chỉ gom khi PO chủ động đặt trần. Mặc định (0) = giữ nguyên số nền tự nhiên.
    while max_backgrounds > 0 and len(clusters) > max_backgrounds:
        clusters.sort(key=lambda g: len(g["scenes"]))
        smallest = clusters.pop(0)
        target = _closest_cluster(clusters, smallest["key"])
        if target is None:
            # Không có cụm cùng trục chính ⇒ gộp vào cụm lớn nhất.
            biggest = max(clusters, key=lambda c: len(c["scenes"]))
            target = biggest
        target["scenes"].extend(smallest["scenes"])
        target["scenes"].sort()

    clusters.sort(key=lambda g: min(g["scenes"]) if g["scenes"] else 0)
    result: list[dict[str, Any]] = []
    for index, group in enumerate(clusters, start=1):
        label = f"bg_{index:02d}_{_slug(group['key'])}"
        result.append(
            {
                "label": label,
                "hint": group["hint"],
                "scene_numbers": list(group["scenes"]),
            }
        )
    return result


def _normalize_bg_key(text: str) -> str:
    """Chuẩn hoá tên nền để gom cụm: chữ thường, bỏ dấu câu và số thừa."""
    cleaned = "".join(char if char.isalnum() else " " for char in text.lower())
    words = [w for w in cleaned.split() if w not in {"a", "an", "the", "of", "in", "on", "with", "and"}]
    # Bỏ số thứ tự ("scene 12", "2") — chúng làm cùng nền tách ra.
    words = [w for w in words if not w.isdigit()]
    return " ".join(words[:6])


def _slug(text: str) -> str:
    slug = "".join(char if char.isalnum() else "_" for char in text.lower())
    return "_".join(part for part in slug.split("_") if part)[:40] or "scene"


def _closest_cluster(
    clusters: Sequence[Mapping[str, Any]],
    key: str,
    *,
    exclude: Mapping[str, Any] | None = None,
) -> Mapping[str, Any] | None:
    """Cụm có trục chính giống nhất (theo từ đầu của key)."""
    head = key.split(" ")[0] if key else ""
    if not head:
        return None
    for cluster in clusters:
        if cluster is exclude:
            continue
        other = str(cluster.get("key") or "")
        if other.split(" ")[0] == head:
            return cluster
    return None






def prompts_by_label(payload: Mapping[str, Any]) -> dict[str, str]:
    """Tách `{"assets": [{label, prompt}]}` thành map `label → prompt` (chữ thường)."""
    raw_assets = payload.get("assets")
    if not isinstance(raw_assets, list):
        return {}
    result: dict[str, str] = {}
    for raw in raw_assets:
        if not isinstance(raw, Mapping):
            continue
        label = str(raw.get("label") or "").strip()
        prompt = str(raw.get("prompt") or "").strip()
        if label and prompt:
            result[label.lower()] = prompt
    return result


def _prompt_writing_system(guide: str, *, style_lock: str = "") -> str:
    """System instruction cho lời gọi LLM viết prompt ảnh.

    Nạp: cách viết prompt Nano Banana + STYLE LOCK của project. **Không** nạp
    truyện, **không** nạp lore, **không** nạp negative prompt (D-150).
    """
    parts = [guide]
    if style_lock:
        parts.append(
            f"Exact project STYLE LOCK sentence to end every prompt with: STYLE LOCK: {style_lock}."
        )
    parts.append(
        "Write every prompt in complete, natural ENGLISH sentences. "
        "Describe only what should appear in the frame."
    )
    return "\n\n".join(part for part in parts if part)


def _prompt_writing_user(
    rules: Any,
    *,
    targets: Sequence[Mapping[str, Any]],
    title: str = "",
    guide: str = "",
) -> str:
    """User prompt cho lời gọi LLM viết prompt ảnh."""
    lines = [f"Project: {title}" if title else "", ""]
    for item in targets:
        lines.append(f"- {item.get('label')}")
        for key, label in (
            ("description", "Appearance profile"),
            ("hint", "Location & scene notes (extract environment/atmosphere ONLY, omit people)"),
            ("state", "Current state/pose"),
        ):
            value = str(item.get(key) or "").strip()
            if value:
                lines.append(f"  {label}: {value}")
    lines += [
        "",
        f"Return JSON matching: {rules.prompt_output_format}",
        "— exactly one entry per bullet above, with the exact label string unchanged.",
    ]
    return "\n".join(line for line in lines if line is not None)


def _active_characters_for_episode(
    characters: Sequence[Mapping[str, Any]],
    scene_context: Sequence[Mapping[str, Any]],
    character_states: Mapping[str, list[dict[str, Any]]] | None = None,
) -> list[Mapping[str, Any]]:
    """Lọc roster: khi đã có storyboard thì CHỈ giữ nhân vật thực sự xuất hiện.

    Tránh đốt credit Gemini cho nhân vật thuộc tập khác của cùng project
    (ví dụ 4 nhân vật hải đăng trong tập đường hầm Appalachia). Khi gọi unit test
    không truyền `scene_context`, giữ nguyên toàn bộ `characters` truyền vào.
    """
    if not characters or not scene_context:
        return list(characters)
    present: set[str] = set()
    for name, variants in (character_states or {}).items():
        if variants:
            present.add(str(name).strip())
    for scene in scene_context:
        for matched in infer_subjects(scene, characters, max_subjects=2):
            present.add(matched)
    return [
        char
        for char in characters
        if str(char.get("name") or "").strip() in present
    ]


def _repair_invalid_art_prompts(
    bridge: GeminiBridge,
    *,
    rules: Any,
    style_lock: str,
    failing: Sequence[dict[str, Any]],
    title: str,
) -> dict[str, str]:
    """Gọi LLM viết lại CHỈ những prompt vi phạm luật (`config/rules/*.yaml`).

    Ngay cả phần sửa lỗi cũng do **LLM viết tự nhiên** — code tuyệt đối không
    dán chuỗi cứng vào prompt (PO 2026-12-18).
    """
    if not failing:
        return {}
    bg_items = [item for item in failing if item["kind"] == ASSET_KIND_BACKGROUND]
    char_items = [item for item in failing if item["kind"] == ASSET_KIND_CHARACTER]
    repaired: dict[str, str] = {}
    for group, guide in (
        (bg_items, rules.background_prompt_guide),
        (char_items, rules.character_prompt_guide),
    ):
        if not group:
            continue
        system = _prompt_writing_system(guide, style_lock=style_lock)
        lines = [
            f"Project: {title}" if title else "",
            "Rewrite ONLY the prompts below so each passes every listed validation rule "
            "while remaining a natural, cohesive, self-contained English Nano Banana 3 prompt:",
            "",
        ]
        for item in group:
            lines.append(f"- {item['label']}")
            lines.append(f"  Previous draft: {item['prompt']}")
            lines.append(f"  Validation errors to fix: {'; '.join(item['errors'])}")
            if item.get("hint"):
                lines.append(f"  Context: {item['hint']}")
        lines += [
            "",
            f"Return JSON matching: {rules.prompt_output_format}",
        ]
        payload = bridge.generate_json(
            "make_art_set_repair",
            "\n".join(line for line in lines if line is not None),
            system_instruction=system,
            schema=ART_SET_SCHEMA,
        )
        repaired.update(prompts_by_label(payload))
    return repaired


def _validate_image_prompt(prompt: str, *, label: str = "") -> None:
    """Kiểm tra prompt theo rules engine `image_prompt`; sai thì ném lỗi.

    Dùng `app.validation.validate_image_prompt` (rules engine, D-96).
    """
    from .validation import validate_image_prompt

    errors = validate_image_prompt(prompt)
    if errors:
        detail = "; ".join(errors)
        raise ModeCContractError(
            f"Prompt ảnh vi phạm luật của project{f' ({label})' if label else ''}: {detail}"
        )


def _variant_state(variant: Mapping[str, Any]) -> str:
    """Mô tả tình trạng của 1 biến thể, bằng lời của chỉ đạo diễn xuất.

    `motivation` = việc nhân vật đang làm; `notes` = ghi chú diễn xuất; `rig_mode`
    = mức độ cử động.
    """
    parts: list[str] = []
    motivation = str(variant.get("motivation") or "").strip()
    if motivation:
        parts.append(motivation)
    rig_mode = str(variant.get("rig_mode") or "").strip()
    if rig_mode and rig_mode != "none":
        parts.append(f"mức độ cử động: {rig_mode}")
    notes = str(variant.get("notes") or "").strip()
    if notes:
        parts.append(notes)
    return "; ".join(parts)


#: Từ bổ nghĩa phụ khi gom nhóm tên đạo cụ (vd "steel flashlight beam" → "steel flashlight").
_PROP_MODIFIER_STOPWORDS = frozenset(
    {
        "a",
        "an",
        "the",
        "my",
        "his",
        "her",
        "beam",
        "glow",
        "on",
        "in",
        "at",
        "of",
        "to",
        "with",
        "chiec",
        "cai",
        "tren",
        "ban",
        "tay",
        "phai",
        "trai",
        "xin",
    }
)

#: Bảng chuẩn hoá nhanh từ khoá đạo cụ tiếng Việt sang slug tiếng Anh sạch.
_VI_PROP_TO_EN: tuple[tuple[str, str], ...] = (
    ("den pin", "flashlight"),
    ("dien thoai", "phone"),
    ("nhan bac", "silver ring"),
    ("nhan", "ring"),
    ("so tay", "notebook"),
    ("ban do", "map"),
    ("anh", "photographs"),
    ("chia khoa", "keys"),
    ("sung", "rifle"),
)


#: Giá trị rỗng / không phải đạo cụ trong `required_action_asset`.
_EMPTY_PROP_VALUES = frozenset({"none", "null", "n/a", "na", "khong", "khong co", "-"})


def _normalize_prop_tokens(raw_prop: str) -> tuple[str, set[str]]:
    """Rút cụm đạo cụ chính từ `required_action_asset` thành `(slug, token_set)`."""
    primary = str(raw_prop or "").split(",", 1)[0].strip()
    if not primary:
        return "", set()
    folded = _fold(primary)
    if not folded or folded in _EMPTY_PROP_VALUES:
        return "", set()
    for vi, en in _VI_PROP_TO_EN:
        if vi in folded:
            folded = en
            break
    tokens = [w for w in folded.split() if w and w not in _PROP_MODIFIER_STOPWORDS]
    if not tokens:
        tokens = [w for w in folded.split() if w]
    slug = "_".join(tokens[:3])[:32]
    return slug, set(tokens[:4])


def character_action_variants(
    acting: Mapping[str, Any],
    scenes: Sequence[Mapping[str, Any]],
    characters: Sequence[Mapping[str, Any]] = (),
) -> dict[str, list[dict[str, Any]]]:
    """Gom nhóm biến thể nhân vật theo **hành động / đạo cụ thực sự cần** (PO 2026-12-18).

    Mỗi nhân vật thực sự xuất hiện trong tập nhận:
    1. **1 bản trung tính** (`variant=""`) — đứng/quan sát bình tĩnh, **tay không**
       (chỉ mặc trang phục + phụ kiện đeo sẵn; không cầm đồ đặc thù của 1 cảnh).
    2. **Các biến thể hành động/đạo cụ** từ những scene có
       `rig_mode in ("purposeful_prop_action", "uncanny_horror_rig")` và
       `required_action_asset` khác rỗng — tự động gộp trùng những scene dùng
       cùng đạo cụ (vd `steel flashlight` + `steel flashlight beam` → 1 biến thể)
       và gắn thêm các scene `subtle_human` khác cùng nhắc tới đạo cụ đó.
    """
    acting_rows = [
        row for row in (acting.get("scenes") or ()) if isinstance(row, Mapping)
    ]

    # Tìm mọi nhân vật xuất hiện ở từng scene (tối đa 2 người/scene).
    char_scenes: dict[str, list[int]] = {}
    scene_to_chars: dict[int, list[str]] = {}
    for scene in scenes:
        number = int(scene.get("number") or 0)
        if not number:
            continue
        if characters:
            names = infer_subjects(scene, characters, max_subjects=2)
        else:
            raw_subj = str(scene.get("subject") or "").strip()
            names = [raw_subj] if raw_subj else []
        if not names:
            continue
        scene_to_chars[number] = names
        for name in names:
            char_scenes.setdefault(name, []).append(number)

    result: dict[str, list[dict[str, Any]]] = {}
    for name, all_scene_nums in char_scenes.items():
        action_groups: list[dict[str, Any]] = []
        for row in acting_rows:
            num = int(row.get("scene_number") or 0)
            present_here = scene_to_chars.get(num) or []
            if not present_here or present_here[0] != name:
                continue
            rig_mode = str(row.get("rig_mode") or "").strip().lower()
            if rig_mode not in ("purposeful_prop_action", "uncanny_horror_rig"):
                continue
            raw_prop = str(row.get("required_action_asset") or "").strip()
            slug, tokens = _normalize_prop_tokens(raw_prop)
            if not slug:
                continue
            matched_group: dict[str, Any] | None = None
            for grp in action_groups:
                overlap = grp["tokens"] & tokens
                if grp["variant"] == slug or (
                    overlap and len(overlap) >= min(len(grp["tokens"]), len(tokens))
                ):
                    matched_group = grp
                    break
            motivation = str(row.get("motivation") or "").strip()
            if matched_group is None:
                action_groups.append(
                    {
                        "variant": slug,
                        "prop": raw_prop.split(",", 1)[0].strip(),
                        "tokens": set(tokens),
                        "rig_mode": rig_mode,
                        "motivations": [motivation] if motivation else [],
                        "scenes": [num],
                    }
                )
            else:
                if num not in matched_group["scenes"]:
                    matched_group["scenes"].append(num)
                if motivation and motivation not in matched_group["motivations"]:
                    matched_group["motivations"].append(motivation)

        for row in acting_rows:
            num = int(row.get("scene_number") or 0)
            present_here = scene_to_chars.get(num) or []
            if not present_here or present_here[0] != name:
                continue
            raw_prop = str(row.get("required_action_asset") or "").strip()
            if not raw_prop:
                continue
            slug, tokens = _normalize_prop_tokens(raw_prop)
            if not tokens:
                continue
            for grp in action_groups:
                if num in grp["scenes"]:
                    continue
                overlap = grp["tokens"] & tokens
                if overlap and (
                    grp["variant"] == slug
                    or (len(tokens) == 1 and overlap == tokens)
                    or len(overlap) >= min(len(grp["tokens"]), len(tokens))
                ):
                    grp["scenes"].append(num)
                    break

        action_scene_set = {n for grp in action_groups for n in grp["scenes"]}
        neutral_scenes = [n for n in sorted(all_scene_nums) if n not in action_scene_set]
        entries: list[dict[str, Any]] = [
            {
                "variant": "",
                "prop": "",
                "rig_mode": "subtle_human",
                "state": (
                    "Neutral composed standing/observing posture, BOTH hands completely empty "
                    "(wearing only signature outfit and worn accessories; zero hand-held props)."
                ),
                "scenes": neutral_scenes or sorted(all_scene_nums),
            }
        ]
        for grp in sorted(action_groups, key=lambda g: min(g["scenes"])):
            prop_name = grp["prop"]
            mot = "; ".join(grp["motivations"][:2])
            state_text = (
                f"Active prop action ({grp['rig_mode']}): holding ONLY '{prop_name}' "
                f"with natural two-hand posture (no extra props). "
                + (f"Action context: {mot}" if mot else "")
            ).strip()
            entries.append(
                {
                    "variant": grp["variant"],
                    "prop": prop_name,
                    "rig_mode": grp["rig_mode"],
                    "state": state_text,
                    "scenes": sorted(grp["scenes"]),
                }
            )
        result[name] = entries
    return result


def character_states_from_acting(
    acting: Mapping[str, Any],
    scenes: Sequence[Mapping[str, Any]],
    characters: Sequence[Mapping[str, Any]] = (),
) -> dict[str, list[dict[str, str]]]:
    """Gom **biến thể tư thế** của từng nhân vật từ chỉ đạo diễn xuất (D-151).

    Một nhân vật có thể xuất hiện ở nhiều scene với tình trạng khác nhau. Ta gom
    theo **khoá tình trạng** = (subject_type, rig_mode, motivation).

    **Khoá là tên trong ROSTER** (`characters`), không phải `subject` của LLM:
    đo thật 2026-12-18 (tập `b35a69a3`), LLM viết `subject` = "Người kể",
    "T.", "Narrator, T." — không khớp tên nhân vật trong project. Nếu khoá theo
    `subject` thì ra 18 "nhân vật" bịa ra (tốn credit vô ích) và bước ⑥ không
    gán được nhân vật nào.

    `subject` của LLM được map về roster bằng `infer_subject`; không khớp được
    ⇒ scene đó **không** gán biến thể nào (nhân vật không có trong project).

    Trả về: `{tên nhân vật trong roster: [{"key", "subject_type", "rig_mode",
    "motivation", "notes", "scenes"}]}`
    """
    by_number = {int(scene.get("number") or 0): scene for scene in scenes}
    variants: dict[str, dict[str, dict[str, Any]]] = {}

    for row in acting.get("scenes") or []:
        if not isinstance(row, Mapping):
            continue
        number = int(row.get("scene_number") or 0)
        scene = by_number.get(number)
        if scene is None:
            continue
        raw_subject = str(scene.get("subject") or "").strip()
        if not raw_subject:
            continue
        if characters:
            name = infer_subject(scene, characters)
            if not name:
                continue
        else:
            name = raw_subject
        subject_type = str(row.get("subject_type") or "").strip()
        rig_mode = str(row.get("rig_mode") or "").strip()
        motivation = str(row.get("motivation") or "").strip()
        notes = str(row.get("notes") or "").strip()
        key = "|".join((subject_type, rig_mode, motivation))
        bucket = variants.setdefault(name, {})
        entry = bucket.get(key)
        if entry is None:
            entry = {
                "key": key,
                "subject_type": subject_type,
                "rig_mode": rig_mode,
                "motivation": motivation,
                "notes": notes,
                "scenes": [],
            }
            bucket[key] = entry
        entry["scenes"].append(number)

    return {
        name: [dict(entry) for entry in sorted(bucket.values(), key=lambda e: min(e["scenes"]))]
        for name, bucket in variants.items()
    }


def plan_art_set_prompts(
    bridge: GeminiBridge,
    prompts: ModeCPrompts,
    *,
    title: str,
    characters: Sequence[Mapping[str, Any]],
    project_id: str = "",
    aspect_ratio: str = DEFAULT_ASPECT_RATIO,
    image_size: str = DEFAULT_IMAGE_SIZE,
    backgrounds: Sequence[Mapping[str, Any]] = (),
    character_states: Mapping[str, list[dict[str, Any]]] | None = None,
    scene_context: Sequence[Mapping[str, Any]] = (),
    context: Any = None,
    check_library: bool = True,
) -> list[dict[str, Any]]:
    """Lập kế hoạch + prompt cuối cùng cho bước ⑤ — **KHÔNG gọi Gemini sinh ảnh**.

    **100% prompt do LLM viết tự nhiên bằng tiếng Anh** (PO chốt 2026-12-18) —
    code KHÔNG bọc/ghép template cứng lên trên prompt LLM. Code chỉ:
    1. Lọc đúng nhân vật có mặt trong tập (không sinh nhân vật không xuất hiện).
    2. Validate từng prompt theo `config/rules/image_prompt.yaml` + `character_prompt.yaml`.
    3. Nếu prompt nào vi phạm luật ⇒ gọi LLM viết lại đúng mục lỗi (1 lượt repair),
       vẫn lỗi thì chặn (`ModeCContractError`, không đốt credit).
    """
    from .platform.config_loader import load_config
    from .validation import validate_image_prompt

    art = getattr(context, "art_direction", None)
    style_lock = str(getattr(art, "style_lock", "") or "").strip()
    rules = load_config().image_rules
    if not style_lock:
        style_lock = str(getattr(rules, "style_lock", "") or "").strip()

    by_number = {int(scene.get("number") or 0): scene for scene in scene_context}
    bg_targets: list[dict[str, str]] = []
    for item in backgrounds:
        label = str(item.get("label") or "").strip()
        if not label:
            continue
        scene_numbers = [int(n) for n in item.get("scene_numbers") or ()]
        descriptions = [
            str(by_number[n].get("visual_description") or "").strip()
            for n in scene_numbers
            if n in by_number and str(by_number[n].get("visual_description") or "").strip()
        ]
        place = str(item.get("hint") or "").strip()
        hint = " | ".join([part for part in (place, *descriptions[:2]) if part])
        bg_targets.append(
            {
                "label": label,
                "hint": hint,
                "scenes": ", ".join(str(n) for n in scene_numbers),
            }
        )

    active_characters = _active_characters_for_episode(
        characters, scene_context, character_states
    )
    char_targets: list[dict[str, str]] = []
    for character in active_characters:
        name = str(character.get("name") or "").strip()
        if not name:
            continue
        description = str(character.get("profile") or "").strip()
        variants = (character_states or {}).get(name) or []
        if variants and any("variant" in v for v in variants):
            for v in variants:
                v_slug = str(v.get("variant") or "").strip()
                label = f"{name}__{v_slug}" if v_slug else name
                state = str(v.get("state") or _variant_state(v) or "").strip()
                v_scenes = ", ".join(str(n) for n in (v.get("scenes") or ()))
                char_targets.append(
                    {
                        "label": label,
                        "description": description,
                        "state": state,
                        "variant": v_slug,
                        "scenes": v_scenes,
                    }
                )
        else:
            state = _variant_state(variants[0]) if variants else (
                "Neutral composed standing/observing posture, BOTH hands completely empty "
                "(wearing only signature outfit and worn accessories; zero hand-held props)."
            )
            char_targets.append(
                {
                    "label": name,
                    "description": description,
                    "state": state,
                    "variant": "",
                    "scenes": "",
                }
            )

    library: dict[str, Any] = {}
    if check_library and project_id:
        from .asset_library import list_library

        library = {
            entry.label.lower(): entry for entry in list_library(project_id, kind="background")
        }

    # Lời gọi 1: LLM viết prompt NỀN trọn vẹn (tiếng Anh, không có người).
    bg_prompts: dict[str, str] = {}
    if bg_targets:
        bg_system = _prompt_writing_system(rules.background_prompt_guide, style_lock=style_lock)
        bg_prompt = _prompt_writing_user(
            rules,
            targets=bg_targets,
            title=title,
            guide=rules.background_prompt_guide,
        )
        payload = bridge.generate_json(
            "make_art_set_background",
            bg_prompt,
            system_instruction=bg_system,
            schema=ART_SET_SCHEMA,
        )
        bg_prompts = prompts_by_label(payload)

    # Lời gọi 2: LLM viết prompt NHÂN VẬT trọn vẹn (tiếng Anh, bám profile riêng).
    char_prompts: dict[str, str] = {}
    if char_targets:
        char_system = _prompt_writing_system(rules.character_prompt_guide, style_lock=style_lock)
        char_prompt = _prompt_writing_user(
            rules,
            targets=char_targets,
            title=title,
            guide=rules.character_prompt_guide,
        )
        payload = bridge.generate_json(
            "make_art_set_character",
            char_prompt,
            system_instruction=char_system,
            schema=ART_SET_SCHEMA,
        )
        char_prompts = prompts_by_label(payload)

    plan: list[dict[str, Any]] = []
    failing: list[dict[str, Any]] = []
    for item in bg_targets + char_targets:
        kind = ASSET_KIND_BACKGROUND if item in bg_targets else ASSET_KIND_CHARACTER
        label = item["label"]
        base_label = label.split("__", 1)[0] if kind == ASSET_KIND_CHARACTER else label
        asset_key = scene_asset_key(kind, label)
        filename = asset_filename(kind, label)
        background = "transparent" if asset_background_is_transparent(kind) else "opaque"

        if kind == ASSET_KIND_BACKGROUND and library and project_id:
            from .asset_library import find_by_prompt_hint

            existing = find_by_prompt_hint(
                project_id, item.get("hint") or label, kind="background"
            )
            if existing is not None:
                plan.append(
                    {
                        "kind": kind,
                        "label": label,
                        "base_label": base_label,
                        "key": asset_key,
                        "filename": filename,
                        "prompt": existing.prompt,
                        "aspect_ratio": aspect_ratio,
                        "image_size": image_size,
                        "background": background,
                        "reused": True,
                        "library_path": str(existing.path),
                        "scenes": item.get("scenes", ""),
                        "hint": item.get("hint", ""),
                        "variant": item.get("variant", ""),
                    }
                )
                continue

        # Dùng NGUYÊN VĂN prompt LLM viết — KHÔNG bọc/ghép khung cứng bằng code.
        prompt = (
            bg_prompts.get(label.lower(), "").strip()
            if kind == ASSET_KIND_BACKGROUND
            else char_prompts.get(label.lower(), "").strip()
        )
        entry: dict[str, Any] = {
            "kind": kind,
            "label": label,
            "base_label": base_label,
            "key": asset_key,
            "filename": filename,
            "prompt": prompt,
            "aspect_ratio": aspect_ratio,
            "image_size": image_size,
            "background": background,
            "reused": False,
            "library_path": "",
            "scenes": item.get("scenes", ""),
            "hint": item.get("hint", ""),
            "variant": item.get("variant", ""),
        }
        plan.append(entry)
        errors = validate_image_prompt(prompt) if prompt else ["LLM returned an empty prompt."]
        if errors:
            failing.append(
                {
                    "kind": kind,
                    "label": label,
                    "prompt": prompt,
                    "errors": errors,
                    "hint": item.get("hint") or item.get("description") or "",
                }
            )

    # Nếu có prompt vi phạm luật ⇒ gọi LLM viết lại đúng những mục đó (1 lượt).
    if failing:
        repaired = _repair_invalid_art_prompts(
            bridge, rules=rules, style_lock=style_lock, failing=failing, title=title
        )
        for entry in plan:
            if entry.get("reused"):
                continue
            replacement = repaired.get(str(entry["label"]).lower(), "").strip()
            if replacement:
                entry["prompt"] = replacement

    # Kiểm tra cuối trước khi trả về — sai luật thì chặn, không đốt credit.
    for entry in plan:
        if entry.get("reused"):
            continue
        _validate_image_prompt(str(entry["prompt"]), label=str(entry["label"]))
    return plan


def make_art_set(
    bridge: GeminiBridge,
    prompts: ModeCPrompts,
    *,
    title: str,
    brand_bible: str,
    characters: Sequence[Mapping[str, Any]],
    assets_dir: Path,
    repository: Any = None,
    episode_id: str = "",
    project_id: str = "",
    image_model: str = "",
    aspect_ratio: str = DEFAULT_ASPECT_RATIO,
    image_size: str = DEFAULT_IMAGE_SIZE,
    backgrounds: Sequence[Mapping[str, Any]] = (),
    character_states: Mapping[str, list[dict[str, Any]]] | None = None,
    scene_context: Sequence[Mapping[str, Any]] = (),
    context: Any = None,
    prompt_plan: Sequence[Mapping[str, Any]] | None = None,
) -> list[dict[str, Any]]:
    """⑤ Sinh bộ ảnh của dự án: nhân vật (nền trong suốt) + nền (bốn cạnh kín).

    Ảnh được ghi vào `assets_dir` và ghi vào bảng `assets` (writer `upsert_asset`
    trước đây **chết** — bảng có DDL nhưng 0 row; D-137).

    Khi truyền `prompt_plan` (từ `plan_art_set_prompts` sau khi PO duyệt), hàm
    gửi **đúng prompt đã duyệt** tới Gemini mà không gọi lại LLM text.
    """
    if prompt_plan is not None:
        planned = [dict(entry) for entry in prompt_plan]
    else:
        planned = plan_art_set_prompts(
            bridge,
            prompts,
            title=title,
            characters=characters,
            project_id=project_id,
            aspect_ratio=aspect_ratio,
            image_size=image_size,
            backgrounds=backgrounds,
            character_states=character_states,
            scene_context=scene_context,
            context=context,
            check_library=repository is not None and bool(project_id),
        )

    # ── Sinh ảnh (hoặc copy từ thư viện) ───────────────────────────────────
    created: list[dict[str, Any]] = []
    for entry in planned:
        kind = str(entry.get("kind") or ASSET_KIND_BACKGROUND)
        label = str(entry.get("label") or "").strip()
        if not label:
            continue
        base_label = str(
            entry.get("base_label")
            or (label.split("__", 1)[0] if kind == ASSET_KIND_CHARACTER else label)
        )
        asset_key = str(entry.get("key") or scene_asset_key(kind, label))
        filename = str(entry.get("filename") or asset_filename(kind, label))
        prompt = str(entry.get("prompt") or "").strip()

        if entry.get("reused") and entry.get("library_path"):
            existing_path = Path(str(entry["library_path"]))
            local_path = assets_dir / filename
            local_path.parent.mkdir(parents=True, exist_ok=True)
            if existing_path.is_file() and existing_path.resolve() != local_path.resolve():
                shutil.copy2(existing_path, local_path)
            reused_record: dict[str, Any] = {
                "kind": kind,
                "label": label,
                "prompt": prompt,
                "path": str(local_path),
                "filename": filename,
                "key": asset_key,
                "reused": True,
            }
            if repository is not None and episode_id:
                saved = repository.upsert_asset(
                    episode_id,
                    kind=kind,
                    label=base_label,
                    path=str(local_path),
                    prompt=prompt,
                    status="ready",
                    metadata={
                        "asset_key": asset_key,
                        "variant": entry.get("variant", ""),
                        "source": "library",
                        "library_path": str(existing_path),
                    },
                )
                reused_record["id"] = saved.get("id", "")
            created.append(reused_record)
            continue

        target_path = assets_dir / filename
        if target_path.is_file() and target_path.stat().st_size > 0:
            existing_record: dict[str, Any] = {
                "kind": kind,
                "label": label,
                "prompt": prompt,
                "path": str(target_path),
                "filename": filename,
                "key": asset_key,
                "reused": True,
            }
            if repository is not None and episode_id:
                saved = repository.upsert_asset(
                    episode_id,
                    kind=kind,
                    label=label,
                    path=str(target_path),
                    prompt=prompt,
                    status="ready",
                    metadata={
                        "asset_key": asset_key,
                        "base_label": base_label,
                        "variant": entry.get("variant", ""),
                        "source": "gemini_cached",
                        "model": image_model,
                    },
                )
                existing_record["id"] = saved.get("id", "")
            created.append(existing_record)
            continue

        _validate_image_prompt(prompt, label=label)
        background = str(
            entry.get("background")
            or ("transparent" if asset_background_is_transparent(kind) else "opaque")
        )
        data = bridge.generate_image(
            "make_art_set",
            prompt,
            model=image_model,
            aspect_ratio=str(entry.get("aspect_ratio") or aspect_ratio),
            image_size=str(entry.get("image_size") or image_size),
            background=background,
        )
        path = write_png(target_path, data)
        record: dict[str, Any] = {
            "kind": kind,
            "label": label,
            "prompt": prompt,
            "path": str(path),
            "filename": filename,
            "key": asset_key,
        }
        if repository is not None and episode_id:
            saved = repository.upsert_asset(
                episode_id,
                kind=kind,
                label=label,
                path=str(path),
                prompt=prompt,
                status="ready",
                metadata={
                    "asset_key": asset_key,
                    "base_label": base_label,
                    "variant": entry.get("variant", ""),
                    "source": "gemini",
                    "model": image_model,
                },
            )
            record["id"] = saved.get("id", "")
        if project_id:
            from .asset_library import save_to_library

            try:
                lib_entry = save_to_library(
                    project_id,
                    kind=kind,
                    label=label,
                    image_path=path,
                    prompt=prompt,
                    source_episode_id=episode_id,
                )
                record["library_key"] = lib_entry.key
            except (OSError, ValueError):
                pass
        created.append(record)
    return created


# ---------------------------------------------------------------------------
# ⑥ make_scene_specs
# ---------------------------------------------------------------------------


def build_scene_assets(
    scene: Mapping[str, Any],
    *,
    backgrounds: Sequence[Mapping[str, Any]] = (),
    asset_paths: Mapping[str, str] | None = None,
    characters: Sequence[Mapping[str, Any]] = (),
    character_variants: Mapping[str, Sequence[Mapping[str, Any]]] | None = None,
    acting_row: Mapping[str, Any] | None = None,
) -> dict[str, str]:
    """Chọn asset cho 1 scene — **bằng CODE**, không nhờ LLM (D-153).

    Đây là thay đổi quan trọng nhất của bước ⑥. Lần chạy thật 2026-12-17
    (`8c9eff4a`) hỏng vì LLM trả **mô tả văn xuôi** thay vì khoá asset
    ("Toàn cảnh rừng Appalachia xanh thẫm…") ⇒ "scene spec thiếu layer bắt
    buộc ['character']". Mode B đã publish không dính vì **code** tự gán
    (`bg_06_keeper_desk.png` dùng 15 lần cho 136 scene).

    - **Nền**: scene thuộc cụm nền nào (`cluster_backgrounds()`) thì lấy nền
      đó. Cụm nền không còn trong danh sách ⇒ nền đầu tiên có sẵn.
    - **Nhân vật**: `scene["subject"]` → ảnh nhân vật tương ứng. Nếu project
      có roster, `subject` của LLM được **map về roster** (`infer_subject`) —
      LLM hay viết "Người kể"/"T." chứ không phải tên trong project.
    - **Scene không có nhân vật** ⇒ không gán `character` (template 2.5D chấp
      nhận thiếu — đã kiểm chứng bằng `mode_b_contract.validate_template`).

    Chỉ trả về khoá **có thật** trong `asset_paths` ⇒ không bao giờ gán khoá
    ma (khoá không tồn tại ⇒ HyperFrames không tìm được file ⇒ render fail).
    """
    available = dict(asset_paths or {})
    if not available:
        return {}

    chosen: dict[str, str] = {}

    # ── Nền: theo cụm nền ────────────────────────────────────────────────
    number = int(scene.get("number") or 0)
    background_key = ""
    for cluster in backgrounds:
        scene_numbers = {int(n) for n in cluster.get("scene_numbers") or ()}
        if number in scene_numbers:
            background_key = scene_asset_key(ASSET_KIND_BACKGROUND, str(cluster.get("label") or ""))
            break
    if background_key not in available:
        # Không khớp cụm nào (hoặc cụm không có ảnh) ⇒ nền nền có sẵn đầu tiên.
        fallback = next(
            (key for key in available if key.startswith(f"{ASSET_KIND_BACKGROUND}_")),
            "",
        )
        background_key = fallback
    if background_key:
        chosen["background"] = background_key

    # ── Nhân vật: tối đa 2 nhân vật (chính + phụ, ưu tiên biến thể hành động) ─
    def _resolve_char_key(char_name: str) -> str:
        base_key = scene_asset_key(ASSET_KIND_CHARACTER, char_name)
        variant_key = ""
        for entry in (character_variants or {}).get(char_name) or ():
            v_slug = str(entry.get("variant") or "").strip()
            if not v_slug:
                continue
            v_scenes = {int(n) for n in (entry.get("scenes") or ())}
            if number in v_scenes:
                candidate_key = scene_asset_key(ASSET_KIND_CHARACTER, f"{char_name}__{v_slug}")
                if candidate_key in available:
                    variant_key = candidate_key
                    break
                # Nếu bước ④ chạy lại tạo slug gần giống (vd `flashlight` vs `steel_flashlight`),
                # khớp theo độ trùng token với các biến thể đã có sẵn của cùng nhân vật.
                v_tokens = {t for t in v_slug.split("_") if len(t) >= 3}
                prefix = f"{base_key}_"
                best_key, best_score = "", 0
                for key in available:
                    if not key.startswith(prefix):
                        continue
                    k_tokens = {t for t in key[len(prefix) :].split("_") if len(t) >= 3}
                    score = len(v_tokens & k_tokens)
                    if score > best_score:
                        best_key, best_score = key, score
                if best_key:
                    variant_key = best_key
                    break
        character_key = variant_key or base_key
        if character_key in available:
            return character_key
        folded = _fold(char_name)
        for key in available:
            if not key.startswith(f"{ASSET_KIND_CHARACTER}_"):
                continue
            candidate = _fold(key[len(ASSET_KIND_CHARACTER) :].replace("_", " "))
            if candidate and candidate in folded:
                return key
        return ""

    subject_raw = str(scene.get("subject") or "").strip()
    matched_subjects: list[str] = []
    if subject_raw and characters:
        matched_subjects = infer_subjects(scene, characters, max_subjects=2)
    elif subject_raw:
        matched_subjects = [subject_raw]

    resolved_keys: list[str] = []
    for char_name in matched_subjects:
        key = _resolve_char_key(char_name)
        if key and key not in resolved_keys:
            resolved_keys.append(key)
    if resolved_keys:
        chosen["character"] = resolved_keys[0]
    if len(resolved_keys) >= 2:
        chosen["character_secondary"] = resolved_keys[1]

    # Nếu bước ④ chỉ đạo cảnh thực thể (`uncanny_horror_rig` / `entity`) và dàn cast
    # có sẵn sprite `role == "entity"`, đảm bảo thực thể thật sự xuất hiện trên khung hình!
    if acting_row and characters:
        a_rig = str(acting_row.get("rig_mode") or "").strip().lower()
        a_subj = str(acting_row.get("subject_type") or "").strip().lower()
        if a_rig == "uncanny_horror_rig" or a_subj == "entity":
            entity_key = ""
            for char in characters:
                if str(char.get("role") or "").strip().lower() == "entity":
                    cand = _resolve_char_key(str(char.get("name") or "").strip())
                    if cand:
                        entity_key = cand
                        break
            if entity_key and entity_key not in chosen.values():
                if "character" not in chosen:
                    chosen["character"] = entity_key
                else:
                    chosen["character_secondary"] = entity_key
    return chosen


def make_scene_specs(
    bridge: GeminiBridge,
    prompts: ModeCPrompts,
    *,
    scene: Mapping[str, Any],
    asset_paths: Mapping[str, str],
    templates: Sequence[str],
    duration_seconds: float,
    context: Any = None,
    backgrounds: Sequence[Mapping[str, Any]] = (),
    characters: Sequence[Mapping[str, Any]] = (),
) -> dict[str, Any]:
    """⑥ Sinh 1 scene spec cho template 2.5D của 1 scene.

    **Code chọn asset, LLM chỉ trang trí** (D-153). `assets` trong spec là
    **khoá asset** (`background_bg_01_ham`), không phải đường dẫn —
    `mode_b._resolve_asset_path` cần đường dẫn tương đối so với
    `assets_root` nên Mode C ghi đường dẫn tương đối khi ghép spec.

    LLM vẫn được hỏi (để chọn biến thể nhân vật mà template cần, vd
    `character_open`/`character_blink`), nhưng:
    - khoá LLM trả về **phải nằm trong** `asset_paths` — sai thì bỏ qua;
    - `assets` cuối cùng do **code** ghi đè (`build_scene_assets`);
    - `duration_seconds` do **code** quyết định (không tin LLM — cùng nguyên
      tắc `pace_scenes` ở bước ③).

    ⇒ LLM **không thể** làm hỏng tập (đây là điều làm lần chạy trước hỏng).
    """
    available = "\n".join(f"- {name} → {path}" for name, path in asset_paths.items())
    system = (
        context.system_for("make_scene_specs")
        if context is not None
        else prompts.system("make_scene_specs")
    )
    payload = bridge.generate_json(
        "make_scene_specs",
        prompts.render(
            "make_scene_specs",
            scene_number=scene.get("number"),
            narration=scene.get("narration", ""),
            visual_description=scene.get("visual_description", ""),
            shot=scene.get("shot", "") or scene.get("shot_type", ""),
            available_assets=available or "- chưa có",
            templates=", ".join(templates) or DEFAULT_SCENE_TEMPLATE,
        ),
        system_instruction=system,
        schema=SCENE_SPEC_SCHEMA,
    )
    raw_specs = payload.get("specs")
    if not isinstance(raw_specs, list) or not raw_specs:
        raise ModeCContractError("make_scene_specs returned no specs.")
    raw = raw_specs[0]
    if not isinstance(raw, Mapping):
        raise ModeCContractError("make_scene_specs returned a malformed spec.")

    # ── Asset: CODE quyết định (D-153) ──────────────────────────────────
    # LLM được chọn khoá **phụ** (character_open/blink…) nhưng chỉ khi khoá
    # đó **có thật** trong `asset_paths`. Lớp `background`/`character` do
    # `build_scene_assets` gán ⇒ không bao giờ thiếu, không bao giờ sai.
    chosen = build_scene_assets(
        scene,
        backgrounds=backgrounds,
        asset_paths=asset_paths,
        characters=characters,
    )
    llm_assets = raw.get("assets")
    if isinstance(llm_assets, Mapping):
        for layer, key in llm_assets.items():
            layer_name = str(layer)
            value = str(key).strip()
            if not value or value not in asset_paths:
                continue  # khoá không có thật (hoặc LLM viết mô tả) ⇒ bỏ qua
            if layer_name in REQUIRED_LAYERS:
                continue  # lớp bắt buộc: code đã gán
            chosen.setdefault(layer_name, value)

    spec: dict[str, Any] = {
        "scene_number": int(scene.get("number") or 1),
        # Template: **code** quyết định (PO chốt 2026-12-18: giữ 1 template cho
        # cả tập ⇒ mọi scene cùng một ngôn ngữ hình ảnh). LLM chọn template
        # khác sẽ hỏng render: `talking_character_v1` cần `character_open` +
        # `character_blink` mà Mode C **không** sinh (chỉ 1 ảnh/nhân vật).
        "template": DEFAULT_SCENE_TEMPLATE,
        "duration_seconds": round(max(1.0, float(duration_seconds)), 3),
        "assets": chosen,
        "variables": _scene_variables(raw.get("variables"), scene),
    }
    return spec


def build_scene_spec_direct(
    scene: Mapping[str, Any],
    *,
    backgrounds: Sequence[Mapping[str, Any]] = (),
    asset_paths: Mapping[str, str] | None = None,
    characters: Sequence[Mapping[str, Any]] = (),
    acting_row: Mapping[str, Any] | None = None,
    character_variants: Mapping[str, Sequence[Mapping[str, Any]]] | None = None,
    duration_seconds: float = 5.0,
    prev_background_key: str = "",
) -> dict[str, Any]:
    """⑥ Dựng scene spec **trực tiếp bằng code** (0 LLM call — <50ms cho cả tập)
    và **tuân thủ đầy đủ chỉ đạo diễn xuất bước ④** (PO 2026-12-18).

    Đọc đủ `rig_mode`, `subject_type`, `camera_motion`, `tension_level`,
    `active_joints`, `motions`, `template_hint` từ `acting_row` để điều khiển:
    - Nền/camera (mặc định `static` đứng yên; chống giật lùi khi trùng nền liên tiếp),
    - Diễn xuất nhân vật / thực thể (`subtle_human`, `purposeful_prop_action`, `uncanny_horror_rig`),
    - Hiệu ứng đèn pin quét (`flashlight_sweep`) và độ căng thẳng (`dread`/`climax`).
    """
    scene_number = int(scene.get("number") or scene.get("scene_number") or 1)
    chosen = build_scene_assets(
        scene,
        backgrounds=backgrounds,
        asset_paths=asset_paths or {},
        characters=characters,
        character_variants=character_variants,
        acting_row=acting_row,
    )
    variables = _framing_variables(
        scene,
        acting_row=acting_row,
        scene_number=scene_number,
        chosen_assets=chosen,
        characters=characters,
        prev_background_key=prev_background_key,
    )
    return {
        "scene_number": scene_number,
        "template": DEFAULT_SCENE_TEMPLATE,
        "duration_seconds": round(max(1.0, float(duration_seconds)), 3),
        "assets": chosen,
        "variables": variables,
    }


def _entity_asset_keys(characters: Sequence[Mapping[str, Any]]) -> set[str]:
    """Tập khoá asset thuộc các thực thể (`role == 'entity'` hoặc tên chỉ thực thể)."""
    keys: set[str] = set()
    for char in characters:
        name = str(char.get("name") or "").strip()
        if not name:
            continue
        role = str(char.get("role") or "").strip().lower()
        folded_name = _fold(name)
        is_entity = role == "entity" or any(
            tok in folded_name
            for tok in ("entity", "ghost", "monster", "creature", "shadow", "stalker", "apparition", "wraith")
        )
        if is_entity:
            keys.add(scene_asset_key(ASSET_KIND_CHARACTER, name))
    return keys


def _resolve_acting_directives(
    scene: Mapping[str, Any],
    *,
    acting_row: Mapping[str, Any] | None = None,
    chosen_assets: Mapping[str, str] | None = None,
    characters: Sequence[Mapping[str, Any]] = (),
    prev_background_key: str = "",
) -> dict[str, str]:
    """Dịch đầy đủ chỉ đạo diễn xuất bước ④ thành biến CSS/data cho `comic_scene_v2.html`.

    Tuân thủ D-96 (không hardcode từ khoá nội dung trong code): chỉ đọc các trường
    cấu trúc từ `acting_row` (`camera_motion`, `tension_level`, `rig_mode`,
    `subject_type`, `active_joints`) và thuật ngữ quay phim thuần tuý trong `template_hint`.
    """
    row = acting_row or {}
    assets = chosen_assets or {}
    rig_mode = str(row.get("rig_mode") or "").strip().lower()
    if not rig_mode:
        rig_mode = "subtle_human" if assets.get("character") else "none"
    subject_type = str(row.get("subject_type") or "").strip().lower()
    joints = {str(j).strip().lower() for j in (row.get("active_joints") or ()) if str(j).strip()}
    hint_folded = _fold(str(row.get("template_hint") or ""))

    # ── Xác định lớp thực thể (`primary` | `secondary` | `none`) ─────────
    entity_keys = _entity_asset_keys(characters)
    primary_key = str(assets.get("character") or "")
    secondary_key = str(assets.get("character_secondary") or "")
    if primary_key and primary_key in entity_keys:
        entity_layer = "primary"
    elif secondary_key and secondary_key in entity_keys:
        entity_layer = "secondary"
    else:
        entity_layer = "none"

    # ── Mức độ căng thẳng (`calm` | `uneasy` | `dread` | `climax`) ───────
    tension = str(row.get("tension_level") or "").strip().lower()
    if tension not in {"calm", "uneasy", "dread", "climax"}:
        if rig_mode == "uncanny_horror_rig" or subject_type == "entity":
            tension = "dread"
        elif rig_mode == "purposeful_prop_action":
            tension = "uneasy"
        else:
            tension = "calm"

    # ── Hiệu ứng ánh sáng / bầu không khí (`fx_mode`) ────────────────────
    wants_flashlight_sweep = "prop_beam" in joints or (
        "flashlight" in hint_folded
        and any(tok in hint_folded for tok in ("sweep", "pov", "intersecting"))
    )
    if wants_flashlight_sweep:
        fx_mode = "flashlight_sweep"
    elif tension == "climax":
        fx_mode = "climax_strobe"
    elif rig_mode == "uncanny_horror_rig" or tension == "dread":
        fx_mode = "dread_pulse"
    else:
        fx_mode = "ambient"

    # ── Chuyển động nền / camera (`camera_motion`) ───────────────────────
    # Mặc định `static` (đứng yên) — chỉ chuyển động khi chỉ đạo yêu cầu,
    # và KHÔNG bao giờ zoom/drift lặp lại khi trùng nền liền kề (tránh giật lùi!).
    curr_bg = str(assets.get("background") or "")
    same_bg = bool(prev_background_key and curr_bg and prev_background_key == curr_bg)

    camera_motion = str(row.get("camera_motion") or "").strip().lower()
    if camera_motion not in {"static", "slow_drift", "slow_push", "handheld_shake", "jolt"}:
        if rig_mode == "uncanny_horror_rig" or subject_type == "entity":
            camera_motion = "jolt" if (wants_flashlight_sweep or "full_body_warp" in joints) else "handheld_shake"
        elif tension == "climax":
            camera_motion = "handheld_shake"
        elif any(tok in hint_folded for tok in ("handheld", "shake")):
            camera_motion = "handheld_shake"
        elif any(tok in hint_folded for tok in ("static", "tinh", "giu khung", "minimal")):
            camera_motion = "static"
        elif any(tok in hint_folded for tok in ("push in", "push-in", "tien vao")):
            camera_motion = "slow_push"
        elif any(tok in hint_folded for tok in ("tracking", "montage", "aerial", "pan")):
            camera_motion = "slow_drift"
        else:
            camera_motion = "static"

    if same_bg and camera_motion in {"slow_push", "slow_drift"}:
        camera_motion = "static"

    return {
        "camera_motion": camera_motion,
        "rig_mode": rig_mode,
        "fx_mode": fx_mode,
        "tension_level": tension,
        "entity_layer": entity_layer,
    }


def _framing_variables(
    scene: Mapping[str, Any],
    *,
    acting_row: Mapping[str, Any] | None = None,
    scene_number: int = 1,
    chosen_assets: Mapping[str, str] | None = None,
    characters: Sequence[Mapping[str, Any]] = (),
    prev_background_key: str = "",
) -> dict[str, str]:
    """Suy ra toàn bộ biến CSS & chỉ đạo diễn xuất từ `shot_type` + `acting_row`."""
    shot = _fold(str(scene.get("shot_type") or scene.get("shot") or ""))
    env_folded = _fold(str(scene.get("environment") or ""))

    # Tỉ lệ nhân vật +35% với công thức bù `offset_y` đảm bảo khoảng thoáng đầu >= 8.5%
    # (không bao giờ bị cắt chỏm tóc ở mép trên trên ảnh 16:9 PNG).
    if any(token in shot for token in ("extreme close", "close up", "closeup", "can canh")):
        height_pct = 128
        align = "center"
        base_offset_pct = 24
    elif any(token in shot for token in ("medium close", "trung can")):
        height_pct = 116
        align = "flex-start" if scene_number % 2 == 0 else "flex-end"
        base_offset_pct = 17
    elif any(token in shot for token in ("wide", "establishing", "long", "toan canh")):
        height_pct = 98
        align = "flex-end" if scene_number % 2 == 0 else "flex-start"
        base_offset_pct = 4
    else:
        height_pct = 108
        align = ("flex-end", "flex-start", "center")[scene_number % 3]
        base_offset_pct = 11

    directives = _resolve_acting_directives(
        scene,
        acting_row=acting_row,
        chosen_assets=chosen_assets,
        characters=characters,
        prev_background_key=prev_background_key,
    )
    # Chỉ giảm opacity khi CHÍNH nhân vật chính là thực thể; không làm mờ người thật!
    opacity = "0.90" if directives["entity_layer"] == "primary" else "0.97"
    secondary_align = "flex-start" if align != "flex-start" else "flex-end"
    # Nội thất xe hơi: nâng tỉ lệ bán thân để nhân vật ngồi tự nhiên phía trên taplo.
    in_car = any(tok in env_folded for tok in ("inside car", "car interior", "trong xe"))
    if in_car:
        height_pct = max(height_pct, 126)
        base_offset_pct = 24
    secondary_height_pct = 120 if in_car else 104

    return {
        "char_height": f"{height_pct}%",
        "char_align": align,
        "char_opacity": opacity,
        "char_offset_y": f"{base_offset_pct}%",
        "char_secondary_height": f"{secondary_height_pct}%",
        "char_secondary_align": secondary_align,
        "char_secondary_opacity": "0.94",
        **directives,
    }


def _scene_variables(
    variables: Any,
    scene: Mapping[str, Any],
) -> dict[str, Any]:
    """Biến template — LLM gợi ý, **code bù** giá trị thiếu (D-153).

    `comic_scene_v2.html` cần `char_height` / `char_align` / `char_opacity` và
    các biến chỉ đạo diễn xuất (`camera_motion`, `rig_mode`, `fx_mode`,
    `tension_level`, `entity_layer`, `char_offset_y`).
    """
    result: dict[str, Any] = {}
    if isinstance(variables, Mapping):
        for key, value in variables.items():
            if value not in (None, ""):
                result[str(key)] = value
    result.setdefault("char_height", "92%")
    result.setdefault("char_align", "flex-end")
    result.setdefault("char_opacity", "0.97")
    result.setdefault("char_offset_y", "0%")
    result.setdefault("camera_motion", "static")
    result.setdefault("rig_mode", "subtle_human")
    result.setdefault("fx_mode", "ambient")
    result.setdefault("tension_level", "calm")
    result.setdefault("entity_layer", "none")
    return result


# ---------------------------------------------------------------------------
# ⑦ render_clips
# ---------------------------------------------------------------------------


def render_clips(
    *,
    scenes: Sequence[Mapping[str, Any]],
    specs: Mapping[int, Mapping[str, Any]],
    starting_frames: Mapping[int, str],
    output_dir: Path,
    assets_root: Path,
    asset_paths: Mapping[str, str] | None = None,
    renderer: Callable[..., Any] | None = None,
) -> list[dict[str, Any]]:
    """⑦ Render clip từng scene bằng HyperFrames — **không** gọi LLM.

    Tái dùng `mode_b.render_clip` + `mode_b.resolve_template`; giống Mode B, clip
    tối đa 10s (D-73) và thiếu spec ⇒ chặn chứ không đoán.
    """
    from .mode_b import render_clip as default_render
    from .mode_b import resolve_template

    render = renderer or default_render
    resolved_asset_map = dict(asset_paths or {})
    clips: list[dict[str, Any]] = []
    missing: dict[int, str] = {}
    for scene in scenes:
        number = int(scene["number"])
        if number not in specs:
            missing[number] = "no scene spec"
    if missing:
        raise ModeCAssetError(f"Mode C render thiếu scene spec cho scene {sorted(missing)}.")

    for scene in scenes:
        number = int(scene["number"])
        video_path = output_dir / "clips" / f"scene-{number:03d}.mp4"
        if video_path.is_file() and video_path.stat().st_size > 0:
            clips.append({"scene_number": number, "path": str(video_path), "reused": True})
            continue

        raw_spec = specs[number]
        inner = raw_spec.get("spec") if isinstance(raw_spec.get("spec"), Mapping) else raw_spec
        spec = dict(inner)
        if not spec.get("template") and raw_spec.get("template"):
            spec["template"] = str(raw_spec["template"])
        spec.setdefault("scene_number", number)
        if "duration_seconds" not in spec and scene.get("target_duration_seconds"):
            spec["duration_seconds"] = float(scene["target_duration_seconds"])

        # Giải khoá asset (`background_bg_01_ham` → đường dẫn file PNG thật)
        # trước khi đưa cho Mode B / HyperFrames.
        assets_map = dict(spec.get("assets") or {})
        if resolved_asset_map:
            assets_map = {
                layer: resolved_asset_map.get(str(ref), str(ref))
                for layer, ref in assets_map.items()
            }

        # Mode B ưu tiên starting frame làm nền; Mode C thay bằng asset nền đã sinh.
        frame_path = starting_frames.get(number)
        if frame_path:
            assets_map.setdefault("background", frame_path)
        if assets_map:
            spec["assets"] = assets_map

        template_ref = str(spec.get("template") or DEFAULT_SCENE_TEMPLATE)
        template_html = resolve_template(template_ref)
        result = render(spec, template_html, video_path, assets_root=assets_root)
        clips.append(
            {
                "scene_number": number,
                "path": str(result.output_path),
                "duration_seconds": float(getattr(result, "duration_seconds", 0.0)),
                "template": template_ref,
                "warnings": list(getattr(result, "warnings", ()) or ()),
            }
        )
    return clips


# ---------------------------------------------------------------------------
# ⑧ assemble
# ---------------------------------------------------------------------------


def build_edl(
    bridge: GeminiBridge,
    prompts: ModeCPrompts,
    *,
    scenes: Sequence[Mapping[str, Any]],
    source_durations: Mapping[int, float],
    target_durations: Mapping[int, float],
) -> list[dict[str, Any]]:
    """⑧ Lập edit decision list bằng LLM, rồi **chặn trong contract**.

    LLM chỉ được chọn *cắt trong* clip; code giữ luật: không vượt thời lượng
    nguồn, không vượt thời lượng mục tiêu, mọi scene có mặt đúng một lần.
    """
    rows = [
        {
            "scene_number": int(scene["number"]),
            "source_duration_seconds": round(float(source_durations.get(int(scene["number"]), 0.0)), 3),
            "target_duration_seconds": round(float(target_durations.get(int(scene["number"]), 5.0)), 3),
            "narration": scene.get("narration"),
        }
        for scene in scenes
    ]
    payload = bridge.generate_json(
        "make_edl",
        prompts.render("make_edl", scenes=json.dumps(rows, ensure_ascii=False)),
        system_instruction=prompts.system("make_edl"),
        schema=EDL_SCHEMA,
    )
    raw_edl = payload.get("edl")
    if not isinstance(raw_edl, list) or not raw_edl:
        raise ModeCContractError("make_edl returned an empty EDL.")

    plan: list[dict[str, Any]] = []
    for raw in raw_edl:
        if not isinstance(raw, Mapping):
            continue
        try:
            number = int(raw.get("scene_number"))
        except (TypeError, ValueError):
            continue
        source = float(source_durations.get(number, 0.0))
        target = float(target_durations.get(number, 5.0))
        start = max(0.0, float(raw.get("start_seconds") or 0.0))
        end = float(raw.get("end_seconds") or source)
        end = min(end, source) if source > 0 else end
        if end <= start:
            end = source if source > start else start + max(0.5, target)
        rate = float(raw.get("playback_rate") or 1.0)
        rate = max(0.5, min(1.7, rate))
        # Rendered duration = (end - start) / rate ⇒ nằm trong target.
        if source > 0 and (end - start) / rate > target:
            end = start + target * rate
        plan.append(
            {
                "scene_number": number,
                "start_seconds": round(start, 3),
                "end_seconds": round(end, 3),
                "playback_rate": rate,
                "transition": "cut",
            }
        )

    # Bảo đảm mọi scene có mặt đúng 1 lần theo đúng thứ tự (tránh LLM cắt cụt).
    by_number: dict[int, dict[str, Any]] = {}
    for item in plan:
        by_number.setdefault(int(item["scene_number"]), item)
    ordered: list[dict[str, Any]] = []
    for scene in scenes:
        number = int(scene["number"])
        if number in by_number:
            ordered.append(by_number[number])
            continue
        source = float(source_durations.get(number, 0.0))
        target = float(target_durations.get(number, 5.0))
        end = min(source, target) if source > 0 else max(0.5, target)
        ordered.append(
            {
                "scene_number": number,
                "start_seconds": 0.0,
                "end_seconds": round(max(0.5, end), 3),
                "playback_rate": 1.0,
                "transition": "cut",
            }
        )
    return ordered


def assemble_final(
    *,
    plan: Sequence[Mapping[str, Any]],
    clips: Mapping[int, str],
    output_dir: Path,
    ffmpeg_path: str | None = None,
) -> Path:
    """Ghép master từ các clip theo EDL (không LLM).

    Dùng file concat (`assemble_concat.txt`) với đường dẫn **absolute POSIX**
    (`path.resolve().as_posix()`, AGENTS §6) để tránh `[WinError 206]` trên
    Windows khi tập có 100–300 scene và tránh mở 100+ decoder song song gây OOM.
    """
    from .jobs import clip_duration_seconds

    ffmpeg = ffmpeg_path or shutil.which("ffmpeg")
    if not ffmpeg:
        raise RuntimeError("FFmpeg is required for final assembly but was not found on PATH")

    inputs = [Path(clips[int(item["scene_number"])]) for item in plan]
    if not inputs:
        raise ValueError("Mode C assemble has no clips to join.")
    for clip in inputs:
        if not clip.is_file():
            raise ValueError(f"Mode C assemble is missing a clip: {clip}")

    output_dir.mkdir(parents=True, exist_ok=True)
    edited_dir = output_dir / "edited_clips"
    concat_entries: list[Path] = []
    any_reencoded = False

    for index, (item, clip) in enumerate(zip(plan, inputs), start=1):
        start = max(0.0, float(item.get("start_seconds") or 0.0))
        end = float(item.get("end_seconds") or 0.0)
        rate = float(item.get("playback_rate") or 1.0)
        try:
            src_dur = clip_duration_seconds(clip)
        except Exception:
            src_dur = 0.0
        needs_edit = (
            start > 0.02
            or abs(rate - 1.0) > 0.02
            or (src_dur > 0.0 and end > 0.0 and end < src_dur - 0.1)
        )
        if not needs_edit:
            concat_entries.append(clip)
            continue

        edited_dir.mkdir(parents=True, exist_ok=True)
        part_path = edited_dir / f"part-{index:04d}.mp4"
        duration = max(0.25, end - start) if end > start else max(0.25, src_dur - start)
        vf = f"setpts=(PTS-STARTPTS)/{rate:.4f}" if abs(rate - 1.0) > 0.02 else "null"
        trim_cmd = [
            ffmpeg,
            "-y",
            "-ss",
            f"{start:.3f}",
            "-t",
            f"{duration:.3f}",
            "-i",
            str(clip),
            "-vf",
            vf,
            "-an",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            str(part_path),
        ]
        res = subprocess.run(trim_cmd, capture_output=True, text=True, timeout=300)
        if res.returncode != 0 or not part_path.is_file():
            raise RuntimeError(f"FFmpeg clip edit failed for scene {item['scene_number']}: {res.stderr[-600:]}")
        concat_entries.append(part_path)
        any_reencoded = True

    concat_file = output_dir / "assemble_concat.txt"
    concat_lines = [
        f"file '{path.resolve().as_posix().replace(chr(39), chr(39) + chr(92) + chr(39) + chr(39))}'"
        for path in concat_entries
    ]
    concat_file.write_text("\n".join(concat_lines) + "\n", encoding="utf-8")

    final_video = output_dir / "final_no_voiceover.mp4"
    video_args = (
        ["-c:v", "libx264", "-pix_fmt", "yuv420p"]
        if any_reencoded
        else ["-c:v", "copy"]
    )
    command = [
        ffmpeg,
        "-y",
        "-f",
        "concat",
        "-safe",
        "0",
        "-i",
        str(concat_file),
        *video_args,
        "-an",
        "-movflags",
        "+faststart",
        str(final_video),
    ]
    completed = subprocess.run(command, capture_output=True, text=True, timeout=1800)
    if completed.returncode != 0 or not final_video.is_file():
        raise RuntimeError(f"FFmpeg assembly failed: {completed.stderr[-1000:]}")
    return final_video


__all__ = [
    "DEFAULT_ASPECT_RATIO",
    "DEFAULT_IMAGE_SIZE",
    "DEFAULT_SCENE_TEMPLATE",
    "ModeCAssetError",
    "assemble_final",
    "beats_text",
    "build_edl",
    "build_scene_spec_direct",
    "character_action_variants",
    "direct_acting",
    "extract_beats",
    "extract_episode_cast",
    "infer_subjects",
    "load_mode_c_prompts",
    "make_art_set",
    "make_scene_specs",
    "plan_art_set_prompts",
    "render_clips",
    "write_script",
]
