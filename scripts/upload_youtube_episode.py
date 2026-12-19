"""Resumable YouTube uploader + CTR thumbnail composer for Nightmare Studio episodes.

Reads OAuth credentials from `.env` (never logs secrets), composes a crisp
1280x720 (<2 MB) JPEG thumbnail with bold horror hook typography, uploads the
episode MP4 via YouTube Data API v3 resumable upload, sets the custom thumbnail,
optionally attaches SRT captions, and records the publication in `data/studio.db`.
"""

from __future__ import annotations

import argparse
import json
import sys
import time
import urllib.parse
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Callable
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from PIL import Image, ImageDraw, ImageFilter, ImageFont

VN_TZ = timezone(timedelta(hours=7))
REPO_ROOT = Path(__file__).resolve().parents[1]
ENV_PATH = REPO_ROOT / ".env"
VALID_PRIVACY = frozenset({"private", "unlisted", "public"})
CHUNK_SIZE_BYTES = 16 * 1024 * 1024  # 16 MB (multiple of 256 KB per YouTube resumable spec)


def load_env(path: Path = ENV_PATH) -> dict[str, str]:
    values: dict[str, str] = {}
    if not path.is_file():
        return values
    for raw in path.read_text(encoding="utf-8-sig").splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        values[k.strip()] = v.strip().strip('"').strip("'")
    return values


def refresh_access_token(env: dict[str, str], *, opener: Callable[..., Any] = urlopen) -> str:
    body = urllib.parse.urlencode(
        {
            "client_id": env["NIGHTMARE_YOUTUBE_CLIENT_ID"],
            "client_secret": env["NIGHTMARE_YOUTUBE_CLIENT_SECRET"],
            "refresh_token": env["NIGHTMARE_YOUTUBE_REFRESH_TOKEN"],
            "grant_type": "refresh_token",
        }
    ).encode("utf-8")
    req = Request(
        "https://oauth2.googleapis.com/token",
        data=body,
        headers={"Content-Type": "application/x-www-form-urlencoded"},
        method="POST",
    )
    with opener(req, timeout=30) as resp:
        payload = json.loads(resp.read().decode("utf-8"))
    return str(payload["access_token"])


def next_daily_vn_publish_iso(
    *,
    hour_vn: int = 17,
    minute_vn: int = 0,
    now_utc: datetime | None = None,
    occupied_dates: set[str] | None = None,
) -> str:
    """Return next free daily Vietnam-time (GMT+7) slot formatted as UTC ISO-8601 `...Z`."""
    occupied = occupied_dates or set()
    now_vn = (now_utc or datetime.now(timezone.utc)).astimezone(VN_TZ)
    candidate = now_vn.replace(hour=hour_vn, minute=minute_vn, second=0, microsecond=0)
    if candidate <= now_vn + timedelta(minutes=15):
        candidate += timedelta(days=1)
    while candidate.strftime("%Y-%m-%d") in occupied:
        candidate += timedelta(days=1)
    return candidate.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def fetch_occupied_vn_publish_dates(access_token: str, *, opener: Callable[..., Any] = urlopen) -> set[str]:
    """Query existing scheduled/published video dates on our channel so daily slots never collide."""
    hdr = {"Authorization": f"Bearer {access_token}"}
    occupied: set[str] = set()
    try:
        ch = json.loads(
            opener(Request("https://www.googleapis.com/youtube/v3/channels?part=contentDetails&mine=true", headers=hdr), timeout=20).read().decode("utf-8")
        )
        up_pl = ch["items"][0]["contentDetails"]["relatedPlaylists"]["uploads"]
        pl = json.loads(
            opener(Request(f"https://www.googleapis.com/youtube/v3/playlistItems?part=snippet&playlistId={up_pl}&maxResults=15", headers=hdr), timeout=20).read().decode("utf-8")
        )
        vids = [i["snippet"]["resourceId"]["videoId"] for i in pl.get("items", [])]
        if vids:
            det = json.loads(
                opener(Request(f"https://www.googleapis.com/youtube/v3/videos?part=status&id={','.join(vids)}", headers=hdr), timeout=20).read().decode("utf-8")
            )
            for item in det.get("items", []):
                pub = (item.get("status") or {}).get("publishAt")
                if pub:
                    dt = datetime.fromisoformat(pub.replace("Z", "+00:00")).astimezone(VN_TZ)
                    occupied.add(dt.strftime("%Y-%m-%d"))
    except Exception:
        pass
    return occupied


def build_video_metadata(
    title: str,
    description: str,
    tags: list[str],
    *,
    category_id: str = "24",
    privacy_status: str = "unlisted",
    publish_at: str | None = None,
    default_language: str = "en",
) -> dict[str, Any]:
    if privacy_status not in VALID_PRIVACY:
        raise ValueError(f"Invalid privacy_status {privacy_status!r}; expected one of {sorted(VALID_PRIVACY)}.")
    clean_title = title.strip()[:100]
    clean_desc = description.strip()[:5000]
    dedup_tags: list[str] = []
    seen: set[str] = set()
    total_chars = 0
    for raw_tag in tags:
        t = raw_tag.strip()
        low = t.lower()
        if not t or low in seen:
            continue
        if total_chars + len(t) > 480:
            break
        seen.add(low)
        dedup_tags.append(t)
        total_chars += len(t)
    status_block: dict[str, Any] = {
        "privacyStatus": "private" if publish_at else privacy_status,
        "selfDeclaredMadeForKids": False,
    }
    if publish_at:
        status_block["publishAt"] = publish_at
    return {
        "snippet": {
            "title": clean_title,
            "description": clean_desc,
            "tags": dedup_tags,
            "categoryId": category_id,
            "defaultLanguage": default_language,
            "defaultAudioLanguage": default_language,
        },
        "status": status_block,
    }


def _load_bold_font(size: int) -> ImageFont.FreeTypeFont | ImageFont.ImageFont:
    # Obeys channel_manager.yaml: clean modern sans-serif (never generic Impact font)
    candidates = [
        Path(r"C:\Windows\Fonts\segoeuib.ttf"),
        Path(r"C:\Windows\Fonts\bahnschrift.ttf"),
        Path(r"C:\Windows\Fonts\arialbd.ttf"),
        Path(r"C:\Windows\Fonts\calibrib.ttf"),
    ]
    for fp in candidates:
        if fp.is_file():
            return ImageFont.truetype(str(fp), size=size)
    return ImageFont.load_default()


def compose_thumbnail_with_hook(
    src_image: Path,
    out_jpg: Path,
    hook_lines: list[str],
    *,
    accent_line_index: int = 1,
) -> Path:
    """Create a high-CTR 1280x720 JPEG (<2 MB) with Left-Text -> Right-Subject layout."""
    base = Image.open(src_image).convert("RGBA").resize((1280, 720), Image.Resampling.LANCZOS)

    # Smooth left-side dark gradient vignette so left-aligned sans-serif pops while right subject stays crisp
    vignette = Image.new("RGBA", (1280, 720), (0, 0, 0, 0))
    vdraw = ImageDraw.Draw(vignette)
    for x in range(0, 720):
        ratio = max(0.0, 1.0 - (x / 720.0))
        alpha = int(205 * (ratio ** 1.35))
        vdraw.line([(x, 0), (x, 720)], fill=(4, 6, 10, alpha))
    composed = Image.alpha_composite(base, vignette)

    if hook_lines:
        txt_layer = Image.new("RGBA", (1280, 720), (0, 0, 0, 0))
        shadow_layer = Image.new("RGBA", (1280, 720), (0, 0, 0, 0))
        tdraw = ImageDraw.Draw(txt_layer)
        sdraw = ImageDraw.Draw(shadow_layer)

        left_margin = 58
        max_text_width = 585
        fonts: list[ImageFont.FreeTypeFont | ImageFont.ImageFont] = []
        heights: list[int] = []

        for idx, line in enumerate(hook_lines):
            target_size = 94 if idx == accent_line_index else 82
            font = _load_bold_font(target_size)
            while target_size > 46:
                bbox = tdraw.textbbox((0, 0), line, font=font, stroke_width=3)
                if (bbox[2] - bbox[0]) <= max_text_width:
                    break
                target_size -= 6
                font = _load_bold_font(target_size)
            bbox = tdraw.textbbox((0, 0), line, font=font, stroke_width=3)
            fonts.append(font)
            heights.append(bbox[3] - bbox[1])

        line_gap = 22
        total_h = sum(heights) + line_gap * max(0, len(heights) - 1)
        y_cursor = max(72, (720 - total_h) // 2 - 20)

        for idx, (line, font, th) in enumerate(zip(hook_lines, fonts, heights, strict=True)):
            # Deep soft cinematic drop shadow
            sdraw.text(
                (left_margin + 5, y_cursor + 7),
                line,
                font=font,
                fill=(0, 0, 0, 240),
                stroke_width=8,
                stroke_fill=(0, 0, 0, 240),
            )
            if idx == accent_line_index:
                fill_rgb = (232, 46, 38, 255)  # eerie blood-crimson accent
            else:
                fill_rgb = (244, 240, 232, 255)  # stark off-white
            tdraw.text(
                (left_margin, y_cursor),
                line,
                font=font,
                fill=fill_rgb,
                stroke_width=3,
                stroke_fill=(8, 10, 14, 255),
            )
            y_cursor += th + line_gap

        shadow_layer = shadow_layer.filter(ImageFilter.GaussianBlur(radius=8))
        composed = Image.alpha_composite(composed, shadow_layer)
        composed = Image.alpha_composite(composed, txt_layer)

    rgb = composed.convert("RGB")
    out_jpg.parent.mkdir(parents=True, exist_ok=True)
    for quality in (92, 86, 80, 72):
        rgb.save(out_jpg, "JPEG", quality=quality, optimize=True)
        if out_jpg.stat().st_size < 1_950_000:
            break
    return out_jpg


def upload_video_resumable(
    video_path: Path,
    metadata: dict[str, Any],
    access_token: str,
    *,
    chunk_size: int = CHUNK_SIZE_BYTES,
    opener: Callable[..., Any] = urlopen,
) -> str:
    file_size = video_path.stat().st_size
    init_body = json.dumps(metadata).encode("utf-8")
    init_req = Request(
        "https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status",
        data=init_body,
        headers={
            "Authorization": f"Bearer {access_token}",
            "Content-Type": "application/json; charset=UTF-8",
            "X-Upload-Content-Length": str(file_size),
            "X-Upload-Content-Type": "video/mp4",
        },
        method="POST",
    )
    with opener(init_req, timeout=60) as resp:
        upload_url = resp.headers.get("Location") or resp.headers.get("location")
    if not upload_url:
        raise RuntimeError("YouTube resumable upload init did not return a Location header.")

    # Single PUT for small files (and unit tests); 16 MB chunked PUTs for large MP4 masters
    if file_size <= chunk_size:
        req = Request(
            upload_url,
            data=video_path.read_bytes(),
            headers={
                "Authorization": f"Bearer {access_token}",
                "Content-Type": "video/mp4",
                "Content-Length": str(file_size),
            },
            method="PUT",
        )
        with opener(req, timeout=600) as resp:
            data = json.loads(resp.read().decode("utf-8"))
        return str(data["id"])

    offset = 0
    t0 = time.time()
    with video_path.open("rb") as fh:
        while offset < file_size:
            chunk = fh.read(chunk_size)
            if not chunk:
                break
            end = offset + len(chunk) - 1
            req = Request(
                upload_url,
                data=chunk,
                headers={
                    "Authorization": f"Bearer {access_token}",
                    "Content-Type": "video/mp4",
                    "Content-Length": str(len(chunk)),
                    "Content-Range": f"bytes {offset}-{end}/{file_size}",
                },
                method="PUT",
            )
            try:
                with opener(req, timeout=600) as resp:
                    payload = json.loads(resp.read().decode("utf-8"))
                    if "id" in payload:
                        print(
                            f"[YouTube] Upload complete: 100.0% ({file_size / 1e6:.1f} MB in {time.time() - t0:.1f}s)",
                            flush=True,
                        )
                        return str(payload["id"])
            except HTTPError as exc:
                if exc.code == 308:
                    rng = exc.headers.get("Range") or exc.headers.get("range")
                    if rng and "-" in rng:
                        offset = int(rng.split("-")[-1]) + 1
                    else:
                        offset = end + 1
                    pct = (offset / file_size) * 100.0
                    print(
                        f"[YouTube] Uploaded {offset / 1e6:.1f}/{file_size / 1e6:.1f} MB ({pct:.1f}%) — {time.time() - t0:.0f}s",
                        flush=True,
                    )
                    fh.seek(offset)
                    continue
                detail = exc.read().decode("utf-8", errors="replace")
                raise RuntimeError(f"YouTube upload chunk failed (HTTP {exc.code}): {detail}") from exc
    raise RuntimeError("YouTube resumable upload reached EOF without returning a video id.")


def upload_thumbnail(
    video_id: str,
    thumb_jpg: Path,
    access_token: str,
    *,
    opener: Callable[..., Any] = urlopen,
) -> dict[str, Any]:
    req = Request(
        f"https://www.googleapis.com/upload/youtube/v3/thumbnails/set?videoId={urllib.parse.quote(video_id)}",
        data=thumb_jpg.read_bytes(),
        headers={
            "Authorization": f"Bearer {access_token}",
            "Content-Type": "image/jpeg",
        },
        method="POST",
    )
    with opener(req, timeout=60) as resp:
        return json.loads(resp.read().decode("utf-8"))


def upload_captions_srt(
    video_id: str,
    srt_path: Path,
    access_token: str,
    *,
    language: str = "en",
    name: str = "English",
    opener: Callable[..., Any] = urlopen,
) -> dict[str, Any]:
    boundary = "nightmare_studio_srt_boundary"
    meta_json = json.dumps({"snippet": {"videoId": video_id, "language": language, "name": name, "isDraft": False}})
    srt_bytes = srt_path.read_bytes()
    body = (
        f"--{boundary}\r\n"
        "Content-Type: application/json; charset=UTF-8\r\n\r\n"
        f"{meta_json}\r\n"
        f"--{boundary}\r\n"
        "Content-Type: application/octet-stream\r\n\r\n"
    ).encode("utf-8") + srt_bytes + f"\r\n--{boundary}--\r\n".encode("utf-8")

    req = Request(
        "https://www.googleapis.com/upload/youtube/v3/captions?part=snippet&uploadType=multipart",
        data=body,
        headers={
            "Authorization": f"Bearer {access_token}",
            "Content-Type": f"multipart/related; boundary={boundary}",
        },
        method="POST",
    )
    with opener(req, timeout=60) as resp:
        return json.loads(resp.read().decode("utf-8"))


def main() -> int:
    parser = argparse.ArgumentParser(description="Upload a rendered Nightmare Studio episode to YouTube.")
    parser.add_argument("--episode-id", required=True)
    parser.add_argument("--title", required=True)
    parser.add_argument("--description-file", required=True, type=Path)
    parser.add_argument("--tags", required=True, help="Comma-separated YouTube tags")
    parser.add_argument("--thumbnail", type=Path, default=None)
    parser.add_argument("--video-file", type=Path, default=None)
    parser.add_argument("--srt-file", type=Path, default=None)
    parser.add_argument("--privacy", default="unlisted", choices=sorted(VALID_PRIVACY))
    parser.add_argument("--publish-at", default="", help="Explicit UTC ISO-8601 publishAt (e.g. 2026-12-16T10:00:00Z)")
    parser.add_argument("--schedule-vn-hour", type=int, default=None, help="Auto-queue next free daily Vietnam-time slot (e.g. 17 for 17:00 GMT+7)")
    args = parser.parse_args()

    out_dir = REPO_ROOT / "data" / "outputs" / args.episode_id
    video_path = args.video_file or (out_dir / "final_master_with_voiceover.mp4")
    srt_path = args.srt_file or (out_dir / "subtitles.srt")
    if not video_path.is_file():
        print(f"ERROR: Video file not found: {video_path}", file=sys.stderr)
        return 1

    env = load_env(ENV_PATH)
    access_token = refresh_access_token(env)
    publish_at = args.publish_at.strip() or None
    if not publish_at and args.schedule_vn_hour is not None:
        occupied = fetch_occupied_vn_publish_dates(access_token)
        publish_at = next_daily_vn_publish_iso(hour_vn=args.schedule_vn_hour, occupied_dates=occupied)
        print(f"[YouTube] Auto-scheduled next free daily {args.schedule_vn_hour:02d}:00 VN slot -> publishAt={publish_at}", flush=True)

    tags = [t.strip() for t in args.tags.split(",") if t.strip()]
    metadata = build_video_metadata(
        title=args.title,
        description=args.description_file.read_text(encoding="utf-8"),
        tags=tags,
        privacy_status=args.privacy,
        publish_at=publish_at,
    )

    print(f"[YouTube] Starting resumable upload ({video_path.stat().st_size / 1e6:.1f} MB, privacy={args.privacy})...", flush=True)
    video_id = upload_video_resumable(video_path, metadata, access_token)
    watch_url = f"https://www.youtube.com/watch?v={video_id}"
    studio_url = f"https://studio.youtube.com/video/{video_id}/edit"
    print(f"[YouTube] Video uploaded! id={video_id} | watch={watch_url}", flush=True)

    thumb_ok = False
    if args.thumbnail and args.thumbnail.is_file():
        try:
            upload_thumbnail(video_id, args.thumbnail, access_token)
            thumb_ok = True
            print(f"[YouTube] Custom thumbnail set: {args.thumbnail.name}", flush=True)
        except HTTPError as exc:
            detail = exc.read().decode("utf-8", errors="replace")
            print(f"[YouTube] WARNING: Thumbnail upload skipped (HTTP {exc.code}): {detail[:300]}", flush=True)

    caption_ok = False
    if srt_path.is_file():
        try:
            upload_captions_srt(video_id, srt_path, access_token)
            caption_ok = True
            print(f"[YouTube] SRT captions attached: {srt_path.name}", flush=True)
        except HTTPError as exc:
            detail = exc.read().decode("utf-8", errors="replace")
            print(f"[YouTube] NOTE: SRT caption upload skipped (HTTP {exc.code}; burned-in subs already in video): {detail[:180]}", flush=True)

    # Save local publication receipt + record in studio.db
    receipt = {
        "episode_id": args.episode_id,
        "youtube_video_id": video_id,
        "watch_url": watch_url,
        "studio_url": studio_url,
        "privacy": metadata["status"]["privacyStatus"],
        "publish_at": publish_at,
        "title": metadata["snippet"]["title"],
        "tags_count": len(metadata["snippet"]["tags"]),
        "thumbnail_uploaded": thumb_ok,
        "captions_uploaded": caption_ok,
    }
    (out_dir / "youtube_publication.json").write_text(json.dumps(receipt, indent=2), encoding="utf-8")

    try:
        sys.path.insert(0, str(REPO_ROOT))
        from app.repository import StudioRepository

        repo = StudioRepository(REPO_ROOT / "data" / "studio.db")
        if hasattr(repo, "record_publication"):
            repo.record_publication(
                episode_id=args.episode_id,
                platform="youtube",
                platform_video_id=video_id,
                url=watch_url,
                status=args.privacy,
            )
            print("[DB] Recorded publication in studio.db", flush=True)
    except Exception as exc:
        print(f"[DB] Note: {exc}", flush=True)

    print(f"DONE_YOUTUBE_UPLOAD={json.dumps(receipt)}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
