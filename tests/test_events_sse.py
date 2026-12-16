"""Tests for the studio SSE stream (`GET /api/events`) and its frame contract.

The stream is unbounded by design, so every test either bounds it with `max_events`
(what the endpoint exposes as `?limit=`) or pulls a fixed number of frames from the
generator directly. Nothing here starts a server or sleeps for real time.
"""

import json
import time

from fastapi.testclient import TestClient

from app.main import create_app, event_stream, sse_frame


def _app(tmp_path):
    return create_app(tmp_path / "studio.db")


def _seed(client):
    project = client.post("/api/projects", json={"name": "P", "description": ""}).json()
    episode = client.post(
        "/api/episodes", json={"project_id": project["id"], "title": "E", "source_url": "", "source_text": "s"}
    ).json()
    return project, episode


def _frames(text):
    """Split an SSE payload into `(event, data)` pairs, dropping comment/heartbeat frames."""
    frames = []
    for block in text.split("\n\n"):
        if not block.strip() or block.lstrip().startswith(":"):
            continue
        event = ""
        data_lines = []
        for line in block.splitlines():
            if line.startswith("event: "):
                event = line[len("event: ") :]
            elif line.startswith("data: "):
                data_lines.append(line[len("data: ") :])
        frames.append((event, json.loads("\n".join(data_lines))))
    return frames


def test_sse_frame_carries_id_event_and_single_line_json():
    frame = sse_frame("log", {"message": "a\nb"}, event_id="17")

    assert frame.endswith("\n\n")
    assert "id: 17" in frame
    assert "event: log" in frame
    # A newline inside the payload must not split the frame into two data fields.
    assert len([line for line in frame.splitlines() if line.startswith("data: ")]) == 1


def test_stream_starts_with_hello_then_a_jobs_snapshot(tmp_path):
    app = _app(tmp_path)

    output = "".join(event_stream(app.state.repository, replay=0, max_events=2, poll_seconds=0.5))

    frames = _frames(output)
    assert [event for event, _ in frames] == ["hello", "jobs"]
    hello = frames[0][1]
    assert hello["sources"] == ["job_events", "jobs"]
    assert hello["poll_seconds"] == 0.5
    assert frames[1][1]["jobs"] == []


def test_stream_replays_existing_job_events_oldest_first(tmp_path):
    app = _app(tmp_path)
    client = TestClient(app)
    _, episode = _seed(client)
    client.post(f"/api/episodes/{episode['id']}/jobs/rewrite")

    output = "".join(event_stream(app.state.repository, replay=10, max_events=3, poll_seconds=0.01))

    frames = _frames(output)
    assert frames[0][0] == "hello"
    logs = [data for event, data in frames if event == "log"]
    assert logs, "replayed job_events should show up as log frames"
    assert "Queued rewrite job" in logs[0]["message"]
    assert logs[0]["seq"] < (logs[1]["seq"] if len(logs) > 1 else 10**9)
    assert logs[0]["level"] == "info"
    assert {"id", "job_id", "created_at", "episode_id"} <= set(logs[0])


def test_stream_pushes_a_job_event_that_arrives_after_connect(tmp_path):
    app = _app(tmp_path)
    client = TestClient(app)
    _, episode = _seed(client)
    repository = app.state.repository
    job = client.post(f"/api/episodes/{episode['id']}/jobs/storyboard").json()

    stream = event_stream(
        repository, replay=0, max_events=8, poll_seconds=0.01, heartbeat_seconds=0.01
    )
    assert json.loads(next(stream).split("data: ", 1)[1])["sources"] == ["job_events", "jobs"]
    collected = []
    # The queued job is already in the table, so the first pass reports it and its log.
    collected.extend(_frames(next(stream)))
    repository.add_job_event(job["id"], "warning", "late arrival")

    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        try:
            collected.extend(_frames(next(stream)))
        except StopIteration:
            break
        if any(event == "log" and data["message"] == "late arrival" for event, data in collected):
            break
    events = [event for event, _ in collected]
    assert "jobs" in events
    assert any(event == "log" and data["message"] == "late arrival" for event, data in collected)


def test_stream_filters_by_episode(tmp_path):
    app = _app(tmp_path)
    client = TestClient(app)
    _, first = _seed(client)
    _, second = _seed(client)
    repository = app.state.repository
    client.post(f"/api/episodes/{first['id']}/jobs/rewrite")
    second_job = client.post(f"/api/episodes/{second['id']}/jobs/rewrite").json()

    output = "".join(
        event_stream(repository, episode_id=first["id"], replay=25, max_events=4, poll_seconds=0.01)
    )

    logs = [data for event, data in _frames(output) if event == "log"]
    assert {entry["episode_id"] for entry in logs} == {first["id"]}
    assert second_job["episode_id"] not in {entry["episode_id"] for entry in logs}


def test_events_endpoint_streams_text_event_stream_and_stops_at_limit(tmp_path):
    app = _app(tmp_path)

    response = TestClient(app).get("/api/events", params={"limit": 2})

    assert response.status_code == 200
    assert response.headers["content-type"].startswith("text/event-stream")
    assert response.headers["cache-control"] == "no-cache, no-transform"
    frames = _frames(response.text)
    assert [event for event, _ in frames] == ["hello", "jobs"]


def test_events_endpoint_rejects_an_out_of_range_limit(tmp_path):
    client = TestClient(_app(tmp_path))

    assert client.get("/api/events", params={"limit": 0}).status_code == 422
    assert client.get("/api/events", params={"replay": 5000}).status_code == 422
