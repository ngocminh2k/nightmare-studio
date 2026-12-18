"""Audio providers for speech synthesis and voiceover narration.

Two worlds live side by side here, and the boundary matters:

* the **legacy** providers (`VoiceStudioAudioProvider`, `EdgeTTSAudioProvider`,
  `DeterministicAudioProvider`) keep their exact behaviour so existing callers
  and tests stay green;
* the **registry** provider (:class:`RegistryAudioProvider`) is the pluggable
  one: it reads `config/tts.yaml` and runs the four-layer stack of
  :mod:`app.platform.tts` (registry → chunker → adapter → post-processor).

The one rule that overrides everything (AGENTS §4.1, D-102): **missing
configuration is an error, never pink noise.**  There is no default provider
and no silent fallback — see :func:`configured_audio_provider`.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Protocol
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlsplit
from urllib.request import Request, urlopen
import uuid

from app.platform.config_loader import ConfigError
from app.platform.tts import TtsRequest, TtsService, VoiceRegistry

#: Legacy modes that are still selectable by name.
LEGACY_MODES = frozenset({"voice_studio", "edge_tts"})

#: Modes that produce synthetic (fake) media.  They are only ever used when
#: explicitly asked for — never as a fallback (AGENTS §4.1).
SYNTHETIC_AUDIO_MODES = frozenset({"deterministic", "mock"})


class AudioProvider(Protocol):
    """Generates speech audio files for scene narrations."""

    name: str

    def generate_speech(
        self,
        text: str,
        output_path: Path,
        voice: str | None = None,
        speed: float | None = None,
    ) -> Path:
        """Synthesize text to speech and write audio bytes to output_path."""
        ...

    def generate_continuous_speech(
        self,
        text: str,
        output_path: Path,
        voice: str | None = None,
        speed: float | None = None,
    ) -> Path:
        """Synthesize long-form continuous speech for whole episode scripts."""
        ...


@dataclass(frozen=True)
class AudioSettings:
    """Settings for audio narration and VoiceStudio synthesis.

    ``audio_mode`` has **no default**: an unset mode is a configuration error,
    not an invitation to synthesize pink noise (D-102).  It names either a
    legacy provider (``voice_studio``, ``edge_tts``), a synthetic provider
    (``deterministic``, ``mock``) or a voice declared in `config/tts.yaml`.
    """

    audio_mode: str = ""
    voice_studio_url: str = "http://127.0.0.1:3900"
    default_voice: str = "mrkane"
    default_model: str = "omnivoice"
    response_format: str = "mp3"
    timeout_seconds: int = 60
    # VoiceStudio extensions the OpenAI-compatible route accepts. num_step=32
    # is the OmniVoice model's documented quality preset — the route's own
    # default is 16, which is what a plain request gets.
    num_step: int = 32
    guidance_scale: float = 2.0
    language: str = "en"
    speed: float = 1.0

    @classmethod
    def from_environment(cls) -> "AudioSettings":
        """Load audio settings from environment variables.

        There is no fallback value for ``NIGHTMARE_AUDIO_MODE``: when it is
        missing the mode stays empty and :func:`configured_audio_provider`
        raises an explicit error (D-102).
        """
        return cls(
            audio_mode=os.environ.get("NIGHTMARE_AUDIO_MODE", "").strip().lower(),
            voice_studio_url=os.environ.get("NIGHTMARE_VOICE_STUDIO_URL", "http://127.0.0.1:3900").rstrip("/"),
            default_voice=os.environ.get("NIGHTMARE_AUDIO_VOICE", "mrkane"),
            default_model=os.environ.get("NIGHTMARE_AUDIO_MODEL", "omnivoice"),
            response_format=os.environ.get("NIGHTMARE_AUDIO_FORMAT", "mp3"),
            timeout_seconds=int(os.environ.get("NIGHTMARE_AUDIO_TIMEOUT_SECONDS", "60")),
            num_step=int(os.environ.get("NIGHTMARE_AUDIO_NUM_STEP", "32")),
            guidance_scale=float(os.environ.get("NIGHTMARE_AUDIO_GUIDANCE_SCALE", "2.0")),
            language=os.environ.get("NIGHTMARE_AUDIO_LANGUAGE", "en"),
            speed=float(os.environ.get("NIGHTMARE_AUDIO_SPEED", "1.0")),
        )


class VoiceStudioAudioProvider:
    """VoiceStudio TTS provider calling /v1/audio/speech."""

    name = "voice_studio"

    def __init__(self, settings: AudioSettings | None = None) -> None:
        self.settings = settings or AudioSettings(audio_mode="voice_studio")
        self._voice_id_cache: dict[str, str] = {}  # name → id

    def _resolve_voice_id(self, voice: str) -> str:
        """Resolve a profile name like 'mrkane' to its UUID like 'ab36bbf3'.
        Falls back to the original string if lookup fails."""
        if voice in self._voice_id_cache:
            return self._voice_id_cache[voice]
        # Already looks like an ID (short hex) — use as-is
        import re as _re

        if _re.fullmatch(r"[0-9a-f]{8}", voice):
            return voice
        try:
            base_url, auth_headers = parse_voicestudio_endpoint(self.settings.voice_studio_url)
            req = Request(f"{base_url}/profiles", headers=auth_headers, method="GET")
            with urlopen(req, timeout=5) as r:
                profiles = json.loads(r.read())
            for p in profiles:
                self._voice_id_cache[p["name"]] = p["id"]
        except Exception:
            pass
        return self._voice_id_cache.get(voice, voice)

    def _synthesize_single_chunk(
        self,
        chunk_text: str,
        selected_voice: str,
        speed: float = 1.0,
        instruct: str | None = None,
    ) -> bytes:
        model_name = (self.settings.default_model or "omnivoice").strip()
        payload: dict[str, object] = {
            "model": model_name,
            "input": chunk_text,
            "voice": selected_voice,
            "response_format": self.settings.response_format,
            "speed": speed,
        }
        # Only OmniVoice engines accept `num_step` and `guidance_scale`; CosyVoice 3
        # rejects them with HTTP 400 and uses `instruct` for emotional direction instead.
        if model_name.lower().startswith("omnivoice"):
            payload["num_step"] = self.settings.num_step
            payload["guidance_scale"] = self.settings.guidance_scale
        if self.settings.language:
            payload["language"] = self.settings.language
        clean_instruct = (instruct or "").strip()
        if clean_instruct:
            payload["instruct"] = clean_instruct

        base_url, auth_headers = parse_voicestudio_endpoint(self.settings.voice_studio_url)
        endpoint = f"{base_url}/v1/audio/speech"
        data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        request = Request(
            endpoint,
            data=data,
            headers={
                "Content-Type": "application/json",
                "User-Agent": "NightmareStudio/1.0",
                **auth_headers,
            },
            method="POST",
        )

        try:
            with urlopen(request, timeout=self.settings.timeout_seconds) as response:
                audio_bytes = response.read()
        except HTTPError as exc:
            error_body = ""
            try:
                error_body = exc.read().decode("utf-8", errors="replace")
            except Exception:
                pass
            raise RuntimeError(
                f"VoiceStudio speech generation failed: HTTP {exc.code} {exc.reason}. Detail: {error_body}"
            ) from exc
        except (URLError, TimeoutError) as exc:
            raise RuntimeError(f"Cannot reach VoiceStudio at {self.settings.voice_studio_url}: {exc}") from exc

        if not audio_bytes:
            raise RuntimeError("VoiceStudio returned empty audio payload")
        return audio_bytes

    def generate_speech(
        self,
        text: str,
        output_path: Path,
        voice: str | None = None,
        speed: float | None = None,
        instruct: str | None = None,
    ) -> Path:
        """Call VoiceStudio /v1/audio/speech to synthesize narration."""
        clean_text = text.strip()
        if not clean_text:
            raise ValueError("Narration text cannot be empty")

        selected_voice = self._resolve_voice_id((voice or self.settings.default_voice).strip())
        output_path.parent.mkdir(parents=True, exist_ok=True)
        if speed is None:
            speed = self.settings.speed

        try:
            if len(clean_text) <= 400:
                audio_bytes = self._synthesize_single_chunk(
                    clean_text, selected_voice, speed, instruct=instruct
                )
                output_path.write_bytes(audio_bytes)
                return output_path

            sentences = [s.strip() for s in re.split(r"(?<=[.!?])\s+", clean_text) if s.strip()]
            if not sentences:
                sentences = [clean_text]

            chunks: list[str] = []
            current: list[str] = []
            current_len = 0
            for s in sentences:
                if current and (current_len + len(s) + 1) > 350:
                    chunks.append(" ".join(current))
                    current = [s]
                    current_len = len(s)
                else:
                    current.append(s)
                    current_len += len(s) + 1
            if current:
                chunks.append(" ".join(current))

            if len(chunks) == 1:
                audio_bytes = self._synthesize_single_chunk(
                    chunks[0], selected_voice, speed, instruct=instruct
                )
                output_path.write_bytes(audio_bytes)
                return output_path

            with tempfile.TemporaryDirectory() as temp_dir:
                temp_path = Path(temp_dir)
                chunk_files: list[Path] = []
                for i, chunk in enumerate(chunks):
                    c_bytes = self._synthesize_single_chunk(
                        chunk, selected_voice, speed, instruct=instruct
                    )
                    c_file = temp_path / f"part_{i:03d}.mp3"
                    c_file.write_bytes(c_bytes)
                    chunk_files.append(c_file)

                ffmpeg = shutil.which("ffmpeg")
                if ffmpeg:
                    concat_list = temp_path / "concat.txt"
                    concat_list.write_text(
                        "\n".join(f"file '{f.name}'" for f in chunk_files) + "\n",
                        encoding="utf-8",
                    )
                    res = subprocess.run(
                        [
                            ffmpeg,
                            "-y",
                            "-f",
                            "concat",
                            "-safe",
                            "0",
                            "-i",
                            str(concat_list),
                            "-c",
                            "copy",
                            str(output_path),
                        ],
                        capture_output=True,
                        cwd=temp_dir,
                        timeout=60,
                    )
                    if res.returncode == 0 and output_path.is_file() and output_path.stat().st_size > 0:
                        return output_path

                # Fallback if ffmpeg is missing or copy fails: binary append
                with output_path.open("wb") as dest:
                    for c_file in chunk_files:
                        dest.write(c_file.read_bytes())

            return output_path
        except Exception as exc:
            # Fail loud. Falling back to atmospheric audio here is what produced
            # a silent master video: the episode looks finished but carries no
            # narration. The deterministic provider stays reachable on purpose
            # via NIGHTMARE_AUDIO_MODE, not via a silent catch-all.
            import logging

            logging.getLogger("nightmare_studio.audio").error(
                "VoiceStudio synthesis failed (%s); episode audio cannot be generated", exc
            )
            raise

    def generate_continuous_speech(
        self,
        text: str,
        output_path: Path,
        voice: str | None = None,
        speed: float | None = None,
    ) -> Path:
        return self.generate_speech(text, output_path, voice=voice, speed=speed)


class DeterministicAudioProvider:
    """Deterministic local audio provider generating atmospheric room-tone audio for episodes."""

    name = "mock"

    def generate_speech(
        self,
        text: str,
        output_path: Path,
        voice: str | None = None,
        speed: float | None = None,
    ) -> Path:
        output_path.parent.mkdir(parents=True, exist_ok=True)
        ffmpeg = shutil.which("ffmpeg")
        if ffmpeg:
            dur = max(2.5, round(len(text.split()) / 2.5, 2))
            cmd = [
                ffmpeg,
                "-y",
                "-f",
                "lavfi",
                "-i",
                "anoisesrc=c=pink:r=48000:a=0.005",
                "-t",
                str(dur),
                "-c:a",
                "libmp3lame",
                str(output_path),
            ]
            res = subprocess.run(cmd, capture_output=True)
            if res.returncode == 0 and output_path.is_file() and output_path.stat().st_size > 1000:
                return output_path

        # Fallback minimal valid MP3 header
        output_path.write_bytes(b"\xff\xfb\x90\x00" + b"\x00" * 256)
        return output_path

    def generate_continuous_speech(
        self,
        text: str,
        output_path: Path,
        voice: str | None = None,
        speed: float | None = None,
    ) -> Path:
        return self.generate_speech(text, output_path, voice=voice, speed=speed)


class EdgeTTSAudioProvider:
    """Neural TTS provider using Microsoft Edge TTS."""

    name = "edge_tts"

    def __init__(self, default_voice: str = "en-GB-RyanNeural") -> None:
        self.default_voice = default_voice

    def generate_continuous_speech(
        self,
        text: str,
        output_path: Path,
        voice: str | None = None,
        speed: float | None = None,
    ) -> Path:
        return self.generate_speech(text, output_path, voice=voice, speed=speed)

    def generate_speech(
        self,
        text: str,
        output_path: Path,
        voice: str | None = None,
        speed: float | None = None,
    ) -> Path:
        clean_text = text.strip()
        if not clean_text:
            raise ValueError("Narration text cannot be empty")
        selected_voice = (voice or self.default_voice).strip()
        output_path.parent.mkdir(parents=True, exist_ok=True)
        import asyncio
        import edge_tts

        speed = 1.0 if speed is None else speed

        async def _run() -> None:
            rate_pct = int(round((speed - 1.0) * 100))
            rate_str = f"{rate_pct:+d}%"
            communicate = edge_tts.Communicate(clean_text, selected_voice, rate=rate_str)
            await communicate.save(str(output_path))

        asyncio.run(_run())
        return output_path


MockAudioProvider = DeterministicAudioProvider


class RegistryAudioProvider:
    """Pluggable audio provider driven by `config/tts.yaml` (D-103, D-104).

    The provider is *declared*, not coded: which endpoint serves which voice,
    how the text is chunked and which DSP chain runs are all config.  This class
    only adapts the registry stack to the legacy :class:`AudioProvider`
    interface the rest of the studio already speaks.
    """

    name = "tts_registry"

    def __init__(
        self,
        service: TtsService | None = None,
        *,
        registry: VoiceRegistry | None = None,
        default_voice: str = "",
    ) -> None:
        self.registry = registry or (service.registry if service else VoiceRegistry())
        self.service = service or TtsService(self.registry)
        self.default_voice = default_voice or self._first_voice()

    def _first_voice(self) -> str:
        """The first declared voice — used only when the caller names none."""
        voices = self.registry.voice_ids()
        return voices[0] if voices else ""

    def generate_speech(
        self,
        text: str,
        output_path: Path,
        voice: str | None = None,
        speed: float | None = None,
    ) -> Path:
        """Synthesize text through the registry stack and write it to disk."""
        request = TtsRequest(
            text=text,
            voice_id=(voice or self.default_voice).strip(),
            out_path=Path(output_path),
            speed=float(speed) if speed is not None else 1.0,
            fmt="mp3",
        )
        return self.service.synthesize(request)

    def generate_continuous_speech(
        self,
        text: str,
        output_path: Path,
        voice: str | None = None,
        speed: float | None = None,
    ) -> Path:
        """Long-form narration uses the same path (the chunker handles length)."""
        return self.generate_speech(text, output_path, voice=voice, speed=speed)


def configured_audio_provider(
    settings: AudioSettings | None = None,
    *,
    config_root: Path | str | None = None,
) -> AudioProvider:
    """Build the audio provider named by the configuration.

    The selection is **declaration-driven**: a legacy mode name selects the
    matching legacy provider, anything else is looked up as a voice in
    `config/tts.yaml`.

    Raises:
        ConfigError: no mode is configured, the mode names nothing, or a
            synthetic provider was requested without the test flag.  There is
            deliberately **no** fallback branch — a missing configuration must
            fail loudly instead of producing pink noise (AGENTS §4.1, D-102).
    """
    active_settings = settings or AudioSettings.from_environment()
    mode = (active_settings.audio_mode or "").strip().lower()

    if not mode:
        raise ConfigError(
            "Chưa cấu hình nhà cung cấp TTS (NIGHTMARE_AUDIO_MODE rỗng). "
            "Cách sửa: đặt NIGHTMARE_AUDIO_MODE=voice_studio (provider cũ) hoặc trỏ tới một voice "
            "khai báo trong config/tts.yaml (ví dụ `mrkane`). "
            "TUYỆT ĐỐI không dùng chế độ tổng hợp giả — master im lặng là lỗi nghiêm trọng nhất "
            "của dự án (AGENTS §4.1)."
        )

    if mode in LEGACY_MODES:
        if mode == "voice_studio":
            return VoiceStudioAudioProvider(active_settings)
        return EdgeTTSAudioProvider(default_voice=active_settings.default_voice or "en-GB-RyanNeural")

    if mode in SYNTHETIC_AUDIO_MODES:
        if os.environ.get("NIGHTMARE_ALLOW_SYNTHETIC_MEDIA", "").strip() != "1":
            raise ConfigError(
                f"audio mode {mode!r} sinh media giả (pink noise/silence) — bị cấm (AGENTS §4.1, D-102). "
                "Cách sửa: dùng provider thật; chỉ khi test mới đặt NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1."
            )
        return DeterministicAudioProvider()

    registry = VoiceRegistry(root=config_root)
    if not registry.has_voice(mode):
        raise ConfigError(
            f"{registry.root / 'tts.yaml'}: voice {mode!r} chưa được khai báo. "
            f"Cách sửa: thêm block `voices.{mode}` (adapter + params + dsp + limits) "
            f"hoặc dùng một trong {registry.voice_ids()}."
        )
    return RegistryAudioProvider(registry=registry, default_voice=mode)


def resolve_scene_voice_direction(
    acting_row: dict | None,
    *,
    default_speed: float = 0.88,
) -> tuple[str, float]:
    """Resolve CosyVoice 3 ``(instruct, speed)`` from Step 4 acting direction + YAML policy."""
    from .acting_direction import load_acting_policy

    row = acting_row or {}
    policy = load_acting_policy()
    tension = str(row.get("tension_level") or "").strip().lower()
    if not tension:
        rig = str(row.get("rig_mode") or "").strip().lower()
        tension = "dread" if rig == "uncanny_horror_rig" else ("uneasy" if rig == "purposeful_prop_action" else "calm")

    preset = policy.voice_directions.get(tension) or policy.voice_directions.get("calm") or {}
    explicit = str(row.get("voice_direction") or "").strip()
    instruct = explicit or str(preset.get("instruct") or "").strip()
    speed = float(preset.get("speed") or default_speed)
    return instruct, round(max(0.70, min(1.15, speed)), 2)


def decorate_text_for_cosyvoice(
    text: str,
    *,
    acting_row: dict | None = None,
) -> str:
    """Add subtle ``[breath]`` cues on dread/climax scenes when policy requests it."""
    from .acting_direction import load_acting_policy

    clean = text.strip()
    if not clean or "[breath]" in clean:
        return clean
    row = acting_row or {}
    policy = load_acting_policy()
    tension = str(row.get("tension_level") or "").strip().lower()
    if not tension and str(row.get("rig_mode") or "").strip().lower() == "uncanny_horror_rig":
        tension = "dread"
    preset = policy.voice_directions.get(tension) or {}
    if bool(preset.get("breath_prefix")):
        return f"[breath] {clean}"
    return clean


def parse_voicestudio_endpoint(raw_url: str) -> tuple[str, dict[str, str]]:
    """Split a VoiceStudio URL (optionally containing ``?pin=XXXXXX``) into ``(base_url, headers)``.

    Example: ``http://192.168.1.74:3901/?pin=914051`` ->
    ``("http://192.168.1.74:3901", {"X-OmniVoice-Pin": "914051"})``.
    """
    cleaned = str(raw_url or "").strip()
    if not cleaned:
        return "http://127.0.0.1:3900", {}
    parts = urlsplit(cleaned)
    qs = parse_qs(parts.query)
    pin = (qs.get("pin") or [""])[0].strip()
    base = f"{parts.scheme}://{parts.netloc}{parts.path}".rstrip("/")
    headers = {"X-OmniVoice-Pin": pin} if pin else {}
    return base, headers


def ensure_voicestudio_engine(
    base_url: str = "http://127.0.0.1:3900",
    backend_id: str = "cosyvoice",
    *,
    timeout_s: float = 60.0,
) -> dict:
    """Select active TTS backend on VoiceStudio (``omnivoice`` / ``cosyvoice``).

    Checks ``GET /health`` first: if ``backend_id`` is already active (e.g. on a
    LAN node where ``POST /engines/select`` is loopback-only), returns without
    issuing a switch request.
    """
    clean_base, auth_headers = parse_voicestudio_endpoint(base_url)
    try:
        with urlopen(Request(f"{clean_base}/health", headers=auth_headers, method="GET"), timeout=10.0) as hresp:
            health = json.loads(hresp.read().decode("utf-8"))
        if str(health.get("engine") or "").strip().lower() == backend_id.strip().lower():
            return {"family": "tts", "active": backend_id, "already_active": True, **health}
    except Exception:
        pass
    endpoint = f"{clean_base}/engines/select"
    req = Request(
        endpoint,
        data=json.dumps({"family": "tts", "backend_id": backend_id}).encode("utf-8"),
        headers={"Content-Type": "application/json", "User-Agent": "NightmareStudio/1.0", **auth_headers},
        method="POST",
    )
    with urlopen(req, timeout=timeout_s) as resp:
        return json.loads(resp.read().decode("utf-8"))


def sync_voicestudio_voice_profile(
    source_url: str,
    target_url: str,
    voice_name: str = "mrkane",
    *,
    timeout_s: float = 30.0,
) -> dict:
    """Ensure ``voice_name`` exists on ``target_url`` by cloning ``ref_audio`` + metadata from ``source_url``."""
    src_base, src_hdrs = parse_voicestudio_endpoint(source_url)
    dst_base, dst_hdrs = parse_voicestudio_endpoint(target_url)

    with urlopen(Request(f"{dst_base}/profiles", headers=dst_hdrs, method="GET"), timeout=timeout_s) as r:
        dst_profiles = json.loads(r.read().decode("utf-8"))
    for p in dst_profiles:
        if str(p.get("name") or "").strip().lower() == voice_name.strip().lower():
            return p

    with urlopen(Request(f"{src_base}/profiles", headers=src_hdrs, method="GET"), timeout=timeout_s) as r:
        src_profiles = json.loads(r.read().decode("utf-8"))
    src_prof = next(
        (p for p in src_profiles if str(p.get("name") or "").strip().lower() == voice_name.strip().lower()),
        None,
    )
    if src_prof is None:
        raise RuntimeError(f"Voice profile {voice_name!r} not found on source VoiceStudio {src_base}")

    with urlopen(
        Request(f"{src_base}/profiles/{src_prof['id']}/audio", headers=src_hdrs, method="GET"),
        timeout=timeout_s,
    ) as r:
        wav_bytes = r.read()

    boundary = uuid.uuid4().hex
    parts: list[bytes] = []
    for key, val in (
        ("name", str(src_prof.get("name") or voice_name)),
        ("ref_text", str(src_prof.get("ref_text") or "")),
        ("instruct", str(src_prof.get("instruct") or "")),
        ("language", str(src_prof.get("language") or "Auto")),
        ("seed", str(src_prof.get("seed") or 770661142)),
        ("kind", "clone"),
    ):
        parts.append(
            f'--{boundary}\r\nContent-Disposition: form-data; name="{key}"\r\n\r\n{val}\r\n'.encode("utf-8")
        )
    parts.append(
        (
            f'--{boundary}\r\nContent-Disposition: form-data; name="ref_audio"; '
            f'filename="{voice_name}.wav"\r\nContent-Type: audio/wav\r\n\r\n'
        ).encode("utf-8")
        + wav_bytes
        + b"\r\n"
    )
    parts.append(f"--{boundary}--\r\n".encode("utf-8"))

    req = Request(
        f"{dst_base}/profiles",
        data=b"".join(parts),
        headers={**dst_hdrs, "Content-Type": f"multipart/form-data; boundary={boundary}"},
        method="POST",
    )
    with urlopen(req, timeout=timeout_s) as r:
        return json.loads(r.read().decode("utf-8"))

