# Mode B Renderer (M1), MCP Tool Surface (M2), and Pipeline Integration (M3) — TDD Evidence

**Date:** 2026-12-14
**Traceability:** D-21, D-30…D-32, D-41, D-52, D-55, D-56, D-60, D-61, D-73, D-76, D-83…D-95, D-97, D-105, D-113, D-116…D-118 · R-MODB-06, R-MODB-11…13, R-AGT-08, R-SF-06
**Branch:** `feat/v7-agent-roles-and-memory` (uncommitted alongside round-8 work; `main` untouched)

## Guarantees Verified

| Work Stream | Guarantee | Tests | Result |
|---|---|---|---|
| **M1 — Mode B Renderer** | `SceneSpec` parses arbitrary agent JSON verbatim (D-73), clamps `duration_seconds` to `<= 10.0s` (D-97), rejects invalid scene/duration | `tests/test_mode_b.py` (13 tests) | PASS |
| **M1 — Mode B Renderer** | `build_composition` substitutes `{{...}}` placeholders, overrides root/layer timing attributes, injects missing `z-index` without touching existing `z-index` or removing `background`/`character` | `tests/test_mode_b.py` (12 tests) | PASS |
| **M1 — Mode B Renderer** | `motion_capability` checks `>= 2` independent moving layers + camera move; warns without raising | `tests/test_mode_b.py` (9 tests) | PASS |
| **M1 — Mode B Renderer** | `render_clip` validates via `assert_valid_template` early (ALL violations), invokes `hyperframes render -c <comp> -o <out> -f <fps> -q <quality> --format mp4` with `cwd=comp_path.parent` (D-116), verifies MP4 via `ffprobe`, deletes broken MP4 on failure (D-113) | `tests/test_mode_b.py` (16 tests) | PASS |
| **M2 — Persistence** | `episodes.production_mode` defaults to `'flow'`, supports `'code'`, immutable once set (D-32); `episodes.blocked_reason` persists while hidden when empty (D-117); `scene_specs` stores verbatim JSON | `tests/test_scene_specs.py` (11 tests) | PASS |
| **M2 — MCP Surface** | 19 Agent↔Studio tools exposed (`save_script`, `save_storyboard`, `upsert_starting_frame` with PNG magic-byte check, `upsert_spec`, `get_episode_context`, `get_character_digest`, task queue, role-enforced strategy/metrics/QC verdict) | `tests/test_mcp_server.py` (32 tests) + `tests/test_mcp_agent_tools.py` (16 tests) | PASS |
| **M3 — Pipeline** | `stage_resource('video', production_mode='code')` routes to `'code.render'`; `JobRunner._run_video` dispatches Mode B without touching Flow; missing specs produce resumable `missing_scene_spec` block; `EpisodeProductionService.resume` preserves `production_mode` | `tests/test_mode_b_pipeline.py` (7 tests, including full MCP→Mode B E2E) | PASS |

## TDD Cycle Evidence

1. **RED Phase**:
   - M1: `pytest tests/test_mode_b.py` failed with `ModuleNotFoundError: No module named 'app.mode_b'`.
   - M2: `pytest tests/test_scene_specs.py tests/test_mcp_agent_tools.py -q` failed with `14 failed, 11 errors` (`create_episode() got an unexpected keyword argument 'production_mode'`, `Unknown tool: get_project_bible`).
   - M3: `pytest tests/test_mode_b_pipeline.py -q` failed with `5 failed` (`stage_resource() got an unexpected keyword argument 'production_mode'`, `JobRunner.__init__() got an unexpected keyword argument 'mode_b_renderer'`).
2. **GREEN + REFACTOR Phase**:
   - Extracted Agent↔Studio MCP handlers into `app/mcp_agent_tools.py` (keeping `app/mcp_server.py` at 432 lines / 100% coverage and `app/mcp_agent_tools.py` at 527 lines / 93% coverage).
   - Fixed `ruff check` findings (0 errors across all touched files).
3. **Real HyperFrames v0.10.41 + `ffprobe` Smoke Render**:
   - Template: `templates/mode_b/comic_parallax_v1.html` + real RGBA PNGs in temp dir.
   - Output: `REAL_HYPERFRAMES_OK out.mp4 233679 bytes dur= 1.25 meets_motion= True warnings= ()` (verified by real `hyperframes v0.10.41` + `ffprobe 9.0.1`).
4. **Full Suite + Coverage**:
   - Command: `python -m coverage run -m pytest -q && python -m coverage report`
   - Result: **1,190 passed, 0 failed** (`PYTEST_EXIT=0`, +84 new tests over 1,106 baseline).
   - Overall repo coverage: **87%** (9,899 stmts, 1,257 missed; threshold 80%).
   - Touched files combined coverage: **91%** (`app/mode_b.py` 98%, `app/mcp_server.py` 100%, `app/mcp_agent_tools.py` 93%, `app/repository.py` 96%, `app/platform/scheduler.py` 90%, `app/jobs.py` 87%, `app/production.py` 69%).
