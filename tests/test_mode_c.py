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
    build_storyboard,
    direct_acting,
    extract_beats,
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
        self.calls.append(
            {"kind": "json", "prompt": prompt, "system": system_instruction, "schema": schema}
        )
        payload = self._next("json")
        return payload, {"candidates": [{"content": {"parts": [{"text": json.dumps(payload)}]}}]}, model or self.text_model

    def generate_text(self, prompt, *, system_instruction="", model=""):
        self.calls.append({"kind": "text", "prompt": prompt, "system": system_instruction})
        payload = self._next("text")
        return payload, {"candidates": [{"content": {"parts": [{"text": payload}]}}]}, model or self.text_model

    def generate_image(self, prompt, *, model="", aspect_ratio="1:1", image_size="2K", background="transparent"):
        self.calls.append(
            {"kind": "image", "prompt": prompt, "aspect_ratio": aspect_ratio, "background": background}
        )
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

    payload = {
        "steps": [
            {"type": "model_output", "content": [{"type": "text", "text": "not json"}]}
        ]
    }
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
                "content": [
                    {"type": "image", "data": base64.b64encode(png_bytes).decode("ascii")}
                ],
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
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1", project_id="pr-1")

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
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1")

    with pytest.raises(ModeCBlocked) as caught:
        bridge.generate_json("write_script", "prompt", schema=SCRIPT_SCHEMA)

    assert caught.value.blocked_reason == "gemini_quota"
    assert len(recorder.traces) == 1
    assert recorder.traces[0]["error"]
    assert recorder.traces[0]["response"] is None


def test_bridge_records_image_trace_with_modality() -> None:
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter([b"\x89PNG\r\n\x1a\nfake"])
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1")

    data = bridge.generate_image("make_art_set", "prompt", background="transparent")

    assert data.startswith(b"\x89PNG")
    assert recorder.traces[0]["modality"] == "image"
    assert recorder.traces[0]["request"]["response_format"]["mime_type"] == "image/png"


def test_bridge_without_tracer_still_works() -> None:
    adapter = _FakeGeminiAdapter([{"script": "x"}])
    bridge = GeminiBridge(adapter, repository=object(), episode_id="ep-1")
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
    beats = extract_beats(bridge, load_mode_c_prompts(), title="T", source="SRC")
    assert beats == [{"beat": "cánh cửa mở", "tension": 1.0}]


def test_extract_beats_rejects_empty_source() -> None:
    adapter = _FakeGeminiAdapter()
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
    with pytest.raises(ModeCContractError):
        extract_beats(bridge, load_mode_c_prompts(), title="T", source="   ")


def test_extract_beats_rejects_empty_beats_list() -> None:
    adapter = _FakeGeminiAdapter([{"beats": []}])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
    with pytest.raises(ModeCContractError):
        extract_beats(bridge, load_mode_c_prompts(), title="T", source="SRC")


def test_write_script_returns_prose() -> None:
    """Bước ② trả PROSE (guide gốc yêu cầu 1 khối văn bản), không phải JSON."""
    adapter = _FakeGeminiAdapter(["Victor bước vào."])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
    script = write_script(
        bridge, load_mode_c_prompts(), title="T", brand_bible="B", beats=[{"beat": "a"}]
    )
    assert script == "Victor bước vào."


def test_write_script_uses_the_original_authoring_guide() -> None:
    """Bước ② phải nối HƯỚNG DẪN GỐC của kênh vào system instruction."""
    adapter = _FakeGeminiAdapter(["prose"])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
    write_script(bridge, load_mode_c_prompts(), title="T", brand_bible="B", beats=[])
    system = adapter.calls[0]["system"]
    # Dấu hiệu của guide gốc: cấu trúc 5 phần + luật AI-Proofing + độ dài.
    assert "Hook" in system or "HOOK" in system
    assert "Ironic Lesson" in system or "IRONIC" in system.upper()
    assert "AI-Proofing" in system or "AI-Proofed" in system


def test_write_script_rejects_empty_script() -> None:
    adapter = _FakeGeminiAdapter(["   "])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
    with pytest.raises(ModeCContractError):
        write_script(bridge, load_mode_c_prompts(), title="T", brand_bible="", beats=[])


def test_build_storyboard_splits_by_code_not_by_llm() -> None:
    """Số scene do CODE quyết định (như Mode B), LLM chỉ trang trí.

    Lý do (đo thật 2026-12-17): để LLM tự chia, model trả 24 scene cho 856 từ
    ⇒ master 5,7 phút thay vì 15. Tập Mode B đã publish: 136 scene / 19,3 phút.
    """
    script = ". ".join(f"Câu {i} đủ dài để tách riêng thành một scene" for i in range(12))
    adapter = _FakeGeminiAdapter(
        [{"scenes": [{"number": 1, "visual_description": "v1", "shot_type": "wide"}]}]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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


def test_build_storyboard_keeps_narration_when_llm_omits_it() -> None:
    """LLM không trả `narration` ⇒ lấy lời kể do code cắt (không mất lời)."""
    script = "Câu một đủ dài. Câu hai cũng đủ dài để là một scene riêng."
    adapter = _FakeGeminiAdapter([{"scenes": [{"number": 1, "visual_description": "v"}]}])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
    scenes = build_storyboard(bridge, load_mode_c_prompts(), title="T", script=script)
    assert scenes[0]["narration"]
    assert scenes[0]["visual_description"] == "v"


def test_build_storyboard_rejects_empty_script() -> None:
    adapter = _FakeGeminiAdapter([{"scenes": []}])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
    result = direct_acting(bridge, load_mode_c_prompts(), title="T", scenes=[{"number": 1}])
    assert result["scenes"][0]["rig_mode"] == "none"


def test_make_art_set_writes_images_and_records_assets(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d")
    episode = repo.create_episode(project["id"], "T", "u", "src")
    adapter = _FakeGeminiAdapter(
        [
            {
                "assets": [
                    {"kind": "character", "label": "Victor Kane", "prompt": "p1"},
                    {"kind": "background", "label": "bg_01_hallway", "prompt": "p2"},
                ]
            },
            b"\x89PNG\r\n\x1a\none",
            b"\x89PNG\r\n\x1a\ntwo",
        ]
    )
    bridge = GeminiBridge(adapter, repository=repo, episode_id=episode["id"])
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
    adapter = _FakeGeminiAdapter(
        [
            {
                "assets": [
                    {"kind": "character", "label": "A", "prompt": "p1"},
                    {"kind": "background", "label": "bg_01_b", "prompt": "p2"},
                ]
            },
            b"x",
            b"y",
        ]
    )
    bridge = GeminiBridge(adapter, repository=repo, episode_id=episode["id"])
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
    )
    image_calls = [call for call in adapter.calls if call["kind"] == "image"]
    backgrounds = [call["background"] for call in image_calls]
    assert "transparent" in backgrounds
    assert "opaque" in backgrounds


def test_make_scene_specs_requires_mandatory_layers() -> None:
    adapter = _FakeGeminiAdapter(
        [{"specs": [{"scene_number": 1, "template": "comic_scene_v2.html", "assets": {"background": "b.png"}}]}]
    )
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
    with pytest.raises(ModeCAssetError):
        make_scene_specs(
            bridge,
            load_mode_c_prompts(),
            scene={"number": 1, "narration": "n"},
            asset_paths={"background_hallway": "b.png"},
            templates=["comic_scene_v2.html"],
            duration_seconds=5.0,
        )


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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
    spec = make_scene_specs(
        bridge,
        load_mode_c_prompts(),
        scene={"number": 1, "narration": "n"},
        asset_paths={},
        templates=["comic_scene_v2.html"],
        duration_seconds=5.0,
    )
    assert spec["duration_seconds"] == 5.0
    assert spec["assets"] == {
        "background": "background_hallway",
        "character": "character_victor",
    }
    assert spec["variables"] == {"ink": "#101010"}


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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    adapter = _FakeGeminiAdapter(responses)
    return GeminiBridge(adapter, repository=repo, episode_id=episode_id)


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

    bridge = _mode_c_bridge_for(
        repo, episode["id"], []
    )
    bridge.adapter.error = ProviderQuotaExceeded("429", provider_id="gemini")
    runner = JobRunner(repo, media_provider=_ForbiddenMediaProvider(), mode_c_bridge=bridge)
    job = runner.enqueue(episode["id"], "rewrite")
    result = runner.run(job["id"])

    assert result["status"] == "failed"
    assert result["result"]["blocked_reason"] == "gemini_quota"
    # Trace vẫn được ghi để PO thấy lời gọi đã đi (D-134).
    traces = repo.list_llm_calls(episode["id"])
    assert len(traces) == 1
    assert traces[0]["error"]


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
                "scenes": [
                    {"scene_number": 1, "subject_type": "human", "rig_mode": "none"}
                ],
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
            {"assets": [{"kind": "background", "label": "bg_01_hallway", "prompt": "p"}]},
            b"\x89PNG\r\n\x1a\nbg",
            {
                "specs": [
                    {
                        "scene_number": 1,
                        "template": "comic_scene_v2.html",
                        "assets": {
                            "background": "background_hallway",
                            "character": "background_hallway",
                        },
                    }
                ]
            },
        ],
    )
    runner = JobRunner(repo, media_provider=_ForbiddenMediaProvider(), mode_c_bridge=bridge)
    job = runner.enqueue(episode["id"], "assets")
    result = runner.run(job["id"])

    assert result["status"] == "completed", result.get("error")
    assert len(repo.list_assets(episode["id"])) == 1
    specs = repo.list_specs(episode["id"])
    assert len(specs) == 1
    assert specs[0]["scene_number"] == 1
    assert repo.get_episode(episode["id"])["status"] == EpisodeStatus.ASSETS_READY.value


def test_mode_c_full_pipeline_reaches_final_review(
    repo: StudioRepository, monkeypatch: pytest.MonkeyPatch
) -> None:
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

    bridge = _mode_c_bridge_for(
        repo,
        episode["id"],
        [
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
            {"assets": [{"kind": "background", "label": "bg_01_hallway", "prompt": "p"}]},
            b"\x89PNG\r\n\x1a\nbg",
            {
                "specs": [
                    {
                        "scene_number": 1,
                        "template": "comic_scene_v2.html",
                        "assets": {
                            "background": "background_hallway",
                            "character": "background_hallway",
                        },
                    }
                ]
            },
            {"edl": [{"scene_number": 1, "start_seconds": 0, "end_seconds": 5, "playback_rate": 1.0}]},
        ],
    )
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

    # Bước ⑧ — EDL + ghép master.
    episode_row = repo.get_episode(episode["id"])
    episode_row["storyboard"][0]["video_path"] = str(
        repo.database_path.parent / "outputs" / episode["id"] / "clips" / "scene-001.mp4"
    )
    repo.update_episode(episode["id"], storyboard=episode_row["storyboard"])
    job = runner.enqueue(episode["id"], "assemble")
    result = runner.run(job["id"])

    assert result["status"] == "completed", result.get("error")
    assert rendered == [1]
    # `resume()` phải đưa tập tới `awaiting_final_review` — D-136: Mode C chạy
    # `assemble` tường minh, không nhảy thẳng VIDEO_READY → AWAITING_FINAL_REVIEW.
    assert production.resume(episode["id"])["status"] == EpisodeStatus.AWAITING_FINAL_REVIEW.value
    # PO xem được mọi lời gọi LLM (D-134).
    traces = repo.list_llm_calls(episode["id"])
    assert len(traces) >= 6
    assert {trace["step"] for trace in traces} >= {
        "extract_beats",
        "write_script",
        "build_storyboard",
        "direct_acting",
        "make_art_set",
        "make_scene_specs",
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
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1")

    text = bridge.generate_text("bước", "prompt", system_instruction="sys")

    assert text == "dòng thuần"
    assert recorder.traces[0]["modality"] == "text"
    assert recorder.traces[0]["parsed"] == {"text": "dòng thuần"}


def test_bridge_generate_text_blocks_on_provider_error() -> None:
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter(error=ProviderQuotaExceeded("429", provider_id="gemini"))
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1")

    with pytest.raises(ModeCBlocked):
        bridge.generate_text("bước", "prompt")

    assert recorder.traces[0]["error"]
    assert recorder.traces[0]["parsed"] is None


def test_bridge_generate_json_wraps_unexpected_error_as_contract_error() -> None:
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter(error=RuntimeError("socket hỏng"))
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1")

    with pytest.raises(ModeCContractError):
        bridge.generate_json("write_script", "prompt", schema=SCRIPT_SCHEMA)

    assert "socket hỏng" in recorder.traces[0]["error"]


def test_bridge_generate_image_wraps_unexpected_error() -> None:
    recorder = _RecordingRepository()
    adapter = _FakeGeminiAdapter(error=RuntimeError("ảnh hỏng"))
    bridge = GeminiBridge(adapter, repository=recorder, episode_id="ep-1")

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

    adapter = GeminiAdapter(
        "gemini", auth={"type": "header", "name": "x-goog-api-key", "value": "k"}
    )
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

    payload = {
        "steps": [
            {"type": "model_output", "content": [{"type": "text", "text": "[1, 2]"}]}
        ]
    }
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

    payload = {
        "steps": [
            {"type": "model_output", "content": [{"type": "text", "text": "thuần"}]}
        ]
    }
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


def test_router_text_adapter_rejects_non_json(monkeypatch: pytest.MonkeyPatch) -> None:
    from app.platform.adapters import router_text as router_module

    payload = {"choices": [{"message": {"content": "không phải json"}}]}
    monkeypatch.setattr(
        router_module,
        "http_post_json",
        lambda *args, **kwargs: json.dumps(payload).encode("utf-8"),
    )
    adapter = router_module.RouterTextAdapter("router_text", text_model="m")
    with pytest.raises(ProviderBadOutput):
        adapter.generate_json("p", schema={"type": "object"})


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
    adapter = router_module.RouterTextAdapter(
        "router_text", text_model="main", fallback_model="backup", max_retries=2
    )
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
    adapter = router_module.RouterTextAdapter(
        "router_text", text_model="main", fallback_model="backup", max_retries=1
    )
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

    bridge = GeminiBridge(
        gemini, repository=recorder, episode_id="ep-1", text_adapter=router
    )

    bridge.generate_json("write_script", "p", schema=SCRIPT_SCHEMA)
    bridge.generate_image("make_art_set", "p")

    assert [t["provider"] for t in recorder.traces] == ["router_text", "gemini"]


def test_bridge_falls_back_to_gemini_when_router_dies() -> None:
    """9Router chết hẳn ⇒ lùi Gemini, và trace phải ghi lại việc lùi."""
    recorder = _RecordingRepository()
    router = _FakeGeminiAdapter(error=ProviderUnavailable("503", provider_id="router_text"))
    router.kind = "router_text"
    gemini = _FakeGeminiAdapter([{"script": "qua gemini"}])
    gemini.kind = "gemini"

    bridge = GeminiBridge(
        gemini, repository=recorder, episode_id="ep-1", text_adapter=router
    )
    parsed = bridge.generate_json("write_script", "p", schema=SCRIPT_SCHEMA)

    assert parsed == {"script": "qua gemini"}
    assert recorder.traces[0]["error"].startswith("FALLBACK")
    assert bridge.fallback_notices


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
        payload = {
            "candidates": [{"content": {"parts": [{"text": json.dumps({"script": "ok"})}]}}]
        }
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
        payload = {
            "steps": [
                {"type": "model_output", "content": [{"type": "text", "text": '{"script":"x"}'}]}
            ]
        }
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
    from app.mode_c_pipeline import cluster_backgrounds

    scenes = [{"number": 1}, {"number": 2}]
    clusters = cluster_backgrounds(scenes)
    assert len(clusters) == 2
    assert all(c["label"].startswith("bg_") for c in clusters)


# ---------------------------------------------------------------------------
# 13. Thời lượng + bối cảnh do CODE quyết định (D-146)
# ---------------------------------------------------------------------------


def test_pace_scenes_matches_mode_b_duration_range() -> None:
    """Thời lượng scene kẹp trong [4s, 8s] và không cắt lời kể (như Mode B)."""
    from app.mode_c_pipeline import pace_scenes

    scenes = [
        {"number": i, "narration": " ".join(["từ"] * 20)} for i in range(1, 11)
    ]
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

    scenes = [
        {"number": i, "environment": f"hầm biến thể {i % 30}"} for i in range(1, 101)
    ]
    clusters = cluster_backgrounds(scenes, max_backgrounds=20)
    assert len(clusters) <= 20
    assigned = [n for c in clusters for n in c["scene_numbers"]]
    assert sorted(assigned) == list(range(1, 101))


def test_write_script_requires_word_count_not_character_count() -> None:
    """PO đổi độ dài: 8.000–10.000 ký tự → 2.500–3.500 TỪ (D-147)."""
    adapter = _FakeGeminiAdapter(["prose"])
    bridge = GeminiBridge(adapter, repository=_RecordingRepository(), episode_id="ep-1")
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
