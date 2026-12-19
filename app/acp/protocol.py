"""Pure ACP JSON-RPC 2.0 message builders, event normalizers, and permission policy."""

from __future__ import annotations

from pathlib import Path
from typing import Any, Mapping

ACP_PROTOCOL_VERSION = 1

_TRUSTED_TOOL_PREFIXES = (
    "mcp_nightmare-studio_",
    "nightmare-studio/",
    "mcp(nightmare-studio",
)
_TRUSTED_EXACT_TOOLS = frozenset(
    {
        "read_file",
        "list_dir",
        "grep_search",
        "find_by_name",
        "invoke_subagent",
        "define_subagent",
        "send_message",
        "manage_subagents",
        "image-generator",
        "update_steps",
    }
)
_TRUSTED_WRITE_SUBDIRS = ("templates/mode_b/", "data/outputs/")


def build_initialize(req_id: int) -> dict[str, Any]:
    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "initialize",
        "params": {
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {"readTextFile": True, "writeTextFile": True},
                "terminal": False,
            },
            "clientInfo": {"name": "nightmare-studio", "version": "2.0.0"},
        },
    }


def build_session_new(
    req_id: int,
    *,
    cwd: str,
    mcp_url: str = "http://127.0.0.1:8200/mcp",
) -> dict[str, Any]:
    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "session/new",
        "params": {
            "cwd": cwd,
            "mcpServers": [
                {
                    "name": "nightmare-studio",
                    "type": "http",
                    "url": mcp_url,
                    "headers": [],
                }
            ],
        },
    }


def build_session_prompt(req_id: int, acp_session_id: str, text: str) -> dict[str, Any]:
    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "session/prompt",
        "params": {
            "sessionId": acp_session_id,
            "prompt": [{"type": "text", "text": text}],
        },
    }


def build_session_cancel(acp_session_id: str) -> dict[str, Any]:
    return {
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": {"sessionId": acp_session_id},
    }


def build_permission_reply(req_id: Any, option_id: str | None) -> dict[str, Any]:
    if not option_id:
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"outcome": {"outcome": "cancelled"}},
        }
    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "result": {"outcome": {"outcome": "selected", "optionId": option_id}},
    }


def pick_option_id(options: list[dict[str, Any]], decision: str) -> str | None:
    """Resolve UI decision ('allow_once' | 'allow_session' | 'deny') to an ACP optionId."""
    wanted = {
        "allow_once": ("allow_once", "allow"),
        "allow_session": ("allow_always", "allow_session", "allow_once"),
        "deny": ("reject_once", "reject_always", "deny"),
    }.get(decision, ())
    for kind in wanted:
        for opt in options:
            if str(opt.get("kind") or "").lower() == kind:
                return str(opt.get("optionId") or opt.get("id") or "")
    if decision.startswith("allow") and options:
        return str(options[0].get("optionId") or options[0].get("id") or "")
    return None


def should_auto_approve(
    params: Mapping[str, Any],
    approval_policy: str,
    *,
    workspace_root: Path,
) -> str | None:
    """Return an ACP ``optionId`` to auto-approve, or ``None`` if user approval is required."""
    policy = str(approval_policy or "trusted_studio").strip().lower()
    options = [dict(o) for o in (params.get("options") or []) if isinstance(o, Mapping)]
    if policy == "strict":
        return None
    if policy == "full_auto":
        return pick_option_id(options, "allow_session") or pick_option_id(options, "allow_once")

    # trusted_studio: auto-approve Nightmare Studio MCP, subagents, reads, image-generator,
    # and writes scoped inside templates/mode_b/ or data/outputs/.
    tool_call = params.get("toolCall") if isinstance(params.get("toolCall"), Mapping) else {}
    title = str(tool_call.get("title") or params.get("title") or "").strip()
    kind = str(tool_call.get("kind") or params.get("kind") or "").strip().lower()
    raw_input = tool_call.get("rawInput") if isinstance(tool_call.get("rawInput"), Mapping) else {}
    lower_title = title.lower()

    if kind in {"read", "search", "think", "fetch"}:
        return pick_option_id(options, "allow_once")
    if lower_title in _TRUSTED_EXACT_TOOLS or any(lower_title.startswith(p) for p in _TRUSTED_TOOL_PREFIXES):
        return pick_option_id(options, "allow_once")
    if "nightmare-studio" in lower_title or "invoke_subagent" in lower_title or "image-generator" in lower_title:
        return pick_option_id(options, "allow_once")

    if kind in {"edit", "write"}:
        target_path = str(raw_input.get("path") or raw_input.get("Path") or "").replace("\\", "/")
        root_posix = workspace_root.resolve().as_posix().rstrip("/")
        rel = (
            target_path[len(root_posix) + 1 :] if target_path.startswith(root_posix + "/") else target_path.lstrip("./")
        )
        if any(rel.startswith(prefix) for prefix in _TRUSTED_WRITE_SUBDIRS) and ".." not in rel:
            return pick_option_id(options, "allow_once")

    return None


def normalize_session_update(params: Mapping[str, Any]) -> tuple[str, dict[str, Any]]:
    """Map an ACP `session/update` notification into `(browser_event_type, payload)`."""
    update = params.get("update") if isinstance(params.get("update"), Mapping) else params
    kind = str(update.get("sessionUpdate") or update.get("type") or "update").strip()

    if kind in {"agent_message_chunk", "message_chunk"}:
        content = update.get("content")
        text = content.get("text", "") if isinstance(content, Mapping) else str(update.get("text") or "")
        return "message.delta", {"chunk": str(text)}

    if kind in {"agent_thought_chunk", "thought_chunk"}:
        content = update.get("content")
        text = content.get("text", "") if isinstance(content, Mapping) else str(update.get("text") or "")
        return "thought.delta", {"chunk": str(text)}

    if kind == "plan":
        return "plan.updated", {"entries": list(update.get("entries") or [])}

    if kind == "tool_call":
        title = str(update.get("title") or update.get("name") or "")
        raw_input = update.get("rawInput") if isinstance(update.get("rawInput"), Mapping) else {}
        if "invoke_subagent" in title.lower():
            role = str(raw_input.get("TypeName") or raw_input.get("Role") or "subagent")
            return "subagent.update", {
                "tool_call_id": str(update.get("toolCallId") or ""),
                "role": role,
                "status": str(update.get("status") or "running"),
                "summary": str(raw_input.get("Role") or raw_input.get("Prompt") or "")[:200],
            }
        return "tool.call", {
            "tool_call_id": str(update.get("toolCallId") or ""),
            "name": title,
            "kind": str(update.get("kind") or "other"),
            "status": str(update.get("status") or "pending"),
            "input_preview": str(raw_input)[:300] if raw_input else "",
        }

    if kind == "tool_call_update":
        return "tool.update", {
            "tool_call_id": str(update.get("toolCallId") or ""),
            "status": str(update.get("status") or "running"),
            "output_preview": str(update.get("rawOutput") or update.get("content") or "")[:400],
        }

    return "session.update", dict(update)
