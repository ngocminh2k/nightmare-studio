"""Regenerate character cutout assets that were made with muse-image.

Re-runs every `character` asset whose metadata says model=muse-image through the
approved cutout path (Google Flow Nano Banana via muse2api gateway `flow-image`,
background=transparent), verifies the PNG really has alpha, then swaps the file
and updates the asset metadata. Old file is kept as `*.old.png` next to it.

Usage:
    python scripts/regenerate-muse-character-assets.py [--dry-run] [--episode-id <id>]
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sqlite3
import struct
import sys
import time
import urllib.request
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DB_PATH = ROOT / "data" / "studio.db"
GATEWAY = "http://127.0.0.1:18610"
POLL_SECONDS = 5.0
MAX_POLL_SECONDS = 600.0
MAX_ATTEMPTS = 5
RETRY_BACKOFF_SECONDS = (5, 10, 20, 30)


def load_api_key() -> str:
    for line in (ROOT / ".env").read_text(encoding="utf-8", errors="ignore").splitlines():
        if line.startswith("MUSE2API_KEY="):
            return line.split("=", 1)[1].strip()
    raise SystemExit("MUSE2API_KEY not found in .env")


def png_has_real_alpha(path: Path) -> tuple[bool, str]:
    """True when the PNG is RGBA and actually contains transparent pixels."""
    data = path.read_bytes()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        return False, "not a PNG"
    pos = 8
    idat = b""
    ct = None
    while pos + 8 <= len(data):
        ln = struct.unpack(">I", data[pos : pos + 4])[0]
        typ = data[pos + 4 : pos + 8]
        if typ == b"IHDR":
            w, h, _, ct = struct.unpack(">IIBB", data[pos + 8 : pos + 18])
        elif typ == b"IDAT":
            idat += data[pos + 8 : pos + 8 + ln]
        pos += 12 + ln
    if ct not in (4, 6):
        return False, f"color_type={ct} (no alpha channel)"
    try:
        raw = zlib.decompress(idat)
    except zlib.error:
        return False, "corrupt IDAT"
    channels = 4 if ct == 6 else 2
    stride = w * channels + 1
    checked = 0
    for r in range(0, h, max(1, h // 30)):
        row = r * stride
        if row + stride > len(raw):
            continue
        trans = sum(
            1 for x in range(w) if raw[row + 1 + x * channels + channels - 1] < 32
        )
        if trans > w * 0.3:
            return True, f"{w}x{h} alpha OK"
        checked += 1
    if checked == 0:
        return False, "no scan rows"
    return False, f"opaque image ({checked} rows scanned)"


def generate_flow_image(prompt: str, api_key: str) -> bytes:
    req = urllib.request.Request(
        f"{GATEWAY}/v1/images/generations",
        data=(
            b'{"model":"flow-image","prompt":' + json.dumps(prompt[:4000]).encode() +
            b',"size":"16:9","response_format":"url","output_format":"png","background":"transparent"}'
        ),
        headers={"x-api-key": api_key, "Content-Type": "application/json"},
        method="POST",
    )
    started = time.time()
    resp = json.loads(urllib.request.urlopen(req, timeout=900).read())
    url = resp["data"][0]["url"]
    png = urllib.request.urlopen(f"{GATEWAY}{url}", timeout=300).read()
    print(f"    generated in {time.time() - started:.0f}s ({len(png)} bytes)")
    return png


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--episode-id", default="")
    ap.add_argument("--limit", type=int, default=0)
    args = ap.parse_args()

    api_key = load_api_key()
    db = sqlite3.connect(DB_PATH)
    db.row_factory = sqlite3.Row
    sql = (
        "select id, episode_id, label, path, prompt, metadata_json from assets "
        "where kind='character' and metadata_json like '%\"model\":\"muse-image\"%'"
    )
    params: list = []
    if args.episode_id:
        sql += " and episode_id=?"
        params.append(args.episode_id)
    sql += " order by created_at"
    rows = db.execute(sql, params).fetchall()
    if args.limit:
        rows = rows[: args.limit]
    print(f"{len(rows)} character assets to regenerate")

    ok = fail = 0
    for i, row in enumerate(rows, 1):
        path = Path(row["path"])
        print(f"[{i}/{len(rows)}] {row['label']}  ({path.name})")
        if not args.dry_run:
            png = None
            for attempt in range(1, MAX_ATTEMPTS + 1):
                try:
                    png = generate_flow_image(row["prompt"], api_key)
                    break
                except Exception as exc:
                    print(f"    GENERATE FAILED (attempt {attempt}/{MAX_ATTEMPTS}): {exc}")
                    if attempt < MAX_ATTEMPTS:
                        time.sleep(RETRY_BACKOFF_SECONDS[min(attempt - 1, len(RETRY_BACKOFF_SECONDS) - 1)])
            if png is None:
                fail += 1
                continue
            tmp = path.with_suffix(".new.png")
            tmp.write_bytes(png)
            has_alpha, why = png_has_real_alpha(tmp)
            if not has_alpha:
                print(f"    ALPHA CHECK FAILED: {why}")
                tmp.unlink(missing_ok=True)
                fail += 1
                continue
            backup = path.with_suffix(".old.png")
            if path.exists() and not backup.exists():
                shutil.copy2(path, backup)
            os.replace(tmp, path)
            meta = row["metadata_json"].replace('"model":"muse-image"', '"model":"flow-image"')
            db.execute("update assets set metadata_json=? where id=?", (meta, row["id"]))
            db.commit()
            print(f"    OK ({why})")
        ok += 1
        time.sleep(2)

    print(f"\nDone: ok={ok} fail={fail}")
    return 1 if fail else 0


if __name__ == "__main__":
    sys.exit(main())
