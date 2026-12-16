"""One-time local OAuth 2.0 helper to populate YouTube refresh_token & channel_id in .env.

Reads NIGHTMARE_YOUTUBE_CLIENT_ID and NIGHTMARE_YOUTUBE_CLIENT_SECRET from .env,
serves a temporary callback on http://localhost:8080/, exchanges the auth code
for an offline refresh_token, queries channels?mine=true for channel_id, and
updates .env in place without ever printing secrets to stdout.
"""

from __future__ import annotations

import argparse
import json
import sys
import threading
import urllib.parse
import webbrowser
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

REPO_ROOT = Path(__file__).resolve().parents[1]
ENV_PATH = REPO_ROOT / ".env"
REDIRECT_URI = "http://localhost:8080/"
SCOPES = [
    "https://www.googleapis.com/auth/youtube.upload",
    "https://www.googleapis.com/auth/youtube.readonly",
    "https://www.googleapis.com/auth/yt-analytics.readonly",
]


def load_env(path: Path) -> dict[str, str]:
    values: dict[str, str] = {}
    if not path.is_file():
        return values
    for raw in path.read_text(encoding="utf-8-sig").splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, val = line.split("=", 1)
        values[key.strip()] = val.strip().strip('"').strip("'")
    return values


def upsert_env_values(path: Path, updates: dict[str, str]) -> None:
    lines = path.read_text(encoding="utf-8-sig").splitlines() if path.is_file() else []
    seen: set[str] = set()
    new_lines: list[str] = []
    for raw in lines:
        stripped = raw.strip()
        if stripped and not stripped.startswith("#") and "=" in stripped:
            key = stripped.split("=", 1)[0].strip()
            if key in updates:
                new_lines.append(f"{key}={updates[key]}")
                seen.add(key)
                continue
        new_lines.append(raw)
    for key, val in updates.items():
        if key not in seen:
            new_lines.append(f"{key}={val}")
    path.write_text("\n".join(new_lines) + "\n", encoding="utf-8")


def build_auth_url(client_id: str) -> str:
    params = {
        "client_id": client_id,
        "redirect_uri": REDIRECT_URI,
        "response_type": "code",
        "scope": " ".join(SCOPES),
        "access_type": "offline",
        "prompt": "consent",
    }
    return "https://accounts.google.com/o/oauth2/v2/auth?" + urllib.parse.urlencode(params)


def exchange_code(client_id: str, client_secret: str, code: str) -> dict:
    body = urllib.parse.urlencode(
        {
            "client_id": client_id,
            "client_secret": client_secret,
            "code": code,
            "grant_type": "authorization_code",
            "redirect_uri": REDIRECT_URI,
        }
    ).encode("utf-8")
    req = Request(
        "https://oauth2.googleapis.com/token",
        data=body,
        headers={"Content-Type": "application/x-www-form-urlencoded"},
        method="POST",
    )
    with urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8"))


def fetch_my_channel(access_token: str) -> tuple[str, str]:
    req = Request(
        "https://www.googleapis.com/youtube/v3/channels?part=id,snippet&mine=true",
        headers={"Authorization": f"Bearer {access_token}"},
        method="GET",
    )
    with urlopen(req, timeout=30) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    items = data.get("items") or []
    if not items:
        return "", ""
    first = items[0]
    cid = str(first.get("id", "")).strip()
    title = str((first.get("snippet") or {}).get("title", "")).strip()
    return cid, title


def main() -> int:
    parser = argparse.ArgumentParser(description="Obtain YouTube OAuth refresh_token and channel_id.")
    parser.add_argument("--no-browser", action="store_true", help="Do not auto-open default browser.")
    parser.add_argument("--timeout", type=int, default=300, help="Seconds to wait for OAuth callback.")
    args = parser.parse_args()

    env = load_env(ENV_PATH)
    client_id = env.get("NIGHTMARE_YOUTUBE_CLIENT_ID", "")
    client_secret = env.get("NIGHTMARE_YOUTUBE_CLIENT_SECRET", "")
    if not client_id or not client_secret:
        print("ERROR: Set NIGHTMARE_YOUTUBE_CLIENT_ID and NIGHTMARE_YOUTUBE_CLIENT_SECRET in .env first.", file=sys.stderr)
        return 1

    auth_url = build_auth_url(client_id)
    result: dict[str, str] = {}
    done_evt = threading.Event()

    class CallbackHandler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:  # noqa: N802
            parsed = urllib.parse.urlparse(self.path)
            qs = urllib.parse.parse_qs(parsed.query)
            if "error" in qs:
                result["error"] = qs["error"][0]
                html = "<h2>OAuth cancelled or denied.</h2><p>You can close this tab.</p>"
            elif "code" in qs:
                result["code"] = qs["code"][0]
                html = "<h2>Nightmare Studio YouTube OAuth received!</h2><p>You can close this tab now.</p>"
            else:
                self.send_response(404)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(html.encode("utf-8"))
            done_evt.set()

        def log_message(self, format: str, *a: object) -> None:  # noqa: A002
            return

    server = HTTPServer(("127.0.0.1", 8080), CallbackHandler)
    srv_thread = threading.Thread(target=server.serve_forever, daemon=True)
    srv_thread.start()
    print(f"OAUTH_URL={auth_url}", flush=True)
    print(f"Listening on {REDIRECT_URI} (timeout={args.timeout}s)...", flush=True)
    if not args.no_browser:
        webbrowser.open(auth_url)

    got = done_evt.wait(timeout=args.timeout)
    server.shutdown()
    server.server_close()

    if not got:
        print("ERROR: Timed out waiting for Google OAuth callback.", file=sys.stderr)
        return 2
    if "error" in result:
        print(f"ERROR: Google OAuth returned error={result['error']}", file=sys.stderr)
        return 3

    try:
        tokens = exchange_code(client_id, client_secret, result["code"])
    except HTTPError as exc:
        body = exc.read().decode("utf-8", errors="replace")
        print(f"ERROR: Token exchange failed (HTTP {exc.code}): {body}", file=sys.stderr)
        return 4

    refresh_token = str(tokens.get("refresh_token", "")).strip()
    access_token = str(tokens.get("access_token", "")).strip()
    if not refresh_token:
        print("ERROR: Google did not return a refresh_token. Try revoking app access in Google Account and retrying.", file=sys.stderr)
        return 5

    channel_id, channel_title = "", ""
    if access_token:
        try:
            channel_id, channel_title = fetch_my_channel(access_token)
        except Exception as exc:
            print(f"WARNING: Could not auto-fetch YouTube channel ID ({exc}). Refresh token will still be saved.", flush=True)

    updates = {"NIGHTMARE_YOUTUBE_REFRESH_TOKEN": refresh_token}
    if channel_id:
        updates["NIGHTMARE_YOUTUBE_CHANNEL_ID"] = channel_id
    upsert_env_values(ENV_PATH, updates)

    print(f"SUCCESS: Saved NIGHTMARE_YOUTUBE_REFRESH_TOKEN to {ENV_PATH}", flush=True)
    if channel_id:
        print(f"SUCCESS: Saved NIGHTMARE_YOUTUBE_CHANNEL_ID={channel_id} (channel='{channel_title}')", flush=True)
    else:
        print("NOTE: NIGHTMARE_YOUTUBE_CHANNEL_ID was not returned (check YouTube Data API v3 is enabled).", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
