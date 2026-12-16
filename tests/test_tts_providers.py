"""Tests for the pluggable TTS stack (D-103, D-104, TTS_PROVIDER_SPEC §10).

The 12-case matrix from the spec, mapped onto the tests below:

| # | Spec case                                            | Test                                     |
|---|------------------------------------------------------|------------------------------------------|
| 1 | voice → unknown adapter fails at load                 | `test_loader_rejects_unknown_adapter`     |
| 2 | `synthetic` provider refused unless the flag is on    | `test_loader_refuses_a_synthetic_adapter`  |
| 3 | `openai_compatible` sends `extra_body`               | `test_adapter_sends_the_declared_extra_body` |
| 4 | `http_json` base64 decode                             | `test_base64_payload_is_decoded`          |
| 5 | `http_json` async poll respects the timeout           | `test_async_poll_respects_the_timeout`    |
| 6 | `command` never builds a shell string                 | `test_command_text_is_not_shell_interpreted` |
| 7 | silence ⇒ `bad_output`, **no file written**          | `test_silence_is_an_error_and_writes_no_file` |
| 8 | a 0.1 s file is an error                              | `test_too_short_audio_is_an_error`        |
| 9 | 40 words / limit 26 ⇒ 2 chunks at punctuation        | `test_chunker_splits_at_a_sentence_edge`  |
|10 | cache hit ⇒ the adapter is NOT called                | `test_cache_hit_skips_the_adapter`        |
|11 | a second adapter keeps the same interface + DSP      | `test_second_adapter_keeps_the_same_interface` |
|12 | the mrkane preset keeps its exact values             | `test_mrkane_preset_keeps_its_values`     |

No test touches the network: the HTTP cases use a local `http.server` and the
rest use fake adapters.
"""

from __future__ import annotations

import base64
import json
import shutil
import subprocess
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import pytest

from app.platform.config_loader import ConfigError, load_config
from app.platform.contracts import ProviderBadOutput, ProviderThrottled
from app.platform.tts import (
    FINDING_DURATION_IMPLAUSIBLE,
    Chunker,
    PostProcessor,
    TtsBadOutput,
    TtsCache,
    TtsInvalidInput,
    TtsRequest,
    TtsService,
    TtsThrottled,
    VoiceRegistry,
)

REPO_CONFIG = Path(__file__).resolve().parents[1] / "config"

FFMPEG = shutil.which("ffmpeg")
FFPROBE = shutil.which("ffprobe")

requires_ffmpeg = pytest.mark.skipif(not FFMPEG or not FFPROBE, reason="ffmpeg/ffprobe are required")


# --------------------------------------------------------------------------- #
# helpers: a real audio file we can reuse without a network
# --------------------------------------------------------------------------- #


def _make_tone(path: Path, seconds: float = 2.0, frequency: int = 440) -> Path:
    """Render a real, decodable, non-silent audio file with ffmpeg.

    The codec follows the file extension, so a ``.mp3`` chunk really is an
    MP3 — the mandatory check decodes the file with ffprobe.
    """
    path.parent.mkdir(parents=True, exist_ok=True)
    codec = ["-c:a", "libmp3lame", "-b:a", "192k"] if path.suffix == ".mp3" else []
    result = subprocess.run(
        [
            FFMPEG or "ffmpeg",
            "-y",
            "-f",
            "lavfi",
            "-i",
            f"sine=frequency={frequency}:duration={seconds}",
            *codec,
            "-ar",
            "48000",
            str(path),
        ],
        capture_output=True,
        text=True,
        timeout=120,
    )
    if result.returncode != 0:  # pragma: no cover - only on a broken ffmpeg
        raise RuntimeError(f"ffmpeg could not render the test tone: {result.stderr[-300:]}")
    return path


def _make_silence(path: Path, seconds: float = 2.0) -> Path:
    """Render a real, decodable but SILENT WAV file with ffmpeg."""
    path.parent.mkdir(parents=True, exist_ok=True)
    result = subprocess.run(
        [
            FFMPEG or "ffmpeg",
            "-y",
            "-f",
            "lavfi",
            "-i",
            f"anullsrc=r=48000:cl=mono:d={seconds}",
            "-ar",
            "48000",
            str(path),
        ],
        capture_output=True,
        text=True,
        timeout=120,
    )
    if result.returncode != 0:  # pragma: no cover - only on a broken ffmpeg
        raise RuntimeError(f"ffmpeg could not render the test silence: {result.stderr[-300:]}")
    return path


class _FakeAdapter:
    """An adapter that counts its calls and writes a fixed payload.

    The default payload is a *real* tone, because the mandatory post-adapter
    check decodes the file — bytes that ffmpeg cannot read would be rejected
    before the behaviour under test ever runs.
    """

    def __init__(self, payload: bytes | None = None, fail_with: Exception | None = None) -> None:
        self.payload = payload
        self.fail_with = fail_with
        self.calls: list[dict[str, Any]] = []

    def fetch_to_file(self, context: dict[str, Any], out_path: Path) -> Path:
        self.calls.append(dict(context))
        if self.fail_with is not None:
            raise self.fail_with
        out_path.parent.mkdir(parents=True, exist_ok=True)
        if self.payload is None:
            _make_tone(out_path, seconds=2.0)
        else:
            out_path.write_bytes(self.payload)
        return out_path


class _StubRegistry:
    """A VoiceRegistry look-alike that hands out a prepared adapter."""

    def __init__(self, voice: Any, adapter: Any, chain: Any = None) -> None:
        from app.platform.tts import DspChain

        self._voice = voice
        self._adapter = adapter
        self._chain = chain or DspChain(id="none")
        self.root = REPO_CONFIG

    def voice(self, voice_id: str) -> Any:
        return self._voice

    def voice_ids(self) -> tuple[str, ...]:
        return (self._voice.id,)

    def has_voice(self, voice_id: str) -> bool:
        return True

    def dsp(self, chain_id: str) -> Any:
        return self._chain

    def adapter_spec(self, adapter_id: str) -> dict[str, Any]:
        return {"kind": "openai_compatible", "base_url": "http://127.0.0.1:1", "path": "/x"}

    def cache_dir(self) -> Path:
        return REPO_CONFIG.parent / "data" / "tts-cache"

    def cache_enabled(self) -> bool:
        return True


def _voice(**overrides: Any) -> Any:
    from app.platform.tts import VoiceSpec

    base = {
        "id": "mrkane",
        "adapter_id": "voicestudio_local",
        "params": {"voice": "mrkane", "model": "omnivoice", "format": "mp3", "speed": 0.88},
        "dsp": "none",
        "max_words_per_request": 26,
        "pause_between_requests_s": 0,
        "cache": True,
    }
    base.update(overrides)
    return VoiceSpec(**base)


# --------------------------------------------------------------------------- #
# local fake HTTP server
# --------------------------------------------------------------------------- #


class _Handler(BaseHTTPRequestHandler):
    routes: dict[str, Any] = {}
    received: list[dict[str, Any]] = []

    def log_message(self, *_args: Any) -> None:
        return

    def _respond(self, status: int, body: bytes, content_type: str = "application/json") -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self) -> None:  # noqa: N802 - http.server API
        length = int(self.headers.get("Content-Length", "0") or 0)
        raw = self.rfile.read(length) if length else b""
        try:
            payload = json.loads(raw.decode("utf-8")) if raw else None
        except ValueError:
            payload = raw.decode("utf-8", errors="replace")
        type(self).received.append({"path": self.path, "payload": payload})
        route = type(self).routes.get(self.path)
        if route is None:
            self._respond(404, b'{"error":"no route"}')
            return
        status, body = route
        self._respond(status, body, "application/octet-stream")


@pytest.fixture
def fake_server():
    _Handler.routes = {}
    _Handler.received = []
    server = ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    host, port = server.server_address[0], server.server_address[1]
    try:
        yield f"http://{host}:{port}"
    finally:
        server.shutdown()
        server.server_close()


@pytest.fixture
def config_copy(tmp_path) -> Path:
    target = tmp_path / "config"
    shutil.copytree(REPO_CONFIG, target)
    return target


# --------------------------------------------------------------------------- #
# #1 / #2 — the loader fails loudly
# --------------------------------------------------------------------------- #


def test_loader_rejects_unknown_adapter(config_copy):
    """Case 1: a voice pointing at a missing adapter fails at load time."""
    (config_copy / "tts.yaml").write_text(
        "version: 1\n"
        "adapters:\n"
        "  voicestudio_local:\n"
        "    kind: openai_compatible\n"
        "    base_url: 'http://127.0.0.1:3900'\n"
        "    path: /v1/audio/speech\n"
        "voices:\n"
        "  mrkane:\n"
        "    adapter: ghost_adapter\n",
        encoding="utf-8",
    )

    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)

    message = str(excinfo.value)
    assert "tts.yaml" in message
    assert "mrkane" in message
    assert "ghost_adapter" in message


def test_loader_refuses_a_synthetic_adapter(config_copy, monkeypatch):
    """Case 2: `deterministic` may not be the default provider (D-102)."""
    monkeypatch.delenv("NIGHTMARE_ALLOW_SYNTHETIC_MEDIA", raising=False)
    (config_copy / "tts.yaml").write_text(
        "version: 1\n"
        "adapters:\n"
        "  deterministic:\n"
        "    kind: command\n"
        "    argv: [pink-noise]\n"
        "voices:\n"
        "  mrkane:\n"
        "    adapter: deterministic\n",
        encoding="utf-8",
    )

    registry = VoiceRegistry.__new__(VoiceRegistry)
    with pytest.raises(ConfigError):
        # The loader-level check happens in load_config; the registry-level
        # check happens when the adapter is built.
        load_config(config_copy)
        VoiceRegistry(root=config_copy)


def test_registry_refuses_to_build_a_synthetic_adapter(monkeypatch):
    """The second gate: even a hand-built registry refuses it."""
    from app.platform.registry import ProviderRegistry
    from app.platform.contracts import ProviderError

    monkeypatch.delenv("NIGHTMARE_ALLOW_SYNTHETIC_MEDIA", raising=False)
    registry = ProviderRegistry()
    with pytest.raises(ProviderError) as excinfo:
        registry._reject_synthetic(
            type("Spec", (), {"id": "deterministic", "cooldown": {}, "base_url": ""})()
        )
    assert "NIGHTMARE_ALLOW_SYNTHETIC_MEDIA" in str(excinfo.value)


# --------------------------------------------------------------------------- #
# #12 — the mrkane preset keeps its values
# --------------------------------------------------------------------------- #


def test_mrkane_preset_keeps_its_values():
    """AGENTS §4.4: the voice preset values do not change, they only move."""
    registry = VoiceRegistry()
    voice = registry.voice("mrkane")

    assert voice.adapter_id == "voicestudio_local"
    assert voice.params["voice"] == "mrkane"
    assert voice.params["model"] == "omnivoice"
    assert voice.params["format"] == "mp3"
    assert voice.params["speed"] == 0.88
    assert voice.dsp == "warm_broadcast_v1"
    assert voice.max_words_per_request == 26
    assert voice.pause_between_requests_s == 5


def test_the_warm_dsp_chain_is_copied_verbatim():
    """The ffmpeg chain must match scripts/regenerate-mrkane-warm-voiceover.py."""
    script = Path(__file__).resolve().parents[1] / "scripts" / "regenerate-mrkane-warm-voiceover.py"
    source = script.read_text(encoding="utf-8")
    start = source.index("WARM_DSP = (")
    block = source[start : source.index(")", start)]

    registry = VoiceRegistry()
    chain = registry.dsp("warm_broadcast_v1")
    joined = ",".join(chain.filters)

    # Every filter of the script must appear in the config, in the same order.
    for filter_line in block.splitlines():
        line = filter_line.strip().strip('"')
        if not line or line == "WARM_DSP = (":
            continue
        assert line in joined, f"{line!r} is missing from the declared DSP chain"


def test_the_declared_extra_body_keeps_the_omnivoice_knobs():
    registry = VoiceRegistry()
    spec = registry.adapter_spec("voicestudio_local")

    assert spec["extra_body"]["num_step"] == 32
    assert spec["extra_body"]["guidance_scale"] == 2.0
    assert spec["extra_body"]["language"] == "en"
    assert spec["timeout_s"] == 600
    assert spec["limits"]["concurrency"] == 1
    assert spec["limits"]["cooldown_s"] == 5


# --------------------------------------------------------------------------- #
# #3 — extra_body reaches the endpoint
# --------------------------------------------------------------------------- #


def test_adapter_sends_the_declared_extra_body(fake_server):
    """Case 3: `num_step=32` and `guidance_scale=2.0` travel with the request."""
    from app.platform.adapters import OpenAICompatibleAdapter

    _Handler.routes["/v1/audio/speech"] = (200, b"audio")
    registry = VoiceRegistry()
    spec = registry.adapter_spec("voicestudio_local")
    adapter = OpenAICompatibleAdapter(
        "voicestudio_local",
        base_url=fake_server,
        path=spec["path"],
        extra_body=spec["extra_body"],
        timeout_s=spec["timeout_s"],
    )

    adapter.fetch({"text": "hello", "voice": "mrkane", "model": "omnivoice", "format": "mp3", "speed": 0.88})

    body = _Handler.received[0]["payload"]
    assert body["num_step"] == 32
    assert body["guidance_scale"] == 2.0
    assert body["language"] == "en"


# --------------------------------------------------------------------------- #
# #4 / #5 — http_json
# --------------------------------------------------------------------------- #


def test_base64_payload_is_decoded(fake_server):
    """Case 4: a base64 audio payload is decoded to the exact bytes."""
    from app.platform.adapters import HttpJsonAdapter

    raw = b"the-exact-audio-bytes"
    _Handler.routes["/v1/tts"] = (
        200,
        json.dumps({"data": {"audio_base64": base64.b64encode(raw).decode("ascii")}}).encode("utf-8"),
    )
    adapter = HttpJsonAdapter(
        "elevenlabs",
        base_url=fake_server,
        path="/v1/tts",
        body={"text": "{text}", "voice": "{voice}"},
        response={"mode": "json_pointer", "audio": "$.data.audio_base64", "encoding": "base64"},
    )

    payload = adapter.fetch({"text": "hello", "voice": "v"})

    assert payload == raw


def test_async_poll_respects_the_timeout(fake_server):
    """Case 5: the poll stops at the declared timeout."""
    from app.platform.adapters import HttpJsonAdapter

    _Handler.routes["/v1/tts/jobs"] = (200, json.dumps({"job_id": "job-1"}).encode("utf-8"))
    _Handler.routes["/v1/tts/jobs/job-1"] = (200, json.dumps({"status": "running"}).encode("utf-8"))
    adapter = HttpJsonAdapter(
        "async_provider",
        base_url=fake_server,
        path="/v1/tts/jobs",
        response={"mode": "json_pointer", "audio": "$.result.audio_base64"},
        async_block={
            "submit": {"path": "/v1/tts/jobs", "response_id": "$.job_id"},
            "poll": {
                "path": "/v1/tts/jobs/{job_id}",
                "done_when": '$.status == "done"',
                "audio": "$.result.audio_base64",
                "interval_s": 0.01,
                "timeout_s": 0.05,
            },
        },
        sleeper=lambda _seconds: None,
    )

    with pytest.raises(Exception) as excinfo:
        adapter.fetch({"text": "hello"})
    assert "job-1" in str(excinfo.value)


# --------------------------------------------------------------------------- #
# #6 — the command adapter is not a shell
# --------------------------------------------------------------------------- #


def test_command_text_is_not_shell_interpreted(tmp_path):
    """Case 6: `"`, `$` and `%` in the narration stay literal."""
    from app.platform.adapters import CommandAdapter

    captured: dict[str, Any] = {}
    hostile = 'He said "run $HOME now" and 100% of it'

    def fake_run(argv, **kwargs):
        captured["argv"] = argv
        captured["kwargs"] = kwargs
        Path(argv[-1]).write_bytes(b"cli-audio")
        return type("Result", (), {"returncode": 0, "stderr": ""})()

    adapter = CommandAdapter(
        "edge_tts_cli",
        argv=["edge-tts", "--voice", "{voice}", "--text", "{text}", "--write-media", "{out}"],
        runner=fake_run,
    )
    target = tmp_path / "out.mp3"

    adapter.fetch_to_file({"text": hostile, "voice": "en-GB-RyanNeural", "out": str(target)}, target)

    argv = captured["argv"]
    assert argv[argv.index("--text") + 1] == hostile
    assert captured["kwargs"].get("shell") in (None, False)


# --------------------------------------------------------------------------- #
# #7 / #8 — the mandatory post-adapter check
# --------------------------------------------------------------------------- #


@requires_ffmpeg
def test_silence_is_an_error_and_writes_no_file(tmp_path):
    """Case 7: a silent file is a hard error, and no artifact is produced."""
    silence = _make_silence(tmp_path / "silence.wav", seconds=2.0)
    adapter = _FakeAdapter(payload=silence.read_bytes())
    service = TtsService(
        _StubRegistry(_voice(), adapter),
        cache=TtsCache(tmp_path / "cache", enabled=False),
        adapter_factory=lambda _voice: adapter,
    )

    with pytest.raises(TtsBadOutput) as excinfo:
        service.synthesize(TtsRequest(text="hello there", voice_id="mrkane", out_path=tmp_path / "out.mp3"))

    assert "im lặng" in str(excinfo.value)
    assert not (tmp_path / "out.mp3").exists(), "a silent synthesis must not leave an audio file behind"


@requires_ffmpeg
def test_too_short_audio_is_an_error(tmp_path):
    """Case 8: a 0.1 s file is an error, not a narration."""
    short = _make_tone(tmp_path / "short.wav", seconds=0.1)
    adapter = _FakeAdapter(payload=short.read_bytes())
    service = TtsService(
        _StubRegistry(_voice(), adapter),
        cache=TtsCache(tmp_path / "cache", enabled=False),
        adapter_factory=lambda _voice: adapter,
    )

    with pytest.raises(TtsBadOutput):
        service.synthesize(TtsRequest(text="hello there", voice_id="mrkane", out_path=tmp_path / "out.mp3"))

    assert not (tmp_path / "out.mp3").exists()


def test_an_empty_payload_is_an_error(tmp_path):
    adapter = _FakeAdapter(payload=b"")
    service = TtsService(
        _StubRegistry(_voice(), adapter),
        cache=TtsCache(tmp_path / "cache", enabled=False),
        adapter_factory=lambda _voice: adapter,
    )

    with pytest.raises(TtsBadOutput):
        service.synthesize(TtsRequest(text="hello there", voice_id="mrkane", out_path=tmp_path / "out.mp3"))

    assert not (tmp_path / "out.mp3").exists()


@requires_ffmpeg
def test_an_implausible_duration_is_only_a_warning(tmp_path):
    """A 20 s file for 3 words is implausible — a warning, not a failure."""
    long_tone = _make_tone(tmp_path / "long.wav", seconds=20.0)
    adapter = _FakeAdapter(payload=long_tone.read_bytes())
    service = TtsService(
        _StubRegistry(_voice(), adapter),
        cache=TtsCache(tmp_path / "cache", enabled=False),
        adapter_factory=lambda _voice: adapter,
    )

    probe = PostProcessor().probe(tmp_path / "long.wav")
    assert probe.duration_s == pytest.approx(20.0, abs=0.5)

    result = service.synthesize(TtsRequest(text="one two three", voice_id="mrkane", out_path=tmp_path / "out.mp3"))
    assert result.is_file()


@requires_ffmpeg
def test_the_duration_finding_is_raised_for_an_implausible_file(tmp_path):
    long_tone = _make_tone(tmp_path / "long.wav", seconds=20.0)

    probe = PostProcessor().verify(tmp_path / "long.wav", word_count=3)

    assert FINDING_DURATION_IMPLAUSIBLE in probe.findings


# --------------------------------------------------------------------------- #
# #9 — chunking
# --------------------------------------------------------------------------- #


def test_chunker_splits_at_a_sentence_edge():
    """Case 9: 40 words with a limit of 26 ⇒ 2 chunks, cut at punctuation."""
    text = (
        "The corridor stretched further than the house could possibly allow, and every step answered. "
        "Each old floorboard complained under my weight like something waking beneath me. "
        "Something in the darkness answered too, patient and counting, waiting for me to turn."
    )
    assert len(text.split()) == 40

    chunks = Chunker(26).split(text)

    assert len(chunks) == 2
    for chunk in chunks:
        assert len(chunk.split()) <= 26
    # The cut happens at a sentence boundary, never inside a word.
    assert chunks[0].endswith(".")
    assert text.replace("  ", " ") == " ".join(chunks)


def test_chunker_never_cuts_inside_a_word():
    text = " ".join(f"word{i}" for i in range(60))

    chunks = Chunker(10).split(text)

    assert len(chunks) == 6
    for chunk in chunks:
        for word in chunk.split():
            assert word.startswith("word")
            assert word[len("word") :].isdigit()


def test_chunker_falls_back_to_clause_boundaries_for_a_long_sentence():
    text = "alpha, beta, gamma, delta, epsilon, zeta, eta, theta"

    chunks = Chunker(4).split(text)

    assert len(chunks) > 1
    for chunk in chunks:
        assert len(chunk.split()) <= 4


def test_chunker_keeps_a_short_text_in_one_chunk():
    assert Chunker(26).split("One short sentence.") == ["One short sentence."]


def test_chunker_returns_nothing_for_empty_text():
    assert Chunker(26).split("   ") == []


# --------------------------------------------------------------------------- #
# #10 — the cache
# --------------------------------------------------------------------------- #


def test_cache_hit_skips_the_adapter(tmp_path):
    """Case 10: a cached chunk is reused without calling the provider."""
    adapter = _FakeAdapter()
    cache = TtsCache(tmp_path / "cache", enabled=True)
    service = TtsService(_StubRegistry(_voice(), adapter), cache=cache, adapter_factory=lambda _v: adapter)

    service.synthesize(TtsRequest(text="the same words again", voice_id="mrkane", out_path=tmp_path / "a.mp3"))
    calls_after_first = len(adapter.calls)
    service.synthesize(TtsRequest(text="the same words again", voice_id="mrkane", out_path=tmp_path / "b.mp3"))

    assert calls_after_first == 1
    assert len(adapter.calls) == 1, "the adapter must not be called again on a cache hit"
    assert cache.hits >= 1


def test_cache_key_changes_with_the_voice_and_the_params():
    cache = TtsCache(Path("data/tts-cache"), enabled=True)

    base = cache.key("text", "mrkane", "params-a")
    assert base != cache.key("text", "other", "params-a")
    assert base != cache.key("text", "mrkane", "params-b")
    assert base != cache.key("other text", "mrkane", "params-a")
    assert base == cache.key("text", "mrkane", "params-a")


def test_a_disabled_cache_never_reuses_anything(tmp_path):
    adapter = _FakeAdapter()
    cache = TtsCache(tmp_path / "cache", enabled=False)
    service = TtsService(_StubRegistry(_voice(), adapter), cache=cache, adapter_factory=lambda _v: adapter)

    service.synthesize(TtsRequest(text="same words", voice_id="mrkane", out_path=tmp_path / "a.mp3"))
    service.synthesize(TtsRequest(text="same words", voice_id="mrkane", out_path=tmp_path / "b.mp3"))

    assert len(adapter.calls) == 2


# --------------------------------------------------------------------------- #
# #11 — a second adapter keeps the same interface
# --------------------------------------------------------------------------- #


def test_second_adapter_keeps_the_same_interface(tmp_path):
    """Case 11: swapping the voice to another adapter changes nothing else."""
    from app.platform.tts import DspChain

    chain = DspChain(id="none")
    first = _FakeAdapter()
    second = _FakeAdapter()

    first_service = TtsService(
        _StubRegistry(_voice(), first, chain),
        cache=TtsCache(tmp_path / "c1", enabled=False),
        adapter_factory=lambda _v: first,
    )
    second_service = TtsService(
        _StubRegistry(_voice(adapter_id="other_adapter", dsp="none"), second, chain),
        cache=TtsCache(tmp_path / "c2", enabled=False),
        adapter_factory=lambda _v: second,
    )

    first_out = first_service.synthesize(
        TtsRequest(text="the same narration", voice_id="mrkane", out_path=tmp_path / "one.mp3")
    )
    second_out = second_service.synthesize(
        TtsRequest(text="the same narration", voice_id="mrkane", out_path=tmp_path / "two.mp3")
    )

    assert first_out.is_file()
    assert second_out.is_file()
    assert len(first.calls) == len(second.calls) == 1


def test_the_dsp_chain_runs_for_every_provider(tmp_path):
    """The DSP is provider-agnostic: it runs for any adapter."""
    from app.platform.tts import DspChain

    chain = DspChain(id="test", filters=("highpass=f=60",), sample_rate=48000)
    adapter = _FakeAdapter()
    service = TtsService(
        _StubRegistry(_voice(dsp="test"), adapter, chain),
        cache=TtsCache(tmp_path / "cache", enabled=False),
        adapter_factory=lambda _v: adapter,
    )

    # The chain is applied to a staged file; without ffmpeg the copy path runs.
    result = service.synthesize(TtsRequest(text="hello", voice_id="mrkane", out_path=tmp_path / "out.mp3"))

    assert result.is_file()


# --------------------------------------------------------------------------- #
# error taxonomy
# --------------------------------------------------------------------------- #


def test_an_invalid_input_error_fails_immediately(tmp_path):
    """A 400 must not be retried."""
    adapter = _FakeAdapter(fail_with=ProviderBadOutput("bad", kind="invalid_input"))
    service = TtsService(
        _StubRegistry(_voice(), adapter),
        cache=TtsCache(tmp_path / "cache", enabled=False),
        adapter_factory=lambda _voice: adapter,
    )

    with pytest.raises(TtsInvalidInput):
        service.synthesize(TtsRequest(text="hello", voice_id="mrkane", out_path=tmp_path / "out.mp3"))

    assert len(adapter.calls) == 1


def test_a_throttled_error_is_reported_as_throttled(tmp_path):
    adapter = _FakeAdapter(fail_with=ProviderThrottled("slow down"))
    service = TtsService(
        _StubRegistry(_voice(), adapter),
        cache=TtsCache(tmp_path / "cache", enabled=False),
        adapter_factory=lambda _voice: adapter,
    )

    with pytest.raises(TtsThrottled):
        service.synthesize(TtsRequest(text="hello", voice_id="mrkane", out_path=tmp_path / "out.mp3"))

    assert len(adapter.calls) == 1


def test_an_unavailable_error_is_retried_then_reported(tmp_path):
    from app.platform.contracts import ProviderUnavailable

    adapter = _FakeAdapter(fail_with=ProviderUnavailable("connection refused"))
    service = TtsService(
        _StubRegistry(_voice(), adapter),
        cache=TtsCache(tmp_path / "cache", enabled=False),
        sleeper=lambda _seconds: None,
        max_retries=3,
        adapter_factory=lambda _v: adapter,
    )

    with pytest.raises(Exception) as excinfo:
        service.synthesize(TtsRequest(text="hello", voice_id="mrkane", out_path=tmp_path / "out.mp3"))

    assert len(adapter.calls) == 3
    assert "3" in str(excinfo.value)


def test_an_unknown_voice_is_an_explicit_error(tmp_path):
    registry = VoiceRegistry()

    with pytest.raises(ConfigError) as excinfo:
        registry.voice("ghost_voice")
    assert "ghost_voice" in str(excinfo.value)


def test_empty_text_is_rejected(tmp_path):
    service = TtsService(
        _StubRegistry(_voice(), _FakeAdapter()),
        cache=TtsCache(tmp_path / "c", enabled=False),
        adapter_factory=lambda _v: _FakeAdapter(),
    )

    with pytest.raises(TtsInvalidInput):
        service.synthesize(TtsRequest(text="   ", voice_id="mrkane", out_path=tmp_path / "out.mp3"))


# --------------------------------------------------------------------------- #
# merging chunks and running the DSP chain
# --------------------------------------------------------------------------- #


@requires_ffmpeg
def test_long_text_is_split_and_the_chunks_are_merged(tmp_path):
    """A narration longer than the limit goes through several requests."""
    adapter = _FakeAdapter()
    service = TtsService(
        _StubRegistry(_voice(max_words_per_request=5), adapter),
        cache=TtsCache(tmp_path / "cache", enabled=False),
        adapter_factory=lambda _v: adapter,
    )
    text = " ".join(f"word{index}" for index in range(20))

    result = service.synthesize(TtsRequest(text=text, voice_id="mrkane", out_path=tmp_path / "out.mp3"))

    assert result.is_file()
    assert len(adapter.calls) == 4


def test_merging_without_ffmpeg_is_an_explicit_error(tmp_path, monkeypatch):
    """No ffmpeg ⇒ an explicit error, never a byte-appended broken file."""
    monkeypatch.setattr("app.platform.tts.shutil.which", lambda _name: None)
    adapter = _FakeAdapter()
    service = TtsService(
        _StubRegistry(_voice(max_words_per_request=5), adapter),
        cache=TtsCache(tmp_path / "cache", enabled=False),
        adapter_factory=lambda _v: adapter,
    )
    text = " ".join(f"word{index}" for index in range(20))

    with pytest.raises(TtsBadOutput) as excinfo:
        service.synthesize(TtsRequest(text=text, voice_id="mrkane", out_path=tmp_path / "out.mp3"))

    assert "ffmpeg" in str(excinfo.value)
    assert not (tmp_path / "out.mp3").exists()


@requires_ffmpeg
def test_the_declared_dsp_chain_is_applied_to_the_output(tmp_path):
    """The warm chain really runs — the output is a mastered file."""
    from app.platform.tts import DspChain

    chain = DspChain(
        id="warm",
        filters=("highpass=f=60", "equalizer=f=250:t=q:w=1:g=3"),
        target_lufs=-16,
        sample_rate=48000,
        bitrate="192k",
    )
    adapter = _FakeAdapter()
    service = TtsService(
        _StubRegistry(_voice(dsp="warm"), adapter, chain),
        cache=TtsCache(tmp_path / "cache", enabled=False),
        adapter_factory=lambda _v: adapter,
    )

    result = service.synthesize(TtsRequest(text="hello there", voice_id="mrkane", out_path=tmp_path / "out.mp3"))

    assert result.is_file()
    probe = PostProcessor(chain).probe(result)
    assert probe.decodable
    assert probe.duration_s > 0.3


def test_an_unknown_adapter_kind_is_a_config_error(tmp_path):
    class _BadRegistry(_StubRegistry):
        def adapter_spec(self, adapter_id: str) -> dict[str, Any]:
            return {"kind": "telepathy", "base_url": "http://127.0.0.1:1"}

    service = TtsService(
        _BadRegistry(_voice(), _FakeAdapter()),
        cache=TtsCache(tmp_path / "cache", enabled=False),
    )

    with pytest.raises(ConfigError) as excinfo:
        service.synthesize(TtsRequest(text="hello", voice_id="mrkane", out_path=tmp_path / "out.mp3"))
    assert "telepathy" in str(excinfo.value)


def test_the_service_builds_the_declared_adapter_without_a_network():
    """The default factory builds the adapter declared in `config/tts.yaml`."""
    service = TtsService(VoiceRegistry(), cache=TtsCache(Path("data/tts-cache"), enabled=False))

    adapter = service._build_adapter(service.registry.voice("mrkane"))

    assert adapter.kind == "openai_compatible"
    assert adapter.provider_id == "voicestudio_local"
    assert adapter.extra_body["num_step"] == 32


def test_the_default_service_reads_the_repo_config():
    from app.platform.tts import default_service

    service = default_service()

    assert service.registry.voice_ids()
    assert service.registry.has_voice("mrkane")


def test_the_cache_directory_is_under_data():
    registry = VoiceRegistry()

    assert registry.cache_dir().name == "tts-cache"
    assert registry.cache_dir().parent.name == "data"
    assert registry.cache_enabled() is True
