"""TTS provider stack — four layers (TTS_PROVIDER_SPEC §2, D-103, D-104).

```
  caller (jobs.py / script)
        │  TtsRequest{ text, voice_id, out_path, speed, language, fmt }
        ▼
  1. VoiceRegistry  — config/tts.yaml: voice → (adapter, params, dsp, limits)
  2. Chunker        — text ≤ max_words_per_request, cut at sentence/clause edges
  3. Adapter        — I/O only: text + params → bytes/file
  4. PostProcessor  — declared DSP chain + loudness + the mandatory audio check
```

Boundaries that must not move:

* The adapter knows nothing about scenes, EDL, DSP or chunking.
* The DSP chain is provider-agnostic: it runs the same for every provider.
* ``"mrkane"`` is a **config** concept.  No Python module contains that string.

The mandatory check after every adapter call (spec §5.2) is an **invariant**,
not a policy: an empty file, an undecodable file, a 0-second file or a silent
file is an error.  Never a warning, never a "repair".  This is the direct
choke point for the pink-noise/silence failure of AGENTS §4.1.
"""

from __future__ import annotations

import hashlib
import json
import logging
import os
import re
import shutil
import subprocess
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Mapping, Sequence

from .contracts import (
    ProviderBadOutput,
    ProviderError,
    ProviderInvalidInput,
    ProviderQuotaExceeded,
    ProviderThrottled,
    ProviderUnavailable,
)
from .config_loader import ConfigError, StudioConfig, default_config_root, load_config

LOGGER = logging.getLogger("nightmare_studio.tts")

#: A synthesized file smaller than this is a truncated response, not audio.
MIN_AUDIO_BYTES = 1000

#: A file shorter than this cannot contain usable narration.
MIN_AUDIO_SECONDS = 0.3

#: Plausible speaking time per word (seconds).  Outside this band the audio is
#: flagged ``TTS-001-duration-implausible``.
MIN_SECONDS_PER_WORD = 0.15
MAX_SECONDS_PER_WORD = 1.2

#: A peak below this (dBFS) means the file is effectively silent.
SILENCE_PEAK_DBFS = -60.0

#: Finding id raised when the duration does not match the word count.
FINDING_DURATION_IMPLAUSIBLE = "TTS-001-duration-implausible"

#: Finding id raised when the provider returned an empty / silent file.
FINDING_EMPTY_AUDIO = "TTS-002-empty-audio"

#: Sentence boundaries (rank 1) and clause boundaries (rank 2).
_SENTENCE_END = re.compile(r"(?<=[.!?…])[\"')\]]*\s+")
_CLAUSE_END = re.compile(r"(?<=[,;:])\s+")


class TtsError(RuntimeError):
    """Base class for every TTS failure, with a classified ``kind``."""

    kind = "unavailable"

    def __init__(self, message: str, *, kind: str | None = None, voice_id: str = "") -> None:
        super().__init__(message)
        self.voice_id = voice_id
        if kind:
            self.kind = kind


class TtsUnavailable(TtsError):
    """The endpoint could not be reached — retry, then block the episode."""

    kind = "unavailable"


class TtsThrottled(TtsError):
    """The endpoint is throttling us — wait out the cooldown."""

    kind = "throttled"


class TtsInvalidInput(TtsError):
    """The endpoint rejected the text/voice — fail now, do not retry."""

    kind = "invalid_input"


class TtsBadOutput(TtsError):
    """The audio is empty, silent or undecodable — fail now."""

    kind = "bad_output"


class TtsQuotaExceeded(TtsError):
    """The account is out of quota — block the episode and wait."""

    kind = "quota"


#: HTTP status → error class.  Matches TTS_PROVIDER_SPEC §8.
_STATUS_ERRORS = {
    400: TtsInvalidInput,
    402: TtsQuotaExceeded,
    403: TtsQuotaExceeded,
    404: TtsInvalidInput,
    429: TtsThrottled,
}


@dataclass(frozen=True)
class TtsRequest:
    """One synthesis request (spec §5.1)."""

    text: str
    voice_id: str
    out_path: Path
    speed: float = 1.0
    language: str | None = None
    fmt: str = "mp3"

    @property
    def word_count(self) -> int:
        """How many words the text contains."""
        return len(self.text.split())


@dataclass(frozen=True)
class VoiceSpec:
    """One declared voice: adapter + params + dsp + limits."""

    id: str
    adapter_id: str
    params: Mapping[str, Any] = field(default_factory=dict)
    dsp: str = "none"
    max_words_per_request: int = 400
    pause_between_requests_s: float = 0.0
    cache: bool = True
    limits: Mapping[str, Any] = field(default_factory=dict)

    def params_hash(self) -> str:
        """A stable hash of the voice parameters (part of the cache key)."""
        payload = json.dumps(self.params, sort_keys=True, ensure_ascii=False, default=str)
        return hashlib.sha256(payload.encode("utf-8")).hexdigest()[:16]


@dataclass(frozen=True)
class DspChain:
    """One declared DSP chain: an ffmpeg filter list plus its target."""

    id: str
    filters: tuple[str, ...] = ()
    target_lufs: float | None = None
    sample_rate: int = 48000
    bitrate: str | None = None

    @property
    def active(self) -> bool:
        """True when the chain actually filters something."""
        return bool(self.filters)


@dataclass
class AudioProbe:
    """What the mandatory post-adapter check measured."""

    path: Path
    size_bytes: int = 0
    duration_s: float = 0.0
    peak_dbfs: float | None = None
    rms_dbfs: float | None = None
    findings: tuple[str, ...] = ()
    decodable: bool = True

    @property
    def silent(self) -> bool:
        """True when the file carries no signal at all."""
        if self.peak_dbfs is None:
            return False
        return self.peak_dbfs < SILENCE_PEAK_DBFS


class Chunker:
    """Splits narration into chunks the voice's provider can actually serve.

    The limit is a property of the **voice**, not a constant in the code: a
    cloud voice may take 400 words, the local OmniVoice route only 26 (the GPU
    has 4 GB).  Cuts happen at sentence boundaries first, then at clause
    boundaries, and **never inside a word**.

    A sentence that is still too long after the clause pass is split on word
    boundaries as a last resort, with a warning: the narration should really
    be re-segmented upstream (`scripts/resegment-narration.py`).  The word
    limit stays hard either way — exceeding it means a request that times out
    on the GPU, which is exactly what the limit exists to prevent.
    """

    def __init__(self, max_words: int = 400) -> None:
        self.max_words = max(1, int(max_words))

    def split(self, text: str) -> list[str]:
        """Return the text split into chunks of at most ``max_words`` words."""
        cleaned = (text or "").strip()
        if not cleaned:
            return []
        if len(cleaned.split()) <= self.max_words:
            return [cleaned]
        chunks: list[str] = []
        current: list[str] = []
        current_words = 0
        for sentence in _split_sentences(cleaned):
            sentence_words = len(sentence.split())
            if current and current_words + sentence_words > self.max_words:
                chunks.append(" ".join(current))
                current, current_words = [], 0
            if sentence_words > self.max_words:
                # A single sentence longer than the limit: fall back to clause
                # boundaries, then to word boundaries.
                for clause in _split_clauses(sentence):
                    clause_words = len(clause.split())
                    if current and current_words + clause_words > self.max_words:
                        chunks.append(" ".join(current))
                        current, current_words = [], 0
                    if clause_words > self.max_words:
                        LOGGER.warning(
                            "Câu dài %d từ > giới hạn %d — tách tại ranh giới từ. "
                            "Cách sửa: chạy scripts/resegment-narration.py cho lời này.",
                            clause_words,
                            self.max_words,
                        )
                        for piece in _split_words(clause, self.max_words):
                            piece_words = len(piece.split())
                            if current and current_words + piece_words > self.max_words:
                                chunks.append(" ".join(current))
                                current, current_words = [], 0
                            current.append(piece)
                            current_words += piece_words
                        continue
                    current.append(clause)
                    current_words += clause_words
                continue
            current.append(sentence)
            current_words += sentence_words
        if current:
            chunks.append(" ".join(current))
        return [chunk for chunk in chunks if chunk.strip()]


def _split_sentences(text: str) -> list[str]:
    """Split text into sentences (never inside a word)."""
    return [part.strip() for part in _SENTENCE_END.split(text) if part.strip()]


def _split_clauses(text: str) -> list[str]:
    """Split text into clauses (never inside a word)."""
    return [part.strip() for part in _CLAUSE_END.split(text) if part.strip()]


def _split_words(text: str, max_words: int) -> list[str]:
    """Split text into pieces of at most ``max_words`` words (never inside a word)."""
    words = text.split()
    return [" ".join(words[index : index + max_words]) for index in range(0, len(words), max_words)]


class VoiceRegistry:
    """Layer 1 — reads `config/tts.yaml` and resolves a voice to its parts."""

    def __init__(self, config: StudioConfig | None = None, *, root: Path | str | None = None) -> None:
        self.config = config if config is not None else load_config(root or default_config_root())
        self.root = self.config.root
        self._voices: dict[str, VoiceSpec] = {}
        self._dsp: dict[str, DspChain] = {}
        self._adapters: dict[str, dict[str, Any]] = {}
        self._load()

    # -- loading ----------------------------------------------------------

    def _load(self) -> None:
        """Read and validate the declared voices, DSP chains and adapters."""
        document = self.config.tts or {}
        adapters = document.get("adapters") or {}
        if not isinstance(adapters, Mapping):
            raise ConfigError(
                f"{self.root / 'tts.yaml'}: `adapters` phải là mapping. "
                "Cách sửa: khai báo từng adapter một block, ví dụ `voicestudio_local: {kind: ...}`."
            )
        self._adapters = {str(name): dict(block) for name, block in adapters.items() if isinstance(block, Mapping)}

        chains = document.get("dsp_chains") or document.get("dsp") or {}
        if not isinstance(chains, Mapping):
            raise ConfigError(
                f"{self.root / 'tts.yaml'}: `dsp_chains` phải là mapping. "
                "Cách sửa: khai báo `warm_broadcast_v1: {filters: [...], target_lufs: -16}`."
            )
        for name, block in chains.items():
            if not isinstance(block, Mapping):
                raise ConfigError(
                    f"{self.root / 'tts.yaml'}: `dsp_chains.{name}` phải là mapping."
                )
            filters = block.get("filters") or []
            if isinstance(filters, str):
                filters = [filters]
            self._dsp[str(name)] = DspChain(
                id=str(name),
                filters=tuple(str(item) for item in filters),
                target_lufs=_as_float(block.get("target_lufs")),
                sample_rate=int(block.get("sample_rate", 48000) or 48000),
                bitrate=(str(block["bitrate"]) if block.get("bitrate") else None),
            )

        voices = document.get("voices") or {}
        if not isinstance(voices, Mapping):
            raise ConfigError(
                f"{self.root / 'tts.yaml'}: `voices` phải là mapping. "
                "Cách sửa: khai báo `mrkane: {adapter: voicestudio_local, ...}`."
            )
        for name, block in voices.items():
            if not isinstance(block, Mapping):
                raise ConfigError(f"{self.root / 'tts.yaml'}: `voices.{name}` phải là mapping.")
            adapter_id = block.get("adapter") or block.get("provider")
            if not adapter_id:
                raise ConfigError(
                    f"{self.root / 'tts.yaml'}: `voices.{name}` thiếu `adapter`. "
                    f"Cách sửa: trỏ tới một adapter đã khai báo ({sorted(self._adapters) or 'chưa có adapter nào'})."
                )
            if adapter_id not in self._adapters:
                raise ConfigError(
                    f"{self.root / 'tts.yaml'}: `voices.{name}.adapter` trỏ tới adapter "
                    f"{adapter_id!r} không tồn tại. Cách sửa: khai báo adapter đó ở `adapters:` "
                    f"({sorted(self._adapters) or 'chưa có adapter nào'})."
                )
            limits = block.get("limits") or {}
            if not isinstance(limits, Mapping):
                raise ConfigError(f"{self.root / 'tts.yaml'}: `voices.{name}.limits` phải là mapping.")
            dsp_id = str(block.get("dsp", "none"))
            if dsp_id not in self._dsp:
                raise ConfigError(
                    f"{self.root / 'tts.yaml'}: `voices.{name}.dsp` trỏ tới chain {dsp_id!r} không tồn tại. "
                    f"Cách sửa: khai báo chain đó ở `dsp_chains:` ({sorted(self._dsp) or 'chưa có chain nào'})."
                )
            params = block.get("params") or {}
            self._voices[str(name)] = VoiceSpec(
                id=str(name),
                adapter_id=str(adapter_id),
                params=dict(params) if isinstance(params, Mapping) else {},
                dsp=dsp_id,
                max_words_per_request=int(limits.get("max_words_per_request", 400) or 400),
                pause_between_requests_s=float(limits.get("pause_between_requests_s", 0) or 0),
                cache=bool(block.get("cache", True)),
                limits=dict(limits),
            )

    # -- lookup -----------------------------------------------------------

    def voice_ids(self) -> tuple[str, ...]:
        """Every declared voice id."""
        return tuple(sorted(self._voices))

    def has_voice(self, voice_id: str) -> bool:
        """True when the voice is declared."""
        return voice_id in self._voices

    def voice(self, voice_id: str) -> VoiceSpec:
        """Return a declared voice.

        Raises:
            ConfigError: the voice is not declared — there is **no** default
                voice and no implicit fallback (spec §3, invariant 3).
        """
        try:
            return self._voices[voice_id]
        except KeyError:
            raise ConfigError(
                f"{self.root / 'tts.yaml'}: voice {voice_id!r} chưa được khai báo. "
                f"Cách sửa: thêm block `voices.{voice_id}` hoặc dùng một trong {sorted(self._voices)}."
            ) from None

    def dsp(self, chain_id: str) -> DspChain:
        """Return a declared DSP chain (falls back to the identity chain)."""
        return self._dsp.get(chain_id, DspChain(id="none"))

    def adapter_spec(self, adapter_id: str) -> Mapping[str, Any]:
        """Return the raw declaration of one adapter."""
        try:
            return self._adapters[adapter_id]
        except KeyError:
            raise ConfigError(
                f"{self.root / 'tts.yaml'}: adapter {adapter_id!r} chưa được khai báo. "
                f"Cách sửa: khai báo nó ở `adapters:` ({sorted(self._adapters) or 'chưa có adapter nào'})."
            ) from None

    def cache_dir(self) -> Path:
        """Where the raw (pre-DSP) cache lives."""
        document = self.config.tts or {}
        cache = document.get("cache") or {}
        declared = str(cache.get("dir", "data/tts-cache")) if isinstance(cache, Mapping) else "data/tts-cache"
        path = Path(declared)
        if not path.is_absolute():
            path = self.root.parent / path
        return path

    def cache_enabled(self) -> bool:
        """True when the cache is on (globally and for this voice)."""
        document = self.config.tts or {}
        cache = document.get("cache") or {}
        enabled = bool(cache.get("enabled", True)) if isinstance(cache, Mapping) else True
        return enabled


def _as_float(value: Any) -> float | None:
    """Coerce a declared number to ``float`` (``None`` when absent)."""
    if value is None or isinstance(value, bool):
        return None
    try:
        return float(value)
    except (TypeError, ValueError):
        return None


def _as_level(value: Any) -> float | None:
    """Parse an ffmpeg level, where silence is reported as ``-inf``."""
    text = str(value or "").strip().lower()
    if not text:
        return None
    if text in ("-inf", "-infinity"):
        # A truly silent file: the level is minus infinity, not "unknown".
        return float("-inf")
    if text in ("inf", "+inf", "infinity"):
        return float("inf")
    try:
        return float(text)
    except ValueError:
        return None


class PostProcessor:
    """Layer 4 — applies the declared DSP chain and verifies the result.

    The verification is an **invariant** (spec §5.2), not a policy:

    1. the file exists and is bigger than 1000 bytes,
    2. it decodes and lasts longer than 0.3 s,
    3. its duration is plausible for the number of words
       (otherwise a ``TTS-001-duration-implausible`` **warning**),
    4. it is not silence — silence is an **error**, always.
    """

    def __init__(self, chain: DspChain | None = None, *, ffprobe: str | None = None, ffmpeg: str | None = None) -> None:
        self.chain = chain or DspChain(id="none")
        self.ffprobe = ffprobe if ffprobe is not None else shutil.which("ffprobe")
        self.ffmpeg = ffmpeg if ffmpeg is not None else shutil.which("ffmpeg")

    # -- DSP --------------------------------------------------------------

    def apply(self, source: Path, target: Path) -> Path:
        """Run the declared filter chain, writing the result to ``target``."""
        if not self.chain.active:
            if source != target:
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(source, target)
            return target
        if not self.ffmpeg:
            raise TtsBadOutput(
                f"không tìm thấy ffmpeg để chạy DSP chain {self.chain.id!r}. "
                "Cách sửa: cài ffmpeg hoặc đặt `dsp: none` cho voice này.",
                kind="bad_output",
            )
        filters = ",".join(self.chain.filters)
        command = [self.ffmpeg, "-y", "-i", str(source), "-af", filters]
        if self.chain.bitrate:
            command += ["-c:a", "libmp3lame", "-b:a", self.chain.bitrate]
        command += ["-ar", str(self.chain.sample_rate), str(target)]
        target.parent.mkdir(parents=True, exist_ok=True)
        result = subprocess.run(command, capture_output=True, text=True, timeout=600)
        if result.returncode != 0 or not target.is_file():
            raise TtsBadOutput(
                f"FFmpeg mastering thất bại: {result.stderr[-300:]}",
                kind="bad_output",
            )
        return target

    # -- verification -----------------------------------------------------

    def probe(self, path: Path) -> AudioProbe:
        """Measure the file: size, duration, peak/rms level."""
        probe = AudioProbe(path=path)
        if not path.is_file():
            probe.decodable = False
            probe.findings = (FINDING_EMPTY_AUDIO,)
            return probe
        probe.size_bytes = path.stat().st_size
        if probe.size_bytes <= MIN_AUDIO_BYTES:
            probe.decodable = False
            probe.findings = (FINDING_EMPTY_AUDIO,)
            return probe
        duration = _probe_duration(path, self.ffprobe)
        if duration is None or duration <= MIN_AUDIO_SECONDS:
            probe.decodable = False
            probe.findings = (FINDING_EMPTY_AUDIO,)
            return probe
        probe.duration_s = duration
        peak, rms = _probe_levels(path, self.ffmpeg)
        probe.peak_dbfs = peak
        probe.rms_dbfs = rms
        if probe.silent:
            probe.findings = probe.findings + (FINDING_EMPTY_AUDIO,)
        return probe

    def verify(self, path: Path, word_count: int) -> AudioProbe:
        """Run the mandatory check and raise :class:`TtsBadOutput` when it fails.

        A duration that does not match the word count only produces a
        **warning** (``TTS-001-duration-implausible``); silence is fatal.
        """
        probe = self.probe(path)
        if not probe.decodable:
            raise TtsBadOutput(
                f"audio không giải mã được hoặc rỗng ({probe.size_bytes} bytes): {path}",
                kind="bad_output",
            )
        if probe.silent:
            raise TtsBadOutput(
                f"audio im lặng (peak {probe.peak_dbfs:.1f} dBFS) — KHÔNG được phép đi tiếp "
                "(AGENTS §4.1). File: {path}",
                kind="bad_output",
            )
        if word_count > 0:
            per_word = probe.duration_s / word_count
            if not (MIN_SECONDS_PER_WORD <= per_word <= MAX_SECONDS_PER_WORD):
                probe.findings = probe.findings + (FINDING_DURATION_IMPLAUSIBLE,)
                LOGGER.warning(
                    "%s: %0.2fs cho %d từ (%0.3fs/từ) — %s",
                    FINDING_DURATION_IMPLAUSIBLE,
                    probe.duration_s,
                    word_count,
                    per_word,
                    path,
                )
        return probe


def _probe_duration(path: Path, ffprobe: str | None) -> float | None:
    """Read the duration of an audio file with ffprobe."""
    if not ffprobe:
        return None
    try:
        result = subprocess.run(
            [
                ffprobe,
                "-v",
                "error",
                "-show_entries",
                "format=duration",
                "-of",
                "csv=p=0",
                str(path),
            ],
            capture_output=True,
            text=True,
            timeout=60,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    try:
        return float(result.stdout.strip())
    except ValueError:
        return None


def _probe_levels(path: Path, ffmpeg: str | None) -> tuple[float | None, float | None]:
    """Read peak and RMS level (dBFS) with ffmpeg's ``astats`` filter."""
    if not ffmpeg:
        return None, None
    try:
        result = subprocess.run(
            [ffmpeg, "-hide_banner", "-i", str(path), "-af", "astats=metadata=1:reset=0", "-f", "null", "-"],
            capture_output=True,
            text=True,
            timeout=120,
        )
    except (OSError, subprocess.SubprocessError):
        return None, None
    return _parse_astats(result.stderr)


def _parse_astats(stderr: str) -> tuple[float | None, float | None]:
    """Extract `Peak level dB` and `RMS level dB` from ffmpeg's astats output.

    ffmpeg prefixes each line with the filter banner, e.g.
    ``[Parsed_astats_0 @ 0x...] Peak level dB: -12.3``.
    """
    peak: float | None = None
    rms: float | None = None
    for line in (stderr or "").splitlines():
        stripped = line.strip()
        # Drop the "[Parsed_astats_0 @ 0x...]" prefix so the label starts the line.
        if "]" in stripped:
            stripped = stripped.rsplit("]", 1)[-1].strip()
        if stripped.startswith("Peak level dB:"):
            peak = _as_level(stripped.split(":", 1)[1])
        elif stripped.startswith("RMS level dB:"):
            rms = _as_level(stripped.split(":", 1)[1])
    return peak, rms


class TtsCache:
    """Layer 3.5 — reuse a previous synthesis instead of paying for it again.

    The key is ``sha256(text) + voice_id + params_hash`` (spec §7).  The DSP
    chain runs *after* the cache, so changing the DSP does not invalidate the
    raw audio.
    """

    def __init__(self, directory: Path, enabled: bool = True) -> None:
        self.directory = directory
        self.enabled = enabled
        self.hits = 0
        self.misses = 0

    def key(self, text: str, voice_id: str, params_hash: str) -> str:
        """The cache key for one synthesis."""
        digest = hashlib.sha256(text.encode("utf-8")).hexdigest()
        return f"{digest[:32]}-{hashlib.sha256(voice_id.encode('utf-8')).hexdigest()[:16]}-{params_hash}"

    def path_for(self, key: str, suffix: str = "mp3") -> Path:
        """Where the cached raw audio lives."""
        return self.directory / f"{key}.{suffix}"

    def get(self, key: str, suffix: str = "mp3") -> Path | None:
        """Return the cached file when it exists and is usable."""
        if not self.enabled:
            return None
        path = self.path_for(key, suffix)
        if path.is_file() and path.stat().st_size > MIN_AUDIO_BYTES:
            self.hits += 1
            return path
        self.misses += 1
        return None

    def store(self, key: str, source: Path, suffix: str = "mp3") -> Path:
        """Copy a freshly synthesised file into the cache."""
        if not self.enabled:
            return source
        target = self.path_for(key, suffix)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
        return target


class TtsService:
    """The public entry point: text in, verified audio file out.

    This is what `app/audio.py` and the CLI talk to.  It owns the four layers
    and the error taxonomy; it knows nothing about scenes or EDL.
    """

    def __init__(
        self,
        registry: VoiceRegistry | None = None,
        *,
        cache: TtsCache | None = None,
        sleeper: Callable[[float], None] = time.sleep,
        max_retries: int = 3,
        adapter_factory: Callable[[VoiceSpec], Any] | None = None,
    ) -> None:
        self.registry = registry or VoiceRegistry()
        self.cache = cache if cache is not None else TtsCache(
            self.registry.cache_dir(), enabled=self.registry.cache_enabled()
        )
        self._sleep = sleeper
        self.max_retries = max(1, int(max_retries))
        # The factory is the seam that lets a test inject a fake provider
        # without a network; in production it builds the declared adapter.
        self._adapter_factory = adapter_factory or self._build_adapter

    # -- public API -------------------------------------------------------

    def synthesize(self, request: TtsRequest) -> Path:
        """Synthesise ``request.text`` and return the verified audio file.

        The file is chunked when the text is longer than the voice's
        ``max_words_per_request``, the chunks are concatenated, the declared DSP
        chain runs, and the mandatory audio check runs last.

        Raises:
            TtsError: a classified failure (unavailable / throttled /
                invalid_input / bad_output / quota).
            ConfigError: the voice or its adapter is not declared.
        """
        text = (request.text or "").strip()
        if not text:
            raise TtsInvalidInput("text rỗng — không thể tổng hợp giọng nói.", kind="invalid_input")
        voice = self.registry.voice(request.voice_id)
        chunks = Chunker(voice.max_words_per_request).split(text)
        if not chunks:
            raise TtsInvalidInput("text rỗng — không thể tổng hợp giọng nói.", kind="invalid_input")

        request.out_path.parent.mkdir(parents=True, exist_ok=True)
        raw_dir = request.out_path.parent / ".tts-raw"
        raw_dir.mkdir(parents=True, exist_ok=True)
        raw_paths: list[Path] = []
        chain = self.registry.dsp(voice.dsp)
        try:
            for index, chunk in enumerate(chunks):
                raw_paths.append(self._synthesize_chunk(voice, chunk, request, raw_dir, index))
                if voice.pause_between_requests_s > 0 and index < len(chunks) - 1:
                    self._sleep(voice.pause_between_requests_s)
            merged = self._merge(raw_paths, request)
            # The mandatory check runs on a *staging* file: a silent or broken
            # result must never reach the destination (spec §10 case 7).
            staged = request.out_path.parent / ".tts-staged" / request.out_path.name
            staged.parent.mkdir(parents=True, exist_ok=True)
            processed = PostProcessor(chain).apply(merged, staged)
            PostProcessor(chain).verify(processed, len(text.split()))
            request.out_path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(processed, request.out_path)
            return request.out_path
        except Exception:
            # A failed synthesis must not leave a half-written artifact behind.
            request.out_path.unlink(missing_ok=True)
            raise
        finally:
            for path in raw_paths:
                path.unlink(missing_ok=True)
            shutil.rmtree(raw_dir, ignore_errors=True)
            shutil.rmtree(request.out_path.parent / ".tts-staged", ignore_errors=True)

    # -- internals --------------------------------------------------------

    def _synthesize_chunk(
        self,
        voice: VoiceSpec,
        chunk: str,
        request: TtsRequest,
        raw_dir: Path,
        index: int,
    ) -> Path:
        """Synthesise one chunk, using the cache when possible."""
        cache_key = self.cache.key(chunk, voice.id, voice.params_hash())
        suffix = str(request.fmt or "mp3")
        cached = self.cache.get(cache_key, suffix)
        if cached is not None:
            target = raw_dir / f"chunk-{index:03d}.{suffix}"
            shutil.copyfile(cached, target)
            return target

        target = raw_dir / f"chunk-{index:03d}.{suffix}"
        payload = self._call_adapter(voice, chunk, request, target)
        self.cache.store(cache_key, target, suffix)
        return target

    def _call_adapter(
        self,
        voice: VoiceSpec,
        chunk: str,
        request: TtsRequest,
        target: Path,
    ) -> Path:
        """Call the adapter with retries for transient failures."""
        adapter = self._adapter_factory(voice)
        context = self._context(voice, chunk, request, target)
        last_error: Exception | None = None
        for attempt in range(self.max_retries):
            try:
                return adapter.fetch_to_file(context, target)
            except ProviderError as exc:
                last_error = exc
                if exc.kind == "invalid_input":
                    raise TtsInvalidInput(
                        f"provider từ chối request ({exc}) — voice={voice.id!r} text={chunk[:120]!r}",
                        kind="invalid_input",
                        voice_id=voice.id,
                    ) from exc
                if exc.kind == "quota":
                    raise TtsQuotaExceeded(
                        f"hết quota TTS ({exc}) — voice={voice.id!r}",
                        kind="quota",
                        voice_id=voice.id,
                    ) from exc
                if exc.kind == "throttled":
                    raise TtsThrottled(
                        f"provider đang throttle ({exc}) — voice={voice.id!r}",
                        kind="throttled",
                        voice_id=voice.id,
                    ) from exc
                if exc.kind == "bad_output":
                    raise TtsBadOutput(
                        f"provider trả về audio không dùng được ({exc}) — voice={voice.id!r}",
                        kind="bad_output",
                        voice_id=voice.id,
                    ) from exc
                LOGGER.warning(
                    "TTS provider %s không phản hồi (lần %d/%d): %s",
                    voice.adapter_id,
                    attempt + 1,
                    self.max_retries,
                    exc,
                )
                if attempt < self.max_retries - 1:
                    self._sleep(min(2**attempt, 8))
        raise TtsUnavailable(
            f"không gọi được provider TTS sau {self.max_retries} lần ({last_error}) — voice={voice.id!r}",
            kind="unavailable",
            voice_id=voice.id,
        )

    def _build_adapter(self, voice: VoiceSpec) -> Any:
        """Build the adapter declared by the voice."""
        from .adapters import ADAPTER_CLASSES
        from .adapters.base import adapter_kwargs

        spec = dict(self.registry.adapter_spec(voice.adapter_id))
        kind = str(spec.get("kind", ""))
        factory = ADAPTER_CLASSES.get(kind)
        if factory is None:
            raise ConfigError(
                f"{self.registry.root / 'tts.yaml'}: adapter {voice.adapter_id!r} có kind {kind!r} không hợp lệ "
                f"(hợp lệ: {sorted(ADAPTER_CLASSES)})."
            )
        return factory(**adapter_kwargs(kind, voice.adapter_id, spec))

    def _context(
        self,
        voice: VoiceSpec,
        chunk: str,
        request: TtsRequest,
        target: Path,
    ) -> dict[str, Any]:
        """Build the template context handed to the adapter."""
        params = dict(voice.params)
        context: dict[str, Any] = {
            "text": chunk,
            "voice": str(params.get("voice", "")),
            "speed": request.speed if request.speed is not None else float(params.get("speed", 1.0)),
            "model": str(params.get("model", "")),
            "format": str(request.fmt or params.get("format", "mp3")),
            "out": str(target),
            "language": request.language or str(params.get("language", "") or ""),
            "seed": params.get("seed", ""),
        }
        return context

    def _merge(self, parts: Sequence[Path], request: TtsRequest) -> Path:
        """Concatenate the chunk files into one artifact.

        Only a real decoder may join the chunks.  Appending the raw bytes of
        two MP3 streams produces a file that *looks* plausible but is not
        guaranteed to decode — shipping that would mean shipping a broken
        narration, so the failure is reported instead of hidden.
        """
        if len(parts) == 1:
            return parts[0]
        merged = request.out_path.parent / ".tts-merged" / f"merged.{request.fmt or 'mp3'}"
        merged.parent.mkdir(parents=True, exist_ok=True)
        ffmpeg = shutil.which("ffmpeg")
        if not ffmpeg:
            raise TtsBadOutput(
                f"không tìm thấy ffmpeg để ghép {len(parts)} đoạn giọng nói. "
                "Cách sửa: cài ffmpeg (bắt buộc cho pipeline), hoặc giảm độ dài lời để mỗi "
                "scene nằm gọn trong một request.",
                kind="bad_output",
            )
        list_file = merged.parent / "concat.txt"
        list_file.write_text(
            "\n".join(f"file '{part.resolve().as_posix()}'" for part in parts) + "\n",
            encoding="utf-8",
        )
        result = subprocess.run(
            [ffmpeg, "-y", "-f", "concat", "-safe", "0", "-i", str(list_file), "-c", "copy", str(merged)],
            capture_output=True,
            text=True,
            timeout=300,
        )
        if result.returncode != 0 or not merged.is_file() or merged.stat().st_size <= MIN_AUDIO_BYTES:
            merged.unlink(missing_ok=True)
            raise TtsBadOutput(
                f"không ghép được {len(parts)} đoạn giọng nói: {result.stderr[-300:]}",
                kind="bad_output",
            )
        return merged


def default_service(root: Path | str | None = None) -> TtsService:
    """Build a :class:`TtsService` from the default (or given) config directory."""
    return TtsService(VoiceRegistry(root=root))


__all__ = [
    "AudioProbe",
    "Chunker",
    "DspChain",
    "FINDING_DURATION_IMPLAUSIBLE",
    "FINDING_EMPTY_AUDIO",
    "MAX_SECONDS_PER_WORD",
    "MIN_AUDIO_BYTES",
    "MIN_AUDIO_SECONDS",
    "MIN_SECONDS_PER_WORD",
    "PostProcessor",
    "SILENCE_PEAK_DBFS",
    "TtsBadOutput",
    "TtsCache",
    "TtsError",
    "TtsInvalidInput",
    "TtsQuotaExceeded",
    "TtsRequest",
    "TtsService",
    "TtsThrottled",
    "TtsUnavailable",
    "VoiceRegistry",
    "VoiceSpec",
    "default_service",
]
