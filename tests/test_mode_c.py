"""TDD tests cho Mode C — code + LLM gọi Gemini API trực tiếp (D-129…D-142).

Bao phủ 4 tầng:
1. Adapter `gemini` — 2 hợp đồng HTTP (text JSON theo schema + ảnh base64).
2. `GeminiBridge` — gọi + ghi trace + chuyển lỗi thành block resume được.
3. Pipeline 8 bước — mỗi bước ghi 1 artifact + 1 trace.
4. Tích hợp `JobRunner` / `EpisodeProductionService` — Mode C đi trọn đường.
"""

from __future__ import annotations

import base64
import json
from pathlib import Path
from typing import Any

import pytest

from app.domain import EpisodeStatus
from app.jobs import JobRunner
from app.mode_c import (
    ASSET_KIND_BACKGROUND,
    ASSET_KIND_CHARACTER,
    GeminiBridge,
    ModeCBlocked,
    ModeCContractError,
    SCRIPT_SCHEMA,
    asset_background_is_transparent,
    asset_filename,
    asset_key_map,
    ascii_slug,
    load_mode_c_prompts,
    normalize_asset_kind,
    scene_asset_key,
)
from app.mode_c_pipeline import (
    DEFAULT_SCENE_TEMPLATE,
    ModeCAssetError,
    assemble_final,
    beats_text,
    build_edl,
    build_scene_assets,
    build_storyboard,
    direct_acting,
    extract_beats,
    infer_subject,
    make_art_set,
    make_scene_specs,
    render_clips,
    write_script,
)
from app.platform.contracts import ProviderBadOutput, ProviderQuotaExceeded, ProviderUnavailable
from app.production import EpisodeProductionService
from app.repository import StudioRepository


# ---------------------------------------------------------------------------
# Fake adapter — không bao giờ gọi network.
# ---------------------------------------------------------------------------


class _FakeGeminiAdapter:
    """Adapter Gemini giả: trả về payload định sẵn theo từng lời gọi."""

    kind = "gemini"

    def __init__(self, responses: list[Any] | None = None, *, error: Exception | None = None) -> None:
        self.text_model = "gemini-test-text"
        self.image_model = "gemini-test-image"
        self.responses = list(responses or [])
        self.error = error
        self.calls: list[dict[str, Any]] = []

    def _next(self, step: str) -> Any:
        if self.error is not None:
            raise self.error
        if not self.responses:
            raise AssertionError(f"fake Gemini has no response left for {step}")
        return self.responses.pop(0)

    def generate_json(self, prompt, *, system_instruction="", schema=None, model=""):
        self.calls.append({"kind": "json", "prompt": prompt, "system": system_instruction, "schema": schema})
        payload = self._next("json")
        return (
            payload,
            {"candidates": [{"content": {"parts": [{"text": json.dumps(payload)}]}}]},
            model or self.text_model,
        )

    def generate_text(self, prompt, *, system_instruction="", model=""):
        self.calls.append({"kind": "text", "prompt": prompt, "system": system_instruction})
        payload = self._next("text")
        return payload, {"candidates": [{"content": {"parts": [{"text": payload}]}}]}, model or self.text_model

    def generate_image(self, prompt, *, model="", aspect_ratio="1:1", image_size="1K", background="transparent"):
        self.calls.append({"kind": "image", "prompt": prompt, "aspect_ratio": aspect_ratio, "background": background})
        payload = self._next("image")
        if isinstance(payload, Exception):
            raise payload
        return payload, {"steps": []}, model or self.image_model


class _RecordingRepository:
    """Repository giả chỉ ghi lại trace — đủ cho test bridge."""

    def __init__(self) -> None:
        self.traces: list[dict[str, Any]] = []

    def record_llm_call(self, episode_id: str, **kwargs: Any) -> dict[str, Any]:
        self.traces.append({"episode_id": episode_id, **kwargs})
        return self.traces[-1]


@pytest.fixture
def repo(tmp_path: Path) -> StudioRepository:
    return StudioRepository(tmp_path / "studio.db")


# ---------------------------------------------------------------------------
# 1. Adapter `gemini`
# ---------------------------------------------------------------------------


class _StubResponse:
    def __init__(self, payload: bytes) -> None:
        self._payload = payload

    def read(self) -> bytes:
        return self._payload

    def __enter__(self) -> "_StubResponse":
        return self

    def __exit__(self, *args: Any) -> None:
        return None


def test_gemini_adapter_parses_json_response(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import gemini as gemini_module

    payload = {
        "steps": [
            {"type": "thought", "signature": "x"},
            {
                "type": "model_output",
                "content": [{"type": "text", "text": json.dumps({"script": "hello"})}],
            },
        ]
    }
    monkeypatch.setattr(
        gemini_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps(payload).encode("utf-8"),
    )
    adapter = gemini_module.GeminiAdapter(
        "gemini", text_model="gemini-3.8-flash", auth={"type": "header", "name": "x-goog-api-key", "value": "k"}
    )
    parsed, raw, used_model = adapter.generate_json("p", schema={"type": "OBJECT"})
    assert parsed == {"script": "hello"}
    assert raw == payload
    assert used_model == "gemini-3.8-flash"


def test_gemini_adapter_rejects_non_json_text(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import gemini as gemini_module

    payload = {"steps": [{"type": "model_output", "content": [{"type": "text", "text": "not json"}]}]}
    monkeypatch.setattr(
        gemini_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps(payload).encode("utf-8"),
    )
    adapter = gemini_module.GeminiAdapter("gemini", text_model="m")
    with pytest.raises(ProviderBadOutput):
        adapter.generate_json("p")


def test_gemini_adapter_reads_image_base64(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import gemini as gemini_module

    png_bytes = b"\x89PNG\r\n\x1a\nfake"
    payload = {
        "steps": [
            {
                "type": "model_output",
                "content": [{"type": "image", "data": base64.b64encode(png_bytes).decode("ascii")}],
            }
        ]
    }
    monkeypatch.setattr(
        gemini_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps(payload).encode("utf-8"),
    )
    adapter = gemini_module.GeminiAdapter("gemini", image_model="gemini-nano-banana-3")
    data, raw, used_model = adapter.generate_image("p")
    assert data == png_bytes
    assert raw == payload
    assert used_model == "gemini-nano-banana-3"


def test_gemini_adapter_reports_missing_image_envelope(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import gemini as gemini_module

    monkeypatch.setattr(
        gemini_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps({"steps": []}).encode("utf-8"),
    )
    adapter = gemini_module.GeminiAdapter("gemini", image_model="m")
    with pytest.raises(ProviderBadOutput):
        adapter.generate_image("p")


def test_gemini_adapter_is_registered_as_adapter_kind() -> None:
    from app.platform.adapters import ADAPTER_CLASSES

    assert "gemini" in ADAPTER_CLASSES


def test_gemini_adapter_kwargs_carry_declared_models() -> None:
    from app.platform.adapters.base import adapter_kwargs

    kwargs = adapter_kwargs(
        "gemini",
        "gemini",
        {
            "base_url": "https://example.test",
            "text_model": "t",
            "image_model": "i",
            "auth": {"type": "header", "name": "x-goog-api-key", "value": "k"},
        },
    )
    assert kwargs["text_model"] == "t"
    assert kwargs["image_model"] == "i"
    assert kwargs["base_url"] == "https://example.test"


# ---------------------------------------------------------------------------
# 2. GeminiBridge — trace + lỗi
# ---------------------------------------------------------------------------


def test_bridge_records_request_and_response() -> None:
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter([{"script": "text"}])
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1", project_id="pr-1", text_adapter=adapter)

    result = bridge.generate_json("write_script", "prompt", schema=SCRIPT_SCHEMA)

    assert result == {"script": "text"}
    assert len(recorder.traces) == 1
    trace = recorder.traces[0]
    assert trace["step"] == "write_script"
    assert trace["provider"] == "gemini"
    assert trace["modality"] == "text"
    assert trace["error"] == ""
    assert trace["parsed"] == {"script": "text"}
    assert trace["request"]["prompt"] == "prompt"
    assert trace["request"]["schema"] == SCRIPT_SCHEMA
    assert trace["response"]["candidates"][0]["content"]["parts"][0]["text"]


def test_bridge_records_error_and_raises_resumable_block() -> None:
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter(error=ProviderQuotaExceeded("429 hết quota", provider_id="gemini"))
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1", text_adapter=adapter)

    with pytest.raises(ModeCBlocked) as caught:
        bridge.generate_json("write_script", "prompt", schema=SCRIPT_SCHEMA)

    assert caught.value.blocked_reason == "gemini_quota"
    assert len(recorder.traces) == 1
    assert recorder.traces[0]["error"]
    assert recorder.traces[0]["response"] is None


def test_bridge_records_image_trace_with_modality() -> None:
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter([b"\x89PNG\r\n\x1a\nfake"])
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1", text_adapter=adapter)

    data = bridge.generate_image("make_art_set", "prompt", background="transparent")

    assert data.startswith(b"\x89PNG")
    assert recorder.traces[0]["modality"] == "image"
    assert recorder.traces[0]["request"]["response_format"]["mime_type"] == "image/png"
    assert recorder.traces[0]["request"]["response_format"]["image_size"] == "1K"


def test_mode_c_default_image_size_is_1k_for_cost() -> None:
    """PO chốt 2026-12-21: nano-banana-3 chỉ sinh ảnh 1K cho rẻ, không 2K."""
    from app import mode_c_pipeline

    assert mode_c_pipeline.DEFAULT_IMAGE_SIZE == "1K"


def test_bridge_without_tracer_still_works() -> None:
    adapter = _FakeGeminiAdapter([{"script": "x"}])
    bridge = GeminiBridge(adapter, repository=object(), episode_id="ep-1", text_adapter=adapter)
    assert bridge.generate_json("write_script", "p") == {"script": "x"}


# ---------------------------------------------------------------------------
# 3. Prompt config (D-96 — luật là dữ liệu)
# ---------------------------------------------------------------------------


def test_mode_c_prompts_load_all_eight_steps() -> None:
    prompts = load_mode_c_prompts()
    assert set(prompts.steps) >= {
        "extract_beats",
        "write_script",
        "build_storyboard",
        "direct_acting",
        "make_art_set",
        "make_scene_specs",
        "make_edl",
    }
    assert prompts.common_system


def test_mode_c_prompt_render_reports_missing_placeholder() -> None:
    prompts = load_mode_c_prompts()
    with pytest.raises(KeyError):
        prompts.render("write_script", title="t")


# ---------------------------------------------------------------------------
# 4. Pipeline — từng bước
# ---------------------------------------------------------------------------


def test_extract_beats_returns_beats() -> None:
    adapter = _FakeGeminiAdapter([{"beats": [{"beat": "cánh cửa mở", "tension": 1.0}]}])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    beats = extract_beats(bridge, load_mode_c_prompts(), title="T", source="SRC")
    assert beats == [{"beat": "cánh cửa mở", "tension": 1.0}]


def test_extract_beats_rejects_empty_source() -> None:
    adapter = _FakeGeminiAdapter()
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    with pytest.raises(ModeCContractError):
        extract_beats(bridge, load_mode_c_prompts(), title="T", source="   ")


def test_extract_beats_rejects_empty_beats_list() -> None:
    adapter = _FakeGeminiAdapter([{"beats": []}])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    with pytest.raises(ModeCContractError):
        extract_beats(bridge, load_mode_c_prompts(), title="T", source="SRC")


def test_write_script_returns_prose() -> None:
    """Bước ② trả PROSE (guide gốc yêu cầu 1 khối văn bản), không phải JSON."""
    adapter = _FakeGeminiAdapter(["Victor bước vào."])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    script = write_script(bridge, load_mode_c_prompts(), title="T", brand_bible="B", beats=[{"beat": "a"}])
    assert script == "Victor bước vào."


def test_write_script_uses_the_original_authoring_guide() -> None:
    """Bước ② phải nối HƯỚNG DẪN GỐC của kênh vào system instruction."""
    adapter = _FakeGeminiAdapter(["prose"])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    write_script(bridge, load_mode_c_prompts(), title="T", brand_bible="B", beats=[])
    system = adapter.calls[0]["system"]
    # Dấu hiệu của guide gốc: cấu trúc 5 phần + luật AI-Proofing + độ dài.
    assert "Hook" in system or "HOOK" in system
    assert "Ironic Lesson" in system or "IRONIC" in system.upper()
    assert "AI-Proofing" in system or "AI-Proofed" in system


def test_write_script_rejects_empty_script() -> None:
    adapter = _FakeGeminiAdapter(["   "])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    with pytest.raises(ModeCContractError):
        write_script(bridge, load_mode_c_prompts(), title="T", brand_bible="", beats=[])


def test_build_storyboard_splits_by_code_not_by_llm() -> None:
    """Số scene do CODE quyết định (như Mode B), LLM chỉ trang trí.

    Lý do (đo thật 2026-12-17): để LLM tự chia, model trả 24 scene cho 856 từ
    ⇒ master 5,7 phút thay vì 15. Tập Mode B đã publish: 136 scene / 19,3 phút.
    """
    script = ". ".join(f"Câu {i} đủ dài để tách riêng thành một scene" for i in range(12))
    adapter = _FakeGeminiAdapter([{"scenes": [{"number": 1, "visual_description": "v1", "shot_type": "wide"}]}])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    scenes = build_storyboard(bridge, load_mode_c_prompts(), title="T", script=script)

    # Số scene = số đoạn code cắt ra, KHÔNG phải số LLM trả về.
    from app.jobs import _segment_script_sentences

    expected = len(_segment_script_sentences(script, 16))
    assert len(scenes) == expected
    assert expected > 1
    assert [scene["number"] for scene in scenes] == list(range(1, expected + 1))
    # LLM trang trí scene nào thì scene đó có mô tả; scene còn lại giữ lời kể.
    assert scenes[0]["visual_description"] == "v1"
    assert scenes[0]["shot_type"] == "wide"
    assert scenes[0]["narration"]
    assert scenes[1]["narration"]


def test_build_storyboard_batches_scene_decoration() -> None:
    """Bước ③ chia **lô** — 9Router tự dừng sau ~24 scene (D-154).

    Đo thật 2026-12-18 (86 scene): 1 lời gọi trả `finish_reason: "stop"` sau
    24 scene ⇒ 62 scene không có mô tả hình ⇒ ra nền trống.
    """
    from app.mode_c_pipeline import STORYBOARD_BATCH_SIZE
    from app.jobs import _segment_script_sentences

    # 45 scene ⇒ 3 lô (20 + 20 + 5).
    script = ". ".join(f"Câu {i} đủ dài để tách riêng thành một scene riêng" for i in range(120))
    expected = len(_segment_script_sentences(script, 16))
    assert expected >= 41, f"cần ≥41 scene để có 3 lô, có {expected}"

    batches = [
        {
            "scenes": [
                {"number": n, "visual_description": f"v{n}"}
                for n in range(start, min(start + STORYBOARD_BATCH_SIZE, expected + 1))
            ]
        }
        for start in range(1, expected + 1, STORYBOARD_BATCH_SIZE)
    ]
    adapter = _FakeGeminiAdapter(batches)
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    scenes = build_storyboard(bridge, load_mode_c_prompts(), title="T", script=script)

    assert len(adapter.calls) == len(batches), "phải chia lô, không gộp 1 lời gọi"
    # Mọi scene đều có mô tả hình (trước đây 62/86 scene trống).
    described = [s for s in scenes if s["visual_description"]]
    assert len(described) == len(scenes)


def test_build_storyboard_keeps_narration_when_llm_omits_it() -> None:
    """LLM không trả `narration` ⇒ lấy lời kể do code cắt (không mất lời)."""
    script = "Câu một đủ dài. Câu hai cũng đủ dài để là một scene riêng."
    adapter = _FakeGeminiAdapter([{"scenes": [{"number": 1, "visual_description": "v"}]}])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    scenes = build_storyboard(bridge, load_mode_c_prompts(), title="T", script=script)
    assert scenes[0]["narration"]
    assert scenes[0]["visual_description"] == "v"


def test_build_storyboard_rejects_empty_script() -> None:
    adapter = _FakeGeminiAdapter([{"scenes": []}])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    with pytest.raises(ModeCContractError):
        build_storyboard(bridge, load_mode_c_prompts(), title="T", script="   ")


def test_direct_acting_validates_against_policy() -> None:
    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "nhẹ nhàng",
                "scenes": [
                    {
                        "scene_number": 1,
                        "subject_type": "human",
                        "rig_mode": "none",
                        "motivation": "",
                    }
                ],
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    assert result["summary"] == "nhẹ nhàng"
    assert result["scenes"][0]["rig_mode"] == "none"


def test_direct_acting_normalizes_unknown_rig_mode_instead_of_failing() -> None:
    """Rig mode lạ ⇒ chuẩn hoá về `none` (mất 4 phút lời gọi để fail là lãng phí)."""
    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "",
                "scenes": [
                    {
                        "scene_number": 1,
                        "subject_type": "human",
                        "rig_mode": "khong_ton_tai",
                    }
                ],
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    assert result["scenes"][0]["rig_mode"] == "none"


def test_direct_acting_fills_default_joints_instead_of_failing() -> None:
    """LLM bỏ trống `active_joints` ⇒ code gán joint mặc định của rig (D-154).

    Đo thật 2026-12-18: scene 14 chỉ có `subject_type` + `rig_mode` ⇒
    validate fail ⇒ vứt cả lời gọi 5 phút.
    """
    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "",
                "scenes": [
                    {
                        "scene_number": 14,
                        "subject_type": "prop_pov",
                        "rig_mode": "purposeful_prop_action",
                    }
                ],
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 14}])
    scene = result["scenes"][0]
    assert scene["rig_mode"] == "purposeful_prop_action"
    assert scene["active_joints"], "rig cần joint để animate ⇒ phải có joint"


def test_direct_acting_batched_covers_every_scene() -> None:
    """Chia lô: 45 scene / lô 20 ⇒ 3 lời gọi, **giữ đủ** scene (D-154)."""
    from app.mode_c_pipeline import direct_acting_batched

    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "",
                "scenes": [{"scene_number": n, "subject_type": "human", "rig_mode": "none"} for n in range(1, 21)],
            },
            {
                "summary": "",
                "scenes": [{"scene_number": n, "subject_type": "human", "rig_mode": "none"} for n in range(21, 41)],
            },
            {
                "summary": "",
                "scenes": [{"scene_number": n, "subject_type": "human", "rig_mode": "none"} for n in range(41, 46)],
            },
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting_batched(
        bridge,
        load_mode_c_prompts(),
        title="T",
        scenes=[{"number": n} for n in range(1, 46)],
        batch_size=20,
    )
    numbers = [int(s["scene_number"]) for s in result["scenes"]]
    assert numbers == list(range(1, 46))


def test_direct_acting_batched_fills_scenes_the_llm_skipped() -> None:
    """LLM không trả scene nào đó ⇒ code điền chỉ đạo tối thiểu (D-154).

    Scene không được chỉ đạo ⇒ không có `rig_mode` ⇒ bước ⑥ không biết dựng
    thế nào ⇒ scene hỏng. Validate của `acting_direction` **không** bắt
    được (nó chỉ kiểm tra scene có mặt, không kiểm tra scene thiếu).
    """
    from app.mode_c_pipeline import direct_acting_batched

    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "",
                # Chỉ trả về scene 1 — bỏ sót 2 và 3.
                "scenes": [{"scene_number": 1, "subject_type": "human", "rig_mode": "none"}],
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting_batched(
        bridge,
        load_mode_c_prompts(),
        title="T",
        scenes=[{"number": n} for n in (1, 2, 3)],
        batch_size=20,
    )
    numbers = [int(s["scene_number"]) for s in result["scenes"]]
    assert numbers == [1, 2, 3]
    assert all(s.get("rig_mode") for s in result["scenes"])


def _context_with_art_direction(repo: StudioRepository, project_id: str) -> Any:
    """ContextPack thật cho project — art direction lấy từ project hoặc mặc định."""
    from app.context_pack import build_context_pack

    return build_context_pack(project_id=project_id, repository=repo, title="T")


def test_make_art_set_writes_images_and_records_assets(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src")
    adapter = _FakeGeminiAdapter(
        [
            b"\x89PNG\r\n\x1a\none",
            b"\x89PNG\r\n\x1a\ntwo",
        ]
    )
    _valid_bg = (
        "16:9 empty wet tunnel interior under cold chiaroscuro lighting in charcoal and slate blue deep shadow. "
        "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework, painterly cel shading, "
        "cinematic chiaroscuro, volumetric haze."
    )
    _valid_char = (
        "16:9 isolated portrait on transparent background of Victor Kane in dark charcoal wool coat "
        "with black fur collar, red vest, and silver ring, matching reference image character identity, "
        "chiaroscuro lighting and deep shadow. "
        "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework, painterly cel shading, "
        "cinematic chiaroscuro, volumetric haze."
    )
    # 2 lời gọi LLM riêng biệt: (1) viết prompt NỀN, (2) viết prompt NHÂN VẬT.
    text_adapter = _FakeGeminiAdapter(
        [
            {"assets": [{"kind": "background", "label": "bg_01_hallway", "prompt": _valid_bg}]},
            {"assets": [{"kind": "character", "label": "Victor Kane", "prompt": _valid_char}]},
        ]
    )
    text_adapter.kind = "router_text"
    bridge = GeminiBridge(adapter, repository=repo, episode_id=episode["id"], text_adapter=text_adapter)
    assets = make_art_set(
        bridge,
        load_mode_c_prompts(),
        title="T",
        brand_bible="B",
        characters=[{"name": "Victor Kane", "profile": "quan sát"}],
        assets_dir=repo.database_path.parent / "outputs" / episode["id"] / "assets",
        repository=repo,
        episode_id=episode["id"],
        backgrounds=[{"label": "bg_01_hallway", "hint": "a hallway"}],
        context=_context_with_art_direction(repo, project["id"]),
    )
    # Thứ tự: nền trước, nhân vật sau — danh sách mục tiêu do CODE dựng.
    assert [asset["kind"] for asset in assets] == ["background", "character"]
    assert Path(assets[0]["path"]).is_file()
    stored = repo.list_assets(episode["id"])
    assert len(stored) == 2
    assert {row["kind"] for row in stored} == {"character", "background"}
    assert stored[0]["metadata_json"]


def test_make_art_set_uses_transparent_background_for_characters(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src")
    adapter = _FakeGeminiAdapter([b"x", b"y"])
    text_adapter = _FakeGeminiAdapter(
        [
            {
                "assets": [
                    {
                        "kind": "background",
                        "label": "bg_01_b",
                        "prompt": (
                            "16:9 empty dim room in charcoal and slate blue under chiaroscuro lighting. "
                            "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework."
                        ),
                    }
                ]
            },
            {
                "assets": [
                    {
                        "kind": "character",
                        "label": "A",
                        "prompt": (
                            "16:9 isolated figure on transparent background in charcoal tones under chiaroscuro lighting. "
                            "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework."
                        ),
                    }
                ]
            },
        ]
    )
    text_adapter.kind = "router_text"
    bridge = GeminiBridge(adapter, repository=repo, episode_id=episode["id"], text_adapter=text_adapter)
    make_art_set(
        bridge,
        load_mode_c_prompts(),
        title="T",
        brand_bible="",
        characters=[{"name": "A", "profile": "p"}],
        assets_dir=repo.database_path.parent / "outputs" / episode["id"] / "assets",
        repository=repo,
        episode_id=episode["id"],
        backgrounds=[{"label": "bg_01_b", "hint": "b"}],
        context=_context_with_art_direction(repo, project["id"]),
    )
    image_calls = [call for call in adapter.calls if call["kind"] == "image"]
    backgrounds = [call["background"] for call in image_calls]
    assert "transparent" in backgrounds
    assert "opaque" in backgrounds


def test_build_storyboard_saves_progress_after_each_batch() -> None:
    """Tiến độ lưu **từng lô** ⇒ 1 lô timeout không mất cả tập (D-155)."""
    from app.jobs import _segment_script_sentences
    from app.mode_c_pipeline import STORYBOARD_BATCH_SIZE

    script = ". ".join(f"Câu {i} đủ dài để tách riêng thành một scene riêng" for i in range(120))
    expected = len(_segment_script_sentences(script, 16))
    assert expected >= 41

    saved: list[int] = []
    batches = [
        {
            "scenes": [
                {"number": n, "visual_description": f"v{n}"}
                for n in range(start, min(start + STORYBOARD_BATCH_SIZE, expected + 1))
            ]
        }
        for start in range(1, expected + 1, STORYBOARD_BATCH_SIZE)
    ]
    adapter = _FakeGeminiAdapter(batches)
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    scenes = build_storyboard(
        bridge,
        load_mode_c_prompts(),
        title="T",
        script=script,
        on_progress=lambda partial: saved.append(len(partial)),
    )
    assert len(scenes) == expected
    assert len(saved) == len(batches), "phải lưu sau MỖI lô"
    assert saved == sorted(saved), "tiến độ phải tăng dần"


def test_build_storyboard_skips_batches_already_done() -> None:
    """Lần resume ⇒ **không** gọi lại lô đã xong (D-155)."""
    from app.mode_c_pipeline import STORYBOARD_BATCH_SIZE

    script = ". ".join(f"Câu {i} đủ dài để tách riêng thành một scene riêng" for i in range(120))
    # Lô 1 (20 scene) đã có sẵn với mô tả hình ⇒ không được gọi lại.
    existing = [
        {"number": n, "visual_description": f"v{n}", "narration": f"n{n}"} for n in range(1, STORYBOARD_BATCH_SIZE + 1)
    ]
    adapter = _FakeGeminiAdapter(
        [
            {
                "scenes": [
                    {"number": n, "visual_description": f"v{n}"}
                    for n in range(start, min(start + STORYBOARD_BATCH_SIZE, 200))
                ]
            }
            for start in range(21, 200, STORYBOARD_BATCH_SIZE)
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    scenes = build_storyboard(
        bridge,
        load_mode_c_prompts(),
        title="T",
        script=script,
        existing_scenes=existing,
    )
    # Lô 1 không được gọi ⇒ ít nhất 1 lời gọi bị bỏ qua.
    assert len(adapter.calls) < 6
    assert scenes[0]["visual_description"] == "v1"


def test_make_art_set_background_prompt_uses_scene_descriptions() -> None:
    """Prompt nền phải chứa **mô tả hình thật**, không chỉ tên nơi chốn (D-154).

    Trước đây `hint` chỉ là tên nền ("hầm") ⇒ LLM viết prompt chung chung ⇒ mọi
    cụm nền trông giống nhau.
    """
    scenes = [
        {"number": 1, "visual_description": "Rusted iron door half-open in a flooded shaft"},
        {"number": 2, "visual_description": "Water dripping down concrete tunnel walls"},
    ]
    backgrounds = [{"label": "bg_01_hầm", "hint": "hầm", "scene_numbers": [1, 2]}]
    captured: dict[str, Any] = {}

    class _CapturingAdapter(_FakeGeminiAdapter):
        def generate_json(self, prompt, *, system_instruction="", schema=None, model=""):
            captured.setdefault("prompts", []).append(prompt)
            return super().generate_json(prompt, system_instruction=system_instruction, schema=schema, model=model)

    adapter = _CapturingAdapter(
        [
            {
                "assets": [
                    {
                        "kind": "background",
                        "label": "bg_01_hầm",
                        "prompt": (
                            "16:9 empty flooded concrete tunnel with rusted iron door in charcoal and slate blue "
                            "under cold chiaroscuro lighting. "
                            "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework."
                        ),
                    }
                ]
            },
            b"\x89PNG\r\n\x1a\nbg",
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    make_art_set(
        bridge,
        load_mode_c_prompts(),
        title="T",
        brand_bible="b",
        characters=[],
        assets_dir=Path("data/outputs/test-art-set"),
        backgrounds=backgrounds,
        scene_context=scenes,
    )
    background_prompt = captured["prompts"][0]
    assert "Rusted iron door half-open in a flooded shaft" in background_prompt
    assert "hầm" in background_prompt


def test_make_scene_specs_falls_back_when_llm_writes_prose() -> None:
    """LLM trả **mô tả văn xuôi** thay vì khoá asset ⇒ KHÔNG raise (D-153).

    Đây chính là lỗi làm lần chạy thật 2026-12-17 hỏng: LLM trả
    `"background": "Toàn cảnh rừng Appalachia xanh thẫm…"` ⇒ "scene spec thiếu
    layer bắt buộc ['character']". Nay **code** tự gán ⇒ không raise.
    """
    adapter = _FakeGeminiAdapter(
        [
            {
                "specs": [
                    {
                        "scene_number": 1,
                        "template": "comic_scene_v2.html",
                        "assets": {
                            "background": "Toàn cảnh rừng Appalachia xanh thẫm hai bên đường",
                            "character": "Hai người ngồi trong xe, bóng dáng qua cửa kính",
                        },
                    }
                ]
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    spec = make_scene_specs(
        bridge,
        load_mode_c_prompts(),
        scene={"number": 1, "narration": "n", "subject": "Victor Kane"},
        asset_paths={
            "background_bg_01_ham": "assets/background_bg_01_ham.png",
            "character_victor_kane": "assets/character_victor_kane.png",
        },
        templates=["comic_scene_v2.html"],
        duration_seconds=5.0,
        backgrounds=[{"label": "bg_01_hầm", "scene_numbers": [1]}],
    )
    # Code gán nền theo cụm + nhân vật theo `subject` — không phải prose của LLM.
    assert spec["assets"] == {
        "background": "background_bg_01_ham",
        "character": "character_victor_kane",
    }


def test_make_scene_specs_keeps_only_real_asset_keys_from_llm() -> None:
    """Khoá LLM trả về không có thật ⇒ bỏ; khoá có thật (layer phụ) ⇒ giữ."""
    adapter = _FakeGeminiAdapter(
        [
            {
                "specs": [
                    {
                        "scene_number": 1,
                        "template": "comic_scene_v2.html",
                        "assets": {
                            "character_open": "character_victor_kane_open",
                            "character_blink": "một câu mô tả văn xuôi",
                        },
                    }
                ]
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    spec = make_scene_specs(
        bridge,
        load_mode_c_prompts(),
        scene={"number": 1, "narration": "n"},
        asset_paths={
            "background_bg_01_ham": "assets/background_bg_01_ham.png",
            "character_victor_kane_open": "assets/character_victor_kane_open.png",
        },
        templates=["comic_scene_v2.html"],
        duration_seconds=5.0,
        backgrounds=[{"label": "bg_01_hầm", "scene_numbers": [1]}],
    )
    assert spec["assets"]["character_open"] == "character_victor_kane_open"
    assert "character_blink" not in spec["assets"]


def test_make_scene_specs_pins_the_template() -> None:
    """Template do **code** quyết định — LLM chọn template khác sẽ hỏng render.

    `talking_character_v1` cần `character_open` + `character_blink` mà Mode C
    không sinh (chỉ 1 ảnh/nhân vật) ⇒ HyperFrames không tìm được file.
    """
    adapter = _FakeGeminiAdapter(
        [
            {
                "specs": [
                    {
                        "scene_number": 1,
                        "template": "talking_character_v1.html",
                        "assets": {},
                    }
                ]
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    spec = make_scene_specs(
        bridge,
        load_mode_c_prompts(),
        scene={"number": 1, "narration": "n"},
        asset_paths={"background_bg_01_ham": "p.png"},
        templates=[DEFAULT_SCENE_TEMPLATE],
        duration_seconds=5.0,
        backgrounds=[{"label": "bg_01_hầm", "scene_numbers": [1]}],
    )
    assert spec["template"] == DEFAULT_SCENE_TEMPLATE
    assert spec["template"] == "comic_scene_v2.html"


def test_make_scene_specs_returns_normalized_spec() -> None:
    adapter = _FakeGeminiAdapter(
        [
            {
                "specs": [
                    {
                        "scene_number": 1,
                        "template": "comic_scene_v2.html",
                        "duration_seconds": 99,
                        "assets": {"background": "background_hallway", "character": "character_victor"},
                        "variables": {"ink": "#101010"},
                    }
                ]
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    spec = make_scene_specs(
        bridge,
        load_mode_c_prompts(),
        scene={"number": 1, "narration": "n"},
        asset_paths={},
        templates=["comic_scene_v2.html"],
        duration_seconds=5.0,
    )
    assert spec["duration_seconds"] == 5.0
    # Không có asset nào sẵn ⇒ code không gán được gì; LLM cũng không được tin.
    assert spec["assets"] == {}
    assert spec["variables"]["ink"] == "#101010"
    # Biến template 2.5D luôn có mặt (thiếu ⇒ placeholder sót ⇒ HyperFrames fail).
    assert spec["variables"]["char_height"]
    assert spec["variables"]["char_align"]
    assert spec["variables"]["char_opacity"]


def test_build_edl_conforms_to_source_and_target_durations() -> None:
    adapter = _FakeGeminiAdapter(
        [
            {
                "edl": [
                    {
                        "scene_number": 1,
                        "start_seconds": 0,
                        "end_seconds": 30,
                        "playback_rate": 1.0,
                    },
                    {
                        "scene_number": 2,
                        "start_seconds": 0,
                        "end_seconds": 2,
                        "playback_rate": 5.0,
                    },
                ]
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    plan = build_edl(
        bridge,
        load_mode_c_prompts(),
        scenes=[{"number": 1}, {"number": 2}],
        source_durations={1: 8.0, 2: 4.0},
        target_durations={1: 5.0, 2: 6.0},
    )
    assert len(plan) == 2
    # Scene 1: cắt trong nguồn và không vượt target.
    assert plan[0]["end_seconds"] <= 8.0
    assert (plan[0]["end_seconds"] - plan[0]["start_seconds"]) / plan[0]["playback_rate"] <= 5.0 + 1e-6
    # Scene 2: playback_rate bị chặn trong [0.5, 1.7].
    assert 0.5 <= plan[1]["playback_rate"] <= 1.7
    assert plan[1]["transition"] == "cut"


def test_render_clips_requires_a_spec_per_scene() -> None:
    with pytest.raises(ModeCAssetError):
        render_clips(
            scenes=[{"number": 1}],
            specs={},
            starting_frames={},
            output_dir=Path("out"),
            assets_root=Path("out/assets"),
        )


def test_render_clips_skips_existing_clips(tmp_path: Path) -> None:
    clips_dir = tmp_path / "clips"
    clips_dir.mkdir(parents=True)
    (clips_dir / "scene-001.mp4").write_bytes(b"video")

    def _renderer(spec, template_html, output_path, *, assets_root=None):
        raise AssertionError("existing clip must not be re-rendered")

    clips = render_clips(
        scenes=[{"number": 1}],
        specs={1: {"scene_number": 1, "template": DEFAULT_SCENE_TEMPLATE}},
        starting_frames={},
        output_dir=tmp_path,
        assets_root=tmp_path / "assets",
        renderer=_renderer,
    )
    assert clips[0]["reused"] is True


def test_assemble_final_reports_missing_clip(tmp_path: Path) -> None:
    with pytest.raises(ValueError):
        assemble_final(
            plan=[{"scene_number": 1, "start_seconds": 0, "end_seconds": 1, "playback_rate": 1.0}],
            clips={1: str(tmp_path / "missing.mp4")},
            output_dir=tmp_path,
        )


# ---------------------------------------------------------------------------
# 5. Helpers
# ---------------------------------------------------------------------------


def test_beats_text_numbers_each_beat() -> None:
    assert beats_text([{"beat": "a"}, {"beat": "b"}]) == "1. a\n2. b"


def test_asset_filename_slugifies() -> None:
    assert asset_filename("character", "Victor Kane") == "character_victor_kane.png"


def test_scene_asset_key_matches_filename_stem() -> None:
    assert scene_asset_key("character", "Victor Kane") == "character_victor_kane"


def test_scene_asset_key_has_no_diacritics_and_matches_filename() -> None:
    """Khoá asset = tên file bỏ extension — **1 nguồn duy nhất** (D-152).

    Trước đây `scene_asset_key` giữ dấu còn `asset_filename` thì không ⇒
    khoá trong DB ≠ tên file trên đĩa ⇒ bước ⑥ join rỗng ⇒ "scene spec thiếu
    layer bắt buộc".
    """
    for label in ("bg_01_hầm", "Victor Kane", "The Sea Entity (Woman in White)"):
        key = scene_asset_key("background", label)
        stem = Path(asset_filename("background", label)).stem
        assert key == stem, label
        assert key.isascii(), label


def test_asset_key_map_reads_metadata_and_falls_back_to_label() -> None:
    assets = [
        {
            "kind": "background",
            "label": "bg_01_hầm",
            "path": "a/background_bg_01_ham.png",
            "metadata_json": json.dumps({"asset_key": "background_bg_01_ham"}),
        },
        {
            "kind": "character",
            "label": "Victor Kane",
            "path": "a/character_victor_kane.png",
            "metadata_json": "{}",
        },
    ]
    mapping = asset_key_map(assets)
    assert mapping["background_bg_01_ham"] == "a/background_bg_01_ham.png"
    # Không có `asset_key` trong metadata ⇒ dựng lại từ kind + label.
    assert mapping["character_victor_kane"] == "a/character_victor_kane.png"


def test_build_scene_assets_assigns_background_by_cluster() -> None:
    """Nền gán theo **cụm nền** — như Mode B đã publish (20 nền / 136 scene)."""
    backgrounds = [
        {"label": "bg_01_hầm", "scene_numbers": [1, 2, 3]},
        {"label": "bg_02_rừng", "scene_numbers": [4, 5]},
    ]
    asset_paths = {
        "background_bg_01_ham": "p1.png",
        "background_bg_02_rung": "p2.png",
        "character_victor_kane": "p3.png",
    }
    chosen = build_scene_assets({"number": 2}, backgrounds=backgrounds, asset_paths=asset_paths)
    assert chosen["background"] == "background_bg_01_ham"

    other = build_scene_assets({"number": 5}, backgrounds=backgrounds, asset_paths=asset_paths)
    assert other["background"] == "background_bg_02_rung"


def test_build_scene_assets_assigns_character_by_subject() -> None:
    asset_paths = {
        "background_bg_01_ham": "p1.png",
        "character_victor_kane": "p3.png",
    }
    with_character = build_scene_assets(
        {"number": 1, "subject": "Victor Kane"},
        backgrounds=[{"label": "bg_01_hầm", "scene_numbers": [1]}],
        asset_paths=asset_paths,
    )
    assert with_character["character"] == "character_victor_kane"

    # Scene **không có nhân vật** ⇒ không gán layer character (template chấp nhận).
    without = build_scene_assets(
        {"number": 1, "subject": ""},
        backgrounds=[{"label": "bg_01_hầm", "scene_numbers": [1]}],
        asset_paths=asset_paths,
    )
    assert "character" not in without


def test_build_scene_assets_never_returns_a_key_without_a_file() -> None:
    """Khoá không có trong `asset_paths` ⇒ không được gán (render sẽ fail)."""
    chosen = build_scene_assets(
        {"number": 1, "subject": "Victor Kane"},
        backgrounds=[{"label": "bg_01_hầm", "scene_numbers": [1]}],
        asset_paths={"background_bg_01_ham": "p1.png"},
    )
    assert chosen == {"background": "background_bg_01_ham"}


def test_infer_subject_finds_character_name_in_description() -> None:
    """LLM bỏ trống `subject` ⇒ **code** suy từ mô tả hình + roster (D-152)."""
    characters = [{"name": "Victor Kane"}, {"name": "Thomas"}]
    scene = {
        "visual_description": "Victor in his black fur-collar coat freezes mid-step",
        "narration": "I had not believed in ghosts.",
    }
    assert infer_subject(scene, characters) == "Victor Kane"

    none_scene = {
        "visual_description": "Wide establishing shot of an abandoned factory exterior",
        "narration": "Nobody was there.",
    }
    assert infer_subject(none_scene, characters) == ""


def test_infer_subject_matches_whole_name_only() -> None:
    """Khớp theo **cả cụm từ** của tên — "Sea Entity" không khớp "Entity"."""
    characters = [{"name": "The Sea Entity"}, {"name": "Thomas"}]
    scene = {"visual_description": "The sea entity drifts through the fog"}
    assert infer_subject(scene, characters) == "The Sea Entity"

    unrelated = {"visual_description": "A weathered wooden pier at dawn"}
    assert infer_subject(unrelated, characters) == ""


def test_ascii_slug_strips_diacritics() -> None:
    assert ascii_slug("bg_01_hầm") == "bg_01_ham"
    assert ascii_slug("Victor Kane") == "victor_kane"


def test_normalize_asset_kind_maps_to_three_kinds() -> None:
    assert normalize_asset_kind("Background") == ASSET_KIND_BACKGROUND
    assert normalize_asset_kind("a character sheet") == ASSET_KIND_CHARACTER
    assert normalize_asset_kind("prop") == "prop"


def test_only_characters_get_transparent_background() -> None:
    assert asset_background_is_transparent(ASSET_KIND_CHARACTER) is True
    assert asset_background_is_transparent(ASSET_KIND_BACKGROUND) is False


# ---------------------------------------------------------------------------
# 6. Tích hợp — Mode C đi trọn đường, không chạm Google Flow
# ---------------------------------------------------------------------------


class _ForbiddenMediaProvider:
    """Fail ngay nếu Mode C chạm provider media AI (AC-D-01, AC-D-06)."""

    name = "forbidden_flow"

    def generate_image(self, *args: Any, **kwargs: Any) -> Path:
        raise AssertionError("Mode C must NEVER call media_provider.generate_image()")

    def generate_video(self, *args: Any, **kwargs: Any) -> Path:
        raise AssertionError("Mode C must NEVER call media_provider.generate_video()")


class _StubAudioProvider:
    name = "stub_tts"

    def generate_speech(self, text: str, output_path: Path, voice: str = "mrkane") -> Path:
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_bytes(b"ID3" + b"\x00" * 2048)
        return output_path


class _FakeCompleted:
    returncode = 0
    stdout = ""
    stderr = ""


def _mode_c_bridge_for(repo: StudioRepository, episode_id: str, responses: list[Any]) -> GeminiBridge:
    """Bridge test: adapter ảnh + adapter text (9Router) là 2 việc khác nhau (D-149)."""
    adapter = _FakeGeminiAdapter(responses)
    adapter.kind = "gemini"
    text_adapter = _FakeGeminiAdapter(responses)
    text_adapter.kind = "router_text"
    return GeminiBridge(adapter, repository=repo, episode_id=episode_id, text_adapter=text_adapter)


def test_mode_c_rewrite_stage_writes_script_and_draft(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src", production_mode="gemini")
    repo.transition_episode(episode["id"], EpisodeStatus.SELECTED)

    bridge = _mode_c_bridge_for(
        repo,
        episode["id"],
        [{"beats": [{"beat": "một"}]}, "Victor bước vào."],
    )
    runner = JobRunner(repo, media_provider=_ForbiddenMediaProvider(), mode_c_bridge=bridge)
    job = runner.enqueue(episode["id"], "rewrite")
    result = runner.run(job["id"])

    assert result["status"] == "completed", result.get("error")
    stored = repo.get_episode(episode["id"])
    assert stored["script_final"] == "Victor bước vào."
    assert "1. một" in stored["script_draft"]
    assert stored["status"] == EpisodeStatus.AWAITING_SCRIPT_REVIEW.value


def test_mode_c_rewrite_stage_blocks_on_quota(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src", production_mode="gemini")
    repo.transition_episode(episode["id"], EpisodeStatus.SELECTED)

    bridge = _mode_c_bridge_for(repo, episode["id"], [])
    bridge.text_adapter.error = ProviderQuotaExceeded("429", provider_id="router_text")
    runner = JobRunner(repo, media_provider=_ForbiddenMediaProvider(), mode_c_bridge=bridge)
    job = runner.enqueue(episode["id"], "rewrite")
    result = runner.run(job["id"])

    assert result["status"] == "failed"
    assert result["result"]["blocked_reason"] == "gemini_quota"
    # Trace vẫn được ghi để PO thấy lời gọi đã đi (D-134).
    traces = repo.list_llm_calls(episode["id"])
    assert len(traces) == 1
    assert traces[0]["error"]


def test_mode_c_resume_stops_when_provider_blocks(repo: StudioRepository) -> None:
    """Provider lỗi ⇒ tập **bị chặn**, `resume()` dừng — KHÔNG crash (D-135).

    Đo thật 2026-12-18: 9Router timeout giữa chừng bước ③ ⇒ job fail ⇒
    `production._run_job` raise `RuntimeError` ⇒ **mất cả tập** (đã tốn 8
    phút lời gọi). Đúng D-135 thì phải `blocked` + `resume()` được.
    """
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src", production_mode="gemini")
    repo.transition_episode(episode["id"], EpisodeStatus.SELECTED)

    bridge = _mode_c_bridge_for(repo, episode["id"], [])
    bridge.text_adapter.error = ProviderUnavailable("9Router timeout", provider_id="router_text")
    runner = JobRunner(repo, media_provider=_ForbiddenMediaProvider(), mode_c_bridge=bridge)
    service = EpisodeProductionService(repo, runner)

    # `resume` KHÔNG được ném lỗi — phải dừng êm với `blocked_reason`.
    result = service.resume(episode["id"], approve_all=True)
    assert result["blocked_reason"], "phải ghi blocked_reason cho tập"
    assert result["status"] == EpisodeStatus.SELECTED.value


def test_mode_c_resume_clears_stale_blocked_reason_when_provider_recovers(
    repo: StudioRepository,
) -> None:
    """Tập đã bị block từ lần trước ⇒ lần `resume()` sau phải **xoá** block cũ.

    Chỉ chạy tới stage `rewrite` (không `approve_all`) để test tập trung vào
    việc xoá block cũ, không đụng stage sau.
    """
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src", production_mode="gemini")
    repo.transition_episode(episode["id"], EpisodeStatus.SELECTED)
    repo.update_episode(episode["id"], blocked_reason="gemini_quota")

    bridge = _mode_c_bridge_for(
        repo,
        episode["id"],
        [{"beats": [{"beat": "một"}]}, "Victor bước vào hầm."],
    )
    runner = JobRunner(repo, media_provider=_ForbiddenMediaProvider(), mode_c_bridge=bridge)
    service = EpisodeProductionService(repo, runner)

    service.resume(episode["id"], approve_all=False)
    assert not repo.get_episode(episode["id"]).get("blocked_reason")


def test_mode_c_storyboard_stage_writes_scenes_and_acting(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src", production_mode="gemini")
    repo.update_episode(episode["id"], script_final="S")
    for status in (
        EpisodeStatus.SELECTED,
        EpisodeStatus.REWRITTEN,
        EpisodeStatus.AWAITING_SCRIPT_REVIEW,
        EpisodeStatus.SCRIPT_APPROVED,
    ):
        repo.transition_episode(episode["id"], status)

    bridge = _mode_c_bridge_for(
        repo,
        episode["id"],
        [
            {
                "scenes": [
                    {
                        "number": 1,
                        "narration": "một",
                        "visual_description": "v",
                        "target_duration_seconds": 5,
                    }
                ]
            },
            {
                "summary": "s",
                "scenes": [{"scene_number": 1, "subject_type": "human", "rig_mode": "none"}],
            },
        ],
    )
    runner = JobRunner(repo, media_provider=_ForbiddenMediaProvider(), mode_c_bridge=bridge)
    job = runner.enqueue(episode["id"], "storyboard")
    result = runner.run(job["id"])

    assert result["status"] == "completed", result.get("error")
    stored = repo.get_episode(episode["id"])
    assert len(stored["storyboard"]) == 1
    assert repo.get_acting_direction(episode["id"]) is not None
    assert stored["status"] == EpisodeStatus.AWAITING_ASSET_REVIEW.value


def test_mode_c_assets_stage_writes_art_and_specs(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src", production_mode="gemini")
    repo.update_episode(
        episode["id"],
        storyboard=[{"number": 1, "narration": "một", "target_duration_seconds": 5}],
    )
    for status in (
        EpisodeStatus.SELECTED,
        EpisodeStatus.REWRITTEN,
        EpisodeStatus.AWAITING_SCRIPT_REVIEW,
        EpisodeStatus.SCRIPT_APPROVED,
        EpisodeStatus.STORYBOARDED,
        EpisodeStatus.AWAITING_ASSET_REVIEW,
        EpisodeStatus.ASSETS_APPROVED,
    ):
        repo.transition_episode(episode["id"], status)

    bridge = _mode_c_bridge_for(
        repo,
        episode["id"],
        [
            {
                "assets": [
                    {
                        "kind": "background",
                        "label": "bg_01_scene_001",
                        "prompt": (
                            "16:9 empty dark hallway in charcoal and deep shadow under chiaroscuro lighting. "
                            "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework."
                        ),
                    }
                ]
            }
        ],
    )
    # Adapter ảnh (Gemini) nhận bytes PNG; adapter text (9Router) nhận JSON.
    bridge.adapter.responses[:] = [b"\x89PNG\r\n\x1a\nbg"]
    runner = JobRunner(repo, media_provider=_ForbiddenMediaProvider(), mode_c_bridge=bridge)
    job = runner.enqueue(episode["id"], "assets")
    result = runner.run(job["id"])

    assert result["status"] == "completed", result.get("error")
    assert len(repo.list_assets(episode["id"])) == 1
    specs = repo.list_specs(episode["id"])
    assert len(specs) == 1
    assert specs[0]["scene_number"] == 1
    assert repo.get_episode(episode["id"])["status"] == EpisodeStatus.ASSETS_READY.value


def test_mode_c_full_pipeline_reaches_final_review(repo: StudioRepository, monkeypatch: pytest.MonkeyPatch) -> None:
    """Mode C đi từ `selected` tới `awaiting_final_review` mà không chạm Flow."""
    from app import jobs as jobs_module

    # ffprobe không đọc được clip stub ⇒ đo thời lượng cố định (như test hiện có).
    monkeypatch.setattr(jobs_module, "clip_duration_seconds", lambda clip: 5.0)
    monkeypatch.setattr(jobs_module, "clip_has_audio", lambda clip: True)
    monkeypatch.setattr(jobs_module.shutil, "which", lambda name: "ffmpeg" if name == "ffmpeg" else None)

    def _fake_run(command, **_kwargs):
        Path(command[-1]).write_bytes(b"final-video")
        return _FakeCompleted()

    monkeypatch.setattr(jobs_module.subprocess, "run", _fake_run)

    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src", production_mode="gemini")
    repo.transition_episode(episode["id"], EpisodeStatus.SELECTED)

    rendered: list[int] = []

    class _StubRenderer:
        def __call__(self, spec, template_html, output_path, *, assets_root=None):
            rendered.append(int(spec["scene_number"]))
            output_path.parent.mkdir(parents=True, exist_ok=True)
            output_path.write_bytes(b"\x00" * 64)
            from app.mode_b import ModeBRenderResult, MotionCapabilityReport

            return ModeBRenderResult(
                output_path=output_path,
                composition_path=output_path,
                duration_seconds=5.0,
                fps=24,
                warnings=(),
                layers=[],
                motion=MotionCapabilityReport(0, False, False, (), ()),
            )

    # Adapter TEXT (9Router) và adapter ẢNH (Gemini) là 2 việc khác nhau (D-149).
    # Thứ tự lời gọi thật (đo từ trace): ① beats → ② script → ③ storyboard →
    # ④ acting → ⑤ art set (text) → ⑤ art set (image) → ⑥ spec → ⑧ EDL.
    bridge = _mode_c_bridge_for(repo, episode["id"], [])
    bridge.adapter.responses[:] = [b"\x89PNG\r\n\x1a\nbg"]
    bridge.text_adapter.responses[:] = [
        {"beats": [{"beat": "một"}]},
        "Victor bước vào. Cổng sắt khép lại sau lưng tôi. Tôi đếm đếm nhịp thở.",
        {
            "scenes": [
                {
                    "number": 1,
                    "narration": "một",
                    "visual_description": "v",
                    "target_duration_seconds": 5,
                }
            ]
        },
        {"summary": "", "scenes": [{"scene_number": 1, "subject_type": "human", "rig_mode": "none"}]},
        {
            "assets": [
                {
                    "kind": "background",
                    "label": "bg_01_scene_001",
                    "prompt": (
                        "16:9 empty tunnel in charcoal and slate blue under chiaroscuro lighting. "
                        "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework."
                    ),
                }
            ]
        },
        {"edl": [{"scene_number": 1, "start_seconds": 0, "end_seconds": 5, "playback_rate": 1.0}]},
    ]
    runner = JobRunner(
        repo,
        media_provider=_ForbiddenMediaProvider(),
        audio_provider=_StubAudioProvider(),
        mode_b_renderer=_StubRenderer(),
        mode_c_bridge=bridge,
    )
    production = EpisodeProductionService(repo, runner)

    # Bước ① ② — rewrite.
    job = runner.enqueue(episode["id"], "rewrite")
    assert runner.run(job["id"])["status"] == "completed"
    repo.add_review(episode["id"], "script", "approved", "test")

    # Bước ③ ④ — storyboard + acting.
    job = runner.enqueue(episode["id"], "storyboard")
    assert runner.run(job["id"])["status"] == "completed"
    repo.add_review(episode["id"], "assets", "approved", "test")

    # Bước ⑤ ⑥ — art set + scene specs.
    job = runner.enqueue(episode["id"], "assets")
    assert runner.run(job["id"])["status"] == "completed"

    # Bước ⑦ — audio rồi render clip.
    job = runner.enqueue(episode["id"], "audio")
    assert runner.run(job["id"])["status"] == "completed", "audio"
    job = runner.enqueue(episode["id"], "video")
    assert runner.run(job["id"])["status"] == "completed"

    # Bước ⑧ — EDL + ghép master (`video` đã tự lưu `video_path` vào storyboard).
    job = runner.enqueue(episode["id"], "assemble")
    result = runner.run(job["id"])

    assert result["status"] == "completed", result.get("error")
    assert rendered == [1]
    # `resume()` phải đưa tập tới `awaiting_final_review` — D-136: Mode C chạy
    # `assemble` tường minh, không nhảy thẳng VIDEO_READY → AWAITING_FINAL_REVIEW.
    assert production.resume(episode["id"])["status"] == EpisodeStatus.AWAITING_FINAL_REVIEW.value
    # PO xem được mọi lời gọi LLM (D-134). Bước ⑥ dựng trực tiếp bằng code (0 LLM call).
    traces = repo.list_llm_calls(episode["id"])
    assert len(traces) >= 6
    assert {trace["step"] for trace in traces} >= {
        "extract_beats",
        "write_script",
        "build_storyboard",
        "direct_acting",
        "make_art_set",
        "make_edl",
    }


def test_mode_c_is_a_valid_production_mode(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src", production_mode="gemini")
    assert episode["production_mode"] == "gemini"


# ---------------------------------------------------------------------------
# 7. Đường lỗi còn lại — mọi nhánh đều phải ghi trace rồi ném lỗi đúng loại
# ---------------------------------------------------------------------------


def test_bridge_generate_text_returns_text_and_records_trace() -> None:
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter(["dòng thuần"])
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1", text_adapter=adapter)

    text = bridge.generate_text("bước", "prompt", system_instruction="sys")

    assert text == "dòng thuần"
    assert recorder.traces[0]["modality"] == "text"
    assert recorder.traces[0]["parsed"] == {"text": "dòng thuần"}


def test_bridge_generate_text_blocks_on_provider_error() -> None:
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter(error=ProviderQuotaExceeded("429", provider_id="gemini"))
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1", text_adapter=adapter)

    with pytest.raises(ModeCBlocked):
        bridge.generate_text("bước", "prompt")

    assert recorder.traces[0]["error"]
    assert recorder.traces[0]["parsed"] is None


def test_bridge_generate_json_wraps_unexpected_error_as_contract_error() -> None:
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter(error=RuntimeError("socket hỏng"))
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1", text_adapter=adapter)

    with pytest.raises(ModeCContractError):
        bridge.generate_json("write_script", "prompt", schema=SCRIPT_SCHEMA)

    assert "socket hỏng" in recorder.traces[0]["error"]


def test_bridge_generate_json_marks_bad_output_as_contract_error() -> None:
    """Model trả JSON lỗi sau retry là lỗi contract, KHÔNG phải gemini_quota.

    Đo 2026-12-21: storyboard dừng vì `minh` trả JSON có newline thô, nhưng bị
    gắn nhãn `gemini_quota` khiến người vận hành tưởng hết quota Gemini.
    """
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter(error=ProviderBadOutput("JSON lỗi", provider_id="router_text"))
    adapter.kind = "router_text"
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1", text_adapter=adapter)

    with pytest.raises(ModeCContractError):
        bridge.generate_json("build_storyboard", "prompt", schema=SCRIPT_SCHEMA)

    assert recorder.traces[0]["error"]


def test_bridge_generate_image_wraps_unexpected_error() -> None:
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter(error=RuntimeError("ảnh hỏng"))
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1", text_adapter=adapter)

    with pytest.raises(ModeCContractError):
        bridge.generate_image("make_art_set", "prompt")

    assert recorder.traces[0]["modality"] == "image"
    assert "ảnh hỏng" in recorder.traces[0]["error"]


# ---------------------------------------------------------------------------
# 8. Adapter — các nhánh lỗi còn lại
# ---------------------------------------------------------------------------


def test_gemini_adapter_endpoint_excludes_credentials() -> None:
    from app.platform.adapters.gemini import GeminiAdapter

    adapter = GeminiAdapter(
        "gemini",
        base_url="https://example.test",
        text_model="gemini-3.8-flash",
        auth={"type": "header", "name": "x-goog-api-key", "value": "SECRET"},
    )
    assert adapter.endpoint == "https://example.test/v1beta/interactions"
    assert "SECRET" not in adapter.endpoint


def test_gemini_adapter_builds_auth_headers() -> None:
    from app.platform.adapters.gemini import GeminiAdapter

    adapter = GeminiAdapter("gemini", auth={"type": "header", "name": "x-goog-api-key", "value": "k"})
    assert adapter.build_headers() == {"x-goog-api-key": "k"}


def test_gemini_adapter_rejects_empty_text_response(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import gemini as gemini_module

    monkeypatch.setattr(
        gemini_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps({"candidates": []}).encode("utf-8"),
    )
    adapter = gemini_module.GeminiAdapter("gemini", text_model="m")
    with pytest.raises(ProviderBadOutput):
        adapter.generate_json("p")


def test_gemini_adapter_rejects_non_object_json(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import gemini as gemini_module

    payload = {"steps": [{"type": "model_output", "content": [{"type": "text", "text": "[1, 2]"}]}]}
    monkeypatch.setattr(
        gemini_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps(payload).encode("utf-8"),
    )
    adapter = gemini_module.GeminiAdapter("gemini", text_model="m")
    with pytest.raises(ProviderBadOutput):
        adapter.generate_json("p")


def test_gemini_adapter_rejects_unparseable_body(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import gemini as gemini_module

    monkeypatch.setattr(
        gemini_module,
        "http_post_json",
        lambda *args, **kwargs: b"khong phai json",
    )
    adapter = gemini_module.GeminiAdapter("gemini", text_model="m")
    with pytest.raises(ProviderBadOutput):
        adapter.generate_json("p")


def test_gemini_adapter_rejects_non_object_body(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import gemini as gemini_module

    monkeypatch.setattr(
        gemini_module,
        "http_post_json",
        lambda *args, **kwargs: b"[1, 2, 3]",
    )
    adapter = gemini_module.GeminiAdapter("gemini", text_model="m")
    with pytest.raises(ProviderBadOutput):
        adapter.generate_json("p")


def test_gemini_adapter_generate_text_returns_plain_text(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import gemini as gemini_module

    payload = {"steps": [{"type": "model_output", "content": [{"type": "text", "text": "thuần"}]}]}
    monkeypatch.setattr(
        gemini_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps(payload).encode("utf-8"),
    )
    adapter = gemini_module.GeminiAdapter("gemini", text_model="m")
    text, raw, used_model = adapter.generate_text("p", system_instruction="sys")
    assert text == "thuần"
    assert raw == payload
    assert used_model == "m"


def test_gemini_adapter_rejects_invalid_image_base64(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import gemini as gemini_module

    payload = {
        "steps": [
            {
                "type": "model_output",
                "content": [{"type": "image", "data": "khong-phai-base64!!"}],
            }
        ]
    }
    monkeypatch.setattr(
        gemini_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps(payload).encode("utf-8"),
    )
    adapter = gemini_module.GeminiAdapter("gemini", image_model="m")
    with pytest.raises(ProviderBadOutput):
        adapter.generate_image("p")


def test_gemini_adapter_rejects_body_without_steps(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import gemini as gemini_module

    monkeypatch.setattr(
        gemini_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps({"candidates": []}).encode("utf-8"),
    )
    adapter = gemini_module.GeminiAdapter("gemini", image_model="m")
    with pytest.raises(ProviderBadOutput):
        adapter.generate_image("p")


# ---------------------------------------------------------------------------
# 9. Adapter `router_text` — LLM text qua 9Router (D-143)
# ---------------------------------------------------------------------------


def test_router_text_adapter_parses_chat_completion(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import router_text as router_module

    payload = {"choices": [{"message": {"content": "chào"}}]}
    monkeypatch.setattr(
        router_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps(payload).encode("utf-8"),
    )
    adapter = router_module.RouterTextAdapter("router_text", text_model="m")
    text, raw, used_model = adapter.generate_text("p")
    assert text == "chào"
    assert raw == payload
    assert used_model == "m"


def test_router_text_adapter_strips_markdown_fence(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import router_text as router_module

    payload = {"choices": [{"message": {"content": '```json\n{"name":"x"}\n```'}}]}
    monkeypatch.setattr(
        router_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps(payload).encode("utf-8"),
    )
    adapter = router_module.RouterTextAdapter("router_text", text_model="m")
    parsed, _raw, _model = adapter.generate_json("p", schema={"type": "object"})
    assert parsed == {"name": "x"}


def test_router_text_adapter_accepts_raw_control_characters_inside_json_strings(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """`minh` đôi khi trả JSON có newline/tab thô trong string (2026-12-21).

    Trước đây `json.loads` strict từ chối cả response, khiến storyboard dừng ở
    chunk đầu và episode bị block dù nội dung hoàn toàn đọc được.
    """
    from app.platform.adapters import router_text as router_module

    content = '{"scenes":[{"narration":"line one\nline two\ttabbed"}]}'
    payload = {"choices": [{"message": {"content": content}}]}
    monkeypatch.setattr(
        router_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps(payload).encode("utf-8"),
    )
    adapter = router_module.RouterTextAdapter("router_text", text_model="m")
    parsed, _raw, _model = adapter.generate_json("p", schema={"type": "object"})
    assert parsed["scenes"][0]["narration"] == "line one\nline two\ttabbed"


def test_router_text_adapter_rejects_non_json(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import router_text as router_module

    payload = {"choices": [{"message": {"content": "không phải json"}}]}
    monkeypatch.setattr(
        router_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps(payload).encode("utf-8"),
    )
    adapter = router_module.RouterTextAdapter("router_text", text_model="m", retry_delay_seconds=0)
    with pytest.raises(ProviderBadOutput):
        adapter.generate_json("p", schema={"type": "object"})


def test_router_text_adapter_tries_other_model_when_json_is_broken(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """JSON hỏng ở model chính ⇒ **thử model khác** (D-154).

    Lỗi JSON là lỗi của *model*, không phải của request: đo thật 2026-12-18,
    `laguna` trả JSON hỏng 2 lần liên tiếp với cùng 1 prompt, còn
    `oc/hy4-flash-free` trả JSON sạch.
    """
    from app.platform.adapters import router_text as router_module

    calls: list[str] = []

    def _fake_post(url, body, **kwargs):
        model = body.get("model")
        calls.append(model)
        content = "không phải json" if model == "model-hỏng" else '{"ok": true}'
        return json.dumps({"choices": [{"message": {"content": content}}]}).encode("utf-8")

    monkeypatch.setattr(router_module, "http_post_json", _fake_post)
    adapter = router_module.RouterTextAdapter("router_text", text_model="model-hỏng", fallback_model="model-tốt")
    parsed, _raw, used = adapter.generate_json("p", schema={"type": "object"})
    assert parsed == {"ok": True}
    assert used == "model-tốt"
    assert "model-hỏng" in calls and "model-tốt" in calls


def test_router_text_adapter_eps_schema_into_prompt(monkeypatch: pytest.MonkeyPatch) -> None:
    """9Router không có responseSchema ⇒ schema phải được ép bằng prompt."""
    from app.platform.adapters import router_text as router_module

    seen: dict[str, Any] = {}

    def _fake_post(url, body, **kwargs):
        seen["body"] = body
        return json.dumps({"choices": [{"message": {"content": '{"name":"x"}'}}]}).encode("utf-8")

    monkeypatch.setattr(router_module, "http_post_json", _fake_post)
    adapter = router_module.RouterTextAdapter("router_text", text_model="m")
    schema = {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}
    adapter.generate_json("viết lời", schema=schema)

    prompt = seen["body"]["messages"][-1]["content"]
    assert "viết lời" in prompt
    assert "name" in prompt
    assert "JSON" in prompt


def test_router_text_adapter_falls_back_to_second_model(monkeypatch: pytest.MonkeyPatch) -> None:
    """Model chính chết ⇒ thử model dự phòng."""
    from app.platform.adapters import router_text as router_module

    calls: list[str] = []

    def _fake_post(url, body, **kwargs):
        calls.append(body["model"])
        if body["model"] == "main":
            raise ProviderUnavailable("503 upstream chết", provider_id="router_text")
        return json.dumps({"choices": [{"message": {"content": "ok"}}]}).encode("utf-8")

    monkeypatch.setattr(router_module, "http_post_json", _fake_post)
    monkeypatch.setattr(router_module.time, "sleep", lambda _s: None)
    adapter = router_module.RouterTextAdapter("router_text", text_model="main", fallback_model="backup", max_retries=2)
    text, _raw, used_model = adapter.generate_text("p")

    assert text == "ok"
    assert used_model == "backup"
    assert "main" in calls and "backup" in calls


def test_router_text_adapter_raises_when_all_models_fail(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import router_text as router_module

    def _fake_post(url, body, **kwargs):
        raise ProviderUnavailable("503", provider_id="router_text")

    monkeypatch.setattr(router_module, "http_post_json", _fake_post)
    monkeypatch.setattr(router_module.time, "sleep", lambda _s: None)
    adapter = router_module.RouterTextAdapter("router_text", text_model="main", fallback_model="backup", max_retries=1)
    with pytest.raises(ProviderUnavailable):
        adapter.generate_text("p")


def test_router_text_adapter_is_registered_as_adapter_kind() -> None:
    from app.platform.adapters import ADAPTER_CLASSES

    assert "router_text" in ADAPTER_CLASSES


def test_router_text_adapter_kwargs_carry_models() -> None:
    from app.platform.adapters.base import adapter_kwargs

    kwargs = adapter_kwargs(
        "router_text",
        "router_text",
        {"base_url": "http://x/v1", "text_model": "t", "fallback_model": "f", "max_retries": 5},
    )
    assert kwargs["text_model"] == "t"
    assert kwargs["fallback_model"] == "f"
    assert kwargs["max_retries"] == 5


def test_bridge_uses_text_adapter_for_text_and_gemini_for_image() -> None:
    """D-143: text đi qua router, ảnh đi thẳng Gemini."""
    recorder = _RecordingRepository()
    router = _FakeGeminiAdapter([{"script": "qua router"}])
    router.kind = "router_text"
    gemini = _FakeGeminiAdapter([b"\x89PNG\r\n\x1a\nfake"])
    gemini.kind = "gemini"

    bridge = GeminiBridge(gemini, repository=recorder, episode_id="ep-1", text_adapter=router)

    bridge.generate_json("write_script", "p", schema=SCRIPT_SCHEMA)
    bridge.generate_image("make_art_set", "p")

    assert [t["provider"] for t in recorder.traces] == ["router_text", "gemini"]


def test_bridge_does_not_fall_back_to_gemini_when_router_dies() -> None:
    """9Router chết ⇒ **KHÔNG** lùi Gemini (D-149).

    PO chốt: *"llm tôi chỉ dùng llm của 9router còn ảnh thì gọi gemini"*. Lùi
    sang Gemini sẽ phá vỡ "LLM text đi qua 9Router" và làm giọng rò giữa các
    bước. Lỗi phải nổi lên ⇒ `ModeCBlocked` ⇒ tập dừng, resume được.
    """
    recorder = _RecordingRepository()
    router = _FakeGeminiAdapter(error=ProviderUnavailable("503", provider_id="router_text"))
    router.kind = "router_text"
    gemini = _FakeGeminiAdapter([{"script": "qua gemini"}])
    gemini.kind = "gemini"

    bridge = GeminiBridge(gemini, repository=recorder, episode_id="ep-1", text_adapter=router)
    with pytest.raises(ModeCBlocked):
        bridge.generate_json("write_script", "p", schema=SCRIPT_SCHEMA)

    # Gemini KHÔNG được gọi.
    assert gemini.calls == []
    assert recorder.traces[0]["error"]


def test_bridge_requires_a_text_adapter() -> None:
    """Không có adapter text (9Router) ⇒ lỗi rõ ràng, không âm thầm dùng Gemini."""
    recorder = _RecordingRepository()
    gemini = _FakeGeminiAdapter([{"script": "x"}])
    gemini.kind = "gemini"
    bridge = GeminiBridge(gemini, repository=recorder, episode_id="ep-1")

    with pytest.raises(ModeCContractError):
        bridge.generate_json("write_script", "p", schema=SCRIPT_SCHEMA)
    assert gemini.calls == []


# ---------------------------------------------------------------------------
# 10. Đường dự phòng `generateContent` + fallback của adapter Gemini (D-144)
# ---------------------------------------------------------------------------


def test_gemini_adapter_falls_back_to_generate_content_on_404(monkeypatch: pytest.MonkeyPatch) -> None:
    """Model/path không có ở Interactions API ⇒ lùi `generateContent`."""
    from app.platform.adapters import gemini as gemini_module

    urls: list[str] = []

    def _fake_post(url, body, **kwargs):
        urls.append(url)
        if "/interactions" in url:
            raise ProviderUnavailable(
                "HTTP 404 từ ...: Model 'x' not found for API version v1beta",
                provider_id="gemini",
            )
        payload = {"candidates": [{"content": {"parts": [{"text": json.dumps({"script": "ok"})}]}}]}
        return json.dumps(payload).encode("utf-8")

    monkeypatch.setattr(gemini_module, "http_post_json", _fake_post)
    adapter = gemini_module.GeminiAdapter("gemini", text_model="gemini-3.8-flash")

    parsed, raw, model = adapter.generate_json("p", schema=SCRIPT_SCHEMA)

    assert parsed == {"script": "ok"}
    assert model == "gemini-3.8-flash"
    assert any("/interactions" in u for u in urls)
    assert any("generateContent" in u for u in urls)
    assert "candidates" in raw


def test_gemini_adapter_falls_back_on_missing_steps_envelope(monkeypatch: pytest.MonkeyPatch) -> None:
    """Response không có `steps[]` ⇒ coi như đường Interactions không phục vụ ⇒ lùi."""
    from app.platform.adapters import gemini as gemini_module

    urls: list[str] = []

    def _fake_post(url, body, **kwargs):
        urls.append(url)
        if "/interactions" in url:
            return json.dumps({"unexpected": True}).encode("utf-8")
        payload = {"candidates": [{"content": {"parts": [{"text": "thuần"}]}}]}
        return json.dumps(payload).encode("utf-8")

    monkeypatch.setattr(gemini_module, "http_post_json", _fake_post)
    adapter = gemini_module.GeminiAdapter("gemini", text_model="m")

    text, _raw, _model = adapter.generate_text("p")

    assert text == "thuần"
    assert any("generateContent" in u for u in urls)


def test_gemini_adapter_does_not_fallback_on_quota_error(monkeypatch: pytest.MonkeyPatch) -> None:
    """402/429 KHÔNG fallback — che lỗi quota sẽ tốn tiền vô ích."""
    from app.platform.adapters import gemini as gemini_module

    calls: list[str] = []

    def _fake_post(url, body, **kwargs):
        calls.append(url)
        raise ProviderQuotaExceeded("HTTP 402 hết credit", provider_id="gemini")

    monkeypatch.setattr(gemini_module, "http_post_json", _fake_post)
    adapter = gemini_module.GeminiAdapter("gemini", text_model="m")

    with pytest.raises(ProviderQuotaExceeded):
        adapter.generate_json("p", schema=SCRIPT_SCHEMA)
    assert len(calls) == 1


def test_gemini_adapter_interactions_sends_api_revision_header(monkeypatch: pytest.MonkeyPatch) -> None:
    """Header `Api-Revision` là bắt buộc của Interactions API (D-144)."""
    from app.platform.adapters import gemini as gemini_module

    seen: dict[str, Any] = {}

    def _fake_post(url, body, **kwargs):
        seen["headers"] = kwargs.get("headers") or {}
        seen["body"] = body
        payload = {"steps": [{"type": "model_output", "content": [{"type": "text", "text": "OK"}]}]}
        return json.dumps(payload).encode("utf-8")

    monkeypatch.setattr(gemini_module, "http_post_json", _fake_post)
    adapter = gemini_module.GeminiAdapter(
        "gemini", text_model="m", auth={"type": "header", "name": "x-goog-api-key", "value": "k"}
    )
    adapter.generate_text("p")

    assert seen["headers"]["Api-Revision"] == "2026-05-20"
    assert seen["headers"]["x-goog-api-key"] == "k"
    assert seen["body"]["model"] == "m"


def test_gemini_adapter_interactions_sends_schema_in_response_format(monkeypatch: pytest.MonkeyPatch) -> None:
    """Structured output của Interactions API dùng `response_format.schema`."""
    from app.platform.adapters import gemini as gemini_module

    seen: dict[str, Any] = {}

    def _fake_post(url, body, **kwargs):
        seen["body"] = body
        payload = {"steps": [{"type": "model_output", "content": [{"type": "text", "text": '{"script":"x"}'}]}]}
        return json.dumps(payload).encode("utf-8")

    monkeypatch.setattr(gemini_module, "http_post_json", _fake_post)
    adapter = gemini_module.GeminiAdapter("gemini", text_model="m")
    schema = {"type": "object", "properties": {"script": {"type": "string"}}}
    adapter.generate_json("p", schema=schema)

    assert seen["body"]["response_format"]["type"] == "text"
    assert seen["body"]["response_format"]["mime_type"] == "application/json"
    assert seen["body"]["response_format"]["schema"] == schema


# ---------------------------------------------------------------------------
# 11. Chuẩn hoá enum của bước ④ (9Router không ép được enum như Gemini)
# ---------------------------------------------------------------------------


def test_direct_acting_normalizes_invented_subject_type() -> None:
    """Model bịa `subject_type` ⇒ chuẩn hoá về giá trị hợp lệ, không fail cả tập."""
    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "",
                "scenes": [
                    {
                        "scene_number": 1,
                        "subject_type": "surfer_man",
                        "rig_mode": "none",
                        "motivation": "",
                    }
                ],
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    assert result["scenes"][0]["subject_type"] in {"human", "entity", "prop_pov", "environment"}


def test_direct_acting_normalizes_invented_rig_mode() -> None:
    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "",
                "scenes": [
                    {
                        "scene_number": 1,
                        "subject_type": "human",
                        "rig_mode": "spooky_walk",
                        "motivation": "",
                    }
                ],
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    assert result["scenes"][0]["rig_mode"] in {
        "none",
        "subtle_human",
        "purposeful_prop_action",
        "uncanny_horror_rig",
    }


def test_direct_acting_prompt_lists_allowed_enums() -> None:
    """Enum hợp lệ phải nằm trong prompt (đọc từ YAML, không hardcode trong code)."""
    adapter = _FakeGeminiAdapter(
        [{"summary": "", "scenes": [{"scene_number": 1, "subject_type": "human", "rig_mode": "none"}]}]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    prompt = adapter.calls[0]["prompt"]
    assert "human" in prompt and "entity" in prompt
    assert "uncanny_horror_rig" in prompt


def test_direct_acting_keeps_valid_values_untouched() -> None:
    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "",
                "scenes": [
                    {
                        "scene_number": 1,
                        "subject_type": "entity",
                        "rig_mode": "uncanny_horror_rig",
                        "motivation": "vì nó không phải người",
                    }
                ],
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    assert result["scenes"][0]["subject_type"] == "entity"
    assert result["scenes"][0]["rig_mode"] == "uncanny_horror_rig"


def test_direct_acting_drops_joints_not_allowed_for_rig_mode() -> None:
    """Joint ngoài `allowed_joints` ⇒ bỏ (không fail cả tập)."""
    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "",
                "scenes": [
                    {
                        "scene_number": 1,
                        "subject_type": "human",
                        "rig_mode": "subtle_human",
                        "motivation": "nhẹ nhàng",
                        "active_joints": ["head", "spine"],
                        "motions": ["head_nod", "spine_twist"],
                    }
                ],
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    joints = result["scenes"][0]["active_joints"]
    assert "head" in joints
    assert "spine" not in joints
    # Motion tương ứng với joint bị bỏ cũng phải bỏ.
    assert "spine_twist" not in result["scenes"][0]["motions"]


def test_direct_acting_prompt_lists_allowed_joints() -> None:
    adapter = _FakeGeminiAdapter(
        [{"summary": "", "scenes": [{"scene_number": 1, "subject_type": "human", "rig_mode": "none"}]}]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    prompt = adapter.calls[0]["prompt"]
    assert "mouth_breath" not in prompt  # placeholder đã điền, không còn sót
    assert "head" in prompt and "mouth" in prompt


def test_direct_acting_switches_rig_when_pair_is_not_allowed() -> None:
    """`uncanny_horror_rig` chỉ dành cho `entity` ⇒ đổi RIG, giữ subject."""
    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "",
                "scenes": [
                    {
                        "scene_number": 1,
                        "subject_type": "environment",
                        "rig_mode": "uncanny_horror_rig",
                        "motivation": "bóng tối",
                    }
                ],
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    scene = result["scenes"][0]
    assert scene["subject_type"] == "environment"
    assert scene["rig_mode"] != "uncanny_horror_rig"


def test_direct_acting_fills_missing_motivation_when_rig_requires_it() -> None:
    """`subtle_human` bắt buộc có motivation ⇒ điền tối thiểu thay vì fail."""
    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "",
                "scenes": [
                    {
                        "scene_number": 1,
                        "subject_type": "human",
                        "rig_mode": "subtle_human",
                        "motivation": "",
                    }
                ],
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    assert result["scenes"][0]["motivation"]


def test_direct_acting_fills_missing_action_asset_when_rig_requires_it() -> None:
    """`purposeful_prop_action` bắt buộc có `required_action_asset` ⇒ điền tối thiểu."""
    adapter = _FakeGeminiAdapter(
        [
            {
                "summary": "",
                "scenes": [
                    {
                        "scene_number": 1,
                        "subject_type": "human",
                        "rig_mode": "purposeful_prop_action",
                        "motivation": "cầm đèn pin",
                        "required_action_asset": "",
                        "active_joints": ["head"],
                    }
                ],
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    result = direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    assert result["scenes"][0]["required_action_asset"]


# ---------------------------------------------------------------------------
# 12. Gom cụm nền — số nền do CODE quyết định (D-145)
# ---------------------------------------------------------------------------


def test_cluster_backgrounds_groups_scenes_by_environment() -> None:
    """Scene cùng `environment` ⇒ chung 1 nền (tái dùng, như Mode B)."""
    from app.mode_c_pipeline import cluster_backgrounds

    scenes = [
        {"number": 1, "environment": "dim concrete tunnel interior"},
        {"number": 2, "environment": "dim concrete tunnel interior"},
        {"number": 3, "environment": "cluttered geologist office"},
    ]
    clusters = cluster_backgrounds(scenes)
    assert len(clusters) == 2
    by_scene = {num: c["label"] for c in clusters for num in c["scene_numbers"]}
    assert by_scene[1] == by_scene[2]
    assert by_scene[3] != by_scene[1]


def test_cluster_backgrounds_respects_max_count() -> None:
    """Nhiều nền khác nhau ⇒ gom còn tối đa `max_backgrounds`."""
    from app.mode_c_pipeline import cluster_backgrounds

    scenes = [{"number": i, "environment": f"unique location {i}"} for i in range(1, 41)]
    clusters = cluster_backgrounds(scenes, max_backgrounds=20)
    assert len(clusters) <= 20
    # Mọi scene vẫn phải thuộc đúng một cụm.
    assigned = [n for c in clusters for n in c["scene_numbers"]]
    assert sorted(assigned) == list(range(1, 41))


def test_cluster_backgrounds_labels_are_stable_and_safe() -> None:
    from app.mode_c_pipeline import cluster_backgrounds

    scenes = [{"number": 1, "environment": "Cedar Lane / front porch"}]
    clusters = cluster_backgrounds(scenes)
    label = clusters[0]["label"]
    assert label.startswith("bg_01_")
    assert all(ch.isalnum() or ch == "_" for ch in label)


def test_cluster_backgrounds_handles_missing_environment() -> None:
    """Scene **không biết nơi chốn** ⇒ gom vào cụm của scene liền trước.

    Đo thật 2026-12-18: 40/96 scene không có `environment` ⇒ nếu mỗi scene một
    cụm riêng thì ra **50 nền** thay vì ~20 (đắt + mất ý nghĩa "tái dùng").
    "Không biết nơi chốn" ≠ "một nơi chốn riêng".
    """
    from app.mode_c_pipeline import cluster_backgrounds

    scenes = [
        {"number": 1, "environment": "dim concrete tunnel interior"},
        {"number": 2, "environment": ""},
        {"number": 3, "environment": ""},
        {"number": 4, "environment": "cluttered geologist office"},
    ]
    clusters = cluster_backgrounds(scenes)
    by_scene = {num: c["label"] for c in clusters for num in c["scene_numbers"]}
    assert by_scene[1] == by_scene[2] == by_scene[3]
    assert by_scene[4] != by_scene[1]
    # Mọi scene vẫn phải thuộc đúng một cụm.
    assert sorted(by_scene) == [1, 2, 3, 4]


def test_cluster_backgrounds_does_not_multiply_backgrounds_for_unknown_places() -> None:
    """Nhiều scene không biết nơi chốn ⇒ **không** nhân số nền."""
    from app.mode_c_pipeline import cluster_backgrounds

    scenes = [{"number": i, "environment": "same place" if i == 1 else ""} for i in range(1, 41)]
    clusters = cluster_backgrounds(scenes)
    assert len(clusters) == 1


# ---------------------------------------------------------------------------
# 13. Thời lượng + bối cảnh do CODE quyết định (D-146)
# ---------------------------------------------------------------------------


def test_pace_scenes_matches_mode_b_duration_range() -> None:
    """Thời lượng scene kẹp trong [4s, 8s] và không cắt lời kể (như Mode B)."""
    from app.mode_c_pipeline import pace_scenes

    scenes = [{"number": i, "narration": " ".join(["từ"] * 20)} for i in range(1, 11)]
    paced = pace_scenes(scenes, script=" ".join(["từ"] * 200))
    for scene in paced:
        assert 4.0 <= scene["target_duration_seconds"] <= 8.0
        # Lời kể phải vừa clip: 20 từ / 2.5 = 8s.
        assert scene["target_duration_seconds"] * 2.5 >= 20


def test_pace_scenes_respects_mode_b_ceiling_of_8s() -> None:
    """Trần 8s/scene — giống hệt Mode B (D-97).

    Mode B cũng kẹp trần 8s: một scene có lời dài hơn 20 từ thì phần lời vượt
    sẽ bị cắt khi ghép — nhưng đó là hành vi đã được chấp nhận của dự án, Mode C
    phải khớp chứ không tự đặt luật riêng.
    """
    from app.mode_c_pipeline import pace_scenes

    scenes = [{"number": 1, "narration": " ".join(["từ"] * 60)}]
    paced = pace_scenes(scenes, script=" ".join(["từ"] * 60))
    assert paced[0]["target_duration_seconds"] == 8.0


def test_pace_scenes_reaches_project_target_duration() -> None:
    """Lời ngắn vẫn được kéo dài tới mục tiêu dự án (15 phút, D-43)."""
    from app.mode_c_pipeline import pace_scenes

    # 40 scene × lời rất ngắn ⇒ nếu chỉ theo lời kể thì master rất ngắn.
    scenes = [{"number": i, "narration": "ngắn"} for i in range(1, 41)]
    paced = pace_scenes(scenes, script="ngắn " * 40, target_seconds=900.0)
    total = sum(s["target_duration_seconds"] for s in paced)
    # 40 scene × trần 8s = 320s < 900s ⇒ bị kẹp bởi trần, nhưng vẫn dài hơn
    # nếu chỉ bám lời kể (40 × 4s = 160s).
    assert total > 160.0
    assert total <= 40 * 8.0


def test_infer_environment_finds_place_not_camera() -> None:
    """Bối cảnh phải là NƠI CHỐN, không phải góc máy."""
    from app.mode_c_pipeline import infer_environment

    assert infer_environment({"visual_description": "Góc thấp dí sát đất, hầm bê tông ẩm"}) == "hầm"
    assert infer_environment({"narration": "Tôi bước vào kho bỏ hoang."}) == "kho"
    assert infer_environment({"narration": "Cô ấy nhìn tôi."}) == ""


def test_cluster_backgrounds_keeps_at_most_max_backgrounds() -> None:
    """Số nền không vượt trần — và đủ scene được gán nền."""
    from app.mode_c_pipeline import cluster_backgrounds

    scenes = [{"number": i, "environment": f"hầm biến thể {i % 30}"} for i in range(1, 101)]
    clusters = cluster_backgrounds(scenes, max_backgrounds=20)
    assert len(clusters) <= 20
    assigned = [n for c in clusters for n in c["scene_numbers"]]
    assert sorted(assigned) == list(range(1, 101))


def test_write_script_requires_word_count_not_character_count() -> None:
    """PO đổi độ dài: 8.000–10.000 ký tự → 2.500–3.500 TỪ (D-147)."""
    adapter = _FakeGeminiAdapter(["prose"])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    write_script(bridge, load_mode_c_prompts(), title="T", brand_bible="B", beats=[])
    prompt = adapter.calls[0]["prompt"]
    assert "2,500" in prompt and "3,500" in prompt
    assert "từ" in prompt
    assert "8,000" not in prompt


def test_authoring_guide_length_is_in_words() -> None:
    from app.authoring_guide import load_authoring_guide

    guide = load_authoring_guide()
    assert guide.length_unit == "words"
    assert guide.length_range == (2500, 3500)


# ---------------------------------------------------------------------------
# 14. Step ⑦/⑧ Mode C — unpack spec, resolve asset keys, persist video_path,
#     reused library asset persisted locally, and resume after later-stage block
# ---------------------------------------------------------------------------


def test_mode_c_video_unpacks_spec_resolves_asset_keys_and_persists_video_path(
    repo: StudioRepository,
) -> None:
    """`_run_mode_c_video` phải unpack `row["spec"]`, map asset key → file path,
    và lưu `scene["video_path"]` để bước ⑧ (`assemble`) đọc được."""
    from app.mode_b import ModeBRenderResult, MotionCapabilityReport, build_composition

    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src", production_mode="gemini")
    assets_dir = repo.database_path.parent / "outputs" / episode["id"] / "assets"
    assets_dir.mkdir(parents=True, exist_ok=True)
    bg_path = assets_dir / "background_bg_01_ham.png"
    char_path = assets_dir / "character_victor_kane.png"
    bg_path.write_bytes(b"\x89PNG\r\n\x1a\nbg")
    char_path.write_bytes(b"\x89PNG\r\n\x1a\nchar")

    repo.upsert_asset(
        episode["id"],
        kind="background",
        label="bg_01_hầm",
        path=str(bg_path),
        metadata={"asset_key": "background_bg_01_ham"},
    )
    repo.upsert_asset(
        episode["id"],
        kind="character",
        label="Victor Kane",
        path=str(char_path),
        metadata={"asset_key": "character_victor_kane"},
    )
    repo.update_episode(
        episode["id"],
        storyboard=[{"number": 1, "narration": "một", "target_duration_seconds": 5.0}],
    )
    repo.upsert_spec(
        episode["id"],
        1,
        {
            "scene_number": 1,
            "template": "comic_scene_v2.html",
            "duration_seconds": 5.0,
            "assets": {
                "background": "background_bg_01_ham",
                "character": "character_victor_kane",
            },
            "variables": {
                "char_height": "92%",
                "char_align": "flex-end",
                "char_opacity": "0.97",
            },
        },
        template="comic_scene_v2.html",
    )
    for status in (
        EpisodeStatus.SELECTED,
        EpisodeStatus.REWRITTEN,
        EpisodeStatus.AWAITING_SCRIPT_REVIEW,
        EpisodeStatus.SCRIPT_APPROVED,
        EpisodeStatus.STORYBOARDED,
        EpisodeStatus.AWAITING_ASSET_REVIEW,
        EpisodeStatus.ASSETS_APPROVED,
        EpisodeStatus.ASSETS_READY,
        EpisodeStatus.AUDIO_READY,
    ):
        repo.transition_episode(episode["id"], status)

    captured: list[dict[str, Any]] = []

    def _inspecting_renderer(spec, template_html, output_path, *, assets_root=None):
        html = build_composition(spec, template_html, assets_root=assets_root)
        captured.append({"spec": spec, "html": html})
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_bytes(b"\x00" * 64)
        return ModeBRenderResult(
            output_path=output_path,
            composition_path=output_path,
            duration_seconds=5.0,
            fps=24,
            warnings=(),
            layers=[],
            motion=MotionCapabilityReport(0, False, False, (), ()),
        )

    runner = JobRunner(
        repo,
        media_provider=_ForbiddenMediaProvider(),
        mode_b_renderer=_inspecting_renderer,
    )
    job = runner.enqueue(episode["id"], "video")
    result = runner.run(job["id"])

    assert result["status"] == "completed", result.get("error")
    assert len(captured) == 1
    assert "./background_bg_01_ham.png" in captured[0]["html"]
    assert "./character_victor_kane.png" in captured[0]["html"]
    assert "height: 92%" in captured[0]["html"]
    # `video_path` phải được ghi vào storyboard cho bước ⑧ (`assemble`).
    updated = repo.get_episode(episode["id"])
    assert updated["storyboard"][0].get("video_path")
    assert Path(updated["storyboard"][0]["video_path"]).is_file()


def test_make_art_set_reused_library_background_is_copied_and_recorded(
    repo: StudioRepository, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Nền tái dùng từ thư viện project phải được copy vào `assets_dir` và
    ghi vào bảng `assets` để bước ⑦ (HyperFrames) phục vụ được."""
    from app import asset_library

    monkeypatch.setattr(asset_library, "LIBRARY_ROOT", tmp_path / "library")
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src")

    src_png = tmp_path / "seed_ham.png"
    src_png.write_bytes(b"\x89PNG\r\n\x1a\nreused")
    asset_library.save_to_library(
        project["id"],
        kind="background",
        label="hầm",
        image_path=src_png,
        prompt="dark wet tunnel",
        source_episode_id="ep-prev",
    )

    image_adapter = _FakeGeminiAdapter([])
    text_adapter = _FakeGeminiAdapter(
        [{"assets": [{"kind": "background", "label": "bg_01_ham", "prompt": "dark wet tunnel"}]}]
    )
    text_adapter.kind = "router_text"
    bridge = GeminiBridge(image_adapter, repository=repo, episode_id=episode["id"], text_adapter=text_adapter)
    assets_dir = repo.database_path.parent / "outputs" / episode["id"] / "assets"
    created = make_art_set(
        bridge,
        load_mode_c_prompts(),
        title="T",
        brand_bible="",
        characters=[],
        assets_dir=assets_dir,
        repository=repo,
        episode_id=episode["id"],
        project_id=project["id"],
        backgrounds=[{"label": "bg_01_hầm", "hint": "hầm"}],
        context=_context_with_art_direction(repo, project["id"]),
    )

    assert len(created) == 1
    assert created[0]["reused"] is True
    assert image_adapter.calls == [], "tái dùng từ thư viện thì KHÔNG gọi Gemini sinh ảnh"
    local_path = Path(created[0]["path"])
    assert local_path.is_file()
    assert local_path.resolve().is_relative_to(assets_dir.resolve())
    stored = repo.list_assets(episode["id"])
    assert len(stored) == 1
    assert stored[0]["path"] == str(local_path)


def test_mode_c_resume_recovers_after_block_at_storyboard_stage(
    repo: StudioRepository,
) -> None:
    """Episode bị block ở `script_approved` (storyboard) vẫn phải `resume()`
    được khi provider hồi phục — không được dừng sớm vì `blocked_reason` cũ."""
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src", production_mode="gemini")
    repo.update_episode(episode["id"], script_final="Victor bước vào hầm.")
    for status in (
        EpisodeStatus.SELECTED,
        EpisodeStatus.REWRITTEN,
        EpisodeStatus.AWAITING_SCRIPT_REVIEW,
        EpisodeStatus.SCRIPT_APPROVED,
    ):
        repo.transition_episode(episode["id"], status)
    # Giả lập lần trước bị block ở bước ③.
    repo.update_episode(episode["id"], blocked_reason="gemini_unavailable")

    bridge = _mode_c_bridge_for(
        repo,
        episode["id"],
        [
            {
                "scenes": [
                    {
                        "number": 1,
                        "visual_description": "Hầm tối ẩm ướt",
                        "subject": "Victor Kane",
                        "environment": "hầm",
                    }
                ]
            },
            {
                "summary": "s",
                "scenes": [{"scene_number": 1, "subject_type": "human", "rig_mode": "none"}],
            },
        ],
    )
    runner = JobRunner(repo, media_provider=_ForbiddenMediaProvider(), mode_c_bridge=bridge)
    # Chặn ở assets để test chỉ đi qua storyboard (không chạy tiếp).
    original_run_job = EpisodeProductionService._run_job
    service = EpisodeProductionService(repo, runner)

    def _stop_at_assets(self_svc, ep_id, kind):
        if kind == "assets":
            return False
        return original_run_job(self_svc, ep_id, kind)

    service._run_job = lambda ep_id, kind: _stop_at_assets(service, ep_id, kind)  # type: ignore[method-assign]
    resumed = service.resume(episode["id"], approve_all=True)

    assert not resumed.get("blocked_reason")
    assert len(resumed["storyboard"]) == 1
    assert resumed["status"] == EpisodeStatus.ASSETS_APPROVED.value


# ---------------------------------------------------------------------------
# 15. Step ⑤ prompt preview (zero Gemini credit) + Step ⑥ code-direct spec +
#     Step ⑧ EDL backfill
# ---------------------------------------------------------------------------


def test_plan_art_set_prompts_returns_exact_prompts_without_calling_image_api(
    repo: StudioRepository,
) -> None:
    """Preview bước ⑤ trả về đúng prompt cuối cùng (đã gắn STYLE LOCK + validate)
    nhưng TUYỆT ĐỐI không gọi Gemini sinh ảnh."""
    from app.mode_c_pipeline import plan_art_set_prompts

    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src")
    image_adapter = _FakeGeminiAdapter([])
    text_adapter = _FakeGeminiAdapter(
        [
            {
                "assets": [
                    {
                        "kind": "background",
                        "label": "bg_01_ham",
                        "prompt": (
                            "16:9 empty dark concrete tunnel under cold chiaroscuro lighting in charcoal and slate blue. "
                            "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework."
                        ),
                    }
                ]
            },
            {
                "assets": [
                    {
                        "kind": "character",
                        "label": "Victor Kane",
                        "prompt": (
                            "16:9 isolated figure on transparent background of Victor Kane, lean man in dark coat "
                            "with fur collar and ring, matching reference image character identity, chiaroscuro lighting "
                            "in charcoal tones. STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework."
                        ),
                    }
                ]
            },
        ]
    )
    text_adapter.kind = "router_text"
    bridge = GeminiBridge(image_adapter, repository=repo, episode_id=episode["id"], text_adapter=text_adapter)

    plan = plan_art_set_prompts(
        bridge,
        load_mode_c_prompts(),
        title="T",
        characters=[{"name": "Victor Kane", "profile": "lean man"}],
        backgrounds=[{"label": "bg_01_ham", "hint": "hầm", "scene_numbers": [1, 2]}],
        scene_context=[{"number": 1, "subject": "Victor Kane", "visual_description": "Victor in wet tunnel"}],
        context=_context_with_art_direction(repo, project["id"]),
    )

    assert image_adapter.calls == [], "preview KHÔNG được gọi Gemini image API"
    assert len(plan) == 2
    assert plan[0]["kind"] == "background"
    assert plan[0]["background"] == "opaque"
    assert "dark concrete tunnel" in plan[0]["prompt"]
    assert plan[1]["kind"] == "character"
    assert plan[1]["background"] == "transparent"
    assert "lean man in dark coat" in plan[1]["prompt"]


def test_make_art_set_reuses_approved_prompt_plan_without_recalling_text_llm(
    repo: StudioRepository,
) -> None:
    """Khi PO đã duyệt `prompt_plan`, bước ⑤ gửi ĐÚNG prompt đã duyệt tới Gemini
    và không gọi lại LLM text."""
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src")
    image_adapter = _FakeGeminiAdapter([b"\x89PNG\r\n\x1a\nbg"])
    text_adapter = _FakeGeminiAdapter([])
    text_adapter.kind = "router_text"
    bridge = GeminiBridge(image_adapter, repository=repo, episode_id=episode["id"], text_adapter=text_adapter)
    from app.nanobanana_prompt_rules import build_asset_image_prompt

    art = _context_with_art_direction(repo, project["id"]).art_direction
    valid_prompt = build_asset_image_prompt(
        "dark concrete tunnel with wet stone walls",
        kind="background",
        art_direction=art,
    )
    approved_plan = [
        {
            "kind": "background",
            "label": "bg_01_ham",
            "base_label": "bg_01_ham",
            "key": "background_bg_01_ham",
            "filename": "background_bg_01_ham.png",
            "prompt": valid_prompt,
            "aspect_ratio": "16:9",
            "image_size": "2K",
            "background": "opaque",
            "reused": False,
            "variant": "",
        }
    ]
    created = make_art_set(
        bridge,
        load_mode_c_prompts(),
        title="T",
        brand_bible="",
        characters=[],
        assets_dir=repo.database_path.parent / "outputs" / episode["id"] / "assets",
        repository=repo,
        episode_id=episode["id"],
        prompt_plan=approved_plan,
        context=_context_with_art_direction(repo, project["id"]),
    )
    assert text_adapter.calls == [], "có prompt_plan đã duyệt thì KHÔNG gọi lại LLM text"
    assert len(image_adapter.calls) == 1
    assert image_adapter.calls[0]["prompt"] == approved_plan[0]["prompt"]
    assert len(created) == 1


def test_build_scene_spec_direct_derives_framing_from_shot_and_acting() -> None:
    """Bước ⑥ dựng trực tiếp bằng code (0 LLM call) — framing theo shot_type + acting."""
    from app.mode_c_pipeline import build_scene_spec_direct

    asset_paths = {
        "background_bg_01_ham": "a/background_bg_01_ham.png",
        "character_victor_kane": "a/character_victor_kane.png",
        "character_sea_entity": "a/character_sea_entity.png",
    }
    backgrounds = [{"label": "bg_01_ham", "scene_numbers": [1, 2, 3]}]
    characters = [{"name": "Victor Kane"}, {"name": "Sea Entity"}]

    close_spec = build_scene_spec_direct(
        {"number": 1, "shot_type": "close-up", "subject": "Victor Kane"},
        backgrounds=backgrounds,
        asset_paths=asset_paths,
        characters=characters,
        acting_row={"scene_number": 1, "subject_type": "human", "rig_mode": "subtle_life"},
        duration_seconds=5.5,
    )
    wide_spec = build_scene_spec_direct(
        {"number": 2, "shot_type": "wide establishing shot", "subject": "Victor Kane"},
        backgrounds=backgrounds,
        asset_paths=asset_paths,
        characters=characters,
        acting_row={"scene_number": 2, "subject_type": "human", "rig_mode": "none"},
        duration_seconds=6.0,
    )
    entity_spec = build_scene_spec_direct(
        {"number": 3, "shot_type": "medium shot", "subject": "Sea Entity"},
        backgrounds=backgrounds,
        asset_paths=asset_paths,
        characters=characters,
        acting_row={"scene_number": 3, "subject_type": "entity", "rig_mode": "uncanny_horror_rig"},
        duration_seconds=4.5,
    )

    assert close_spec["template"] == DEFAULT_SCENE_TEMPLATE
    assert close_spec["assets"] == {
        "background": "background_bg_01_ham",
        "character": "character_victor_kane",
    }
    assert close_spec["duration_seconds"] == 5.5
    assert int(close_spec["variables"]["char_height"].rstrip("%")) > int(
        wide_spec["variables"]["char_height"].rstrip("%")
    )
    assert float(entity_spec["variables"]["char_opacity"]) < float(close_spec["variables"]["char_opacity"])


def test_build_edl_backfills_scenes_omitted_by_llm() -> None:
    """Nếu LLM chỉ trả về một phần scene ở bước ⑧, code phải bù đủ mọi scene theo thứ tự."""
    adapter = _FakeGeminiAdapter(
        [{"edl": [{"scene_number": 1, "start_seconds": 0, "end_seconds": 4, "playback_rate": 1.0}]}]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    plan = build_edl(
        bridge,
        load_mode_c_prompts(),
        scenes=[{"number": 1, "narration": "a"}, {"number": 2, "narration": "b"}],
        source_durations={1: 5.0, 2: 6.0},
        target_durations={1: 4.0, 2: 5.0},
    )
    assert [item["scene_number"] for item in plan] == [1, 2]
    assert plan[1]["end_seconds"] == 5.0


def test_router_text_adapter_uses_streaming_and_reassembles_sse_chunks(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """9Router đặt `headersTimeout=60s` cho upstream ⇒ phải gửi `stream: true`
    để nhận header ngay và ghép lại SSE chunks thành text hoàn chỉnh."""
    from app.platform.adapters import router_text as router_module

    captured_payloads: list[dict[str, Any]] = []
    sse_body = (
        'data: {"id":"1","model":"openai/gpt-6.1-terra","choices":[{"delta":{"content":"{\\"ok\\": "}}]}\n\n'
        'data: {"id":"1","model":"openai/gpt-6.1-terra","choices":[{"delta":{"content":"true}"},"finish_reason":"stop"}]}\n\n'
        "data: [DONE]\n\n"
    ).encode("utf-8")

    def _fake_post(url, body, **kwargs):
        captured_payloads.append(dict(body))
        return sse_body

    monkeypatch.setattr(router_module, "http_post_json", _fake_post)
    adapter = router_module.RouterTextAdapter("router_text", text_model="minh", retry_delay_seconds=0)
    parsed, raw, used_model = adapter.generate_json("p", schema={"type": "object"})

    assert captured_payloads[0]["stream"] is True
    assert parsed == {"ok": True}
    assert used_model == "minh"
    assert raw["choices"][0]["finish_reason"] == "stop"


# ---------------------------------------------------------------------------
# 16. LLM-authored image prompts (ZERO code-gluing) + đ→d slug + active roster
# ---------------------------------------------------------------------------


def test_ascii_slug_converts_vietnamese_d_stroke() -> None:
    """`ascii_slug` phải chuyển `đ/Đ` → `d/D` (NFKD không tự tách chữ đ)."""
    from app.mode_c import ascii_slug

    assert ascii_slug("bg_02_con_đường") == "bg_02_con_duong"
    assert ascii_slug("Đường Quê") == "duong_que"
    assert ascii_slug("bg_02_con_đường").isascii()


def test_plan_art_set_prompts_uses_llm_prompt_verbatim_without_code_gluing(
    repo: StudioRepository,
) -> None:
    """Prompt ảnh phải do LLM viết trọn vẹn, code KHÔNG dán đè khung cứng
    (`16:9 full-bleed...` / `Subject: Victor Kane` / `Lighting:` mặc định)."""
    from app.mode_c_pipeline import plan_art_set_prompts

    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src")
    llm_bg_prompt = (
        "Wide 16:9 widescreen frame of an empty abandoned Appalachian limestone tunnel "
        "mouth shrouded in cold rain and wet moss, harsh moonlight illuminating crumbling "
        "stone arches in charcoal and slate blue tones with deep shadow. "
        "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework, "
        "painterly cel shading, cinematic chiaroscuro, volumetric haze."
    )
    llm_char_prompt = (
        "16:9 isolated three-quarter portrait on a clean transparent background of "
        "The Sea Entity, a drowned maritime apparition in a tattered slate blue gown "
        "under pale lantern lighting with deep shadow and charcoal ink lines. "
        "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework, "
        "painterly cel shading, cinematic chiaroscuro, volumetric haze."
    )
    image_adapter = _FakeGeminiAdapter([])
    text_adapter = _FakeGeminiAdapter(
        [
            {"assets": [{"label": "bg_01_tunnel", "prompt": llm_bg_prompt}]},
            {"assets": [{"label": "The Sea Entity", "prompt": llm_char_prompt}]},
        ]
    )
    text_adapter.kind = "router_text"
    bridge = GeminiBridge(image_adapter, repository=repo, episode_id=episode["id"], text_adapter=text_adapter)

    plan = plan_art_set_prompts(
        bridge,
        load_mode_c_prompts(),
        title="T",
        characters=[
            {"name": "The Sea Entity", "profile": "drowned maritime apparition"},
            {"name": "Unused Captain", "profile": "absent captain"},
        ],
        backgrounds=[{"label": "bg_01_tunnel", "hint": "tunnel", "scene_numbers": [1]}],
        scene_context=[{"number": 1, "subject": "The Sea Entity", "visual_description": "The Sea Entity emerges."}],
        context=_context_with_art_direction(repo, project["id"]),
    )

    # Chỉ sinh 1 nền + 1 nhân vật có mặt (bỏ qua Unused Captain).
    assert [item["label"] for item in plan] == ["bg_01_tunnel", "The Sea Entity"]
    # Giữ nguyên văn prompt LLM viết — KHÔNG dán đè khung code hay Victor Kane.
    assert plan[0]["prompt"] == llm_bg_prompt
    assert plan[1]["prompt"] == llm_char_prompt
    assert "slender sharp-featured man" not in plan[1]["prompt"]
    assert "Subject and environment:" not in plan[0]["prompt"]


def test_plan_art_set_prompts_repairs_invalid_prompt_via_llm_not_code(
    repo: StudioRepository,
) -> None:
    """Prompt LLM vi phạm luật (`config/rules/image_prompt.yaml`) ⇒ gọi LLM sửa
    lại đúng mục lỗi thay vì ghép chuỗi cứng bằng code."""
    from app.mode_c_pipeline import plan_art_set_prompts

    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src")
    bad_prompt = "An empty dark concrete tunnel."
    repaired_prompt = (
        "Empty 16:9 wide view of a damp abandoned concrete tunnel under cold chiaroscuro "
        "lighting, rendered in charcoal and slate blue deep shadow. "
        "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework, "
        "painterly cel shading, cinematic chiaroscuro, volumetric haze."
    )
    image_adapter = _FakeGeminiAdapter([])
    text_adapter = _FakeGeminiAdapter(
        [
            {"assets": [{"label": "bg_01_tunnel", "prompt": bad_prompt}]},
            {"assets": [{"label": "bg_01_tunnel", "prompt": repaired_prompt}]},
        ]
    )
    text_adapter.kind = "router_text"
    bridge = GeminiBridge(image_adapter, repository=repo, episode_id=episode["id"], text_adapter=text_adapter)

    plan = plan_art_set_prompts(
        bridge,
        load_mode_c_prompts(),
        title="T",
        characters=[],
        backgrounds=[{"label": "bg_01_tunnel", "hint": "tunnel", "scene_numbers": [1]}],
        scene_context=[{"number": 1, "visual_description": "Dark tunnel"}],
        context=_context_with_art_direction(repo, project["id"]),
    )

    assert len(text_adapter.calls) == 2
    assert plan[0]["prompt"] == repaired_prompt


def test_mode_a_generate_starting_frame_uses_existing_llm_prompt_verbatim(tmp_path: Path) -> None:
    """Mode A (`generate_starting_frame`) phải dùng nguyên văn `scene['prompt']`
    do LLM viết nếu hợp lệ — KHÔNG ghi đè bằng template ghép code."""
    from app.media import generate_starting_frame

    llm_prompt = (
        "16:9 atmospheric wide view of an empty rain-slicked Appalachian creek bed at dawn, "
        "pale moonlight cutting across wet limestone in charcoal, ivory, and slate blue deep shadow. "
        "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework, "
        "painterly cel shading, cinematic chiaroscuro, volumetric haze."
    )
    seen_prompts: list[str] = []

    class _CaptureProvider:
        def generate_image(self, prompt: str, output_path: Path) -> Path:
            seen_prompts.append(prompt)
            output_path.parent.mkdir(parents=True, exist_ok=True)
            output_path.write_bytes(b"\x89PNG\r\n\x1a\nok")
            return output_path

    scene = {
        "number": 1,
        "shot_type": "wide_establishing",
        "visual_description": "Empty creek bed at dawn",
        "prompt": llm_prompt,
    }
    res = generate_starting_frame(scene, _CaptureProvider(), tmp_path)
    assert seen_prompts == [llm_prompt]
    assert res["prompt"] == llm_prompt


def test_mode_a_build_storyboard_scenes_uses_llm_authored_image_prompts() -> None:
    """Mode A (`build_storyboard_scenes`) khi có LLM thật phải để LLM viết trọn
    vẹn `scene['prompt']`, không ghép cứng bằng `build_victor_kane_image_prompt`."""
    from app.jobs import build_storyboard_scenes
    from app.providers import LLMProvider

    llm_prompt = (
        "16:9 moody establishing frame of a deserted wooden hallway at midnight, "
        "faint lantern lighting casting charcoal and amber deep shadow across peeling wallpaper. "
        "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework, "
        "painterly cel shading, cinematic chiaroscuro, volumetric haze."
    )

    class _FakeRealLLM(LLMProvider):
        def __init__(self) -> None:
            self.calls = 0

        def generate(self, messages: list[dict[str, str]]) -> str:
            self.calls += 1
            if self.calls == 1:
                return "| Scene | Scene Visual Description |\n|---|---|\n| 1 | [BEAT:dread] Empty hallway at midnight |"
            return json.dumps({"prompts": [{"scene_number": 1, "prompt": llm_prompt}]})

    llm = _FakeRealLLM()
    scenes = build_storyboard_scenes("The wooden hallway groaned in the dark.", llm_provider=llm)
    assert len(scenes) == 1
    assert scenes[0]["prompt"] == llm_prompt
    assert "Subject and environment:" not in scenes[0]["prompt"]


def test_infer_subject_ignores_common_words_and_maps_narrator() -> None:
    """Không khớp nhầm từ phổ thông ('white', 'lane') vào thực thể tập khác,
    và map `narrator` / `người kể chuyện` về nhân vật chính của series."""
    characters = [
        {"name": "Victor Kane", "profile": "first-person narrator and chronicler"},
        {"name": "The Sea Entity (Woman in White)", "profile": "maritime apparition"},
        {"name": "Cedar Lane Entity", "profile": "shadow figure"},
    ]
    # "white" và "lane" trong mô tả cảnh KHÔNG được kéo 2 thực thể hải đăng vào.
    env_scene = {
        "subject": "",
        "visual_description": "A white flashlight beam illuminates a dark muddy lane.",
    }
    assert infer_subject(env_scene, characters) == ""

    narrator_scene = {
        "subject": "người kể chuyện, T.",
        "visual_description": "He walks down the dark lane with a white flashlight.",
    }
    assert infer_subject(narrator_scene, characters) == "Victor Kane"


# ---------------------------------------------------------------------------
# 17. Biến thể nhân vật theo nhóm hành động/đạo cụ cần thiết (PO 2026-12-18)
# ---------------------------------------------------------------------------


def test_character_action_variants_groups_prop_actions_and_includes_neutral_base() -> None:
    """Mỗi nhân vật có mặt được sinh: 1 bản trung tính tay không + các biến thể
    theo nhóm hành động/đạo cụ thực sự cần từ `acting_directions` (gộp trùng)."""
    from app.mode_c_pipeline import character_action_variants

    characters = [{"name": "Victor Kane", "profile": "first-person narrator"}]
    scenes = [
        {"number": 1, "subject": "narrator", "visual_description": "Standing by the road"},
        {"number": 43, "subject": "narrator", "visual_description": "Taking steel flashlight"},
        {"number": 44, "subject": "narrator", "visual_description": "Sweeping steel flashlight beam"},
        {"number": 47, "subject": "narrator", "visual_description": "Phone light in tunnel"},
    ]
    acting = {
        "scenes": [
            {"scene_number": 1, "subject_type": "human", "rig_mode": "subtle_human", "motivation": "observe"},
            {
                "scene_number": 43,
                "subject_type": "human",
                "rig_mode": "purposeful_prop_action",
                "motivation": "take flashlight",
                "required_action_asset": "steel flashlight, glove box",
            },
            {
                "scene_number": 44,
                "subject_type": "human",
                "rig_mode": "purposeful_prop_action",
                "motivation": "sweep beam",
                "required_action_asset": "steel flashlight beam, tunnel darkness",
            },
            {
                "scene_number": 47,
                "subject_type": "human",
                "rig_mode": "purposeful_prop_action",
                "motivation": "check tunnel with phone",
                "required_action_asset": "phone flashlight, distant light",
            },
        ]
    }
    grouped = character_action_variants(acting, scenes, characters)
    vk = grouped["Victor Kane"]
    # 1 bản trung tính (variant == "") + 2 biến thể đạo cụ (flashlight gộp 43+44, phone 47).
    assert vk[0]["variant"] == ""
    variants = {item["variant"]: item["scenes"] for item in vk[1:]}
    assert len(variants) == 2
    assert any(set(nums) >= {43, 44} for nums in variants.values())
    assert any(47 in nums for nums in variants.values())


def test_make_art_set_persists_base_and_action_variants_as_distinct_assets(
    repo: StudioRepository,
) -> None:
    """Các biến thể cùng nhân vật phải được lưu thành các dòng `assets` riêng biệt
    (không ghi đè lẫn nhau) và bước ⑥ gán đúng biến thể theo scene."""
    from app.mode_c_pipeline import build_scene_spec_direct, character_action_variants

    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src")
    characters = [{"name": "Victor Kane", "profile": "first-person narrator"}]
    scenes = [
        {"number": 1, "subject": "narrator", "environment": "road", "visual_description": "Empty road"},
        {"number": 43, "subject": "narrator", "environment": "tunnel", "visual_description": "Flashlight"},
    ]
    acting = {
        "scenes": [
            {"scene_number": 1, "subject_type": "human", "rig_mode": "subtle_human", "motivation": "watch"},
            {
                "scene_number": 43,
                "subject_type": "human",
                "rig_mode": "purposeful_prop_action",
                "motivation": "hold flashlight",
                "required_action_asset": "steel flashlight, tunnel",
            },
        ]
    }
    char_variants = character_action_variants(acting, scenes, characters)
    variant_label = f"Victor Kane__{char_variants['Victor Kane'][1]['variant']}"

    valid_bg = (
        "16:9 empty abandoned tunnel in charcoal and slate blue under chiaroscuro lighting. "
        "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework."
    )
    valid_base = (
        "16:9 isolated neutral figure of Victor Kane, hands empty, matching reference image character identity, "
        "charcoal coat with fur collar, vest, ring, chiaroscuro lighting. "
        "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework."
    )
    valid_flash = (
        "16:9 isolated figure of Victor Kane holding a steel flashlight aimed forward, matching reference image "
        "character identity, charcoal coat with fur collar, vest, ring, chiaroscuro lighting. "
        "STYLE LOCK: 2.5D dark comic-book illustration, tightly inked linework."
    )
    image_adapter = _FakeGeminiAdapter([b"\x89PNGbg", b"\x89PNGbase", b"\x89PNGflash"])
    text_adapter = _FakeGeminiAdapter(
        [
            {"assets": [{"label": "bg_01_tunnel", "prompt": valid_bg}]},
            {
                "assets": [
                    {"label": "Victor Kane", "prompt": valid_base},
                    {"label": variant_label, "prompt": valid_flash},
                ]
            },
        ]
    )
    text_adapter.kind = "router_text"
    bridge = GeminiBridge(image_adapter, repository=repo, episode_id=episode["id"], text_adapter=text_adapter)
    created = make_art_set(
        bridge,
        load_mode_c_prompts(),
        title="T",
        brand_bible="",
        characters=characters,
        assets_dir=repo.database_path.parent / "outputs" / episode["id"] / "assets",
        repository=repo,
        episode_id=episode["id"],
        backgrounds=[{"label": "bg_01_tunnel", "hint": "tunnel", "scene_numbers": [1, 43]}],
        character_states=char_variants,
        scene_context=scenes,
        context=_context_with_art_direction(repo, project["id"]),
    )

    assert len(created) == 3
    stored = repo.list_assets(episode["id"])
    assert len(stored) == 3, "base + action variant phải lưu thành 2 dòng character riêng trong DB"

    asset_paths = asset_key_map(stored)
    spec_neutral = build_scene_spec_direct(
        scenes[0],
        backgrounds=[{"label": "bg_01_tunnel", "scene_numbers": [1, 43]}],
        asset_paths=asset_paths,
        characters=characters,
        acting_row=acting["scenes"][0],
        character_variants=char_variants,
    )
    spec_action = build_scene_spec_direct(
        scenes[1],
        backgrounds=[{"label": "bg_01_tunnel", "scene_numbers": [1, 43]}],
        asset_paths=asset_paths,
        characters=characters,
        acting_row=acting["scenes"][1],
        character_variants=char_variants,
    )
    assert spec_neutral["assets"]["character"] == "character_victor_kane"
    assert spec_action["assets"]["character"] == scene_asset_key("character", variant_label)


# ---------------------------------------------------------------------------
# 18. Trích dàn nhân vật của tập (`extract_episode_cast`) + hỗ trợ 2 nhân vật
# ---------------------------------------------------------------------------


def test_extract_episode_cast_merges_roster_and_adds_guest_characters() -> None:
    """`extract_episode_cast` giữ nguyên profile của nhân vật cố định có mặt
    (Victor Kane), bỏ nhân vật tập khác (Sea Entity), và thêm nhân vật khách
    của tập (T., Emma) kèm aliases."""
    from app.mode_c_pipeline import extract_episode_cast

    project_characters = [
        {"name": "Victor Kane", "profile": "Canonical Victor profile from DB."},
        {"name": "The Sea Entity (Woman in White)", "profile": "Lighthouse ghost."},
    ]
    adapter = _FakeGeminiAdapter(
        [
            {
                "characters": [
                    {
                        "name": "Victor Kane",
                        "aliases": ["narrator", "I", "người kể chuyện"],
                        "role": "protagonist",
                        "profile": "LLM summary should NOT overwrite canonical DB profile",
                        "from_roster": True,
                    },
                    {
                        "name": "T.",
                        "aliases": ["T.", "T"],
                        "role": "supporting",
                        "profile": "Late-20s wiry man in a worn flannel jacket and jeans.",
                        "from_roster": False,
                    },
                    {
                        "name": "Emma",
                        "aliases": ["Emma"],
                        "role": "supporting",
                        "profile": "Early-30s sharp-eyed woman in a muted wool sweater.",
                        "from_roster": False,
                    },
                ]
            }
        ]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1", text_adapter=adapter)
    cast = extract_episode_cast(
        bridge,
        title="Tunnel",
        script="T. drove the Ford Escape. Later Emma watched my ring hand.",
        project_characters=project_characters,
    )

    assert [c["name"] for c in cast] == ["Victor Kane", "T.", "Emma"]
    # Profile gốc trong roster của Victor Kane PHẢI được giữ nguyên.
    assert cast[0]["profile"] == "Canonical Victor profile from DB."
    assert "người kể chuyện" in cast[0]["aliases"]
    assert cast[1]["profile"].startswith("Late-20s")


def test_two_character_scene_assigns_primary_and_secondary_and_renders_clean_html(
    tmp_path: Path,
) -> None:
    """Scene có 2 nhân vật (Victor Kane + T.) ⇒ gán đủ `character` +
    `character_secondary` ở 2 phía đối diện trong `comic_scene_v2.html`."""
    from app.mode_b import build_composition, resolve_template
    from app.mode_b_contract import assert_valid_template
    from app.mode_c_pipeline import build_scene_spec_direct, infer_subjects

    cast = [
        {"name": "Victor Kane", "aliases": ["narrator", "người kể chuyện"], "profile": "protagonist"},
        {"name": "T.", "aliases": ["T.", "T"], "profile": "driver friend"},
    ]
    scene = {
        "number": 13,
        "subject": "người kể chuyện, T.",
        "shot_type": "medium shot",
        "visual_description": "Inside car with T. driving and narrator watching.",
    }
    assert infer_subjects(scene, cast) == ["Victor Kane", "T."]

    assets_dir = tmp_path / "assets"
    assets_dir.mkdir(parents=True)
    bg_file = assets_dir / "background_bg_01_car.png"
    vk_file = assets_dir / "character_victor_kane.png"
    t_file = assets_dir / "character_t.png"
    for f in (bg_file, vk_file, t_file):
        f.write_bytes(b"\x89PNG\r\n\x1a\nx")

    asset_paths = {
        "background_bg_01_car": str(bg_file),
        "character_victor_kane": str(vk_file),
        "character_t": str(t_file),
    }
    spec = build_scene_spec_direct(
        scene,
        backgrounds=[{"label": "bg_01_car", "scene_numbers": [13]}],
        asset_paths=asset_paths,
        characters=cast,
        duration_seconds=5.0,
    )
    assert spec["assets"]["character"] == "character_victor_kane"
    assert spec["assets"]["character_secondary"] == "character_t"
    assert spec["variables"]["char_secondary_align"] != spec["variables"]["char_align"]

    # Render HTML thật qua Mode B contract với đường dẫn đã giải khoá.
    resolved_spec = {
        **spec,
        "assets": {layer: asset_paths[key] for layer, key in spec["assets"].items()},
    }
    html = build_composition(resolved_spec, resolve_template("comic_scene_v2.html"), assets_root=assets_dir)
    assert_valid_template(html)
    assert "./character_victor_kane.png" in html
    assert "./character_t.png" in html


def test_assemble_final_handles_large_episode_without_long_windows_cmdline(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Tập 100+ clip KHÔNG được tạo dòng lệnh FFmpeg > 32KB (gây `[WinError 206]`
    trên Windows) — phải dùng file concat với đường dẫn absolute POSIX (AGENTS §6)."""
    from app import mode_c_pipeline as pipeline_mod

    clips_dir = tmp_path / "clips"
    clips_dir.mkdir(parents=True)
    plan: list[dict[str, Any]] = []
    clips: dict[int, str] = {}
    for i in range(1, 121):
        p = clips_dir / f"scene-{i:03d}.mp4"
        p.write_bytes(b"\x00" * 16)
        clips[i] = str(p)
        plan.append({"scene_number": i, "start_seconds": 0.0, "end_seconds": 5.0, "playback_rate": 1.0})

    commands: list[list[str]] = []

    def _fake_run(command, **_kwargs):
        commands.append(list(command))
        Path(command[-1]).write_bytes(b"final-video")
        return _FakeCompleted()

    monkeypatch.setattr(pipeline_mod.subprocess, "run", _fake_run)
    out = assemble_final(plan=plan, clips=clips, output_dir=tmp_path, ffmpeg_path="ffmpeg")
    assert out.is_file()
    assert commands, "phải gọi ffmpeg"
    for cmd in commands:
        # Không lệnh nào được dài quá giới hạn Windows CreateProcess.
        assert sum(len(arg) + 1 for arg in cmd) < 4000
    concat_file = tmp_path / "assemble_concat.txt"
    assert concat_file.is_file()
    content = concat_file.read_text(encoding="utf-8")
    assert "\\" not in content, "đường dẫn trong file concat phải là POSIX (AGENTS §6)"
    assert "scene-120.mp4" in content


# ---------------------------------------------------------------------------
# Acting Direction → Step ⑤ / ⑥ / ⑦ end-to-end obedience (PO 2026-12-18)
# ---------------------------------------------------------------------------


def test_acting_policy_declares_camera_motions_and_tension_levels() -> None:
    """`acting_direction.yaml` phải định nghĩa camera_motions và tension_levels."""
    from app.acting_direction import load_acting_policy, validate_scene_acting

    policy = load_acting_policy()
    assert {"static", "slow_drift", "slow_push", "handheld_shake", "jolt"}.issubset(policy.camera_motions)
    assert {"calm", "uneasy", "dread", "climax"}.issubset(policy.tension_levels)

    clean = validate_scene_acting(
        {
            "scene_number": 50,
            "subject_type": "entity",
            "rig_mode": "uncanny_horror_rig",
            "motivation": "Bóng đen rình rập ngoài rìa sáng",
            "active_joints": ["full_body_warp"],
            "camera_motion": "handheld_shake",
            "tension_level": "dread",
        },
        policy=policy,
    )
    assert clean["camera_motion"] == "handheld_shake"
    assert clean["tension_level"] == "dread"


def test_build_scene_spec_direct_obeys_acting_direction_camera_fx_and_rig() -> None:
    """Bước ⑥ PHẢI đọc và áp dụng chỉ đạo diễn xuất vào variables của template:
    - Nền mặc định `static` (đứng yên, không còn zoom lặp giật cục mọi cảnh).
    - `template_hint` có 'push-in' trên nền mới → `slow_push`, nhưng nếu trùng nền
      liên tiếp với cảnh trước (`prev_background_key`) thì ép về `static` để tránh giật lùi!
    - `prop_beam` / flashlight sweep → `fx_mode == 'flashlight_sweep'`.
    - `uncanny_horror_rig` / `entity` → `rig_mode == 'uncanny_horror_rig'`,
      `tension_level == 'dread'`, không làm mờ nhân vật chính (`char_opacity == '0.97'`).
    """
    from app.mode_c_pipeline import build_scene_spec_direct

    cast = [
        {"name": "Victor Kane", "aliases": ["narrator"]},
        {"name": "Shadow Stalker", "aliases": ["entity", "shadow"], "role": "entity"},
    ]
    asset_paths = {
        "background_bg_01_car": "/tmp/bg_car.png",
        "background_bg_02_tunnel": "/tmp/bg_tunnel.png",
        "character_victor_kane": "/tmp/vk.png",
        "character_victor_kane_steel_flashlight": "/tmp/vk_flash.png",
        "character_shadow_stalker": "/tmp/shadow.png",
    }
    bgs = [
        {"label": "bg_01_car", "scene_numbers": [1, 2]},
        {"label": "bg_02_tunnel", "scene_numbers": [44, 50, 64]},
    ]
    variants = {
        "Victor Kane": [
            {"variant": "", "prop": "", "scenes": [1, 2]},
            {"variant": "steel_flashlight", "prop": "steel flashlight", "scenes": [44, 64]},
        ]
    }

    # 1. Cảnh thường → nền static, không zoom.
    spec_calm = build_scene_spec_direct(
        {"number": 1, "subject": "narrator", "shot_type": "medium shot", "environment": "inside car"},
        backgrounds=bgs,
        asset_paths=asset_paths,
        characters=cast,
        acting_row={
            "scene_number": 1,
            "subject_type": "human",
            "rig_mode": "subtle_human",
            "template_hint": "Static two-shot trong xe",
        },
        character_variants=variants,
        duration_seconds=6.0,
    )
    assert spec_calm["variables"]["camera_motion"] == "static"
    assert spec_calm["variables"]["rig_mode"] == "subtle_human"
    assert spec_calm["variables"]["tension_level"] == "calm"
    assert spec_calm["variables"]["fx_mode"] == "ambient"

    # 2. Cảnh liền kề TRÙNG NỀN dù hint ghi push-in → vẫn giữ static để không giật lùi!
    spec_same_bg = build_scene_spec_direct(
        {"number": 2, "subject": "narrator", "shot_type": "medium shot", "environment": "inside car"},
        backgrounds=bgs,
        asset_paths=asset_paths,
        characters=cast,
        acting_row={
            "scene_number": 2,
            "subject_type": "human",
            "rig_mode": "subtle_human",
            "template_hint": "Slow push-in",
        },
        character_variants=variants,
        duration_seconds=6.0,
        prev_background_key="background_bg_01_car",
    )
    assert spec_same_bg["variables"]["camera_motion"] == "static"

    # 3. Cảnh đèn pin quét (`prop_beam`) → bật `flashlight_sweep`!
    spec_torch = build_scene_spec_direct(
        {"number": 44, "subject": "narrator", "shot_type": "low-angle close-up", "environment": "abandoned tunnel"},
        backgrounds=bgs,
        asset_paths=asset_paths,
        characters=cast,
        acting_row={
            "scene_number": 44,
            "subject_type": "prop_pov",
            "rig_mode": "purposeful_prop_action",
            "active_joints": ["prop_beam", "wrist_prop"],
            "template_hint": "flashlight POV sweep",
        },
        character_variants=variants,
        duration_seconds=7.0,
        prev_background_key="background_bg_01_car",
    )
    assert spec_torch["variables"]["fx_mode"] == "flashlight_sweep"
    assert spec_torch["variables"]["rig_mode"] == "purposeful_prop_action"

    # 4. Cảnh `uncanny_horror_rig` có entity + người → chèn entity vào secondary,
    # bật hiệu ứng kinh dị + rung/giật, KHÔNG làm mờ nhân vật chính!
    spec_entity = build_scene_spec_direct(
        {"number": 64, "subject": "narrator", "shot_type": "wide shot", "environment": "abandoned tunnel"},
        backgrounds=bgs,
        asset_paths=asset_paths,
        characters=cast,
        acting_row={
            "scene_number": 64,
            "subject_type": "entity",
            "rig_mode": "uncanny_horror_rig",
            "active_joints": ["full_body_warp", "head"],
            "template_hint": "roadside_entity_intersecting_flashlight_beam",
        },
        character_variants=variants,
        duration_seconds=7.0,
    )
    assert spec_entity["variables"]["rig_mode"] == "uncanny_horror_rig"
    assert spec_entity["variables"]["tension_level"] in ("dread", "climax")
    assert spec_entity["variables"]["camera_motion"] in ("handheld_shake", "jolt")
    assert spec_entity["variables"]["char_opacity"] == "0.97"
    assert spec_entity["assets"].get("character_secondary") == "character_shadow_stalker"
    assert spec_entity["variables"]["entity_layer"] == "secondary"


def test_comic_scene_v2_obeys_static_and_horror_acting_directives(tmp_path: Path) -> None:
    """`comic_scene_v2.html` phải bỏ zoom chồng 2 lớp, giữ nền đứng yên khi `static`,
    nhận chỉ đạo `camera_motion`/`rig_mode`/`fx_mode`/`tension_level` và vẫn pass contract."""
    from app.mode_b import build_composition, motion_capability, resolve_template
    from app.mode_b_contract import assert_valid_template

    assets_dir = tmp_path / "assets"
    assets_dir.mkdir(parents=True)
    bg = assets_dir / "bg.png"
    ch = assets_dir / "ch.png"
    for f in (bg, ch):
        f.write_bytes(b"\x89PNG\r\n\x1a\nx")

    template_html = resolve_template("comic_scene_v2.html")
    # Không còn 2 lớp scale 1.075 × 1.12 hardcode như trước.
    assert "scale(1.12)" not in template_html

    for mode_vars in (
        {
            "char_height": "90%",
            "char_align": "flex-end",
            "char_opacity": "0.97",
            "camera_motion": "static",
            "rig_mode": "subtle_human",
            "fx_mode": "ambient",
            "tension_level": "calm",
            "entity_layer": "none",
        },
        {
            "char_height": "96%",
            "char_align": "center",
            "char_opacity": "0.97",
            "camera_motion": "jolt",
            "rig_mode": "uncanny_horror_rig",
            "fx_mode": "flashlight_sweep",
            "tension_level": "dread",
            "entity_layer": "secondary",
        },
    ):
        html = build_composition(
            {
                "scene_number": 1,
                "template": "comic_scene_v2.html",
                "duration_seconds": 6.0,
                "assets": {"background": str(bg), "character": str(ch)},
                "variables": mode_vars,
            },
            template_html,
            assets_root=assets_dir,
        )
        assert_valid_template(html)
        cap = motion_capability(html)
        assert cap.meets_minimum is True, f"Failed motion_capability: {cap}"
        assert f'data-camera-motion="{mode_vars["camera_motion"]}"' in html
        assert f'data-rig-mode="{mode_vars["rig_mode"]}"' in html
        assert f'data-fx-mode="{mode_vars["fx_mode"]}"' in html
