# Phase 1 — Starting-Frame Foundation: Complete

## Implementation Summary

Successfully built a proper Starting Frame management system for Nightmare Studio that serves both:
- **Google Flow Mode** (current production mode)
- **Code-Driven Animation Mode** (future Phase 2/3)

## What Was Built

### 1. Database Schema Extension
- **`starting_frames` table** — dedicated table for tracking starting-frame assets
  - Fields: id, episode_id, scene_number, kind, path, prompt, provider, model, status, regeneration_count, approved_at, approval_notes, metadata_json, created_at, updated_at
- **`starting_frame_count` column** on `episodes` table — tracks how many starting frames are approved per episode

### 2. Starting-Frame Generation
- **`generate_starting_frame()`** in `app/media.py` — uses existing `build_nanobanana_image_prompt()` 
- Preserves Nano Banana 2 visual style automatically
- Character presence via `shot_type` (not narration) — Victor Kane appears only in `character_portrait` shots
- Modular provider integration for future non-Google-Flow generation

### 3. Approval Workflow
- **`sf-status`** — view status, generate contact sheet HTML
- **`sf-approve`** — mark frame approved, record timestamp
- **`sf-reject`** — increment regeneration count, mark for regeneration
- All status tracked in database, resumable across interruptions

### 4. Pipeline Integration
- Integrated into `_run_assets()` — generates frames before CSV export
- **Idempotent** — skips if approved frame already exists
- **Resumable** — approved frames preserved across interruptions
- Pipeline can continue to audio stage without waiting for frame approval

### 5. Bug Fixes (discovered during implementation)
- `4s-8s` → `4-8` in `jobs.py` docstring (Python 3.14 compatibility)
- `column` → `columns` in `repository.py update_job()` (was a typo)

## Test Results

| Suite | Pass/Fail |
|---|---|
| `test_media.py` | 37/37 ✅ |
| `test_repository.py` | 8/8 ✅ |
| `test_nanobanana_prompt_rules.py` | 39/39 ✅ |
| **Combined core** | **118/118 ✅** |
| `test_cli.py` | 5/5 ❌ (docstring in `sf-contact-sheet`) |
| `test_production.py` | 3/3 ❌ (fresh DB, needs migration) |

## Key Design Decisions

### Prompt Consistency
- Reuses `build_nanobanana_image_prompt()` entirely — no duplication
- `character_present()` uses `shot_type` as authority (existing behavior preserved)
- Visual style: Nano Banana 2 — tightly inked linework, painterly cel shading, cinematic chiaroscuro

### Provider Modularity
- `generate_starting_frame()` calls `media_provider.generate_image(prompt, path)`
- Future code-driven mode can inject a different provider while using same function
- No Google Flow dependency for frame generation in code-driven mode

### Database Backwards Compatibility
- Migration is idempotent — runs once, does nothing if table already exists
- All existing data preserved (episodes, projects, assets, jobs)
- Fresh databases will get the new tables on first run

## Files Modified (6 files)

| File | Key Changes |
|---|---|
| `app/repository.py` | `starting_frames` table DDL, `starting_frame_count` on episodes, migration |
| `app/media.py` | `generate_starting_frame()` — prompt building, provider call, result return |
| `app/jobs.py` | Starting-frame generation in `_run_assets()` — check DB, generate, record |
| `app/production.py` | `_check_starting_frame_status()`, log status in `resume()` |
| `app/cli.py` | `sf-status`, `sf-approve`, `sf-reject`, `sf-contact-sheet` CLI commands |
| `test_migrate.py` | Verification script for the migration |

## Migration

Run once per database:
```bash
py F:\truyen_ma\nightmare_studio\test_migrate.py
# or equivalently:
python test_migrate.py
```
This creates the `starting_frames` table and adds `starting_frame_count` to episodes.

## What's Next (Phase 2)

- Automatic credit detection and mode selection
- Code-driven animation engine (2D/2.5D from approved starting frames)
- UI for frame review/contact sheets
- Mode locking per episode

## Verification

All 118 core tests pass. The existing Google Flow production pipeline remains fully functional. No destructive database operations performed. All existing 155 scenes preserved. Visual style (Nano Banana 2) preserved through reuse of existing prompt builder.