"""Tests for the three adapter kinds (D-101, TTS_PROVIDER_SPEC §4, §10).

Covers the adapter half of the 12-case test matrix:

* #3  `openai_compatible` sends `extra_body` (`num_step=32`, `guidance_scale=2.0`)
* #4  `http_json` decodes a base64 payload
* #5  `http_json` polls asynchronously without exceeding its timeout
* #6  `command` never builds a shell string (text with `"`, `$`, `%`)

Every HTTP call goes to a **local** `http.server` fixture — no network egress.
"""

from __future__ import annotations

import base64
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import pytest

from app.platform.adapters import CommandAdapter, HttpJsonAdapter, OpenAICompatibleAdapter
from app.platform.adapters.base import (
    build_auth_headers,
    classify_http_error,
    join_url,
    render_template,
    resolve_json_pointer,
)
from app.platform.contracts import (
    ProviderBadOutput,
    ProviderInvalidInput,
    ProviderQuotaExceeded,
    ProviderThrottled,
    ProviderUnavailable,
)

# --------------------------------------------------------------------------- #
# Local fake server
# --------------------------------------------------------------------------- #


class _Handler(BaseHTTPRequestHandler):
    """Answers the routes the adapter tests need and records every request."""

    #: Populated by the fixture: route path -> response.
    routes: dict[str, Any] = {}
    #: Every request body the server received, in order.
    received: list[dict[str, Any]] = []

    def log_message(self, *_args: Any) -> None:  # keep the test output clean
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
        type(self).received.append(
            {"path": self.path, "payload": payload, "headers": dict(self.headers)}
        )
        route = type(self).routes.get(self.path)
        if route is None:
            self._respond(404, b'{"error":"no route"}')
            return
        status, body = route
        self._respond(status, body, "application/octet-stream")

    def do_GET(self) -> None:  # noqa: N802 - http.server API
        type(self).received.append({"path": self.path, "payload": None, "headers": dict(self.headers)})
        route = type(self).routes.get(self.path)
        if route is None:
            self._respond(404, b'{"error":"no route"}')
            return
        status, body = route
        self._respond(status, body, "application/octet-stream")


@pytest.fixture
def fake_server():
    """Start a local HTTP server and yield its base URL."""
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


# --------------------------------------------------------------------------- #
# #3 — openai_compatible sends extra_body
# --------------------------------------------------------------------------- #


def test_openai_compatible_sends_extra_body_and_standard_fields(fake_server):
    """The OmniVoice knobs must reach the endpoint unchanged (AGENTS §4.4)."""
    _Handler.routes["/v1/audio/speech"] = (200, b"audio-bytes")
    adapter = OpenAICompatibleAdapter(
        "voicestudio_local",
        base_url=fake_server,
        path="/v1/audio/speech",
        extra_body={"num_step": 32, "guidance_scale": 2.0, "language": "en"},
    )

    payload = adapter.fetch(
        {
            "text": "The hallway is longer than it should be.",
            "voice": "mrkane",
            "model": "omnivoice",
            "format": "mp3",
            "speed": 0.88,
        }
    )

    assert payload == b"audio-bytes"
    request = _Handler.received[0]
    body = request["payload"]
    assert request["path"] == "/v1/audio/speech"
    assert body["input"] == "The hallway is longer than it should be."
    assert body["voice"] == "mrkane"
    assert body["model"] == "omnivoice"
    assert body["response_format"] == "mp3"
    assert body["speed"] == 0.88
    # The provider-specific knobs live in extra_body and must not be dropped.
    assert body["num_step"] == 32
    assert body["guidance_scale"] == 2.0
    assert body["language"] == "en"


def test_openai_compatible_writes_the_bytes_to_the_output_file(fake_server, tmp_path):
    _Handler.routes["/v1/audio/speech"] = (200, b"raw-audio")
    adapter = OpenAICompatibleAdapter("voicestudio_local", base_url=fake_server, path="/v1/audio/speech")
    target = tmp_path / "out.mp3"

    result = adapter.fetch_to_file({"text": "hello", "voice": "mrkane"}, target)

    assert result == target
    assert target.read_bytes() == b"raw-audio"


def test_openai_compatible_uses_a_renamed_body_map(fake_server):
    """`body_map` lets a vendor use different field names."""
    _Handler.routes["/say"] = (200, b"ok")
    adapter = OpenAICompatibleAdapter(
        "renamed",
        base_url=fake_server,
        path="/say",
        body_map={"text": "{text}", "speaker": "{voice}"},
    )

    adapter.fetch({"text": "hello", "voice": "v1"})

    body = _Handler.received[0]["payload"]
    assert body == {"text": "hello", "speaker": "v1"}


def test_openai_compatible_sends_the_declared_auth_header(fake_server):
    _Handler.routes["/v1/audio/speech"] = (200, b"ok")
    adapter = OpenAICompatibleAdapter(
        "secured",
        base_url=fake_server,
        path="/v1/audio/speech",
        auth={"type": "bearer", "token": "secret-token"},
    )

    adapter.fetch({"text": "hi", "voice": "v"})

    assert _Handler.received[0]["headers"]["Authorization"] == "Bearer secret-token"


def test_openai_compatible_rejects_an_empty_body(fake_server):
    _Handler.routes["/v1/audio/speech"] = (200, b"")
    adapter = OpenAICompatibleAdapter("voicestudio_local", base_url=fake_server, path="/v1/audio/speech")

    with pytest.raises(ProviderBadOutput):
        adapter.fetch({"text": "hi", "voice": "v"})


# --------------------------------------------------------------------------- #
# #4 — http_json base64
# --------------------------------------------------------------------------- #


def test_http_json_decodes_a_base64_audio_payload(fake_server):
    raw_audio = b"decoded-audio-bytes"
    _Handler.routes["/v1/tts"] = (
        200,
        json.dumps({"data": {"audio_base64": base64.b64encode(raw_audio).decode("ascii")}}).encode("utf-8"),
    )
    adapter = HttpJsonAdapter(
        "elevenlabs",
        base_url=fake_server,
        path="/v1/tts",
        body={"text": "{text}", "voice": "{voice}"},
        response={"mode": "json_pointer", "audio": "$.data.audio_base64", "encoding": "base64"},
    )

    payload = adapter.fetch({"text": "hello", "voice": "v"})

    assert payload == raw_audio
    assert base64.b64decode(base64.b64encode(payload).decode("ascii")) == raw_audio


def test_http_json_reads_a_nested_pointer(fake_server):
    _Handler.routes["/v1/tts"] = (
        200,
        json.dumps({"result": {"items": [{"url": "https://example.test/a.mp3"}]}}).encode("utf-8"),
    )
    adapter = HttpJsonAdapter(
        "nested",
        base_url=fake_server,
        path="/v1/tts",
        response={"mode": "json_pointer", "audio": "$.result.items[0].url", "encoding": "url"},
    )

    # The URL points at another host, so no credentials may follow it.
    with pytest.raises(ProviderUnavailable):
        adapter.fetch({"text": "hello"})


def test_http_json_reports_a_missing_pointer(fake_server):
    _Handler.routes["/v1/tts"] = (200, json.dumps({"data": {}}).encode("utf-8"))
    adapter = HttpJsonAdapter(
        "elevenlabs",
        base_url=fake_server,
        path="/v1/tts",
        response={"mode": "json_pointer", "audio": "$.data.audio_base64", "encoding": "base64"},
    )

    with pytest.raises(ProviderBadOutput):
        adapter.fetch({"text": "hello"})


def test_http_json_rejects_a_non_json_body(fake_server):
    _Handler.routes["/v1/tts"] = (200, b"<html>not json</html>")
    adapter = HttpJsonAdapter(
        "elevenlabs",
        base_url=fake_server,
        path="/v1/tts",
        response={"mode": "json_pointer", "audio": "$.data.audio_base64"},
    )

    with pytest.raises(ProviderBadOutput):
        adapter.fetch({"text": "hello"})


# --------------------------------------------------------------------------- #
# #5 — http_json async poll
# --------------------------------------------------------------------------- #


def test_http_json_polls_until_the_job_is_done(fake_server):
    _Handler.routes["/v1/tts/jobs"] = (200, json.dumps({"job_id": "job-7"}).encode("utf-8"))
    _Handler.routes["/v1/tts/jobs/job-7"] = (
        200,
        json.dumps(
            {"status": "done", "result": {"audio_base64": base64.b64encode(b"polled").decode("ascii")}}
        ).encode("utf-8"),
    )
    slept: list[float] = []
    adapter = HttpJsonAdapter(
        "async_provider",
        base_url=fake_server,
        path="/v1/tts/jobs",
        response={"mode": "json_pointer", "audio": "$.result.audio_base64", "encoding": "base64"},
        async_block={
            "submit": {"path": "/v1/tts/jobs", "response_id": "$.job_id"},
            "poll": {
                "path": "/v1/tts/jobs/{job_id}",
                "done_when": '$.status == "done"',
                "audio": "$.result.audio_base64",
                "interval_s": 2,
                "timeout_s": 30,
            },
        },
        sleeper=slept.append,
    )

    payload = adapter.fetch({"text": "hello"})

    assert payload == b"polled"
    paths = [request["path"] for request in _Handler.received]
    assert paths[0] == "/v1/tts/jobs"
    assert "/v1/tts/jobs/job-7" in paths


def test_http_json_poll_stops_at_the_timeout(fake_server):
    _Handler.routes["/v1/tts/jobs"] = (200, json.dumps({"job_id": "job-9"}).encode("utf-8"))
    _Handler.routes["/v1/tts/jobs/job-9"] = (200, json.dumps({"status": "running"}).encode("utf-8"))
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

    with pytest.raises(ProviderUnavailable):
        adapter.fetch({"text": "hello"})


# --------------------------------------------------------------------------- #
# #6 — command adapter: argv, never a shell string
# --------------------------------------------------------------------------- #


def test_command_adapter_passes_hostile_text_as_one_argv_element(tmp_path):
    """Text with `"`, `$` and `%` must not be interpreted by a shell."""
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
    assert argv[0] == "edge-tts"
    # The hostile text is exactly one argument, verbatim — nothing was expanded.
    assert argv[argv.index("--text") + 1] == hostile
    assert captured["kwargs"].get("shell") in (None, False)


def test_command_adapter_pipes_the_text_over_stdin(tmp_path):
    captured: dict[str, Any] = {}

    def fake_run(argv, **kwargs):
        captured.update(kwargs)
        Path(argv[-1]).write_bytes(b"piped-audio")
        return type("Result", (), {"returncode": 0, "stderr": ""})()

    adapter = CommandAdapter(
        "local_piper",
        argv=["piper", "--model", "{model}", "--output_file", "{out}"],
        stdin="{text}",
        runner=fake_run,
    )
    target = tmp_path / "out.wav"

    adapter.fetch_to_file({"text": "hello there", "model": "m.onnx", "out": str(target)}, target)

    assert captured["input"] == "hello there"


def test_command_adapter_reports_a_failing_command(tmp_path):
    def fake_run(argv, **_kwargs):
        return type("Result", (), {"returncode": 1, "stderr": "model not found"})()

    adapter = CommandAdapter("local_piper", argv=["piper", "--out", "{out}"], runner=fake_run)
    target = tmp_path / "out.wav"

    with pytest.raises(ProviderBadOutput) as excinfo:
        adapter.fetch_to_file({"text": "hi", "out": str(target)}, target)

    assert "model not found" in str(excinfo.value)


def test_command_adapter_reports_a_missing_binary(tmp_path):
    def fake_run(argv, **_kwargs):
        raise FileNotFoundError("no such file")

    adapter = CommandAdapter("local_piper", argv=["piper", "--out", "{out}"], runner=fake_run)

    with pytest.raises(ProviderUnavailable):
        adapter.fetch_to_file({"text": "hi", "out": str(tmp_path / "out.wav")}, tmp_path / "out.wav")


def test_command_adapter_reports_a_missing_artifact(tmp_path):
    def fake_run(argv, **_kwargs):
        return type("Result", (), {"returncode": 0, "stderr": ""})()

    adapter = CommandAdapter("local_piper", argv=["piper", "--out", "{out}"], runner=fake_run)

    with pytest.raises(ProviderBadOutput):
        adapter.fetch_to_file({"text": "hi", "out": str(tmp_path / "missing.wav")}, tmp_path / "missing.wav")


def test_command_adapter_rejects_an_empty_argv(tmp_path):
    adapter = CommandAdapter("empty", argv=[])

    with pytest.raises(ProviderBadOutput):
        adapter.fetch({"text": "hi", "out": str(tmp_path / "out.wav")})


# --------------------------------------------------------------------------- #
# helpers
# --------------------------------------------------------------------------- #


def test_render_template_substitutes_only_known_placeholders():
    rendered = render_template("{text} / {voice} / {unknown}", {"text": "a", "voice": "b"})
    # An unknown placeholder is left alone: guessing would silently corrupt a
    # request body.
    assert rendered == "a / b / {unknown}"


def test_render_template_walks_nested_structures():
    rendered = render_template({"a": ["{text}", {"b": "{voice}"}]}, {"text": "x", "voice": "y"})
    assert rendered == {"a": ["x", {"b": "y"}]}


def test_join_url_never_doubles_or_drops_the_slash():
    assert join_url("http://x:1/", "/a") == "http://x:1/a"
    assert join_url("http://x:1", "a") == "http://x:1/a"
    assert join_url("http://x:1/", "") == "http://x:1"


def test_resolve_json_pointer_reads_objects_and_arrays():
    document = {"a": {"b": [{"c": 42}]}}
    assert resolve_json_pointer(document, "$.a.b[0].c") == 42


def test_resolve_json_pointer_rejects_a_malformed_pointer():
    with pytest.raises(ProviderBadOutput):
        resolve_json_pointer({"a": 1}, "a.b")


def test_build_auth_headers_supports_the_declared_schemes():
    assert build_auth_headers("none") == {}
    assert build_auth_headers({"type": "bearer", "token": "t"}) == {"Authorization": "Bearer t"}
    assert build_auth_headers({"type": "header", "name": "xi-api-key", "value": "v"}) == {"xi-api-key": "v"}
    assert build_auth_headers({"type": "bearer", "token": ""}) == {}


def test_build_auth_headers_rejects_an_unknown_scheme():
    with pytest.raises(Exception):
        build_auth_headers({"type": "oauth", "token": "t"})


@pytest.mark.parametrize(
    ("status", "expected"),
    [
        (400, ProviderInvalidInput),
        (402, ProviderQuotaExceeded),
        (403, ProviderQuotaExceeded),
        (429, ProviderThrottled),
        (500, ProviderUnavailable),
    ],
)
def test_classify_http_error_maps_the_status_taxonomy(status, expected):
    from urllib.error import HTTPError

    error = HTTPError("http://x", status, "reason", {}, None)
    classified = classify_http_error(error, provider_id="p", endpoint="http://x")
    assert isinstance(classified, expected)
