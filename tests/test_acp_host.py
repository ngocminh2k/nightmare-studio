"""Tests for M3: ACP Host isolation, permission policy, session lifecycle, and SSE replay."""

from __future__ import annotations

import ast
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient

from app.acp import AcpSessionManager
from app.acp.protocol import normalize_session_update, should_auto_approve
from app.main import create_app
from app.repository import StudioRepository

REPO_ROOT = Path(__file__).resolve().parents[1]


# ── D-53 / ToS §6 Architectural Isolation Guard ──────────────────────────────


@pytest.mark.parametrize(
    "rel_path",
    [
        "app/jobs.py",
        "app/mode_b.py",
        "app/mode_c_pipeline.py",
        "app/production.py",
        "app/media.py",
        "app/providers.py",
    ],
)
def test_studio_core_never_imports_acp_host(rel_path: str) -> None:
    """Studio Execution Engine must remain physically isolated from the UI ACP Host (D-53)."""
    source = (REPO_ROOT / rel_path).read_text(encoding="utf-8")
    tree = ast.parse(source, filename=rel_path)
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                assert not alias.name.startswith("app.acp"), f"{rel_path} must not import {alias.name}"
        elif isinstance(node, ast.ImportFrom):
            mod = node.module or ""
            assert not mod.startswith("app.acp") and mod != "acp", f"{rel_path} must not import from {mod}"


# ── Permission Whitelist Policy Tests ────────────────────────────────────────


def test_trusted_studio_policy_auto_approves_studio_mcp_and_blocks_shell() -> None:
    options = [
        {"optionId": "opt_allow", "kind": "allow_once", "name": "Allow once"},
        {"optionId": "opt_deny", "kind": "reject_once", "name": "Deny"},
    ]
    mcp_req = {"toolCall": {"title": "mcp_nightmare-studio_save_script", "kind": "other"}, "options": options}
    subagent_req = {"toolCall": {"title": "invoke_subagent", "kind": "other"}, "options": options}
    template_edit = {
        "toolCall": {
            "title": "edit_file",
            "kind": "edit",
            "rawInput": {"path": str(REPO_ROOT / "templates" / "mode_b" / "action_attic.html")},
        },
        "options": options,
    }
    shell_req = {
        "toolCall": {"title": "run_command", "kind": "execute", "rawInput": {"command": "rm -rf /"}},
        "options": options,
    }
    outside_edit = {
        "toolCall": {
            "title": "edit_file",
            "kind": "edit",
            "rawInput": {"path": str(REPO_ROOT / "app" / "jobs.py")},
        },
        "options": options,
    }

    assert should_auto_approve(mcp_req, "trusted_studio", workspace_root=REPO_ROOT) == "opt_allow"
    assert should_auto_approve(subagent_req, "trusted_studio", workspace_root=REPO_ROOT) == "opt_allow"
    assert should_auto_approve(template_edit, "trusted_studio", workspace_root=REPO_ROOT) == "opt_allow"
    assert should_auto_approve(shell_req, "trusted_studio", workspace_root=REPO_ROOT) is None
    assert should_auto_approve(outside_edit, "trusted_studio", workspace_root=REPO_ROOT) is None
    assert should_auto_approve(mcp_req, "strict", workspace_root=REPO_ROOT) is None
    assert should_auto_approve(shell_req, "full_auto", workspace_root=REPO_ROOT) == "opt_allow"


def test_normalize_session_update_detects_subagent_dispatch() -> None:
    ev_type, payload = normalize_session_update(
        {
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc_1",
                "title": "invoke_subagent",
                "status": "running",
                "rawInput": {"TypeName": "artist", "Role": "Mode B Artist"},
            }
        }
    )
    assert ev_type == "subagent.update"
    assert payload["role"] == "artist"


# ── End-to-End FastAPI ACP Router + Mock Transport ───────────────────────────


class _FakeAcpTransport:
    def __init__(self) -> None:
        self.on_notification = None
        self.on_request = None
        self.on_exit = None
        self.closed = False
        self.sent_prompts: list[str] = []

    async def start(self, *, on_notification, on_request, on_exit) -> None:
        self.on_notification = on_notification
        self.on_request = on_request
        self.on_exit = on_exit

    async def send_request(self, method: str, message: dict[str, Any], *, timeout_s: float = 120.0) -> dict[str, Any]:
        if method == "initialize":
            return {"protocolVersion": 1, "agentCapabilities": {}}
        if method == "session/new":
            return {"sessionId": "acp_fake_sess_01"}
        if method == "session/prompt":
            text = message["params"]["prompt"][0]["text"]
            self.sent_prompts.append(text)
            assert self.on_notification is not None and self.on_request is not None
            await self.on_notification(
                "session/update",
                {"update": {"sessionUpdate": "agent_thought_chunk", "content": {"text": "Dispatching narrator..."}}},
            )
            await self.on_notification(
                "session/update",
                {
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "tc_sub_1",
                        "title": "invoke_subagent",
                        "status": "running",
                        "rawInput": {"TypeName": "narrator", "Role": "Narrator"},
                    }
                },
            )
            # Auto-approved under trusted_studio policy (zero UI prompt!)
            perm_reply = await self.on_request(
                99,
                "session/request_permission",
                {
                    "toolCall": {"title": "mcp_nightmare-studio_save_script", "kind": "other"},
                    "options": [{"optionId": "allow_1", "kind": "allow_once"}],
                },
            )
            assert perm_reply["result"]["outcome"]["optionId"] == "allow_1"
            await self.on_notification(
                "session/update",
                {"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "Episode 1 complete!"}}},
            )
            return {"stopReason": "end_turn"}
        return {}

    async def send_notification(self, message: dict[str, Any]) -> None:
        return None

    async def close(self) -> None:
        self.closed = True


def test_acp_router_session_prompt_and_sse_replay(tmp_path: Path) -> None:
    db_path = tmp_path / "studio.db"
    app = create_app(database_path=db_path)
    repo = StudioRepository(db_path)
    project = repo.create_project("Night Shift", "Horror")
    ep = repo.create_episode(project["id"], "The Attic Ledger", "", "", production_mode="code")

    fake = _FakeAcpTransport()
    app.state.acp_manager = AcpSessionManager(
        repo,
        workspace_root=REPO_ROOT,
        transport_factory=lambda: fake,
    )

    with TestClient(app) as client:
        health = client.get("/api/acp/health").json()
        assert "orchestrator" in health["agents_discovered"]
        assert "artist" in health["agents_discovered"]

        created = client.post(
            "/api/acp/sessions",
            json={"project_id": project["id"], "episode_id": ep["id"], "approval_policy": "trusted_studio"},
        )
        assert created.status_code == 201
        sid = created.json()["session"]["id"]

        prompted = client.post(
            f"/api/acp/sessions/{sid}/prompt",
            json={"text": "Tạo 1 tập Mode B mới"},
        )
        assert prompted.status_code == 202

        # Fetch persisted session + events (turn completes immediately in fake transport)
        detail = client.get(f"/api/acp/sessions/{sid}").json()
        event_types = [e["type"] for e in detail["events"]]
        assert "session.ready" in event_types
        assert "turn.started" in event_types
        assert "subagent.update" in event_types
        assert "permission.resolved" in event_types
        assert "message.delta" in event_types
        assert "turn.completed" in event_types

        # Mode B overview endpoint returns clean snapshot for /studio left panel
        overview = client.get(f"/api/episodes/{ep['id']}/mode-b-overview")
        assert overview.status_code == 200
        assert overview.json()["episode"]["production_mode"] == "code"

        closed = client.delete(f"/api/acp/sessions/{sid}")
        assert closed.status_code == 200
        assert fake.closed is True
