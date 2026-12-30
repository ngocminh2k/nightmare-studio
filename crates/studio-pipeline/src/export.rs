//! Portable final-review package export and image-prompt CSV writer.
//!
//! Mirrors `export_csv.py` and `app/production.py::_export_package` / `_write_storyboard_html`.

use crate::error::{PipelineError, PipelineResult};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use studio_db::StudioRepository;

fn val_to_cell(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(other) => other.to_string(),
    }
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            other => out.push(other),
        }
    }
    out
}

/// Write scene image prompts for human-operated generation (`export_csv.py`).
pub fn write_image_prompt_csv(path: &Path, scenes: &[Value]) -> PipelineResult<PathBuf> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut writer = csv::Writer::from_path(path)?;
    writer.write_record([
        "scene_number",
        "narration",
        "shot",
        "image_prompt",
        "asset_status",
    ])?;
    for scene in scenes {
        let obj = scene.as_object();
        let number = obj.and_then(|m| m.get("number"));
        let narration = obj.and_then(|m| m.get("narration"));
        let shot = obj.and_then(|m| m.get("shot"));
        let prompt = obj.and_then(|m| m.get("prompt"));
        let status = obj
            .and_then(|m| m.get("asset_status"))
            .filter(|v| !v.is_null())
            .map(|v| val_to_cell(Some(v)))
            .unwrap_or_else(|| "awaiting_upload".to_string());
        writer.write_record([
            val_to_cell(number),
            val_to_cell(narration),
            val_to_cell(shot),
            val_to_cell(prompt),
            status,
        ])?;
    }
    writer.flush()?;
    Ok(path.to_path_buf())
}

/// Render a standalone HTML storyboard table (`production.py::_write_storyboard_html`).
pub fn write_storyboard_html(path: &Path, episode: &Value) -> PipelineResult<PathBuf> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let title = episode
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Untitled Episode");
    let scenes = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut rows = String::new();
    for scene in scenes {
        let number = val_to_cell(scene.get("number"));
        let narration = val_to_cell(scene.get("narration"));
        let shot = val_to_cell(scene.get("shot"));
        let prompt = val_to_cell(scene.get("prompt"));
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            html_escape(&number),
            html_escape(&narration),
            html_escape(&shot),
            html_escape(&prompt),
        ));
    }

    let document = format!(
        "<!doctype html><html><head><meta charset='utf-8'><title>Storyboard</title>\
         <style>body{{font:16px system-ui;background:#121416;color:#f4eee3;padding:2rem}}\
         table{{border-collapse:collapse;width:100%}}\
         th,td{{border:1px solid #384045;padding:.75rem;text-align:left;vertical-align:top}}\
         th{{color:#d8ab63}}</style>\
         </head><body><h1>{}</h1>\
         <table><thead><tr><th>#</th><th>Narration</th><th>Shot</th><th>Prompt</th></tr></thead>\
         <tbody>{}</tbody></table></body></html>",
        html_escape(title),
        rows,
    );
    fs::write(path, document)?;
    Ok(path.to_path_buf())
}

/// Resolve the output directory for an episode (`<db_parent>/outputs/<episode_id>`).
pub fn resolve_episode_output_dir(
    repo: &StudioRepository,
    episode_id: &str,
    outputs_root: Option<&Path>,
) -> PathBuf {
    if let Some(root) = outputs_root {
        return root.join(episode_id);
    }
    match repo.database_path().and_then(Path::parent) {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("outputs").join(episode_id),
        _ => PathBuf::from("data").join("outputs").join(episode_id),
    }
}

/// Export `episode_manifest.json`, `image_prompts.csv`, and `storyboard.html`.
///
/// Never replaces an existing finished video `output_path` with the output directory.
pub fn export_episode_package(
    repo: &StudioRepository,
    episode_id: &str,
    outputs_root: Option<&Path>,
) -> PipelineResult<PathBuf> {
    let episode = repo
        .get_episode(episode_id)?
        .ok_or_else(|| PipelineError::NotFound(format!("Episode {episode_id}")))?;
    let output_dir = resolve_episode_output_dir(repo, episode_id, outputs_root);
    fs::create_dir_all(&output_dir)?;

    let existing_output = episode
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if existing_output.is_empty() {
        let _ = repo.update_episode(
            episode_id,
            &serde_json::json!({ "output_path": output_dir.to_string_lossy() }),
        )?;
    }

    let episode = repo
        .get_episode(episode_id)?
        .ok_or_else(|| PipelineError::NotFound(format!("Episode {episode_id}")))?;
    let manifest = repo
        .episode_manifest(episode_id)?
        .ok_or_else(|| PipelineError::NotFound(format!("Manifest for episode {episode_id}")))?;
    let manifest_json = serde_json::to_string_pretty(&manifest)?;
    fs::write(output_dir.join("episode_manifest.json"), manifest_json)?;

    let scenes = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    write_image_prompt_csv(&output_dir.join("image_prompts.csv"), scenes)?;
    write_storyboard_html(&output_dir.join("storyboard.html"), &episode)?;
    Ok(output_dir)
}
