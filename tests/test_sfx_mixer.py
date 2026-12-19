"""Tests for reusable SFX catalog discovery, LLM cue planning, and master audio mixing."""

from __future__ import annotations

import subprocess
from pathlib import Path
from typing import Any

import pytest

from app.sfx_mixer import (
    discover_sfx_catalog,
    mix_sfx_and_bgm_onto_track,
    plan_episode_sfx,
)


class _FakeBridge:
    def __init__(self, payload: dict[str, Any]) -> None:
        self.payload = payload
        self.calls: list[dict[str, Any]] = []

    def generate_json(self, stage: str, prompt: str, **kwargs: Any) -> dict[str, Any]:
        self.calls.append({"stage": stage, "prompt": prompt, **kwargs})
        return self.payload


def test_discover_sfx_catalog_scans_nested_audio_files_deterministically(tmp_path: Path) -> None:
    (tmp_path / "Door Slam.mp3").write_bytes(b"fake-mp3")
    sub = tmp_path / "Soundscapes"
    sub.mkdir()
    (sub / "Ghost_Step.wav").write_bytes(b"fake-wav")
    (tmp_path / "notes.txt").write_text("ignore me", encoding="utf-8")

    catalog = discover_sfx_catalog(tmp_path)
    assert len(catalog) == 2
    ids = [item["id"] for item in catalog]
    assert len(set(ids)) == 2
    assert any(item["name"] == "Door Slam" and item["category"] == "root" for item in catalog)
    assert any(item["name"] == "Ghost_Step" and item["category"] == "Soundscapes" for item in catalog)


def test_plan_episode_sfx_validates_clamps_and_drops_hallucinated_ids(tmp_path: Path) -> None:
    (tmp_path / "Door Slam.mp3").write_bytes(b"a")
    (tmp_path / "Heartbeat.mp3").write_bytes(b"b")
    catalog = discover_sfx_catalog(tmp_path)
    door_id = next(c["id"] for c in catalog if "door" in c["id"])
    hb_id = next(c["id"] for c in catalog if "heartbeat" in c["id"])

    bridge = _FakeBridge(
        {
            "cues": [
                {
                    "scene_number": 50,
                    "sfx_id": door_id,
                    "offset_s": 99.0,  # exceeds clamp
                    "volume": 2.5,  # exceeds clamp
                    "max_duration_s": 40.0,  # exceeds clamp
                    "reason": "door slam",
                },
                {
                    "scene_number": 50,  # duplicate scene -> should keep only first
                    "sfx_id": hb_id,
                    "offset_s": 1.0,
                    "volume": 0.3,
                },
                {
                    "scene_number": 64,
                    "sfx_id": "nonexistent_hallucinated_sfx",
                    "offset_s": 0.5,
                    "volume": 0.3,
                },
                {
                    "scene_number": 68,
                    "sfx_id": hb_id,
                    "offset_s": 0.4,
                    "volume": 0.28,
                    "max_duration_s": 4.0,
                },
            ]
        }
    )
    scenes = [
        {"number": 50, "narration": "A door slammed.", "environment": "tunnel"},
        {"number": 64, "narration": "A shape moved.", "environment": "bridge"},
        {"number": 68, "narration": "Heart pounding.", "environment": "forest"},
    ]
    cues = plan_episode_sfx(
        bridge,
        title="Test Horror",
        scenes=scenes,
        acting_plan={"scenes": [{"scene_number": 50, "rig_mode": "uncanny_horror_rig"}]},
        catalog=catalog,
    )
    assert len(cues) == 2
    assert cues[0]["scene_number"] == 50
    assert cues[0]["sfx_id"] == door_id
    assert 0.0 <= cues[0]["offset_s"] <= 5.0
    assert 0.12 <= cues[0]["volume"] <= 0.55
    assert 1.0 <= cues[0]["max_duration_s"] <= 7.0
    assert cues[1]["scene_number"] == 68
    assert cues[1]["sfx_id"] == hb_id


def test_mix_sfx_and_bgm_onto_track_runs_real_ffmpeg_and_writes_non_empty_wav(
    tmp_path: Path,
) -> None:
    """Smoke test mixing real tiny generated WAV voiceover + SFX + BGM via FFmpeg."""
    vo = tmp_path / "vo.wav"
    sfx_dir = tmp_path / "sfx"
    sfx_dir.mkdir()
    sfx_file = sfx_dir / "Thud.wav"
    bgm_file = tmp_path / "bgm.wav"

    for out_f, freq, dur in ((vo, 220, 4.0), (sfx_file, 110, 1.5), (bgm_file, 65, 3.0)):
        subprocess.run(
            [
                "ffmpeg",
                "-y",
                "-f",
                "lavfi",
                "-i",
                f"sine=frequency={freq}:duration={dur}",
                "-ar",
                "48000",
                "-ac",
                "2",
                str(out_f),
            ],
            capture_output=True,
            check=True,
        )

    catalog = discover_sfx_catalog(sfx_dir)
    out_wav = tmp_path / "mixed.wav"
    result = mix_sfx_and_bgm_onto_track(
        vo,
        timeline=[
            {"scene_number": 1, "start_time": 0.0, "rendered_duration": 2.0},
            {"scene_number": 2, "start_time": 2.0, "rendered_duration": 2.0},
        ],
        sfx_cues=[
            {
                "scene_number": 2,
                "sfx_id": catalog[0]["id"],
                "offset_s": 0.3,
                "volume": 0.35,
                "max_duration_s": 1.2,
            }
        ],
        catalog=catalog,
        output_wav=out_wav,
        bgm_track=bgm_file,
        bgm_volume=0.14,
    )
    assert result == out_wav
    assert out_wav.is_file() and out_wav.stat().st_size > 10_000


def test_mix_sfx_rejects_empty_bgm_volume(tmp_path: Path) -> None:
    vo = tmp_path / "vo.wav"
    vo.write_bytes(b"stub")
    with pytest.raises(ValueError):
        mix_sfx_and_bgm_onto_track(
            vo,
            timeline=[],
            sfx_cues=[],
            catalog=[],
            output_wav=tmp_path / "out.wav",
            bgm_track=tmp_path / "bgm.wav",
            bgm_volume=0.0,
        )


def test_plan_episode_sfx_supports_generate_prompt_fallback(tmp_path: Path) -> None:
    """When no catalog item fits, LLM may return sfx_id='generate' + generate_prompt."""
    (tmp_path / "Door Slam.mp3").write_bytes(b"a")
    catalog = discover_sfx_catalog(tmp_path)
    bridge = _FakeBridge(
        {
            "cues": [
                {
                    "scene_number": 50,
                    "sfx_id": "generate",
                    "generate_prompt": "Slow water dripping onto wet limestone pebbles in a dark cave, followed by a single gravel scrape.",
                    "offset_s": 1.2,
                    "volume": 0.34,
                    "max_duration_s": 4.5,
                    "reason": "bespoke tunnel drip + scrape",
                }
            ]
        }
    )
    cues = plan_episode_sfx(
        bridge,
        title="Test",
        scenes=[{"number": 50, "narration": "Water dripped.", "environment": "tunnel"}],
        catalog=catalog,
        allow_generated_fallback=True,
    )
    assert len(cues) == 1
    assert cues[0]["sfx_id"] == "generate"
    assert "limestone" in cues[0]["generate_prompt"]


def test_generate_and_materialize_voicestudio_sfx_caches_on_disk(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """VoiceStudio MOSS-SoundEffect-v2.0 fallback generates once and reuses cache on disk."""
    from app import sfx_mixer

    calls: list[tuple[str, dict[str, Any]]] = []

    class _FakeResp:
        def __init__(self, body: bytes, content_type: str = "audio/mpeg") -> None:
            self._body = body
            self.headers = {"Content-Type": content_type}

        def read(self) -> bytes:
            return self._body

        def __enter__(self) -> "_FakeResp":
            return self

        def __exit__(self, *_a: Any) -> None:
            return None

    def _fake_urlopen(req: Any, timeout: float = 10.0) -> _FakeResp:
        url = req.full_url if hasattr(req, "full_url") else str(req)
        if url.endswith("/api/sfx/status"):
            return _FakeResp(
                b'{"engine_id":"moss-soundeffect","installed":true,"available":true,"min_seconds":1.0,"max_seconds":30.0}',
                "application/json",
            )
        payload = sfx_mixer.json.loads(req.data.decode("utf-8"))
        calls.append((url, payload))
        return _FakeResp(b"ID3" + b"\x00" * 2048, "audio/mpeg")

    monkeypatch.setattr(sfx_mixer, "urlopen", _fake_urlopen)

    gen_dir = tmp_path / "generated"
    cues = [
        {
            "scene_number": 50,
            "sfx_id": "generate",
            "generate_prompt": "Three sharp tongue clicks echoing in damp woods",
            "offset_s": 1.0,
            "volume": 0.35,
            "max_duration_s": 3.5,
        }
    ]
    resolved_cues, expanded_catalog = sfx_mixer.materialize_generated_sfx_cues(
        cues,
        catalog=[],
        generated_dir=gen_dir,
        base_url="http://127.0.0.1:3900",
    )
    assert len(calls) == 1
    assert calls[0][0].endswith("/elevenlabs/v1/sound-generation")
    assert len(resolved_cues) == 1
    assert resolved_cues[0]["sfx_id"] != "generate"
    assert len(expanded_catalog) == 1
    cached_path = Path(expanded_catalog[0]["path"])
    assert cached_path.is_file() and cached_path.stat().st_size > 1000

    # Second call with identical prompt MUST hit disk cache (0 additional HTTP calls!)
    resolved_again, _ = sfx_mixer.materialize_generated_sfx_cues(
        cues,
        catalog=[],
        generated_dir=gen_dir,
        base_url="http://127.0.0.1:3900",
    )
    assert len(calls) == 1
    assert resolved_again[0]["sfx_id"] == resolved_cues[0]["sfx_id"]


def test_mix_normalizes_quiet_sfx_and_bgm_to_audible_levels(tmp_path: Path) -> None:
    """Quiet -34 dB BGM and -36 dB SFX must be loudnorm-boosted into clear audible range (> -30 dB)."""
    vo = tmp_path / "vo_silent.wav"
    sfx_dir = tmp_path / "sfx"
    sfx_dir.mkdir()
    sfx_file = sfx_dir / "QuietClick.wav"
    bgm_file = tmp_path / "quiet_bgm.wav"

    # Silent VO bed so we measure pure mixed BGM + SFX loudness directly
    subprocess.run(
        ["ffmpeg", "-y", "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo:d=4.0", str(vo)],
        capture_output=True,
        check=True,
    )
    subprocess.run(
        [
            "ffmpeg",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=220:duration=1.5,volume=0.015",
            "-ar",
            "48000",
            "-ac",
            "2",
            str(sfx_file),
        ],
        capture_output=True,
        check=True,
    )
    subprocess.run(
        [
            "ffmpeg",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=110:duration=4.0,volume=0.02",
            "-ar",
            "48000",
            "-ac",
            "2",
            str(bgm_file),
        ],
        capture_output=True,
        check=True,
    )

    catalog = discover_sfx_catalog(sfx_dir)
    out_wav = tmp_path / "audible_mix.wav"
    mix_sfx_and_bgm_onto_track(
        vo,
        timeline=[{"scene_number": 1, "start_time": 0.0, "rendered_duration": 4.0}],
        sfx_cues=[
            {"scene_number": 1, "sfx_id": catalog[0]["id"], "offset_s": 0.5, "volume": 0.25, "max_duration_s": 1.2}
        ],
        catalog=catalog,
        output_wav=out_wav,
        bgm_track=bgm_file,
        bgm_volume=0.36,
    )
    res = subprocess.run(
        ["ffmpeg", "-i", str(out_wav), "-af", "volumedetect", "-f", "null", "-"],
        capture_output=True,
        text=True,
        check=True,
    )
    mean_db = -99.0
    for ln in res.stderr.splitlines():
        if "mean_volume:" in ln:
            mean_db = float(ln.split("mean_volume:")[1].replace("dB", "").strip())
    assert mean_db > -30.0, f"BGM+SFX mix still too quiet: {mean_db} dB"
