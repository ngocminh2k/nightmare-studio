"""Provider registry (PLATFORM_ARCHITECTURE §4, D-101).

`config/providers.yaml` is the single source of truth for *who* serves a
capability.  This module turns that declaration into runnable adapters:

    registry = ProviderRegistry()
    adapter  = registry.adapter_for("tts")            # primary of capability tts
    adapter  = registry.adapter("voicestudio_local")   # by id

Rules that are invariants, not policy:

* The primary of a capability must exist and must declare that capability —
  otherwise the loader already failed, and the registry fails loudly too.
* ``fallback`` is **never** implicit.  An empty fallback list means "do not
  switch provider"; the caller gets a classified error instead of a silent
  switch (P-5, D-101).
* Synthetic providers (pink noise / silence / mock) may not be served unless
  ``NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1`` — the loader already enforces this, the
  registry enforces it again so a hand-built registry cannot bypass it (D-102).
"""

from __future__ import annotations

import importlib
import os
from dataclasses import dataclass
from pathlib import Path
from types import MappingProxyType
from typing import Any, Mapping

from .adapters import ADAPTER_CLASSES, CommandAdapter, HttpJsonAdapter, OpenAICompatibleAdapter
from .config_loader import (
    ALLOW_SYNTHETIC_ENV,
    SYNTHETIC_PROVIDER_IDS,
    CapabilityRoute,
    ConfigError,
    ProviderSpec,
    StudioConfig,
    default_config_root,
    load_config,
)
from .contracts import ProviderError
from .health import CircuitBreaker

#: Media modes served by a bespoke Python implementation (D-70).
#:
#: These providers drive a browser over CDP or a vendor-specific API, so they
#: cannot be expressed as one of the three generic adapter kinds — but they
#: stay first-class registry entries: flowkit is ONE option, never the only
#: one.  Adding a *generic* provider needs no entry here at all: it is a YAML
#: block in `config/providers.yaml` (P-4).
#:
#: The mode → class mapping itself is **declared in `config/providers.yaml`**
#: (`media_modes:`), so this constant is only the fallback for a config that
#: predates that block. A declared mode always wins.
MEDIA_MODE_CLASSES: Mapping[str, str] = MappingProxyType(
    {
        "canvas_cdp": "CanvasCDPMediaProvider",
        "google_flow_cdp": "GoogleFlowCDPMediaProvider",
        "flowkit": "GoogleFlowKitMediaProvider",
        "kira_api": "KiraAIMediaProvider",
        "google_veo": "GoogleVeoMediaProvider",
        "google_veo_api": "GoogleVeoMediaProvider",
        "not_configured": "MediaNotConfiguredProvider",
    }
)


@dataclass(frozen=True)
class ResolvedRoute:
    """The provider chain that serves one capability.

    ``primary`` is the only provider used unless a caller explicitly walks the
    declared ``fallback`` list.
    """

    capability: str
    primary: ProviderSpec
    fallback: tuple[ProviderSpec, ...] = ()

    @property
    def chain(self) -> tuple[ProviderSpec, ...]:
        """Primary first, then the declared fallbacks in declaration order."""
        return (self.primary, *self.fallback)


class ProviderRegistry:
    """Resolves declared providers into runnable adapter instances."""

    def __init__(
        self,
        config: StudioConfig | None = None,
        *,
        root: Path | str | None = None,
        breaker: CircuitBreaker | None = None,
    ) -> None:
        self.config = config if config is not None else load_config(root)
        self.breaker = breaker or CircuitBreaker()

    # -- declarations -----------------------------------------------------

    @property
    def root(self) -> Path:
        """The config directory this registry was loaded from."""
        return self.config.root

    def provider_ids(self) -> tuple[str, ...]:
        """Every declared provider id."""
        return tuple(sorted(self.config.providers))

    def provider(self, provider_id: str) -> ProviderSpec:
        """Return a declared provider or raise a :class:`ConfigError`."""
        return self.config.provider(provider_id)

    def route(self, capability: str) -> ResolvedRoute:
        """Resolve the provider chain that serves ``capability``.

        Raises:
            ConfigError: the capability is undeclared or its primary is missing.
        """
        try:
            route: CapabilityRoute = self.config.capabilities[capability]
        except KeyError:
            raise ConfigError(
                f"{self.root / 'providers.yaml'}: capability {capability!r} chưa được khai báo. "
                f"Cách sửa: thêm mục `capabilities.{capability}` với `primary` + `fallback: []` "
                f"(hoặc một trong: {sorted(self.config.capabilities)})."
            ) from None
        primary = self.config.provider(route.primary)
        fallback = tuple(self.config.provider(provider_id) for provider_id in route.fallback)
        return ResolvedRoute(capability=capability, primary=primary, fallback=fallback)

    def primary_for(self, capability: str) -> ProviderSpec:
        """The primary provider of a capability (no silent fallback, P-5)."""
        return self.route(capability).primary

    def declared_capabilities(self) -> tuple[str, ...]:
        """Every declared capability name."""
        return tuple(sorted(self.config.capabilities))

    # -- adapters ---------------------------------------------------------

    def adapter(self, provider_id: str) -> Any:
        """Build the adapter instance declared by ``provider_id``.

        Raises:
            ConfigError: the provider is unknown or its kind is not supported.
            ProviderError: the provider is synthetic and synthetic media is off.
        """
        spec = self.provider(provider_id)
        self._reject_synthetic(spec)
        factory = ADAPTER_CLASSES.get(spec.kind)
        if factory is None:
            raise ConfigError(
                f"{self.root / 'providers.yaml'}: provider {provider_id!r} có kind {spec.kind!r} "
                f"không có adapter tương ứng (hợp lệ: {sorted(ADAPTER_CLASSES)})."
            )
        return factory(**self._adapter_kwargs(spec))

    def adapter_for(self, capability: str) -> Any:
        """Build the adapter of the capability's primary provider."""
        return self.adapter(self.primary_for(capability).id)

    def adapters_for(self, capability: str) -> tuple[Any, ...]:
        """Build the adapters of the whole chain (primary + declared fallbacks)."""
        return tuple(self.adapter(spec.id) for spec in self.route(capability).chain)

    def _adapter_kwargs(self, spec: ProviderSpec) -> dict[str, Any]:
        """Translate a :class:`ProviderSpec` into adapter constructor kwargs."""
        from .adapters.base import adapter_kwargs

        settings = dict(spec.settings)
        settings.setdefault("extra_body", dict(spec.extra_body))
        settings.setdefault("response", dict(spec.response))
        return adapter_kwargs(spec.kind, spec.id, settings, spec.limits)

    # -- guards -----------------------------------------------------------

    def _reject_synthetic(self, spec: ProviderSpec) -> None:
        """Refuse to serve a synthetic provider unless the test flag is on."""
        if spec.id.lower() not in SYNTHETIC_PROVIDER_IDS:
            return
        if os.environ.get(ALLOW_SYNTHETIC_ENV, "").strip() == "1":
            return
        raise ProviderError(
            f"provider {spec.id!r} sinh media giả (pink noise/silence) — bị cấm "
            f"(AGENTS §4.1, D-102). Cách sửa: dùng provider thật; chỉ khi test mới đặt "
            f"{ALLOW_SYNTHETIC_ENV}=1.",
            provider_id=spec.id,
        )

    # -- health -----------------------------------------------------------

    def cooldown_seconds(self, provider_id: str, message: str = "") -> float:
        """How long a provider must rest after an error (read from the registry)."""
        from .health import cooldown_seconds_for

        spec = self.provider(provider_id)
        return cooldown_seconds_for(spec, message)

    def is_blocked(self, provider_id: str) -> bool:
        """True when the breaker currently holds this provider back."""
        return self.breaker.is_blocked(provider_id)

    # -- media providers --------------------------------------------------

    def media_provider(self, mode: str, settings: Any = None) -> Any:
        """Build the media provider named by ``mode``.

        The mode names either a bespoke implementation (``flowkit``,
        ``canvas_cdp``, …) or a provider declared in `config/providers.yaml`
        that is served by one of the generic adapter kinds.

        Raises:
            ConfigError: the mode names nothing that exists.
        """
        key = (mode or "").strip().lower()
        if not key:
            raise ConfigError(
                "Chưa cấu hình nhà cung cấp media (NIGHTMARE_MEDIA_MODE rỗng). "
                "Cách sửa: đặt NIGHTMARE_MEDIA_MODE=flowkit (hoặc một mode hợp lệ khác)."
            )
        declared = self.config.media_modes.get(key)
        class_name = str(declared["class"]) if declared else MEDIA_MODE_CLASSES.get(key)
        if class_name:
            return self._build_media_class(class_name, settings)
        if key in self.config.providers:
            return self._build_declared_media_provider(key, settings)
        known_modes = sorted({*self.config.media_modes, *MEDIA_MODE_CLASSES})
        raise ConfigError(
            f"NIGHTMARE_MEDIA_MODE={key!r} không hợp lệ. "
            f"Cách sửa: dùng một trong {known_modes} "
            f"hoặc khai báo provider trong {self.root / 'providers.yaml'} "
            f"(đã khai báo: {sorted(self.config.providers)})."
        )

    def _build_media_class(self, class_name: str, settings: Any) -> Any:
        """Instantiate one of the bespoke media provider classes."""
        from app import media as media_module

        factory = getattr(media_module, class_name, None)
        if factory is None:  # pragma: no cover - defensive
            raise ConfigError(f"media provider class {class_name!r} không tồn tại trong app/media.py.")
        if class_name == "MediaNotConfiguredProvider":
            return factory()
        return factory(settings)

    def _build_declared_media_provider(self, provider_id: str, settings: Any) -> Any:
        """Build a media provider from a generic declared adapter."""
        spec = self.provider(provider_id)
        adapter = self.adapter(provider_id)
        return DeclaredMediaProvider(spec=spec, adapter=adapter, settings=settings)


class DeclaredMediaProvider:
    """A media provider served by one of the three generic adapter kinds.

    This is the "plug a new vendor in with a YAML block" path (P-4): the
    adapter does the I/O, this class maps the studio's image/video calls onto
    the declared request/response shape.
    """

    def __init__(self, spec: ProviderSpec, adapter: Any, settings: Any = None) -> None:
        self.spec = spec
        self.adapter = adapter
        self.settings = settings
        self.name = spec.id

    def generate_image(self, prompt: str, output_path: Path) -> Path:
        """Render one still image through the declared adapter."""
        context = {"text": prompt, "prompt": prompt, "out": str(output_path), "kind": "image"}
        context.update(self._declared_params("image"))
        return self.adapter.fetch_to_file(context, Path(output_path))

    def generate_video(self, image_path: Path, motion_prompt: str, output_path: Path) -> Path:
        """Render one motion clip through the declared adapter."""
        context = {
            "text": motion_prompt,
            "prompt": motion_prompt,
            "out": str(output_path),
            "kind": "video",
            "image": str(image_path),
        }
        context.update(self._declared_params("video"))
        return self.adapter.fetch_to_file(context, Path(output_path))

    def _declared_params(self, kind: str) -> dict[str, Any]:
        """Read the per-kind request parameters declared for this provider."""
        request = self.spec.request or {}
        block = request.get(kind) or {}
        if not isinstance(block, Mapping):
            return {}
        params = dict(block)
        body = params.get("body")
        if isinstance(body, Mapping):
            params.update({key: value for key, value in body.items()})
        return params


def default_registry(root: Path | str | None = None) -> ProviderRegistry:
    """Build a registry from the default (or given) config directory."""
    return ProviderRegistry(root=root if root is not None else default_config_root())


__all__ = [
    "CommandAdapter",
    "DeclaredMediaProvider",
    "HttpJsonAdapter",
    "MEDIA_MODE_CLASSES",
    "OpenAICompatibleAdapter",
    "ProviderRegistry",
    "ResolvedRoute",
    "default_registry",
]
