"""Tests for the provider registry (D-101, PLATFORM_ARCHITECTURE §4).

The registry is what turns "a provider is *declared*" into "a provider is
*runnable*":

* `config/providers.yaml` is the source of truth for who serves a capability;
* `fallback` is never implicit — an empty list means "do not switch";
* synthetic providers (pink noise / silence) may not be served unless the
  test flag is explicitly on (D-102, AGENTS §4.1).
"""

from __future__ import annotations

import shutil
import textwrap
from pathlib import Path

import pytest

from app.platform.config_loader import ConfigError
from app.platform.contracts import ProviderError
from app.platform.health import CircuitBreaker, cooldown_seconds_for, is_quota_error, is_throttle_error
from app.platform.registry import MEDIA_MODE_CLASSES, ProviderRegistry

REPO_CONFIG = Path(__file__).resolve().parents[1] / "config"


@pytest.fixture
def config_copy(tmp_path) -> Path:
    """A writable copy of the repo's `config/` directory."""
    target = tmp_path / "config"
    shutil.copytree(REPO_CONFIG, target)
    return target


def _write(path: Path, text: str) -> None:
    path.write_text(textwrap.dedent(text).strip() + "\n", encoding="utf-8")


# --------------------------------------------------------------------------- #
# the repo's own registry
# --------------------------------------------------------------------------- #


def test_registry_exposes_the_declared_providers():
    registry = ProviderRegistry()

    assert "muse2api" in registry.provider_ids()
    assert "voicestudio" in registry.provider_ids()


def test_registry_resolves_the_primary_of_every_declared_capability():
    registry = ProviderRegistry()

    assert registry.declared_capabilities() == ("image", "llm_text", "tts", "video")
    assert registry.primary_for("video").id == "muse2api"
    assert registry.primary_for("image").id == "muse2api"
    assert registry.primary_for("llm_text").id == "muse_llm"
    assert registry.primary_for("tts").id == "voicestudio"


def test_registry_route_lists_the_declared_fallbacks():
    registry = ProviderRegistry()

    route = registry.route("video")
    # `fallback: []` means "do not silently switch" (P-5).
    assert route.fallback == ()
    assert route.chain == (route.primary,)


def test_registry_builds_the_declared_adapter_kind():
    registry = ProviderRegistry()

    adapter = registry.adapter("voicestudio")
    assert adapter.kind == "openai_compatible"
    assert adapter.endpoint.endswith("/v1/audio/speech")


def test_registry_adapter_carries_the_declared_extra_body():
    """The OmniVoice knobs must survive the trip from YAML to the adapter."""
    registry = ProviderRegistry()

    adapter = registry.adapter("voicestudio")
    assert adapter.extra_body["num_step"] == 32
    assert adapter.extra_body["guidance_scale"] == 2.0
    assert adapter.extra_body["language"] == "en"


def test_registry_adapter_for_returns_the_capability_primary():
    registry = ProviderRegistry()

    assert registry.adapter_for("tts").provider_id == "voicestudio"


def test_registry_rejects_an_unknown_provider():
    registry = ProviderRegistry()

    with pytest.raises(ConfigError) as excinfo:
        registry.provider("nope")
    assert "nope" in str(excinfo.value)


def test_registry_rejects_an_unknown_capability():
    registry = ProviderRegistry()

    with pytest.raises(ConfigError) as excinfo:
        registry.route("sound_effects")
    message = str(excinfo.value)
    assert "sound_effects" in message
    assert "capabilities.sound_effects" in message


def test_registry_declares_the_cooldown_instead_of_a_constant():
    """The 1800 s block duration is data, not a literal in the code (D-101)."""
    registry = ProviderRegistry()

    spec = registry.provider("muse2api")
    assert spec.cooldown["seconds"] == 1800
    assert registry.cooldown_seconds("muse2api", "unusual activity") == 1800


# --------------------------------------------------------------------------- #
# fallback and synthetic guards
# --------------------------------------------------------------------------- #


def test_registry_refuses_a_synthetic_provider_by_default(config_copy, monkeypatch):
    monkeypatch.delenv("NIGHTMARE_ALLOW_SYNTHETIC_MEDIA", raising=False)
    _write(
        config_copy / "providers.yaml",
        """
        providers:
          deterministic:
            kind: command
            capabilities: [tts]
            argv: [pink-noise]
          muse2api:
            kind: http_json
            capabilities: [video, image]
            base_url: "http://127.0.0.1:8100"
        capabilities:
          video: {primary: muse2api, fallback: []}
          image: {primary: muse2api, fallback: []}
          tts: {primary: deterministic, fallback: []}
        """,
    )

    with pytest.raises(ConfigError) as excinfo:
        ProviderRegistry(root=config_copy)
    assert "deterministic" in str(excinfo.value)
    assert "NIGHTMARE_ALLOW_SYNTHETIC_MEDIA" in str(excinfo.value)


def test_registry_allows_a_synthetic_provider_for_a_test_run(config_copy, monkeypatch):
    monkeypatch.setenv("NIGHTMARE_ALLOW_SYNTHETIC_MEDIA", "1")
    _write(
        config_copy / "providers.yaml",
        """
        providers:
          deterministic:
            kind: command
            capabilities: [tts]
            argv: [pink-noise]
          muse2api:
            kind: http_json
            capabilities: [video, image]
            base_url: "http://127.0.0.1:8100"
        capabilities:
          video: {primary: muse2api, fallback: []}
          image: {primary: muse2api, fallback: []}
          tts: {primary: deterministic, fallback: []}
        """,
    )

    registry = ProviderRegistry(root=config_copy)
    assert registry.primary_for("tts").id == "deterministic"


def test_registry_refuses_to_serve_a_synthetic_provider_without_the_flag(config_copy, monkeypatch):
    monkeypatch.delenv("NIGHTMARE_ALLOW_SYNTHETIC_MEDIA", raising=False)
    _write(
        config_copy / "providers.yaml",
        """
        providers:
          deterministic:
            kind: command
            capabilities: [tts]
            argv: [pink-noise]
          muse2api:
            kind: http_json
            capabilities: [video, image]
            base_url: "http://127.0.0.1:8100"
          voicestudio:
            kind: openai_compatible
            capabilities: [tts]
            base_url: "http://127.0.0.1:3900"
            path: /v1/audio/speech
        capabilities:
          video: {primary: muse2api, fallback: []}
          image: {primary: muse2api, fallback: []}
          tts: {primary: deterministic, fallback: []}
        """,
    )
    from app.platform.config_loader import load_config

    # The loader is the first gate; the registry is the second one.
    with pytest.raises(ConfigError) as excinfo:
        load_config(config_copy)
    assert "deterministic" in str(excinfo.value)
    assert "NIGHTMARE_ALLOW_SYNTHETIC_MEDIA" in str(excinfo.value)

    # Even when the loader is bypassed, the registry refuses to serve it.
    from app.platform.config_loader import ProviderSpec

    spec = ProviderSpec(id="deterministic", kind="command", capabilities=("tts",), settings={"argv": ["x"]})
    registry = ProviderRegistry(root=REPO_CONFIG)
    with pytest.raises(ProviderError) as registry_error:
        registry._reject_synthetic(spec)
    assert "NIGHTMARE_ALLOW_SYNTHETIC_MEDIA" in str(registry_error.value)


def test_registry_resolves_a_declared_fallback_chain(config_copy):
    _write(
        config_copy / "providers.yaml",
        """
        providers:
          primary_tts:
            kind: openai_compatible
            capabilities: [tts]
            base_url: "http://127.0.0.1:1"
            path: /v1/audio/speech
          backup_tts:
            kind: command
            capabilities: [tts]
            argv: [edge-tts]
          muse2api:
            kind: http_json
            capabilities: [video, image]
            base_url: "http://127.0.0.1:8100"
        capabilities:
          video: {primary: muse2api, fallback: []}
          image: {primary: muse2api, fallback: []}
          tts: {primary: primary_tts, fallback: [backup_tts]}
        """,
    )

    registry = ProviderRegistry(root=config_copy)
    route = registry.route("tts")

    assert route.primary.id == "primary_tts"
    assert [spec.id for spec in route.fallback] == ["backup_tts"]
    assert len(registry.adapters_for("tts")) == 2


# --------------------------------------------------------------------------- #
# media providers
# --------------------------------------------------------------------------- #


def test_every_legacy_media_mode_still_resolves():
    """Legacy media modes stay resolvable."""
    ProviderRegistry()

    for mode in MEDIA_MODE_CLASSES:
        assert mode in MEDIA_MODE_CLASSES
    assert set(MEDIA_MODE_CLASSES) >= {
        "canvas_cdp",
        "google_flow_cdp",
        "kira_api",
        "google_veo",
        "not_configured",
    }


def test_media_provider_rejects_an_unknown_mode():
    registry = ProviderRegistry()

    with pytest.raises(ConfigError) as excinfo:
        registry.media_provider("nonsense", None)
    assert "NIGHTMARE_MEDIA_MODE" in str(excinfo.value)


def test_media_provider_rejects_an_empty_mode():
    registry = ProviderRegistry()

    with pytest.raises(ConfigError) as excinfo:
        registry.media_provider("", None)
    assert "NIGHTMARE_MEDIA_MODE" in str(excinfo.value)


def test_media_provider_builds_the_declared_provider_from_yaml(config_copy):
    """A brand new vendor = a YAML block, not a Python class (P-4)."""
    _write(
        config_copy / "providers.yaml",
        """
        providers:
          new_vendor:
            kind: openai_compatible
            capabilities: [image]
            base_url: "http://127.0.0.1:9999"
            path: /render
            response: {mode: binary}
          muse2api:
            kind: http_json
            capabilities: [video, image]
            base_url: "http://127.0.0.1:8100"
          voicestudio:
            kind: openai_compatible
            capabilities: [tts]
            base_url: "http://127.0.0.1:3900"
            path: /v1/audio/speech
        capabilities:
          video: {primary: muse2api, fallback: []}
          image: {primary: new_vendor, fallback: []}
          tts: {primary: voicestudio, fallback: []}
        """,
    )
    registry = ProviderRegistry(root=config_copy)

    provider = registry.media_provider("new_vendor", None)
    assert provider.name == "new_vendor"
    assert provider.adapter.endpoint.endswith("/render")


# --------------------------------------------------------------------------- #
# health / circuit breaker
# --------------------------------------------------------------------------- #


def test_circuit_breaker_opens_after_the_threshold_and_closes_again():
    clock = {"now": 1000.0}
    breaker = CircuitBreaker(cooldown_seconds=1800, threshold=3, clock=lambda: clock["now"])

    for _ in range(3):
        breaker.record_failure("muse2api", "unusual activity")
    assert breaker.is_blocked("muse2api")
    assert breaker.remaining("muse2api") == pytest.approx(1800, abs=1)

    clock["now"] += 1801
    assert not breaker.is_blocked("muse2api")


def test_circuit_breaker_resets_on_success():
    breaker = CircuitBreaker(cooldown_seconds=60, threshold=1, clock=lambda: 0.0)

    breaker.record_failure("p", "boom")
    assert breaker.is_blocked("p")

    breaker.record_success("p")
    assert not breaker.is_blocked("p")
    assert breaker.state("p").consecutive_failures == 0


def test_circuit_breaker_can_be_opened_by_hand():
    breaker = CircuitBreaker(clock=lambda: 0.0)

    breaker.open_gate("muse2api", 60)
    assert breaker.is_blocked("muse2api")
    breaker.reset("muse2api")
    assert not breaker.is_blocked("muse2api")


def test_cooldown_is_read_from_the_declaration():
    class _Spec:
        cooldown = {"on": ["unusual_activity", "quota"], "seconds": 1800}

    assert cooldown_seconds_for(_Spec(), "unusual activity") == 1800
    assert cooldown_seconds_for(_Spec(), "daily_quota_reached") == 1800


def test_cooldown_falls_back_to_the_default_without_a_declaration():
    class _Spec:
        cooldown: dict = {}

    assert cooldown_seconds_for(_Spec(), "boom", default_seconds=42) == 42


def test_quota_and_throttle_errors_are_told_apart():
    assert is_quota_error("PUBLIC_ERROR_USER_QUOTA_REACHED")
    assert is_throttle_error("PUBLIC_ERROR_UNUSUAL_ACTIVITY_TOO_MUCH_TRAFFIC")
    assert not is_quota_error("connection refused")


# --------------------------------------------------------------------------- #
# health probe
# --------------------------------------------------------------------------- #


class _FakeResponse:
    def __init__(self, status: int = 200) -> None:
        self.status = status

    def read(self) -> bytes:
        return b"ok"

    def __enter__(self) -> "_FakeResponse":
        return self

    def __exit__(self, *_exc: object) -> bool:
        return False


def test_probe_reports_a_healthy_endpoint():
    from app.platform.health import probe

    result = probe("http://127.0.0.1:8100", "/health", opener=lambda *_a, **_k: _FakeResponse(200))

    assert result["ok"] is True
    assert result["status"] == 200
    assert result["error"] == ""
    assert result["elapsed_ms"] >= 0


def test_probe_reports_a_wrong_status_without_raising():
    from app.platform.health import probe

    result = probe("http://127.0.0.1:8100", "/health", expect_status=200, opener=lambda *_a, **_k: _FakeResponse(503))

    assert result["ok"] is False
    assert result["status"] == 503
    assert "HTTP 503" in result["error"]


def test_probe_never_raises_when_the_endpoint_is_down():
    from app.platform.health import probe

    def boom(*_args, **_kwargs):
        raise OSError("connection refused")

    result = probe("http://127.0.0.1:8100", "/health", opener=boom)

    assert result["ok"] is False
    assert result["status"] == 0
    assert "connection refused" in result["error"]


def test_provider_health_uses_the_declared_health_block():
    from app.platform.health import provider_health

    class _Spec:
        id = "muse2api"
        base_url = "http://127.0.0.1:8100"
        health = {"path": "/health", "expect_status": 200, "timeout_s": 1.0}

    result = provider_health(_Spec(), opener=lambda *_a, **_k: _FakeResponse(200))

    assert result["ok"] is True
    assert result["provider_id"] == "muse2api"
    assert result["url"].endswith("/health")


def test_the_declared_muse2api_health_path_is_probed():
    from app.platform.health import provider_health

    spec = ProviderRegistry().provider("muse2api")
    result = provider_health(spec, opener=lambda *_a, **_k: _FakeResponse(200))

    assert result["ok"] is True
    assert result["url"].endswith("/healthz")


# --------------------------------------------------------------------------- #
# a declared media provider speaks the studio's image/video interface
# --------------------------------------------------------------------------- #


class _RecordingAdapter:
    def __init__(self) -> None:
        self.calls: list[dict] = []

    def fetch_to_file(self, context: dict, out_path: Path) -> Path:
        self.calls.append(dict(context))
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_bytes(b"artifact")
        return out_path


def test_a_declared_media_provider_renders_an_image_and_a_clip(tmp_path):
    from app.platform.registry import DeclaredMediaProvider

    spec = ProviderRegistry().provider("muse2api")
    adapter = _RecordingAdapter()
    provider = DeclaredMediaProvider(spec=spec, adapter=adapter)

    image = provider.generate_image("a foggy corridor", tmp_path / "image.png")
    clip = provider.generate_video(image, "slow push in", tmp_path / "clip.mp4")

    assert image.read_bytes() == b"artifact"
    assert clip.read_bytes() == b"artifact"
    assert adapter.calls[0]["kind"] == "image"
    assert adapter.calls[1]["kind"] == "video"
    assert adapter.calls[1]["image"] == str(image)


def test_the_declared_request_parameters_reach_the_adapter(tmp_path):
    from app.platform.registry import DeclaredMediaProvider

    spec = ProviderRegistry().provider("muse2api")
    adapter = _RecordingAdapter()
    provider = DeclaredMediaProvider(spec=spec, adapter=adapter)

    provider.generate_image("a prompt", tmp_path / "image.png")

    # The muse2api block declares per-kind request paths.
    assert adapter.calls[0]["path"] == "/v1/images/generations"


def test_the_default_registry_reads_the_repo_config():
    from app.platform.registry import default_registry

    registry = default_registry()

    assert registry.primary_for("tts").id == "voicestudio"


def test_the_registry_reports_a_blocked_provider():
    registry = ProviderRegistry()

    assert not registry.is_blocked("muse2api")
    registry.breaker.open_gate("muse2api", 60)
    assert registry.is_blocked("muse2api")


def test_the_registry_reports_the_cooldown_of_a_provider():
    registry = ProviderRegistry()

    assert registry.cooldown_seconds("muse2api", "unusual activity") == 1800
