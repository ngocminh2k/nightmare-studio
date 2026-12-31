"""Browser smoke for the static NOIR studio-web SPA (trunk build in crates/studio-web/dist).

No backend is started: every /api/** request is fulfilled with deterministic mock JSON by
page.route, and non-local origins (Google Fonts) are aborted. Mutating API calls are never
sent to a real server; they are recorded so tests can assert nothing was written.
"""

from __future__ import annotations

import http.server
import json
import mimetypes
import re
import threading
from pathlib import Path
from urllib.parse import urlsplit

import pytest

from playwright.sync_api import Error as PlaywrightError
from playwright.sync_api import sync_playwright

DIST = Path(__file__).parents[2] / "crates" / "studio-web" / "dist"
NAV_ROUTES = ["/", "/episodes", "/schedule", "/channel", "/settings"]

mimetypes.add_type("application/wasm", ".wasm")


def _payload(path: str):
    """Minimal valid JSON per endpoint (all Rust payload structs are #[serde(default)])."""
    return {
        "/api/dashboard": {"cost_total": 0, "episode_count": 0, "project_count": 0, "status_counts": {}},
        "/api/control": {
            "generated_at": "2026-12-31T00:00:00Z",
            "episodes": [],
            "queue": {},
            "active_jobs": [],
            "blocked": [],
            "providers": {},
            "counts": {"projects": 0, "episodes": 0, "published": 0},
        },
        "/api/schedule": {"generated_at": "2026-12-31T00:00:00Z"},
        "/api/settings": {},
        "/api/providers": {"voice_studio": {"configured": True, "mode": "voice_studio"}},
        "/api/providers/models": {},
        "/api/youtube/oauth/status": {},
        "/api/acp/health": {},
        "/api/acp/sessions": {},
        "/api/kill": {"active": False},
        "/api/projects": [],
        "/api/episodes": [],
        "/api/library": {},
        "/api/analytics": {},
        "/api/agent/tasks": {},
        "/api/jobs": [],
    }.get(path, {})


class _SpaHandler(http.server.SimpleHTTPRequestHandler):
    """Static files from dist, falling back to index.html for non-file paths."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, directory=str(DIST), **kwargs)

    def log_message(self, format, *args):  # silence test output
        pass

    def do_GET(self):
        path = urlsplit(self.path).path
        if path.startswith("/api/"):
            self.send_error(404, "API must be mocked by the test")
            return
        candidate = (DIST / path.lstrip("/")).resolve()
        is_file = candidate.is_file() and DIST.resolve() in candidate.parents
        if path != "/" and not is_file and path != "/index.html":
            self.path = "/index.html"
        super().do_GET()

    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        super().end_headers()


class _State:
    def __init__(self, host: str):
        self.host = host
        self.api_calls: list[tuple[str, str]] = []

    def handler(self, route):
        request = route.request
        parts = urlsplit(request.url)
        if parts.netloc != self.host:
            route.abort()
            return
        if parts.path.startswith("/api/"):
            self.api_calls.append((request.method, parts.path))
            route.fulfill(
                status=200,
                headers={"content-type": "application/json", "cache-control": "no-store"},
                body=json.dumps(_payload(parts.path)),
            )
            return
        route.continue_()


@pytest.fixture(scope="module")
def studio():
    if not (DIST / "index.html").is_file():
        pytest.skip("crates/studio-web/dist/index.html missing — run `trunk build` in crates/studio-web")

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _SpaHandler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"

    with sync_playwright() as playwright:
        try:
            browser = playwright.chromium.launch()
        except PlaywrightError as exc:
            server.shutdown()
            pytest.skip(f"Playwright chromium unavailable: {exc}")
        try:
            yield browser, base, _State(host=urlsplit(base).netloc)
        finally:
            browser.close()
            server.shutdown()
            server.server_close()


def _open(studio, path: str):
    browser, base, shared = studio
    state = _State(host=shared.host)
    page = browser.new_page()
    console_errors: list[str] = []

    def on_console(msg):
        if msg.type == "error":
            text = msg.text
            if any(noise in text for noise in ("net::ERR", "Failed to load resource", "ERR_FAILED")):
                return
            console_errors.append(text)

    page.on("console", on_console)
    page.on("pageerror", lambda exc: console_errors.append(f"pageerror: {exc}"))
    page.route("**/*", state.handler)
    page.goto(base + path, wait_until="load")
    page.locator(".ns-app").wait_for(state="visible", timeout=20_000)
    return page, state, console_errors


@pytest.mark.parametrize("route", NAV_ROUTES)
def test_noir_shell_renders_each_nav_route(studio, route):
    page, _state, errors = _open(studio, route)
    try:
        assert page.locator(".ns-app").count() == 1
        nav = page.locator("nav.ns-nav")
        assert nav.get_attribute("aria-label") == "Điều hướng chính"
        assert nav.locator("a").count() == 5
        assert page.locator("main#main").count() == 1
        page.wait_for_timeout(300)  # let mock fetches settle into the DOM
        assert errors == [], f"console errors on {route}: {errors}"
    finally:
        page.close()


@pytest.mark.parametrize(
    ("legacy", "target", "query"),
    [
        ("/bible", "/channel", "tab=bible"),
        ("/library", "/channel", "tab=library"),
        ("/analytics", "/channel", "tab=analytics"),
        ("/review", "/episodes", None),
        ("/studio", "/settings", "tab=nangcao"),
        ("/monitor", "/settings", "tab=nangcao"),
        ("/mode-a", "/episodes", "taomoi=1"),
    ],
)
def test_legacy_urls_redirect_to_noir_screens(studio, legacy, target, query):
    page, _state, errors = _open(studio, legacy)
    try:
        expected = f"**{target}?{query}" if query else f"**{target}"
        page.wait_for_url(expected, timeout=10_000)
        path = urlsplit(page.url)
        assert path.path == target
        assert path.query == (query or "")
        if legacy == "/mode-a":
            page.get_by_role("dialog", name="Tạo tập mới").wait_for(state="visible", timeout=10_000)
        assert errors == [], f"console errors on {legacy}: {errors}"
    finally:
        page.close()


def test_unknown_path_shows_not_found_screen(studio):
    page, _state, errors = _open(studio, "/does-not-exist")
    try:
        page.get_by_text("Không tìm thấy màn hình").wait_for(state="visible", timeout=10_000)
        assert errors == []
    finally:
        page.close()


def test_create_dialog_opens_offers_mode_b_and_closes_with_escape(studio):
    page, state, errors = _open(studio, "/episodes")
    try:
        page.get_by_role("button", name=re.compile(r"Tập mới")).click()
        dialog = page.get_by_role("dialog", name="Tạo tập mới")
        dialog.wait_for(state="visible", timeout=10_000)
        options = dialog.locator("#create-mode option")
        assert options.count() >= 3
        assert any("Mode B" in (options.nth(i).inner_text()) for i in range(options.count()))

        page.keyboard.press("Escape")
        dialog.wait_for(state="hidden", timeout=10_000)

        assert not [c for c in state.api_calls if c[0] != "GET"], f"writes attempted: {state.api_calls}"
        assert errors == []
    finally:
        page.close()


def test_ctrl_k_opens_palette_and_escape_closes_it(studio):
    page, _state, errors = _open(studio, "/")
    try:
        page.keyboard.press("Control+k")
        palette = page.get_by_role("dialog", name="Chuyển nhanh")
        palette.wait_for(state="visible", timeout=10_000)
        page.keyboard.press("Escape")
        palette.wait_for(state="hidden", timeout=10_000)
        assert errors == []
    finally:
        page.close()


def test_skip_link_is_first_focusable_and_targets_main(studio):
    page, _state, errors = _open(studio, "/")
    try:
        skip = page.locator("a.ns-skip")
        assert skip.count() == 1
        assert skip.get_attribute("href") == "#main"
        page.keyboard.press("Tab")
        focused_class = page.evaluate("document.activeElement && document.activeElement.className")
        assert "ns-skip" in (focused_class or "")
        assert errors == []
    finally:
        page.close()
