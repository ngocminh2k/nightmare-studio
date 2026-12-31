"""`providers verify --health` — probe sức khoẻ provider mà không sinh media.

Provider nhiều operation (muse2api khai báo một path cho mỗi operation) không có
một endpoint "chính" để gọi; probe `health.path` là bằng chứng rẻ và không tốn credit.
"""

import json
from pathlib import Path

from app.cli import cmd_providers_verify


class _Args:
    provider_id = "muse2api"
    text = ""
    voice = ""
    out = ""
    health = True


def test_health_probe_reports_ok_without_generating_media(tmp_path, monkeypatch):
    calls: dict[str, object] = {}

    def fake_probe(base_url, path, *, expect_status=200, timeout_s=5.0, opener=None):
        calls["base_url"] = base_url
        calls["path"] = path
        return {"ok": True, "status": 200, "elapsed_ms": 1.0, "url": f"{base_url}{path}", "error": ""}

    monkeypatch.setattr("app.platform.health.probe", fake_probe)

    result = cmd_providers_verify(_Args(), None)

    assert result["ok"] is True
    assert result["mode"] == "health"
    assert result["size_bytes"] == 0
    assert result["error"] == ""
    assert calls["base_url"].startswith("http")
    assert Path(result["evidence"]).is_file(), "bằng chứng phải được ghi ra file"


def test_health_probe_failure_is_reported_not_raised(tmp_path, monkeypatch):
    def fake_probe(base_url, path, *, expect_status=200, timeout_s=5.0, opener=None):
        raise RuntimeError("connection refused")

    monkeypatch.setattr("app.platform.health.probe", fake_probe)

    result = cmd_providers_verify(_Args(), None)

    assert result["ok"] is False
    assert "connection refused" in result["error"]


def test_evidence_file_is_valid_json(tmp_path, monkeypatch):
    def fake_probe(base_url, path, *, expect_status=200, timeout_s=5.0, opener=None):
        return {"ok": True, "status": 200, "elapsed_ms": 1.0, "url": f"{base_url}{path}", "error": ""}

    monkeypatch.setattr("app.platform.health.probe", fake_probe)

    result = cmd_providers_verify(_Args(), None)

    payload = json.loads(Path(result["evidence"]).read_text(encoding="utf-8"))
    assert payload["provider_id"] == "muse2api"
    assert payload["ok"] is True
