"""Unit tests for scripts/build-azure-neural-version.py."""

from __future__ import annotations

import importlib.util
from pathlib import Path

import pytest

SCRIPT_PATH = Path(__file__).resolve().parents[1] / "scripts" / "build-azure-neural-version.py"
_SPEC = importlib.util.spec_from_file_location("build_azure_neural_version", SCRIPT_PATH)
assert _SPEC and _SPEC.loader
az = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(az)


def test_resolve_azure_credentials_fails_loud_when_missing(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("AZURE_SPEECH_KEY", raising=False)
    monkeypatch.delenv("AZURE_SPEECH_REGION", raising=False)
    with pytest.raises(RuntimeError, match="AZURE_SPEECH_KEY"):
        az.resolve_azure_credentials()


def test_resolve_azure_credentials_returns_tuple(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("AZURE_SPEECH_KEY", "test-key-123")
    monkeypatch.setenv("AZURE_SPEECH_REGION", "eastus")
    assert az.resolve_azure_credentials() == ("test-key-123", "eastus")


def test_build_ssml_escapes_xml_and_applies_horror_style() -> None:
    ssml = az.build_ssml("Tom & Jerry <locked> the door.", voice="en-US-DavisNeural", beat="horror")
    assert "&amp;" in ssml
    assert "&lt;locked&gt;" in ssml
    assert 'style="whispering"' in ssml
    assert 'name="en-US-DavisNeural"' in ssml


def test_build_ssml_non_style_voice_omits_express_as() -> None:
    ssml = az.build_ssml("Hello world.", voice="en-US-AndrewMultilingualNeural", beat="horror")
    assert "mstts:express-as" not in ssml
    assert 'name="en-US-AndrewMultilingualNeural"' in ssml


def test_compute_atempo_clamped_within_safe_bounds() -> None:
    assert az.compute_atempo_for_slot(4.5, 6.0) == 1.0
    assert 1.0 < az.compute_atempo_for_slot(6.5, 6.0) <= 1.35
    assert az.compute_atempo_for_slot(12.0, 5.0) == 1.35
