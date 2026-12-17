"""Mode C trên HTTP surface: `production_mode=gemini` + đường đọc `llm-calls` (D-134, D-142).

Bảng `llm_call_traces` và 2 hàm repository do worker khác sở hữu; test ở đây chỉ
kiểm tra **hợp đồng HTTP**: tạo tập Mode C qua REST, đọc lại trace đã ghi, và
đảm bảo bí mật không bao giờ lọt ra ngoài.
"""

import json
import sqlite3

from fastapi.testclient import TestClient

from app.main import create_app


def _project(client: TestClient, name: str = "Night Shift") -> dict:
    return client.post("/api/projects", json={"name": name, "description": ""}).json()


def _episode(client: TestClient, project_id: str, **overrides) -> dict:
    payload = {
        "project_id": project_id,
        "title": "The archive",
        "source_url": "",
        "source_text": "A file whispered.",
    }
    payload.update(overrides)
    response = client.post("/api/episodes", json=payload)
    assert response.status_code == 201, response.text
    return response.json()


# ── R-B1: production_mode trên EpisodeInput ────────────────────────────────


def test_api_creates_a_gemini_mode_episode(tmp_path):
    client = TestClient(create_app(tmp_path / "studio.db"))
    project = _project(client)

    episode = _episode(client, project["id"], production_mode="gemini")

    assert episode["production_mode"] == "gemini"


def test_api_rejects_an_unknown_production_mode(tmp_path):
    client = TestClient(create_app(tmp_path / "studio.db"))
    project = _project(client)

    response = client.post(
        "/api/episodes",
        json={
            "project_id": project["id"],
            "title": "Bad mode",
            "source_url": "",
            "source_text": "",
            "production_mode": "bogus",
        },
    )

    assert response.status_code in (400, 422)
    assert response.status_code != 500
    # 422 của FastAPI đóng gói lỗi validate vào `detail` dạng list.
    detail = response.json()["detail"]
    message = json.dumps(detail, ensure_ascii=False)
    assert "gemini" in message
    assert "flow" in message
    assert "code" in message


def test_api_defaults_the_production_mode_to_flow(tmp_path):
    client = TestClient(create_app(tmp_path / "studio.db"))
    project = _project(client)

    episode = _episode(client, project["id"])

    assert episode["production_mode"] == "flow"


def test_api_accepts_the_flow_and_code_production_modes(tmp_path):
    client = TestClient(create_app(tmp_path / "studio.db"))
    project = _project(client)

    assert _episode(client, project["id"], production_mode="flow")["production_mode"] == "flow"
    assert _episode(client, project["id"], production_mode="code")["production_mode"] == "code"


# ── R-B2: default_production_mode trong settings ───────────────────────────


def test_settings_config_accepts_the_gemini_default_production_mode(tmp_path):
    client = TestClient(create_app(tmp_path / "studio.db"))
    project = _project(client)

    response = client.patch(
        "/api/settings/config",
        json={"project_id": project["id"], "default_production_mode": "gemini"},
    )

    assert response.status_code == 200, response.text
    assert response.json()["editable_config"]["default_production_mode"] == "gemini"


def test_settings_config_rejects_an_unknown_default_production_mode(tmp_path):
    client = TestClient(create_app(tmp_path / "studio.db"))
    project = _project(client)

    response = client.patch(
        "/api/settings/config",
        json={"project_id": project["id"], "default_production_mode": "bogus"},
    )

    assert response.status_code == 422
    detail = response.json()["detail"]
    assert "gemini" in detail
    assert "flow" in detail
    assert "code" in detail


def test_settings_view_round_trips_the_gemini_default_production_mode(tmp_path):
    client = TestClient(create_app(tmp_path / "studio.db"))
    project = _project(client)

    client.patch(
        "/api/settings/config",
        json={"project_id": project["id"], "default_production_mode": "gemini"},
    )

    stored = client.get("/api/settings", params={"project_id": project["id"]}).json()

    assert stored["editable_config"]["default_production_mode"] == "gemini"


def test_settings_config_keeps_the_other_settings_when_switching_mode(tmp_path):
    client = TestClient(create_app(tmp_path / "studio.db"))
    project = _project(client)

    client.patch(
        "/api/settings/config",
        json={"project_id": project["id"], "default_production_mode": "flow", "bgm_volume": 0.4},
    )
    client.patch(
        "/api/settings/config",
        json={"project_id": project["id"], "default_production_mode": "gemini"},
    )

    editable = client.get("/api/settings", params={"project_id": project["id"]}).json()["editable_config"]

    assert editable["default_production_mode"] == "gemini"
    assert editable["bgm_volume"] == 0.4


def test_settings_view_reads_a_strategy_row_stored_with_flat_keys(tmp_path):
    """Row `project_strategy` ghi key phẳng (đường ghi cũ) vẫn phải đọc được."""
    db_path = tmp_path / "studio.db"
    app = create_app(db_path)
    client = TestClient(app)
    project = _project(client)
    now = "2026-01-01T00:00:00+00:00"
    connection = sqlite3.connect(db_path)
    connection.execute(
        """INSERT INTO project_strategy(
               id, project_id, strategy_json, rationale, evidence_json, updated_at, created_at
           ) VALUES (?, ?, ?, ?, ?, ?, ?)""",
        (
            "legacy-strategy",
            project["id"],
            json.dumps({"default_production_mode": "gemini"}),
            "legacy",
            "{}",
            now,
            now,
        ),
    )
    connection.commit()
    connection.close()

    stored = client.get("/api/settings", params={"project_id": project["id"]}).json()

    assert stored["editable_config"]["default_production_mode"] == "gemini"


# ── R-B3: đường đọc llm-calls ─────────────────────────────────────────────


def test_llm_calls_of_an_episode_without_traces_is_an_empty_list(tmp_path):
    client = TestClient(create_app(tmp_path / "studio.db"))
    project = _project(client)
    episode = _episode(client, project["id"], production_mode="gemini")

    response = client.get(f"/api/episodes/{episode['id']}/llm-calls")

    assert response.status_code == 200
    assert response.json() == []


def test_llm_calls_returns_the_recorded_trace_metadata(tmp_path):
    app = create_app(tmp_path / "studio.db")
    repo = app.state.repository
    project = _project(TestClient(app))
    episode = _episode(TestClient(app), project["id"], production_mode="gemini")
    repo.record_llm_call(
        episode["id"],
        step="write_script",
        provider="gemini",
        model="gemini-3-pro",
        modality="text",
        request={"contents": [{"parts": [{"text": "viết lời"}]}]},
        response={"candidates": []},
        parsed={"beats": []},
        duration_ms=42,
        project_id=project["id"],
    )

    with TestClient(app) as client:
        response = client.get(f"/api/episodes/{episode['id']}/llm-calls")

    assert response.status_code == 200
    rows = response.json()
    assert len(rows) == 1
    assert rows[0]["step"] == "write_script"
    assert rows[0]["provider"] == "gemini"
    assert rows[0]["model"] == "gemini-3-pro"
    assert rows[0]["modality"] == "text"
    assert rows[0]["duration_ms"] == 42


def test_llm_calls_masks_secrets_before_returning_them(tmp_path):
    app = create_app(tmp_path / "studio.db")
    repo = app.state.repository
    project = _project(TestClient(app))
    episode = _episode(TestClient(app), project["id"], production_mode="gemini")
    repo.record_llm_call(
        episode["id"],
        step="write_script",
        provider="gemini",
        model="gemini-3-pro",
        modality="text",
        request={"api_key": "SECRET-VALUE", "prompt": "viết lời"},
        response={"authorization": "SECRET-VALUE"},
        parsed={"nested": {"private_key": "SECRET-VALUE"}},
        project_id=project["id"],
    )

    with TestClient(app) as client:
        response = client.get(f"/api/episodes/{episode['id']}/llm-calls")

    assert response.status_code == 200
    body = response.text
    assert "SECRET-VALUE" not in body
    assert "***" in body


def test_llm_calls_of_an_unknown_episode_is_not_found(tmp_path):
    client = TestClient(create_app(tmp_path / "studio.db"))

    response = client.get("/api/episodes/does-not-exist/llm-calls")

    assert response.status_code == 404


def test_llm_calls_tolerates_an_empty_payload_column(tmp_path):
    app = create_app(tmp_path / "studio.db")
    repo = app.state.repository
    project = _project(TestClient(app))
    episode = _episode(TestClient(app), project["id"], production_mode="gemini")
    repo.record_llm_call(
        episode["id"],
        step="write_script",
        provider="gemini",
        model="gemini-3-pro",
        modality="text",
        request={"prompt": "viết lời"},
        project_id=project["id"],
    )

    with TestClient(app) as client:
        response = client.get(f"/api/episodes/{episode['id']}/llm-calls")

    assert response.status_code == 200
    row = response.json()[0]
    # `response_json`/`parsed_json` rỗng phải vẫn là chuỗi JSON hợp lệ cho UI parse.
    assert row["response_json"] == ""
    assert row["parsed_json"] == ""
    assert json.loads(row["request_json"])["prompt"] == "viết lời"


def test_llm_calls_limit_caps_the_number_of_rows(tmp_path):
    app = create_app(tmp_path / "studio.db")
    repo = app.state.repository
    project = _project(TestClient(app))
    episode = _episode(TestClient(app), project["id"], production_mode="gemini")
    for index in range(3):
        repo.record_llm_call(
            episode["id"],
            step=f"step_{index}",
            provider="gemini",
            model="gemini-3-pro",
            modality="text",
            request={"prompt": "viết lời"},
            project_id=project["id"],
        )

    with TestClient(app) as client:
        response = client.get(f"/api/episodes/{episode['id']}/llm-calls", params={"limit": 2})

    assert response.status_code == 200
    assert len(response.json()) == 2


def test_llm_calls_masks_a_credential_embedded_in_the_error_text(tmp_path):
    app = create_app(tmp_path / "studio.db")
    repo = app.state.repository
    project = _project(TestClient(app))
    episode = _episode(TestClient(app), project["id"], production_mode="gemini")
    repo.record_llm_call(
        episode["id"],
        step="write_script",
        provider="gemini",
        model="gemini-3-pro",
        modality="text",
        request={"prompt": "viết lời"},
        error="HTTP 403 từ https://generativelanguage.googleapis.com/v1beta?key=SECRET-VALUE",
        project_id=project["id"],
    )

    with TestClient(app) as client:
        response = client.get(f"/api/episodes/{episode['id']}/llm-calls")

    assert response.status_code == 200
    assert "SECRET-VALUE" not in response.text
    assert "***" in response.json()[0]["error"]


def test_llm_calls_drops_a_payload_that_is_not_valid_json(tmp_path):
    app = create_app(tmp_path / "studio.db")
    repo = app.state.repository
    project = _project(TestClient(app))
    episode = _episode(TestClient(app), project["id"], production_mode="gemini")
    repo.record_llm_call(
        episode["id"],
        step="write_script",
        provider="gemini",
        model="gemini-3-pro",
        modality="text",
        request={"prompt": "viết lời"},
        project_id=project["id"],
    )
    connection = sqlite3.connect(app.state.repository.database_path)
    connection.execute(
        "UPDATE llm_call_traces SET response_json = ? WHERE episode_id = ?",
        ("{không phải JSON", episode["id"]),
    )
    connection.commit()
    connection.close()

    with TestClient(app) as client:
        response = client.get(f"/api/episodes/{episode['id']}/llm-calls")

    assert response.status_code == 200
    assert response.json()[0]["response_json"] == ""
