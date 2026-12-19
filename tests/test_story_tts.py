"""Unit tests for app.story_tts — VoiceStudio Story markup, chunking, synthesis, and alignment."""

from __future__ import annotations

from pathlib import Path
from unittest.mock import MagicMock, patch

import pytest

from app.story_tts import (
    StoryChunk,
    align_chunk_scenes_from_words,
    annotate_scenes_story_markup,
    pack_story_chunks,
    render_story_chunk,
    sanitize_story_markup,
    strip_story_tags,
)


def test_sanitize_story_markup_strips_invalid_tags_and_preserves_valid():
    original = "The door opened. Run now. I understood."
    raw = (
        "[voice:Narrator] [emotion:fear] The door opened. [/emotion] "
        "[whisper]Run now.[/whisper] [pause 0.6s] [slow][emphasis]I understood.[/emphasis][/slow]"
    )
    cleaned = sanitize_story_markup(raw, original=original, default_emotion="fear")

    assert "[/emotion]" not in cleaned
    assert "[whisper]" not in cleaned
    assert "[/whisper]" not in cleaned
    assert "[voice:Narrator]" in cleaned
    assert "[emotion:fear]" in cleaned
    assert "[pause 0.6s]" in cleaned
    assert "[slow][emphasis]I understood.[/emphasis][/slow]" in cleaned
    assert strip_story_tags(cleaned).split() == original.split()


def test_sanitize_story_markup_falls_back_when_llm_rewrites_words():
    original = "The first thing I noticed was the tooth."
    hallucinated = "[voice:Narrator] [emotion:dread] Completely different made up sentence about dragons."
    cleaned = sanitize_story_markup(hallucinated, original=original, default_emotion="dread")

    assert cleaned == "[voice:Narrator] [emotion:dread] The first thing I noticed was the tooth."


def test_sanitize_story_markup_removes_unbalanced_span_tags():
    original = "Faces perform. Teeth only endure."
    raw = "[voice:Narrator] [emotion:dread] Faces perform. [slow]Teeth only endure."
    cleaned = sanitize_story_markup(raw, original=original, default_emotion="dread")

    assert "[slow]" not in cleaned
    assert "[/slow]" not in cleaned
    assert strip_story_tags(cleaned) == original


def test_pack_story_chunks_respects_1000_char_limit_and_complete_sentences():
    scenes = [
        {
            "scene_number": i,
            "narration": f"Sentence number {i} describes a quiet hallway with cold iron shadows along the wall.",
            "markup": (
                f"[voice:Narrator] [emotion:dread] Sentence number {i} describes a quiet hallway "
                f"with cold iron shadows along the wall. [pause 0.4s]"
            ),
        }
        for i in range(1, 15)
    ]
    chunks = pack_story_chunks(scenes, title="Test Story", max_chars=500)

    assert len(chunks) >= 3
    covered: list[int] = []
    for chunk in chunks:
        assert isinstance(chunk, StoryChunk)
        assert len(chunk.text) <= 500
        # Never cut mid-sentence
        plain = strip_story_tags(chunk.text).strip()
        assert plain.endswith((".", "!", "?", '"', "'", "\u201d"))
        covered.extend(chunk.scene_numbers)
    assert covered == list(range(1, 15))


def test_pack_story_chunks_splits_single_oversized_scene_at_sentence_boundary():
    long_narration = " ".join(f"This is complete horror sentence number {i} ending cleanly." for i in range(1, 30))
    scenes = [
        {
            "scene_number": 1,
            "narration": long_narration,
            "markup": f"[voice:Narrator] [emotion:dread] {long_narration}",
        }
    ]
    chunks = pack_story_chunks(scenes, title="Long", max_chars=450)

    assert len(chunks) >= 3
    for chunk in chunks:
        assert len(chunk.text) <= 450
        assert strip_story_tags(chunk.text).strip().endswith(".")


def test_annotate_scenes_story_markup_batches_and_preserves_order():
    bridge = MagicMock()
    bridge.generate_json.return_value = {
        "scenes": [
            {
                "scene_number": 1,
                "emotion": "dread",
                "markup": "[voice:Narrator] [emotion:dread] The door clicked shut. [pause 0.5s]",
            },
            {
                "scene_number": 2,
                "emotion": "fear",
                "markup": "[voice:Narrator] [emotion:fear] [slow]Something breathed behind me.[/slow]",
            },
        ]
    }
    scenes = [
        {"number": 1, "narration": "The door clicked shut."},
        {"number": 2, "narration": "Something breathed behind me."},
    ]
    acting = {"scenes": [{"scene_number": 1, "tension_level": "dread"}, {"scene_number": 2, "tension_level": "climax"}]}

    annotated = annotate_scenes_story_markup(
        bridge,
        title="The Door",
        scenes=scenes,
        acting_plan=acting,
        batch_size=10,
    )

    assert len(annotated) == 2
    assert annotated[0]["scene_number"] == 1
    assert "[pause 0.5s]" in annotated[0]["markup"]
    assert "[slow]Something breathed behind me.[/slow]" in annotated[1]["markup"]
    bridge.generate_json.assert_called_once()


def test_render_story_chunk_posts_preview_and_downloads_audio(tmp_path: Path):
    chunk = StoryChunk(
        index=1,
        scene_numbers=[1, 2],
        text="# Chunk 1\n\n[voice:Narrator] [emotion:dread] Hello dark world.",
        scenes=[
            {"scene_number": 1, "narration": "Hello dark world.", "markup": "[voice:Narrator] Hello dark world."}
        ],
    )
    out_wav = tmp_path / "chunk-001.wav"

    preview_resp = MagicMock()
    preview_resp.status_code = 200
    preview_resp.json.return_value = {"output": "longform_cache\\abc123.wav", "duration_s": 4.2}

    audio_resp = MagicMock()
    audio_resp.status_code = 200
    audio_resp.content = b"RIFF" + b"\x00" * 5000

    with (
        patch("app.story_tts.httpx.post", return_value=preview_resp) as mock_post,
        patch("app.story_tts.httpx.get", return_value=audio_resp) as mock_get,
    ):
        result = render_story_chunk(
            chunk,
            base_url="http://192.168.1.74:3901",
            voice_id="09958b6d",
            output_path=out_wav,
            headers={"X-OmniVoice-Pin": "123456"},
        )

    assert result["path"] == out_wav
    assert result["duration_s"] == pytest.approx(4.2)
    assert out_wav.read_bytes() == audio_resp.content
    assert mock_post.call_args[0][0] == "http://192.168.1.74:3901/audiobook/preview"
    assert mock_get.call_args[0][0] == "http://192.168.1.74:3901/audio/longform_cache/abc123.wav"


def test_render_story_chunk_retries_simplified_markup_on_http_500(tmp_path: Path):
    chunk = StoryChunk(
        index=8,
        scene_numbers=[44],
        text="# Chunk 8\n\n[voice:Narrator] [emotion:dread] “The principal is [emphasis]ten million[/emphasis].”",
        scenes=[{"scene_number": 44, "narration": "The principal is ten million.", "markup": ""}],
    )
    out_wav = tmp_path / "chunk-008.wav"

    err_resp = MagicMock()
    err_resp.status_code = 500
    err_resp.text = "internal error"

    ok_resp = MagicMock()
    ok_resp.status_code = 200
    ok_resp.json.return_value = {"output": "longform_cache/ok8.wav", "duration_s": 3.5}

    audio_resp = MagicMock()
    audio_resp.status_code = 200
    audio_resp.content = b"RIFF" + b"\x00" * 5000

    with (
        patch("app.story_tts.httpx.post", side_effect=[err_resp, err_resp, ok_resp]) as mock_post,
        patch("app.story_tts.httpx.get", return_value=audio_resp),
    ):
        result = render_story_chunk(
            chunk,
            base_url="http://192.168.1.74:3901",
            voice_id="09958b6d",
            output_path=out_wav,
        )

    assert result["duration_s"] == pytest.approx(3.5)
    assert mock_post.call_count == 3
    last_text = mock_post.call_args_list[-1].kwargs["json"]["text"]
    assert "[emphasis]" not in last_text
    assert "[emotion:dread]" in last_text


def test_align_chunk_scenes_from_words_maps_monotonic_boundaries():
    scenes = [
        {"scene_number": 1, "narration": "The door opened slowly."},
        {"scene_number": 2, "narration": "Nothing was there."},
    ]
    words = [
        {"word": "The", "start": 0.0, "end": 0.2},
        {"word": "door", "start": 0.2, "end": 0.6},
        {"word": "opened", "start": 0.6, "end": 1.1},
        {"word": "slowly.", "start": 1.1, "end": 1.8},
        {"word": "Nothing", "start": 2.4, "end": 2.9},
        {"word": "was", "start": 2.9, "end": 3.2},
        {"word": "there.", "start": 3.2, "end": 3.8},
    ]
    spans = align_chunk_scenes_from_words(scenes, words=words, total_duration_s=4.2)

    assert len(spans) == 2
    assert spans[0]["scene_number"] == 1
    assert spans[0]["start_s"] == pytest.approx(0.0)
    assert 1.8 <= spans[0]["end_s"] <= 2.4
    assert spans[1]["start_s"] == pytest.approx(spans[0]["end_s"])
    assert spans[1]["end_s"] == pytest.approx(4.2)


def test_align_chunk_scenes_fallback_without_words():
    scenes = [
        {"scene_number": 10, "narration": "One two three four."},
        {"scene_number": 11, "narration": "Five six seven eight nine ten eleven twelve."},
    ]
    spans = align_chunk_scenes_from_words(scenes, words=[], total_duration_s=12.0)

    assert len(spans) == 2
    assert spans[0]["start_s"] == pytest.approx(0.0)
    assert spans[0]["end_s"] == pytest.approx(4.0, abs=0.2)
    assert spans[1]["end_s"] == pytest.approx(12.0)
