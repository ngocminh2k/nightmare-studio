"""TDD tests for reusable Horror BGM auto-ducking mixer (app/bgm.py, D-126)."""

from __future__ import annotations

from pathlib import Path

import pytest

from app.bgm import (
    DEFAULT_BGM_DIR,
    build_bgm_ducking_filtergraph,
    discover_bgm_tracks,
    select_bgm_track,
)


def test_discover_and_select_bgm_tracks_from_directory(tmp_path: Path) -> None:
    (tmp_path / "README.md").write_text("docs", encoding="utf-8")
    (tmp_path / "02_abyss_piano.wav").write_bytes(b"RIFF")
    (tmp_path / "01_dark_fog_drone.mp3").write_bytes(b"ID3")

    tracks = discover_bgm_tracks(tmp_path)
    assert [p.name for p in tracks] == ["01_dark_fog_drone.mp3", "02_abyss_piano.wav"]
    assert select_bgm_track(tmp_path, index=0).name == "01_dark_fog_drone.mp3"
    assert select_bgm_track(tmp_path, index=1).name == "02_abyss_piano.wav"
    assert select_bgm_track(tmp_path, index=2).name == "01_dark_fog_drone.mp3"


def test_select_bgm_track_returns_none_when_empty(tmp_path: Path) -> None:
    assert discover_bgm_tracks(tmp_path) == []
    assert select_bgm_track(tmp_path) is None
    assert DEFAULT_BGM_DIR.name == "music"


def test_build_bgm_ducking_filtergraph_uses_sidechaincompress_and_warm_bandpass() -> None:
    fg = build_bgm_ducking_filtergraph(bgm_volume=0.22, duck_threshold=0.04, duck_ratio=5.0)
    assert "sidechaincompress" in fg
    assert "highpass=f=45" in fg
    assert "lowpass=f=3600" in fg
    assert "volume=0.22" in fg
    assert "alimiter" in fg


def test_build_bgm_ducking_filtergraph_rejects_invalid_volume() -> None:
    with pytest.raises(ValueError, match="bgm_volume"):
        build_bgm_ducking_filtergraph(bgm_volume=1.5)
