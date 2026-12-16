"""Provider contracts (PLATFORM_ARCHITECTURE §4.4, D-101).

The platform speaks to every external system through a `Protocol`, never through a
concrete vendor class.  A provider is *declared* in `config/providers.yaml` and
materialised by one of the three adapter kinds; these protocols are the only
vocabulary the rest of the studio needs to know.

Rules that hold for every implementation (D-101, AGENTS §4.1):

* An adapter performs **I/O only**.  It knows nothing about scenes, EDL, DSP or
  chunking.
* A provider that cannot serve a request raises a classified error
  (:class:`~app.platform.tts.TtsError` for TTS, :class:`ProviderError` here).
  It never returns a placeholder artifact.
* Synthetic media (pink noise, silence, mock bytes) is only ever produced by an
  explicitly enabled test double — never by a declared provider.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping, Protocol, runtime_checkable


class ProviderError(RuntimeError):
    """Base class for every provider failure.

    ``kind`` names the failure class so callers can decide between "retry",
    "block the episode" and "fail the job now" without string matching.
    """

    kind = "unavailable"

    def __init__(self, message: str, *, provider_id: str = "", kind: str | None = None) -> None:
        super().__init__(message)
        self.provider_id = provider_id
        if kind:
            self.kind = kind


class ProviderUnavailable(ProviderError):
    """The endpoint could not be reached (DNS, connection refused, timeout)."""

    kind = "unavailable"


class ProviderThrottled(ProviderError):
    """The endpoint answered 429 / "unusual activity" — back off, do not fail."""

    kind = "throttled"


class ProviderInvalidInput(ProviderError):
    """The endpoint rejected the payload (HTTP 400).  Retrying will not help."""

    kind = "invalid_input"


class ProviderQuotaExceeded(ProviderError):
    """HTTP 402/403 — the account is out of quota and must wait for a reset."""

    kind = "quota"


class ProviderBadOutput(ProviderError):
    """The provider answered, but the artifact is empty, silent or undecodable."""

    kind = "bad_output"


@dataclass(frozen=True)
class MediaRequest:
    """One media job: a prompt in, one file out."""

    prompt: str
    out_path: Path
    #: Optional still image the clip must start from (video only).
    image_path: Path | None = None
    #: Provider-specific knobs, already merged with the declared ``params``.
    params: Mapping[str, Any] = None  # type: ignore[assignment]

    def __post_init__(self) -> None:
        if self.params is None:
            object.__setattr__(self, "params", {})


@runtime_checkable
class ImageProvider(Protocol):
    """Renders a still image for one scene."""

    name: str

    def generate_image(self, prompt: str, output_path: Path) -> Path:
        """Write an image artifact to ``output_path`` and return it."""
        ...


@runtime_checkable
class VideoProvider(Protocol):
    """Renders one motion clip starting from a still frame."""

    name: str

    def generate_video(self, image_path: Path, motion_prompt: str, output_path: Path) -> Path:
        """Write a video artifact to ``output_path`` and return it."""
        ...


@runtime_checkable
class TtsProvider(Protocol):
    """Synthesises speech for one narration chunk."""

    name: str

    def synthesize(self, text: str, out_path: Path, voice_id: str | None = None) -> Path:
        """Write an audio artifact to ``out_path`` and return it."""
        ...


@runtime_checkable
class Publisher(Protocol):
    """Publishes a finished episode to a destination (YouTube and friends)."""

    name: str

    def publish(self, video_path: Path, title: str, description: str) -> str:
        """Publish the artifact and return the remote id."""
        ...


__all__ = [
    "ImageProvider",
    "MediaRequest",
    "ProviderBadOutput",
    "ProviderError",
    "ProviderInvalidInput",
    "ProviderQuotaExceeded",
    "ProviderThrottled",
    "ProviderUnavailable",
    "Publisher",
    "TtsProvider",
    "VideoProvider",
]
