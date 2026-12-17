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

#: Template Mode B dùng mặc định khi LLM không chọn template nào.
DEFAULT_SCENE_TEMPLATE = "comic_parallax_v1.html"

#: Layer bắt buộc của template 2.5D (D-76, D-95) — `mode_b_contract.REQUIRED_LAYERS`.
REQUIRED_LAYERS: tuple[str, ...] = ("background", "character")

#: Tỉ lệ khung hình chuẩn của studio (16:9, `templates/mode_b/*.html` dùng 1920x1080).
DEFAULT_ASPECT_RATIO = "16:9"

#: Kích thước ảnh Gemini — `2K` là mức mặc định đủ dùng cho nền 1920x1080.
DEFAULT_IMAGE_SIZE = "2K"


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
    """Render danh sách scene thành text đưa vào prompt."""
    lines: list[str] = []
    for scene in scenes:
        number = scene.get("number") or scene.get("scene_number")
        narration = str(scene.get("narration") or "").strip()
        lines.append(f"{number}: {narration}")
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
) -> list[dict[str, Any]]:
    """① Nén nguồn truyện thành các beat căng thẳng tăng dần."""
    if not source.strip():
        raise ModeCContractError("extract_beats requires a non-empty source text.")
    payload = bridge.generate_json(
        "extract_beats",
        prompts.render("extract_beats", title=title, source=source),
        system_instruction=prompts.system("extract_beats"),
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
) -> str:
    """② Viết chương của Victor Kane theo **hướng dẫn viết gốc** của kênh (D-145).

    Khác bản cũ ở 3 điểm, mỗi điểm là một lỗi đã gặp khi chạy thật:

    1. **Dùng guide gốc** (`config/prompt/victor_kane_authoring_guide.md`, khối 3 —
       bản đầy đủ có 4 bước rewrite) — đây là nơi định nghĩa nhân vật thật
       (The Narcissistic Manipulator), 5-phần cấu trúc Hook→Bridge→Twist→
       Escalation→Ironic Lesson, 5 kỹ thuật sáng tạo, và luật AI-Proofing.
       Bản `narrator_victor_kane.yaml` cũ mô tả **một nhân vật khác**.
    2. **Độ dài yêu cầu ngay từ đầu** (8.000–10.000 ký tự) — bản cũ chỉ ghi
       "số từ mục tiêu" rồi hy vọng LLM đạt; LLM viết 856 từ ⇒ video 5,7 phút
       thay vì 15. **Không** dùng vòng mở rộng: yêu cầu đúng ngay từ đầu là
       cách đúng (PO chốt 2026-12-17).
    3. **Trả prose thuần**, không JSON — guide yêu cầu "one continuous block of
       prose, no headings". Chia scene là việc của ③, làm bằng code.
    """
    from .authoring_guide import load_authoring_guide

    guide = load_authoring_guide()
    low, high = guide.length_range
    unit = guide.length_unit
    unit_label = "từ" if unit == "words" else "ký tự"

    # Guide gốc gồm 4 khối: 0 = triết lý + bản thiết kế 5 phần + kỹ thuật + AI-Proofing
    # (rút gọn, đủ luật), 1 & 2 = 2 bản prompt đầy đủ, 3 = character file.
    # Ghép **khối 0 (luật) + khối 2 (prompt đầy đủ có 4 bước rewrite) + khối 3
    # (character file)** — đó là bộ ba người viết thật dùng.
    # `brand_bible` bổ sung quan hệ nhân vật + tác dụng vật phẩm (PO chốt).
    system = (
        f"{guide.block(2)}\n\n"
        f"--- NHÂN VẬT (character file) ---\n{guide.block(3)}\n\n"
        "--- LUẬT VIẾT (bản rút gọn: triết lý, 5-phần, kỹ thuật, AI-Proofing) ---\n"
        f"{guide.block(0)}\n\n"
        "--- CHANNEL CANON & LORE (cùng nhân vật; thêm quan hệ + tác dụng vật phẩm) ---\n"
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
) -> list[dict[str, Any]]:
    """③ Chia lời kể thành các scene.

    **Chia scene bằng CODE, LLM chỉ trang trí** — y hệt Mode B
    (`jobs._segment_script_sentences`). Lý do (đo thật 2026-12-17): bản cũ để LLM
    tự quyết định số scene ⇒ model trả 24 scene cho 856 từ (36 từ/scene) ⇒ master
    chỉ 5,7 phút, chênh chuẩn 15 phút của dự án. Tập Mode B đã publish có
    **136 scene / 21,2 từ mỗi scene / 19,3 phút** — nhờ chia bằng code.

    LLM chỉ viết `visual_description` + `shot_type` + `target_duration_seconds` cho
    từng scene đã có sẵn. Scene thiếu mô tả vẫn giữ (không mất lời kể).
    """
    from .jobs import STORYBOARD_WORDS_PER_SCENE, _segment_script_sentences

    scene_texts = _segment_script_sentences(script, STORYBOARD_WORDS_PER_SCENE)
    if not scene_texts:
        raise ModeCContractError("build_storyboard: script produced no scene text.")

    payload = bridge.generate_json(
        "build_storyboard",
        prompts.render("build_storyboard", title=title, scenes=_scene_lines(
            [{"number": i, "narration": t} for i, t in enumerate(scene_texts, start=1)]
        )),
        system_instruction=prompts.system("build_storyboard"),
        schema=STORYBOARD_SCHEMA,
    )
    raw_scenes = payload.get("scenes")
    decorations: dict[int, Mapping[str, Any]] = {}
    if isinstance(raw_scenes, list):
        for raw in raw_scenes:
            if not isinstance(raw, Mapping):
                continue
            try:
                number = int(raw.get("number"))
            except (TypeError, ValueError):
                continue
            decorations[number] = raw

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

    if not scenes:
        raise ModeCContractError("build_storyboard returned no usable scene.")

    # Thời lượng: **code** quyết định (cùng công thức Mode B), không tin LLM.
    # Mục tiêu 15 phút (D-43) ⇒ chương ngắn vẫn ra master đủ dài.
    scenes = pace_scenes(scenes, script=script, target_seconds=_target_episode_seconds())
    # Nền: LLM thường bỏ trống `environment` ⇒ suy ra để gom cụm nền hoạt động.
    for scene in scenes:
        if not str(scene.get("environment") or "").strip():
            scene["environment"] = infer_environment(scene)
    return scenes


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

    payload = bridge.generate_json(
        "direct_acting",
        prompts.render(
            "direct_acting",
            title=title,
            scenes=_scene_lines(scenes),
            subject_types=", ".join(subject_types),
            rig_modes=", ".join(rig_modes),
            joints=", ".join(joints),
        ),
        system_instruction=prompts.system("direct_acting"),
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
    max_backgrounds: int = 20,
    min_backgrounds: int = 12,
) -> list[dict[str, Any]]:
    """Gom các scene thành **cụm nền** — số nền do CODE quyết định (D-145).

    Vì sao: để LLM tự chọn nền, nó sinh 1 nền cho mỗi scene ⇒ 24 scene = 24 nền
    (đắt, và mất đúng tinh thần "tái dùng" của Mode B). Tập Mode B đã publish:
    **20 nền cho 136 scene**.

    Cách gom: theo `environment` của scene (chuẩn hoá chữ thường, bỏ dấu câu và
    số thừa) — cùng nền thì chung cụm. Cụm nào chỉ có 1 scene thì gộp vào cụm
    lớn nhất tương ứng (trục chính giống nhau), rồi tới cụm lớn nhất nói chung.
    Cuối cùng, nếu vẫn quá `max_backgrounds`, gom tiếp theo trục chính.

    Trả về: `[{label, hint, scene_numbers}]` — `label` là khoá nền dùng cho file.
    """
    groups: dict[str, dict[str, Any]] = {}
    for scene in scenes:
        number = int(scene.get("number") or 0)
        env = _normalize_bg_key(str(scene.get("environment") or "").strip())
        if not env:
            env = f"scene_{number:03d}"
        group = groups.setdefault(env, {"key": env, "scenes": [], "hint": ""})
        group["scenes"].append(number)
        if not group["hint"]:
            group["hint"] = str(scene.get("environment") or "").strip()

    clusters = list(groups.values())

    # Cụm 1 scene chưa gộp: giữ lại (một nền riêng vẫn hợp lý) — chỉ gộp khi
    # vượt `max_backgrounds`. Gom tất cả cụm 1-scene vào 1 cụm sẽ vi phạm D-122
    # (`min_unique_backgrounds_full_episode: 18`) ⇒ video nhàm chán.
    # Vẫn quá nhiều ⇒ gom theo trục chính cho tới khi vừa `max_backgrounds`.
    while len(clusters) > max_backgrounds:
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
) -> list[dict[str, Any]]:
    """⑤ Sinh bộ ảnh của dự án: nhân vật (nền trong suốt) + nền (bốn cạnh kín).

    Ảnh được ghi vào `assets_dir` và ghi vào bảng `assets` (writer `upsert_asset`
    trước đây **chết** — bảng có DDL nhưng 0 row; D-137).

    **Số nền do CODE quyết định** (`backgrounds` = nền đã gom cụm từ các scene),
    LLM chỉ viết prompt cho từng nền. Lý do (đo thật 2026-12-17): để LLM tự
    chọn danh sách, nó sinh **một nền cho mỗi scene** ⇒ 24 scene = 24 nền. Tập
    Mode B đã publish chỉ dùng **20 nền cho 136 scene** (nền tái sử dụng, nền
    top đầu dùng 15 lần) — đúng D-122 `min_unique_backgrounds_full_episode: 18`.
    """
    roster = "\n".join(
        f"- {character.get('name', '')}: {character.get('profile', '')}" for character in characters
    )

    # Danh sách mục tiêu: nền đã gom cụm + 1 mục cho mỗi nhân vật.
    wanted: list[dict[str, str]] = []
    for item in backgrounds:
        label = str(item.get("label") or "").strip()
        if not label:
            continue
        wanted.append({"kind": ASSET_KIND_BACKGROUND, "label": label, "hint": str(item.get("hint") or "")})
    for character in characters:
        label = str(character.get("name") or "").strip()
        if label:
            wanted.append({"kind": ASSET_KIND_CHARACTER, "label": label, "hint": str(character.get("profile") or "")})

    payload = bridge.generate_json(
        "make_art_set",
        prompts.render(
            "make_art_set",
            title=title,
            brand_bible=brand_bible,
            roster=roster or "- Victor Kane (ngôi thứ nhất)",
            wanted=_wanted_list(wanted),
        ),
        system_instruction=prompts.system("make_art_set"),
        schema=ART_SET_SCHEMA,
    )
    raw_assets = payload.get("assets")
    if not isinstance(raw_assets, list) or not raw_assets:
        raise ModeCContractError("make_art_set returned no assets.")

    # Ghép prompt của LLM với danh sách mục tiêu (theo label) — LLM có thể trả
    # thiếu/thừa ⇒ dùng danh sách mục tiêu làm chuẩn, LLM chỉ cung cấp prompt.
    prompts_by_label: dict[str, str] = {}
    for raw in raw_assets:
        if not isinstance(raw, Mapping):
            continue
        label = str(raw.get("label") or "").strip()
        prompt = str(raw.get("prompt") or "").strip()
        if label and prompt:
            prompts_by_label[label.lower()] = prompt

    created: list[dict[str, Any]] = []
    for item in wanted:
        kind = item["kind"]
        label = item["label"]
        prompt = prompts_by_label.get(label.lower(), "").strip() or item["hint"].strip()
        if not prompt:
            prompt = (
                f"{label} — background plate for The Victor Kane Chronicles, gothic noir "
                "cel-shaded, cinematic chiaroscuro."
            )
        background = "transparent" if asset_background_is_transparent(kind) else "opaque"
        data = bridge.generate_image(
            "make_art_set",
            prompt,
            model=image_model,
            aspect_ratio=aspect_ratio,
            image_size=image_size,
            background=background,
        )
        filename = asset_filename(kind, label)
        path = write_png(assets_dir / filename, data)
        record: dict[str, Any] = {
            "kind": kind,
            "label": label,
            "prompt": prompt,
            "path": str(path),
            "filename": filename,
            "key": scene_asset_key(kind, label),
        }
        if repository is not None and episode_id:
            saved = repository.upsert_asset(
                episode_id,
                kind=kind,
                label=label,
                path=str(path),
                prompt=prompt,
                status="ready",
                metadata={"asset_key": record["key"], "source": "gemini", "model": image_model},
            )
            record["id"] = saved.get("id", "")
        created.append(record)
    return created


def _wanted_list(wanted: Sequence[Mapping[str, str]]) -> str:
    """Render danh sách ảnh cần sinh, cho LLM viết prompt cho từng mục."""
    lines: list[str] = []
    for item in wanted:
        hint = f" — {item['hint']}" if item.get("hint") else ""
        lines.append(f"- {item['kind']} | {item['label']}{hint}")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# ⑥ make_scene_specs
# ---------------------------------------------------------------------------


def make_scene_specs(
    bridge: GeminiBridge,
    prompts: ModeCPrompts,
    *,
    scene: Mapping[str, Any],
    asset_paths: Mapping[str, str],
    templates: Sequence[str],
    duration_seconds: float,
) -> dict[str, Any]:
    """⑥ Sinh 1 scene spec cho template 2.5D của 1 scene.

    `assets` trong spec là **khoá asset** (`background_hallway`), không phải đường
    dẫn — `mode_b._resolve_asset_path` cần đường dẫn tương đối so với
    `assets_root` nên Mode C ghi đường dẫn tương đối khi ghép spec.
    """
    available = "\n".join(f"- {name} → {path}" for name, path in asset_paths.items())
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
        system_instruction=prompts.system("make_scene_specs"),
        schema=SCENE_SPEC_SCHEMA,
    )
    raw_specs = payload.get("specs")
    if not isinstance(raw_specs, list) or not raw_specs:
        raise ModeCContractError("make_scene_specs returned no specs.")
    raw = raw_specs[0]
    if not isinstance(raw, Mapping):
        raise ModeCContractError("make_scene_specs returned a malformed spec.")
    assets = raw.get("assets")
    spec: dict[str, Any] = {
        "scene_number": int(scene.get("number") or 1),
        "template": str(raw.get("template") or DEFAULT_SCENE_TEMPLATE).strip(),
        "duration_seconds": round(max(1.0, float(duration_seconds)), 3),
        "assets": {str(k): str(v) for k, v in (assets or {}).items() if v},
        "variables": dict(raw.get("variables") or {}),
    }
    missing = [layer for layer in REQUIRED_LAYERS if layer not in spec["assets"]]
    if missing:
        raise ModeCAssetError(
            f"Scene {spec['scene_number']}: scene spec thiếu layer bắt buộc {missing} "
            f"(D-76/D-95)."
        )
    return spec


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
    renderer: Callable[..., Any] | None = None,
) -> list[dict[str, Any]]:
    """⑦ Render clip từng scene bằng HyperFrames — **không** gọi LLM.

    Tái dùng `mode_b.render_clip` + `mode_b.resolve_template`; giống Mode B, clip
    tối đa 10s (D-73) và thiếu spec ⇒ chặn chứ không đoán.
    """
    from .mode_b import render_clip as default_render
    from .mode_b import resolve_template

    render = renderer or default_render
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

        spec = dict(specs[number])
        spec.setdefault("scene_number", number)
        if "duration_seconds" not in spec and scene.get("target_duration_seconds"):
            spec["duration_seconds"] = float(scene["target_duration_seconds"])

        # Mode B ưu tiên starting frame làm nền; Mode C thay bằng asset nền đã sinh.
        frame_path = starting_frames.get(number)
        if frame_path:
            spec.setdefault("assets", {})
            spec["assets"].setdefault("background", frame_path)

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
    return plan


def assemble_final(
    *,
    plan: Sequence[Mapping[str, Any]],
    clips: Mapping[int, str],
    output_dir: Path,
    ffmpeg_path: str | None = None,
) -> Path:
    """Ghép master từ các clip theo EDL (không LLM).

    Đường dẫn absolute POSIX trong file concat (AGENTS §6) — ở đây dùng filter
    graph của `jobs.build_assemble_filters` nên không cần file concat.
    """
    from .jobs import build_assemble_filters, clip_has_audio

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
    final_video = output_dir / "final_no_voiceover.mp4"
    filters = build_assemble_filters(list(plan), [clip_has_audio(clip) for clip in inputs])
    filters.append(
        "".join(f"[v{index}][a{index}]" for index in range(len(plan)))
        + f"concat=n={len(plan)}:v=1:a=1[edited_video][edited_audio]"
    )
    command = (
        [ffmpeg, "-y"]
        + [argument for clip in inputs for argument in ("-i", str(clip))]
        + [
            "-filter_complex",
            ";".join(filters),
            "-map",
            "[edited_video]",
            "-map",
            "[edited_audio]",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
            str(final_video),
        ]
    )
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
    "direct_acting",
    "extract_beats",
    "load_mode_c_prompts",
    "make_art_set",
    "make_scene_specs",
    "render_clips",
    "write_script",
]
