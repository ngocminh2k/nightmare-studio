"""VoiceStudio Story / Audiobook TTS orchestration with LLM-authored markup tags.

Annotates storyboard narrations via text LLM (`minh`), packs complete-sentence chunks
<= 1,000 characters, synthesizes via VoiceStudio `POST /audiobook/preview` + `GET /audio/...`,
and aligns exact scene boundaries using VoiceStudio Whisper word timestamps.
"""

from __future__ import annotations

import json
import re
import subprocess
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping, Sequence

import httpx
import yaml

PROMPT_CONFIG_PATH = Path(__file__).resolve().parent.parent / "config" / "prompt" / "story_voice_markup.yaml"

DEFAULT_ALLOWED_EMOTIONS: tuple[str, ...] = (
    "calm",
    "uneasy",
    "tense",
    "dread",
    "fear",
    "sad",
    "angry",
    "whisper",
)

_TENSION_TO_EMOTION: dict[str, str] = {
    "calm": "calm",
    "uneasy": "uneasy",
    "dread": "dread",
    "climax": "fear",
}

_PAIR_TAGS: tuple[str, ...] = ("slow", "fast", "emphasis", "spell")
_SINGLE_PARALINGUISTICS: frozenset[str] = frozenset({"[sigh]", "[laughter]", "[breath]"})
_ANY_BRACKET_TAG_RE = re.compile(r"\[[^\]]+\]")
_VOICE_TAG_RE = re.compile(r"^\[voice:[A-Za-z0-9_ .-]{1,40}\]$")
_EMOTION_TAG_RE = re.compile(r"^\[emotion:([a-z]+)\]$")
_PAUSE_TAG_RE = re.compile(r"^\[pause\s+(\d+(?:\.\d+)?)\s*s\]$", re.IGNORECASE)
_WORD_NORM_RE = re.compile(r"[a-z0-9]+")
_SENTENCE_SPLIT_RE = re.compile(r'(?<=[.!?"\'\u201d])\s+')


@dataclass(frozen=True)
class StoryChunk:
    """A <= max_chars VoiceStudio Story chapter chunk ending on complete sentences."""

    index: int
    scene_numbers: list[int]
    text: str
    scenes: list[dict[str, Any]]


def load_story_markup_prompt(path: Path | None = None) -> dict[str, Any]:
    """Load D-96 VoiceStudio Story markup prompt policy from YAML."""
    cfg_path = path or PROMPT_CONFIG_PATH
    data = yaml.safe_load(cfg_path.read_text(encoding="utf-8")) or {}
    return dict(data)


def strip_story_tags(text: str) -> str:
    """Remove all bracketed Story markup tags and normalize whitespace."""
    cleaned = _ANY_BRACKET_TAG_RE.sub(" ", text or "")
    return re.sub(r"\s+", " ", cleaned).strip()


def _norm_words(text: str) -> list[str]:
    return _WORD_NORM_RE.findall((text or "").lower())


def _is_valid_tag(tag: str, allowed_emotions: frozenset[str]) -> bool:
    low = tag.strip().lower()
    if low in _SINGLE_PARALINGUISTICS:
        return True
    if _VOICE_TAG_RE.match(tag.strip()):
        return True
    emo_m = _EMOTION_TAG_RE.match(low)
    if emo_m and emo_m.group(1) in allowed_emotions:
        return True
    pause_m = _PAUSE_TAG_RE.match(low)
    if pause_m:
        secs = float(pause_m.group(1))
        return 0.1 <= secs <= 3.0
    for name in _PAIR_TAGS:
        if low in (f"[{name}]", f"[/{name}]"):
            return True
    return False


def _remove_unbalanced_pair_tags(text: str) -> str:
    result = text
    for name in _PAIR_TAGS:
        open_pat = re.compile(rf"\[{name}\]", re.IGNORECASE)
        close_pat = re.compile(rf"\[/{name}\]", re.IGNORECASE)
        tokens = list(re.finditer(rf"\[/?{name}\]", result, re.IGNORECASE))
        depth = 0
        balanced = True
        for m in tokens:
            if m.group(0).startswith("[/"):
                depth -= 1
                if depth < 0:
                    balanced = False
                    break
            else:
                depth += 1
        if not balanced or depth != 0:
            result = open_pat.sub("", result)
            result = close_pat.sub("", result)
    return result


def sanitize_story_markup(
    raw_markup: str,
    *,
    original: str,
    default_voice: str = "Narrator",
    default_emotion: str = "uneasy",
    allowed_emotions: Sequence[str] = DEFAULT_ALLOWED_EMOTIONS,
) -> str:
    """Validate Story markup tags and verify spoken words stay faithful to ``original``."""
    allowed = frozenset(e.lower() for e in allowed_emotions)
    emo = default_emotion.lower() if default_emotion.lower() in allowed else "uneasy"
    fallback = f"[voice:{default_voice}] [emotion:{emo}] {original.strip()}"

    if not raw_markup or not raw_markup.strip():
        return fallback

    def _keep_or_drop(match: re.Match[str]) -> str:
        tok = match.group(0)
        return tok if _is_valid_tag(tok, allowed) else ""

    cleaned = _ANY_BRACKET_TAG_RE.sub(_keep_or_drop, raw_markup)
    cleaned = _remove_unbalanced_pair_tags(cleaned)
    cleaned = re.sub(r"\s+", " ", cleaned).strip()
    cleaned = re.sub(r"\s+([,.;:!?])", r"\1", cleaned)

    orig_words = _norm_words(original)
    spoken_words = _norm_words(strip_story_tags(cleaned))
    if not orig_words:
        return cleaned
    if not spoken_words:
        return fallback

    ratio = len(spoken_words) / max(1, len(orig_words))
    orig_set = set(orig_words)
    overlap = sum(1 for w in spoken_words if w in orig_set) / max(1, len(orig_words))
    if ratio < 0.80 or ratio > 1.25 or overlap < 0.82:
        return fallback

    if not cleaned.startswith("[voice:"):
        if "[emotion:" in cleaned:
            cleaned = f"[voice:{default_voice}] {cleaned}"
        else:
            cleaned = f"[voice:{default_voice}] [emotion:{emo}] {cleaned}"
    return cleaned


def annotate_scenes_story_markup(
    bridge: Any,
    *,
    title: str,
    scenes: Sequence[Mapping[str, Any]],
    acting_plan: Mapping[str, Any] | None = None,
    default_voice: str = "Narrator",
    batch_size: int = 14,
) -> list[dict[str, Any]]:
    """Use text LLM (`bridge.text_json`) to annotate scenes with VoiceStudio Story markup."""
    prompt_cfg = load_story_markup_prompt()
    allowed_emotions = tuple(prompt_cfg.get("allowed_emotions") or DEFAULT_ALLOWED_EMOTIONS)
    system_prompt = str(prompt_cfg.get("system") or "").strip()
    user_template = str(prompt_cfg.get("user_template") or "").strip()

    acting_by_scene: dict[int, Mapping[str, Any]] = {}
    if isinstance(acting_plan, Mapping):
        for row in acting_plan.get("scenes") or []:
            if isinstance(row, Mapping):
                sn = int(row.get("scene_number") or 0)
                if sn > 0:
                    acting_by_scene[sn] = row

    annotated: list[dict[str, Any]] = []
    scene_list = list(scenes)
    for start in range(0, len(scene_list), max(1, batch_size)):
        batch = scene_list[start : start + max(1, batch_size)]
        payload_rows: list[dict[str, Any]] = []
        for sc in batch:
            sn = int(sc.get("number") or sc.get("scene_number") or 0)
            act = acting_by_scene.get(sn) or {}
            tension = str(act.get("tension_level") or sc.get("tension_level") or "uneasy").strip().lower()
            payload_rows.append(
                {
                    "scene_number": sn,
                    "tension_level": tension,
                    "beat": str(sc.get("beat") or ""),
                    "narration": str(sc.get("narration") or "").strip(),
                }
            )

        user_prompt = user_template.format(
            title=title,
            default_voice=default_voice,
            scenes_json=json.dumps(payload_rows, ensure_ascii=False, indent=2),
        )
        schema = {
            "type": "object",
            "properties": {
                "scenes": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "scene_number": {"type": "integer"},
                            "emotion": {"type": "string"},
                            "markup": {"type": "string"},
                        },
                        "required": ["scene_number", "emotion", "markup"],
                    },
                }
            },
            "required": ["scenes"],
        }
        llm_by_scene: dict[int, Mapping[str, Any]] = {}
        try:
            raw = bridge.generate_json(
                "story_voice_markup",
                user_prompt,
                system_instruction=system_prompt,
                schema=schema,
            )
            for item in (raw.get("scenes") or []) if isinstance(raw, Mapping) else []:
                if isinstance(item, Mapping):
                    sn = int(item.get("scene_number") or 0)
                    if sn > 0:
                        llm_by_scene[sn] = item
            print(
                f"  Story markup LLM batch {start + 1}-{start + len(batch)}/{len(scene_list)}: "
                f"{len(llm_by_scene)}/{len(batch)} annotated",
                flush=True,
            )
        except Exception as exc:
            print(f"  [WARN] Story markup LLM batch {start + 1}-{start + len(batch)} failed: {exc}", flush=True)
            llm_by_scene = {}

        for row in payload_rows:
            sn = row["scene_number"]
            narration = row["narration"]
            default_emo = _TENSION_TO_EMOTION.get(row["tension_level"], "uneasy")
            llm_item = llm_by_scene.get(sn) or {}
            emo = str(llm_item.get("emotion") or default_emo).strip().lower()
            if emo not in allowed_emotions:
                emo = default_emo
            markup = sanitize_story_markup(
                str(llm_item.get("markup") or ""),
                original=narration,
                default_voice=default_voice,
                default_emotion=emo,
                allowed_emotions=allowed_emotions,
            )
            annotated.append(
                {
                    "scene_number": sn,
                    "emotion": emo,
                    "narration": narration,
                    "markup": markup,
                }
            )
    return annotated


def _split_oversized_scene(scene: Mapping[str, Any], *, max_body_chars: int) -> list[dict[str, Any]]:
    markup = str(scene.get("markup") or scene.get("narration") or "").strip()
    if len(markup) <= max_body_chars:
        return [dict(scene)]

    voice_m = re.search(r"\[voice:[^\]]+\]", markup)
    emo_m = re.search(r"\[emotion:[^\]]+\]", markup)
    prefix = " ".join(p for p in (voice_m.group(0) if voice_m else "", emo_m.group(0) if emo_m else "") if p).strip()
    plain = strip_story_tags(markup)
    sentences = [s.strip() for s in _SENTENCE_SPLIT_RE.split(plain) if s.strip()]
    if not sentences:
        return [dict(scene)]

    parts: list[dict[str, Any]] = []
    cur: list[str] = []
    for sent in sentences:
        candidate = (f"{prefix} " if prefix else "") + " ".join([*cur, sent])
        if cur and len(candidate) > max_body_chars:
            joined = " ".join(cur)
            parts.append(
                {
                    "scene_number": int(scene["scene_number"]),
                    "emotion": scene.get("emotion", "uneasy"),
                    "narration": joined,
                    "markup": (f"{prefix} {joined}").strip(),
                }
            )
            cur = [sent]
        else:
            cur.append(sent)
    if cur:
        joined = " ".join(cur)
        parts.append(
            {
                "scene_number": int(scene["scene_number"]),
                "emotion": scene.get("emotion", "uneasy"),
                "narration": joined,
                "markup": (f"{prefix} {joined}").strip(),
            }
        )
    return parts


def pack_story_chunks(
    annotated_scenes: Sequence[Mapping[str, Any]],
    *,
    title: str,
    max_chars: int = 1000,
) -> list[StoryChunk]:
    """Pack annotated scenes into complete-sentence chunks <= ``max_chars``."""
    safe_limit = max(250, int(max_chars))
    header_reserve = len(f"# {title[:40]} - Part 999\n\n")
    max_body = max(200, safe_limit - header_reserve)

    expanded: list[dict[str, Any]] = []
    for sc in annotated_scenes:
        expanded.extend(_split_oversized_scene(sc, max_body_chars=max_body))

    chunks: list[StoryChunk] = []
    cur_scenes: list[dict[str, Any]] = []
    cur_blocks: list[str] = []

    def _flush() -> None:
        if not cur_scenes:
            return
        idx = len(chunks) + 1
        header = f"# {title[:40]} - Part {idx}\n\n"
        text = header + "\n\n".join(cur_blocks)
        seen_nums: list[int] = []
        for s in cur_scenes:
            sn = int(s["scene_number"])
            if sn not in seen_nums:
                seen_nums.append(sn)
        chunks.append(
            StoryChunk(
                index=idx,
                scene_numbers=seen_nums,
                text=text,
                scenes=[dict(s) for s in cur_scenes],
            )
        )

    for sc in expanded:
        block = str(sc.get("markup") or sc.get("narration") or "").strip()
        if not block:
            continue
        candidate_body = "\n\n".join([*cur_blocks, block])
        if cur_blocks and (header_reserve + len(candidate_body)) > safe_limit:
            _flush()
            cur_scenes = [sc]
            cur_blocks = [block]
        else:
            cur_scenes.append(sc)
            cur_blocks.append(block)
    _flush()
    return chunks


def _simplify_chunk_markup(text: str) -> str:
    """Fallback cleanup when a chunk hits a VoiceStudio span error: remove inline span splits."""
    simplified = re.sub(r"\[/?(?:slow|fast|emphasis|spell)\]", "", text, flags=re.IGNORECASE)
    return re.sub(r"[ \t]{2,}", " ", simplified).strip()


def _flatten_chunk_markup(text: str) -> str:
    """Last-resort fallback: collapse split single-word spans across lines into continuous prose."""
    lines = text.splitlines()
    header = lines[0] if lines and lines[0].startswith("#") else "# Story"
    body_lines = lines[1:] if lines and lines[0].startswith("#") else lines
    plain = strip_story_tags(" ".join(body_lines))
    plain = re.sub(r"\s+", " ", plain).strip()
    return f"{header}\n\n[voice:Narrator] {plain}"


def render_story_chunk(
    chunk: StoryChunk,
    *,
    base_url: str,
    voice_id: str,
    output_path: Path,
    headers: Mapping[str, str] | None = None,
    voice_map: Mapping[str, str] | None = None,
    language: str = "English",
    line_gap_ms: int = 160,
    paragraph_gap_ms: int = 480,
    trim_edges: bool = False,
    emo_text: str | None = None,
    timeout: float = 300.0,
) -> dict[str, Any]:
    """Synthesize a single <=1,000-char Story chunk via VoiceStudio `/audiobook/preview`."""
    output_path.parent.mkdir(parents=True, exist_ok=True)
    if output_path.is_file() and output_path.stat().st_size > 10_000:
        return {"path": output_path, "duration_s": _probe_duration(output_path), "reused": True}

    req_headers = dict(headers or {})
    merged_map = {"Narrator": voice_id, **dict(voice_map or {})}

    def _build_payload(text_body: str, *, use_trim: bool, use_emo: str | None) -> dict[str, Any]:
        body: dict[str, Any] = {
            "text": text_body,
            "chapter_index": 0,
            "default_voice": voice_id,
            "voice_map": merged_map,
            "language": language,
            "line_gap_ms": line_gap_ms,
            "paragraph_gap_ms": paragraph_gap_ms,
            "trim_edges": use_trim,
        }
        if use_emo:
            body["emo_text"] = use_emo
        return body

    url = f"{base_url.rstrip('/')}/audiobook/preview"
    raw_attempts = [
        _build_payload(chunk.text, use_trim=trim_edges, use_emo=emo_text),
        _build_payload(chunk.text, use_trim=False, use_emo=None),
        _build_payload(_simplify_chunk_markup(chunk.text), use_trim=False, use_emo=None),
        _build_payload(_flatten_chunk_markup(chunk.text), use_trim=False, use_emo=None),
    ]
    attempts: list[dict[str, Any]] = []
    for candidate in raw_attempts:
        if candidate not in attempts:
            attempts.append(candidate)

    def _post_with_retry(req_url: str, *, payload: dict[str, Any]) -> httpx.Response:
        backoffs = (5.0, 10.0, 20.0, 30.0)
        last_exc: Exception | None = None
        for retry in range(len(backoffs) + 1):
            try:
                return httpx.post(req_url, headers=req_headers, json=payload, timeout=timeout)
            except httpx.TransportError as exc:
                last_exc = exc
                if retry >= len(backoffs):
                    raise
                time.sleep(backoffs[retry])
        assert last_exc is not None
        raise last_exc

    def _get_with_retry(req_url: str) -> httpx.Response:
        backoffs = (5.0, 10.0, 20.0, 30.0)
        last_exc: Exception | None = None
        for retry in range(len(backoffs) + 1):
            try:
                return httpx.get(req_url, headers=req_headers, timeout=120.0)
            except httpx.TransportError as exc:
                last_exc = exc
                if retry >= len(backoffs):
                    raise
                time.sleep(backoffs[retry])
        assert last_exc is not None
        raise last_exc

    resp = None
    for idx, payload in enumerate(attempts):
        resp = _post_with_retry(url, payload=payload)
        if resp.status_code == 200:
            break
        if resp.status_code < 500 or idx == len(attempts) - 1:
            raise RuntimeError(f"VoiceStudio /audiobook/preview HTTP {resp.status_code}: {resp.text[:250]}")
    assert resp is not None

    data = resp.json()
    rel_output = str(data.get("output") or "").replace("\\", "/").lstrip("/")
    if not rel_output:
        raise RuntimeError(f"VoiceStudio /audiobook/preview missing output field: {data}")

    audio_url = f"{base_url.rstrip('/')}/audio/{rel_output}"
    audio_resp = _get_with_retry(audio_url)
    if audio_resp.status_code != 200 or len(audio_resp.content) < 1000:
        raise RuntimeError(f"VoiceStudio GET {audio_url} HTTP {audio_resp.status_code} ({len(audio_resp.content)} B)")

    output_path.write_bytes(audio_resp.content)
    duration_s = float(data.get("duration_s") or 0.0) or _probe_duration(output_path)
    return {"path": output_path, "duration_s": duration_s, "reused": False}


def transcribe_chunk_words(
    wav_path: Path,
    *,
    base_url: str,
    headers: Mapping[str, str] | None = None,
    timeout: float = 90.0,
) -> list[dict[str, Any]]:
    """Fetch word-level timestamps for a rendered chunk WAV from VoiceStudio."""
    req_headers = dict(headers or {})
    for retry in range(3):
        try:
            with wav_path.open("rb") as fh:
                resp = httpx.post(
                    f"{base_url.rstrip('/')}/v1/audio/transcriptions",
                    headers=req_headers,
                    data={"response_format": "verbose_json", "timestamp_granularities[]": "word"},
                    files={"file": (wav_path.name, fh, "audio/wav")},
                    timeout=timeout,
                )
            if resp.status_code != 200:
                return []
            payload = resp.json()
            return [dict(w) for w in (payload.get("words") or []) if isinstance(w, Mapping)]
        except httpx.TransportError:
            if retry < 2:
                time.sleep(5.0 * (retry + 1))
    return []


def _weighted_fallback_spans(
    scenes: Sequence[Mapping[str, Any]],
    *,
    total_duration_s: float,
) -> list[dict[str, Any]]:
    weights = [max(1, len(_norm_words(str(s.get("narration") or "")))) for s in scenes]
    total_w = sum(weights) or 1
    spans: list[dict[str, Any]] = []
    cursor = 0.0
    for idx, (sc, w) in enumerate(zip(scenes, weights, strict=True)):
        end = total_duration_s if idx == len(scenes) - 1 else round(cursor + total_duration_s * (w / total_w), 3)
        spans.append(
            {
                "scene_number": int(sc["scene_number"]),
                "start_s": round(cursor, 3),
                "end_s": max(round(cursor + 0.05, 3), end),
            }
        )
        cursor = spans[-1]["end_s"]
    return spans


def align_chunk_scenes_from_words(
    scenes: Sequence[Mapping[str, Any]],
    *,
    words: Sequence[Mapping[str, Any]],
    total_duration_s: float,
) -> list[dict[str, Any]]:
    """Align scenes inside a chunk to monotonic `(start_s, end_s)` windows using word timestamps."""
    if not scenes:
        return []
    if len(scenes) == 1:
        return [{"scene_number": int(scenes[0]["scene_number"]), "start_s": 0.0, "end_s": round(total_duration_s, 3)}]
    if not words:
        return _weighted_fallback_spans(scenes, total_duration_s=total_duration_s)

    norm_w = [(_norm_words(str(w.get("word") or "")) or [""])[0] for w in words]
    n_words = len(words)
    scene_word_starts: list[int] = [0]
    cursor_idx = 0

    for sc_idx in range(1, len(scenes)):
        prev_len = max(1, len(_norm_words(str(scenes[sc_idx - 1].get("narration") or ""))))
        expected = min(n_words - 1, cursor_idx + prev_len)
        target_head = _norm_words(str(scenes[sc_idx].get("narration") or ""))[:4]
        if not target_head:
            scene_word_starts.append(expected)
            cursor_idx = expected
            continue

        lo = max(cursor_idx + 1, expected - 10)
        hi = min(n_words - 1, expected + 12)
        best_idx = expected
        best_score = -1.0
        for cand in range(lo, hi + 1):
            window = norm_w[cand : cand + len(target_head)]
            matches = sum(1 for a, b in zip(target_head, window, strict=False) if a and a == b)
            dist_penalty = abs(cand - expected) * 0.03
            score = matches - dist_penalty
            if score > best_score:
                best_score = score
                best_idx = cand
        scene_word_starts.append(best_idx)
        cursor_idx = best_idx

    spans: list[dict[str, Any]] = []
    boundaries: list[float] = [0.0]
    for sc_idx in range(1, len(scenes)):
        w_idx = scene_word_starts[sc_idx]
        prev_end = float(words[max(0, w_idx - 1)].get("end") or 0.0)
        next_start = float(words[min(n_words - 1, w_idx)].get("start") or prev_end)
        cut = round((prev_end + max(prev_end, next_start)) / 2.0, 3)
        cut = max(boundaries[-1] + 0.1, min(total_duration_s - 0.1, cut))
        boundaries.append(cut)
    boundaries.append(round(total_duration_s, 3))

    for idx, sc in enumerate(scenes):
        spans.append(
            {
                "scene_number": int(sc["scene_number"]),
                "start_s": boundaries[idx],
                "end_s": boundaries[idx + 1],
            }
        )
    return spans


def slice_chunk_to_scene_audios(
    chunk_wav: Path,
    spans: Sequence[Mapping[str, Any]],
    *,
    audio_dir: Path,
) -> dict[int, Path]:
    """Slice a chunk WAV into per-scene MP3s without altering voice speed or pitch."""
    audio_dir.mkdir(parents=True, exist_ok=True)
    # Merge multi-part spans belonging to the same scene_number
    grouped: dict[int, list[Mapping[str, Any]]] = {}
    for sp in spans:
        grouped.setdefault(int(sp["scene_number"]), []).append(sp)

    out_map: dict[int, Path] = {}
    for sn, parts in grouped.items():
        start_s = min(float(p["start_s"]) for p in parts)
        end_s = max(float(p["end_s"]) for p in parts)
        dur_s = max(0.25, end_s - start_s)
        dest = (audio_dir / f"scene-{sn:03d}.mp3").resolve()
        subprocess.run(
            [
                "ffmpeg",
                "-y",
                "-ss",
                f"{start_s:.3f}",
                "-t",
                f"{dur_s:.3f}",
                "-i",
                str(chunk_wav),
                "-c:a",
                "libmp3lame",
                "-b:a",
                "192k",
                str(dest),
            ],
            check=True,
            capture_output=True,
        )
        out_map[sn] = dest
    return out_map


def _probe_duration(path: Path) -> float:
    res = subprocess.run(
        [
            "ffprobe",
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            str(path),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    try:
        return float((res.stdout or "").strip())
    except ValueError:
        return 0.0
