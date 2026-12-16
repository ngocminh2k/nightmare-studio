"""Kill switch qua API — dừng được mọi process, không chỉ tiến trình API (D-105)."""

from fastapi.testclient import TestClient

from app.main import create_app
from app.repository import StudioRepository


def test_kill_switch_round_trips_through_the_api(tmp_path):
    db_path = tmp_path / "studio.db"
    client = TestClient(create_app(db_path))

    assert client.get("/api/kill").json()["active"] is False

    response = client.post("/api/kill", json={"active": True, "reason": "dừng khẩn cấp"})
    assert response.status_code == 200
    assert response.json()["active"] is True
    assert response.json()["reason"] == "dừng khẩn cấp"

    # Another process reads the same database row.
    assert StudioRepository(db_path).get_kill_switch()["active"] is True

    client.post("/api/kill", json={"active": False})
    assert StudioRepository(db_path).get_kill_switch()["active"] is False


def test_settings_view_reports_the_kill_switch(tmp_path):
    db_path = tmp_path / "studio.db"
    client = TestClient(create_app(db_path))

    StudioRepository(db_path).set_kill_switch(True, "kiểm tra")

    payload = client.get("/api/settings").json()

    assert payload["safety"]["state"] == "available"
    assert payload["safety"]["kill_switch"]["active"] is True
