//! Kênh (`/channel`) — "Phòng chiếu lúc nửa đêm" redesign (P4a, mockup 05).
//!
//! Tabs: Bible (`?tab=bible`, mặc định) · Thư viện (`?tab=library`) · Phân tích (`?tab=analytics`).
//! Kênh đang chọn nằm ở `?project=<id>` (mặc định kênh đầu tiên). Giao diện cũ vẫn mở được
//! từng màn hình qua nút "Mở giao diện cũ đầy đủ" ở đầu trang.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;
use web_sys::HtmlSelectElement;
use yew::prelude::*;
use yew_router::prelude::{use_navigator, Navigator};

use crate::api::{patch_json, post_empty_json, post_json, use_query_param, use_resource};
use crate::components::app_shell::AppLink;
use crate::components::ui::noir::{
    status_label, Chip, EmptyNote, ErrorNote, LoadingNote, PageHead, StatusChip,
};
use crate::format::{format_vn_int, stamp};
use crate::routes::Route;
use crate::types::{
    AnalyticsCheckpoint, AnalyticsLearning, AnalyticsPackagingReview, AnalyticsPayload,
    BibleArtDirection, BibleEnvironments, BiblePayload, Character, ControlPayload, EpisodeBrief,
    LibraryPayload, Project,
};
use crate::views::overview::{
    ddmm_local, hhmm_local, local_offset_minutes, parse_iso_epoch_secs, short_id,
};

const REL_LIMIT: usize = 8;
const ENV_PER_KIND: usize = 4;
const EP_PREVIEW_LIMIT: usize = 5;
const LEARN_PREVIEW_LIMIT: usize = 8;
const CP_PREVIEW_LIMIT: usize = 6;
const DECISION_LIMIT: usize = 5;
const LORE_MAX_CHARS: usize = 20_000;

// ── pure helpers (unit-tested on host) ──────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Bible,
    Library,
    Analytics,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Bible, Tab::Library, Tab::Analytics];

    fn from_param(raw: &str) -> Tab {
        match raw.trim().to_ascii_lowercase().as_str() {
            "library" => Tab::Library,
            "analytics" => Tab::Analytics,
            _ => Tab::Bible,
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Tab::Bible => "bible",
            Tab::Library => "library",
            Tab::Analytics => "analytics",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tab::Bible => "Bible",
            Tab::Library => "Thư viện",
            Tab::Analytics => "Phân tích",
        }
    }

    fn href(self, project: &str) -> String {
        channel_href(self, project)
    }
}

fn encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn channel_href(tab: Tab, project: &str) -> String {
    let mut href = format!("/channel?tab={}", tab.slug());
    let project = project.trim();
    if !project.is_empty() {
        href.push_str("&project=");
        href.push_str(&encode_component(project));
    }
    href
}

fn resolve_project<'a>(projects: &'a [Project], wanted: &str) -> Option<&'a Project> {
    let wanted = wanted.trim();
    if !wanted.is_empty() {
        if let Some(found) = projects.iter().find(|p| p.id == wanted) {
            return Some(found);
        }
    }
    projects.first()
}

fn truncate_chars(raw: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max).collect();
    let cut = out.trim_end().to_string();
    out = cut;
    out.push('…');
    out
}

fn humanize_key(raw: &str) -> String {
    raw.trim().replace('_', " ")
}

/// Bỏ các nhãn quyết định nội bộ dạng "(D-127)" khỏi mô tả do API trả về.
fn strip_decision_refs(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find("(D-") {
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        match after.find(')') {
            Some(close) => {
                rest = &after[close + 1..];
                if out.ends_with(' ') {
                    out.pop();
                }
                rest = rest.trim_start_matches(' ');
            }
            None => break,
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

fn date_cell(raw: &str, off: i64) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return "—".to_string();
    }
    match parse_iso_epoch_secs(raw) {
        Some(epoch) => ddmm_local(epoch, off),
        None => raw.chars().take(10).collect(),
    }
}

fn when_cell(raw: &str, off: i64) -> String {
    match parse_iso_epoch_secs(raw.trim()) {
        Some(epoch) => format!("{} {}", ddmm_local(epoch, off), hhmm_local(epoch, off)),
        None => String::new(),
    }
}

fn publish_cell(raw: Option<&str>, off: i64) -> String {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "—".to_string();
    };
    let when = when_cell(raw, off);
    if when.is_empty() {
        raw.chars().take(16).collect()
    } else {
        when
    }
}

/// FIX-05: block-level markdown subset cho lore kênh (heading, đoạn, list, quote, bảng pipe).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LoreBlock {
    Heading { level: u8, text: String },
    Para(String),
    Bullet(Vec<String>),
    Numbered(Vec<String>),
    Quote(Vec<String>),
    Table(Vec<Vec<String>>),
}

fn split_table_row(line: &str) -> Vec<String> {
    let s = line.trim();
    let s = s.strip_prefix('|').unwrap_or(s);
    let s = s.strip_suffix('|').unwrap_or(s);
    s.split('|').map(|c| c.trim().to_string()).collect()
}

fn is_table_sep(line: &str) -> bool {
    let cells = split_table_row(line);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let t = c.trim();
            !t.is_empty() && t.contains('-') && t.chars().all(|ch| matches!(ch, '-' | ':'))
        })
}

fn heading_of(line: &str) -> Option<(u8, String)> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = line[hashes..].trim();
    if rest.is_empty() && line.len() == hashes {
        return None;
    }
    // Yêu cầu dấu cách sau `#` để `#tag` không bị coi là heading.
    if !line[hashes..].starts_with(' ') {
        return None;
    }
    Some((hashes as u8, rest.trim_end_matches('#').trim().to_string()))
}

fn numbered_item(line: &str) -> Option<String> {
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let rest = &line[digits..];
    let item = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") "))?;
    Some(item.trim().to_string())
}

fn bullet_item(line: &str) -> Option<String> {
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(marker) {
            return Some(rest.trim().to_string());
        }
    }
    None
}

fn starts_block(line: &str) -> bool {
    heading_of(line).is_some()
        || line.starts_with('>')
        || bullet_item(line).is_some()
        || numbered_item(line).is_some()
        || line.trim_start().starts_with('|')
}

/// FIX-05: parse markdown thô của lore thành các block sạch để render HTML.
pub(crate) fn parse_lore_blocks(text: &str) -> Vec<LoreBlock> {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if line.is_empty() {
            i += 1;
            continue;
        }
        if let Some((level, heading)) = heading_of(line) {
            blocks.push(LoreBlock::Heading { level, text: heading });
            i += 1;
            continue;
        }
        // Bảng pipe: dòng hiện tại + dòng kế là separator `|---|`.
        if line.contains('|') && i + 1 < lines.len() && is_table_sep(lines[i + 1].trim()) {
            let mut rows = vec![split_table_row(line)];
            i += 2;
            while i < lines.len() {
                let row = lines[i].trim();
                if row.is_empty() || !row.contains('|') {
                    break;
                }
                rows.push(split_table_row(row));
                i += 1;
            }
            blocks.push(LoreBlock::Table(rows));
            continue;
        }
        if line.starts_with('>') {
            let mut quote = Vec::new();
            while i < lines.len() {
                let row = lines[i].trim();
                let Some(rest) = row.strip_prefix('>') else { break };
                let rest = rest.strip_prefix(' ').unwrap_or(rest).trim();
                if !rest.is_empty() {
                    quote.push(rest.to_string());
                }
                i += 1;
            }
            if !quote.is_empty() {
                blocks.push(LoreBlock::Quote(quote));
            }
            continue;
        }
        if bullet_item(line).is_some() {
            let mut items = Vec::new();
            while i < lines.len() {
                let Some(item) = bullet_item(lines[i].trim()) else { break };
                if !item.is_empty() {
                    items.push(item);
                }
                i += 1;
            }
            blocks.push(LoreBlock::Bullet(items));
            continue;
        }
        if numbered_item(line).is_some() {
            let mut items = Vec::new();
            while i < lines.len() {
                let Some(item) = numbered_item(lines[i].trim()) else { break };
                if !item.is_empty() {
                    items.push(item);
                }
                i += 1;
            }
            blocks.push(LoreBlock::Numbered(items));
            continue;
        }
        // Đoạn văn: gom các dòng liền nhau tới dòng trống / block mới.
        let mut para = line.to_string();
        i += 1;
        while i < lines.len() {
            let next = lines[i].trim();
            if next.is_empty() || starts_block(next) {
                break;
            }
            para.push(' ');
            para.push_str(next);
            i += 1;
        }
        blocks.push(LoreBlock::Para(para));
    }
    blocks
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum InlineSeg {
    Text(String),
    Bold(String),
    Italic(String),
    Code(String),
}

fn find_closing(bytes: &[u8], from: usize, marker: &[u8]) -> Option<usize> {
    if marker.len() == 1 {
        (from..bytes.len()).find(|&j| bytes[j] == marker[0] && bytes.get(j + 1) != Some(&marker[0]))
    } else {
        bytes
            .windows(marker.len())
            .enumerate()
            .skip(from)
            .find(|(_, w)| *w == marker)
            .map(|(idx, _)| idx)
    }
}

/// Inline markdown cơ bản: `**bold**`/`__bold__`, `*italic*`/`_italic_`, `` `code` ``.
pub(crate) fn inline_segments(text: &str) -> Vec<InlineSeg> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut plain_start = 0usize;
    let mut i = 0usize;
    let push_text = |out: &mut Vec<InlineSeg>, from: usize, to: usize| {
        if to > from {
            out.push(InlineSeg::Text(text[from..to].to_string()));
        }
    };
    while i < bytes.len() {
        let b = bytes[i];
        let (marker, kind): (&[u8], u8) = if b == b'*' && bytes.get(i + 1) == Some(&b'*') {
            (b"**", 1)
        } else if b == b'_' && bytes.get(i + 1) == Some(&b'_') {
            (b"__", 1)
        } else if b == b'`' {
            (b"`", 3)
        } else if b == b'*' || b == b'_' {
            // `_` giữa chữ (snake_case) không phải italic.
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let next_ok = bytes.get(i + 1).is_some_and(|c| !c.is_ascii_whitespace());
            if b == b'_' && (!prev_ok || !next_ok) {
                i += 1;
                continue;
            }
            if !next_ok {
                i += 1;
                continue;
            }
            (if b == b'*' { b"*" } else { b"_" }, 2)
        } else {
            i += 1;
            continue;
        };
        let content_start = i + marker.len();
        let Some(close) = find_closing(bytes, content_start, marker) else {
            i += marker.len();
            continue;
        };
        if close == content_start {
            i = close + marker.len();
            continue;
        }
        // Với `_italic_` yêu cầu ký tự sau marker đóng không phải chữ/số.
        if marker == b"_" && bytes.get(close + 1).is_some_and(|c| c.is_ascii_alphanumeric()) {
            i += 1;
            continue;
        }
        if close < bytes.len() {
            let content = &text[content_start..close];
            push_text(&mut out, plain_start, i);
            match kind {
                1 => out.push(InlineSeg::Bold(content.to_string())),
                2 => out.push(InlineSeg::Italic(content.to_string())),
                _ => out.push(InlineSeg::Code(content.to_string())),
            }
            plain_start = close + marker.len();
            i = plain_start;
        } else {
            i += 1;
        }
    }
    push_text(&mut out, plain_start, bytes.len());
    out
}

fn render_inline(text: &str) -> Html {
    html! {
        { for inline_segments(text).into_iter().map(|seg| match seg {
            InlineSeg::Text(t) => html! { <>{ t }</> },
            InlineSeg::Bold(t) => html! { <strong>{ t }</strong> },
            InlineSeg::Italic(t) => html! { <em>{ t }</em> },
            InlineSeg::Code(t) => html! { <code class="ns-lore-code">{ t }</code> },
        })}
    }
}

/// FIX-05: render lore markdown thành HTML Yew sạch (không còn `#`, `**`, `|---|` thô).
fn render_lore(text: &str) -> Html {
    html! {
        <div class="ns-lore ns-lore-md">
            { for parse_lore_blocks(text).into_iter().map(|block| match block {
                LoreBlock::Heading { level, text } => match level {
                    1 => html! { <h2 class="ns-lore-h ns-lore-h1">{ render_inline(&text) }</h2> },
                    2 => html! { <h3 class="ns-lore-h ns-lore-h2">{ render_inline(&text) }</h3> },
                    _ => html! { <h4 class="ns-lore-h ns-lore-h3">{ render_inline(&text) }</h4> },
                },
                LoreBlock::Para(text) => html! { <p class="ns-lore-p">{ render_inline(&text) }</p> },
                LoreBlock::Bullet(items) => html! {
                    <ul class="ns-lore-list">
                        { for items.iter().map(|it| html! { <li>{ render_inline(it) }</li> }) }
                    </ul>
                },
                LoreBlock::Numbered(items) => html! {
                    <ol class="ns-lore-list">
                        { for items.iter().map(|it| html! { <li>{ render_inline(it) }</li> }) }
                    </ol>
                },
                LoreBlock::Quote(lines) => html! {
                    <blockquote class="ns-lore-quote">
                        { for lines.iter().map(|l| html! { <p>{ render_inline(l) }</p> }) }
                    </blockquote>
                },
                LoreBlock::Table(rows) => html! {
                    <div class="ns-lore-table-wrap">
                        <table class="ns-table ns-lore-table">
                            { if let Some((head, body)) = rows.split_first() {
                                html! {
                                    <>
                                        <thead>
                                            <tr>
                                                { for head.iter().map(|c| html! { <th>{ render_inline(c) }</th> }) }
                                            </tr>
                                        </thead>
                                        <tbody>
                                            { for body.iter().map(|row| html! {
                                                <tr>
                                                    { for row.iter().map(|c| html! { <td>{ render_inline(c) }</td> }) }
                                                </tr>
                                            }) }
                                        </tbody>
                                    </>
                                }
                            } else {
                                html! {}
                            }}
                        </table>
                    </div>
                },
            })}
        </div>
    }
}

fn lore_source(d: &BiblePayload) -> (&str, &'static str) {
    let brand = d.project.brand_bible.trim();
    if !brand.is_empty() {
        return (brand, "brand_bible");
    }
    let desc = d.project.description.trim();
    if !desc.is_empty() {
        return (desc, "description");
    }
    ("", "brand_bible")
}

fn lore_source_label(src: &str) -> &'static str {
    if src == "description" {
        "Mô tả kênh"
    } else {
        "Lore kênh"
    }
}

/// FIX-17: chỉ tên thư mục cuối để không hiện đường dẫn tuyệt đối bị cắt.
pub(crate) fn last_path_segment(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_string()
}

fn initial_of(name: &str) -> String {
    match name.trim().chars().find(|c| c.is_alphanumeric()) {
        Some(c) => c.to_uppercase().to_string(),
        None => "?".to_string(),
    }
}

fn ava_variant(index: usize) -> &'static str {
    match index % 4 {
        1 => "ns-v2",
        2 => "ns-v3",
        3 => "ns-v4",
        _ => "",
    }
}

fn frame_tone(index: usize) -> &'static str {
    match index % 4 {
        1 => "ns-f2",
        2 => "ns-f3",
        3 => "ns-f5",
        _ => "",
    }
}

fn role_label(ch: &Character) -> String {
    if ch.is_protagonist {
        return "Nhân vật chính".to_string();
    }
    if ch.is_primary_antagonist {
        return "Phản diện".to_string();
    }
    match ch.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(role) => humanize_key(role),
        None => "Phụ".to_string(),
    }
}

fn asset_tiles(env: &BibleEnvironments, per_kind: usize) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (kind, list) in [("bg", env.locations.as_ref()), ("prop", env.props.as_ref())] {
        let Some(items) = list else { continue };
        for asset in items.iter().take(per_kind) {
            out.push((
                format!("{kind} · {}", asset.name.trim()),
                asset.image_url.trim().to_string(),
            ));
        }
    }
    out
}

/// Đọc bảng màu từ `art_direction.thumbnail_style.palette` (mảng màu hoặc {name, hex}).
fn palette_swatches(art: &BibleArtDirection) -> Vec<(String, String)> {
    let Some(style) = art.thumbnail_style.as_ref() else {
        return Vec::new();
    };
    let Some(items) = style.get("palette").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        match item {
            Value::String(raw) => {
                if let Some((name, color)) = raw.split_once(':') {
                    let (name, color) = (name.trim(), color.trim());
                    if !color.is_empty() {
                        let label = if name.is_empty() { color } else { name };
                        out.push((label.to_string(), color.to_string()));
                    }
                } else {
                    let color = raw.trim();
                    if color.starts_with('#') {
                        out.push((color.to_string(), color.to_string()));
                    }
                }
            }
            Value::Object(map) => {
                let color = map
                    .get("hex")
                    .or_else(|| map.get("color"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(color) = color {
                    let name = map
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(color);
                    out.push((name.to_string(), color.to_string()));
                }
            }
            _ => {}
        }
    }
    out
}

fn format_speed(speed: f64) -> String {
    if (speed.fract()).abs() < 1e-9 {
        format!("{speed:.1}")
    } else {
        format!("{speed:.2}")
    }
}

fn compact_views(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.2}B", n as f64 / 1_000_000_000.0)
    } else if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn compact_count(value: Option<u64>) -> String {
    match value.filter(|&n| n > 0) {
        Some(n) => compact_views(n),
        None => "—".to_string(),
    }
}

fn format_size_mb(mb: Option<f64>) -> String {
    let Some(mb) = mb.filter(|v| v.is_finite() && *v >= 0.0) else {
        return "—".to_string();
    };
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{mb:.1} MB")
    }
}

fn format_duration(secs: Option<f64>) -> Option<String> {
    let total = secs.filter(|v| v.is_finite() && *v > 0.0)?.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    Some(if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    })
}

fn media_meta_label(scene_count: Option<u64>, duration_seconds: Option<f64>) -> String {
    let mut parts = Vec::new();
    if let Some(n) = scene_count.filter(|&n| n > 0) {
        parts.push(format!("{} scene", format_vn_int(n as usize)));
    }
    if let Some(duration) = format_duration(duration_seconds) {
        parts.push(duration);
    }
    if parts.is_empty() {
        "—".to_string()
    } else {
        parts.join(" · ")
    }
}

fn episodes_for_project<'a>(
    episodes: &'a [EpisodeBrief],
    project_id: &str,
    limit: usize,
) -> Vec<&'a EpisodeBrief> {
    let mut matched: Vec<&EpisodeBrief> = episodes
        .iter()
        .filter(|e| e.project_id == project_id)
        .collect();
    matched.sort_by(|a, b| {
        let ka = parse_iso_epoch_secs(&a.updated_at).unwrap_or(i64::MIN);
        let kb = parse_iso_epoch_secs(&b.updated_at).unwrap_or(i64::MIN);
        kb.cmp(&ka)
    });
    matched.truncate(limit);
    matched
}

fn youtube_mode_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Chưa rõ".to_string();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "manual approval required" | "manual" => "Duyệt thủ công".to_string(),
        "auto" | "auto publish" | "automatic" => "Tự động đăng".to_string(),
        "semi_auto" | "semi-auto" | "semi auto" => "Bán tự động".to_string(),
        _ => "Chưa rõ".to_string(),
    }
}

fn privacy_display(raw: &str) -> (String, &'static str) {
    match raw.trim().to_ascii_lowercase().as_str() {
        "public" => ("Công khai".to_string(), "sage"),
        "private" => ("Riêng tư".to_string(), "muted"),
        "unlisted" => ("Không công khai".to_string(), "gold"),
        "" => ("—".to_string(), "muted"),
        _ => ("Chưa rõ".to_string(), "muted"),
    }
}

fn variants_label(thumbnail: Option<&str>, title: Option<&str>) -> String {
    let thumb = thumbnail
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_uppercase);
    let title = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_uppercase);
    match (thumb, title) {
        (None, None) => "—".to_string(),
        (Some(t), None) => format!("Ảnh {t}"),
        (None, Some(t)) => format!("Tiêu đề {t}"),
        (Some(a), Some(b)) if a == b => format!("Biến {a}"),
        (Some(a), Some(b)) => format!("Ảnh {a} · Tiêu đề {b}"),
    }
}

/// Chuẩn hoá khoá: lowercase, `_`/`-` → cách, gộp khoảng trắng (để "weak response" == "weak_response").
pub(crate) fn key_norm(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .replace(['_', '-'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn category_label(raw: &str) -> String {
    match key_norm(raw).as_str() {
        "" | "general" => "Chung".to_string(),
        "cadence" => "Nhịp đăng".to_string(),
        "content strategy" => "Chiến lược nội dung".to_string(),
        "packaging" => "Đóng gói".to_string(),
        "retention" => "Giữ chân".to_string(),
        "needs hook fix" | "needs hook repair" => "Cần sửa mở đầu".to_string(),
        "low distribution" => "Phân phối thấp".to_string(),
        "weak response" => "Phản hồi yếu".to_string(),
        _ => "Khác".to_string(),
    }
}

fn category_tone(raw: &str) -> &'static str {
    match key_norm(raw).as_str() {
        "cadence" => "steel",
        "content strategy" => "violet",
        "packaging" => "gold",
        "retention" => "sage",
        "needs hook fix" | "needs hook repair" | "low distribution" | "weak response" => "ember",
        _ => "muted",
    }
}

pub(crate) fn verdict_display(raw: &str) -> (String, &'static str) {
    match key_norm(raw).as_str() {
        "pass" | "passed" | "ok" | "approved" | "approve" => ("Đạt".to_string(), "sage"),
        "warn" | "warning" | "needs work" | "revise" => ("Cần chỉnh".to_string(), "gold"),
        "fail" | "failed" | "reject" | "rejected" => ("Chưa đạt".to_string(), "ember"),
        "" => ("—".to_string(), "muted"),
        _ => ("Chưa rõ".to_string(), "muted"),
    }
}

pub(crate) fn decision_type_label(raw: &str) -> String {
    match key_norm(raw).as_str() {
        "" => "Quyết định".to_string(),
        "strategy update" => "Cập nhật chiến lược".to_string(),
        "packaging update" => "Cập nhật đóng gói".to_string(),
        "retention directive" => "Điều chỉnh giữ chân".to_string(),
        _ => "Quyết định khác".to_string(),
    }
}

/// FIX-06: lý do tiếng Anh dạng thao tác cấu hình → "Nguồn: thao tác cấu hình" (raw trong `<details>`).
/// Text khác giữ nguyên văn nhưng gắn nhãn "Ghi chú".
pub(crate) fn rationale_display(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("operator updated studio configuration")
        || lower.contains("updated studio configuration")
    {
        return ("Nguồn: thao tác cấu hình".to_string(), Some(trimmed.to_string()));
    }
    (format!("Ghi chú: {}", truncate_chars(trimmed, 180)), None)
}

/// FIX-06: tên chỉ số kỹ thuật của YouTube Analytics → tiếng Việt trên mặt tiền.
pub(crate) fn humanize_retention_detail(raw: &str) -> String {
    raw.replace("audienceWatchRatio", "tỷ lệ xem trung bình mỗi khán giả")
        .replace(" sau ~24h Public", " sau ~24h công khai")
}

fn state_label(raw: &str) -> (String, &'static str) {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" => ("—".to_string(), "muted"),
        "ok" | "active" | "healthy" => ("Ổn".to_string(), "sage"),
        "monitoring" => ("Đang theo dõi".to_string(), "steel"),
        "partial" | "pending" | "waiting" => ("Đang chờ".to_string(), "gold"),
        "error" | "failed" | "unavailable" => ("Lỗi".to_string(), "ember"),
        _ => ("Chưa rõ".to_string(), "muted"),
    }
}

pub(crate) fn health_display(health: Option<&str>) -> (String, &'static str) {
    let Some(raw) = health.map(str::trim).filter(|s| !s.is_empty()) else {
        return ("—".to_string(), "muted");
    };
    match key_norm(raw).as_str() {
        "monitoring" => ("Đang theo dõi".to_string(), "steel"),
        "low distribution" => ("Phân phối thấp".to_string(), "gold"),
        "needs hook fix" | "needs hook repair" => ("Cần sửa mở đầu".to_string(), "ember"),
        "weak response" => ("Phản hồi yếu".to_string(), "ember"),
        "healthy" | "good" | "ok" | "strong" => ("Tốt".to_string(), "sage"),
        "critical" | "bad" | "poor" | "fail" | "failed" => ("Kém".to_string(), "ember"),
        "pass" | "passed" | "approve" | "approved" => ("Đạt".to_string(), "sage"),
        _ => ("Chưa rõ".to_string(), "muted"),
    }
}

/// FIX-06: gom nhãn kỹ thuật của checkpoint thành câu tiếng Việt ngắn.
pub(crate) fn recommended_action_label(raw: &str) -> String {
    match key_norm(raw).as_str() {
        "" => String::new(),
        "continue monitoring next checkpoint" => "Tiếp tục theo dõi ở checkpoint sau".to_string(),
        "refresh packaging and topic seo" => "Làm mới đóng gói & SEO chủ đề".to_string(),
        "audit opening hook 30s" => "Rà soát 30 giây mở đầu".to_string(),
        "rework thumbnail contrast, title hook & seo keywords" => {
            "Làm lại tương phản thumbnail, tiêu đề & từ khoá SEO".to_string()
        }
        other => format!("Hành động: {}", truncate_chars(other, 120)),
    }
}

/// FIX-06: learning_summary tiếng Anh của checkpoint → câu tiếng Việt (khớp mẫu, không bịa số liệu).
pub(crate) fn learning_summary_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("collected baseline metrics") {
        return "Đã thu chỉ số nền; đánh giá lại ở checkpoint sau.".to_string();
    }
    if lower.contains("video stalled") {
        return "Video chững lại — làm lại tương phản thumbnail, tiêu đề & từ khoá SEO.".to_string();
    }
    if lower.contains("severe early drop-off") {
        return "Rớt người xem sớm — siết lại 30 giây mở đầu & nhịp hình ảnh.".to_string();
    }
    // Đã là tiếng Việt (có dấu) → giữ nguyên; tiếng Anh lạ → nhãn chung.
    if trimmed.chars().any(|c| !c.is_ascii()) {
        truncate_chars(trimmed, 180)
    } else {
        "Đã ghi nhận chẩn đoán — xem chi tiết kỹ thuật.".to_string()
    }
}

/// FIX-18: gom bài học trùng category + gần nội dung (bỏ khác biệt số liệu/dấu câu) thành 1 dòng.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LessonGroup<'a> {
    pub item: &'a AnalyticsLearning,
    pub count: usize,
    pub key: String,
}

fn lesson_key(category: &str, lesson: &str) -> String {
    let cat = key_norm(category);
    let text: String = lesson
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphabetic())
        .collect();
    format!("{cat}\u{1}{text}")
}

pub(crate) fn group_learnings<'a>(sorted: &[&'a AnalyticsLearning]) -> Vec<LessonGroup<'a>> {
    let mut out: Vec<LessonGroup<'a>> = Vec::new();
    for item in sorted {
        let key = lesson_key(&item.category, &item.lesson);
        if let Some(group) = out.iter_mut().find(|g| g.key == key) {
            group.count += 1;
        } else {
            out.push(LessonGroup { item, count: 1, key });
        }
    }
    out
}

fn checkpoint_hours_label(hours: f64) -> String {
    if !hours.is_finite() {
        return "—".to_string();
    }
    if (hours.fract()).abs() < 1e-9 {
        format!("{}h", hours as i64)
    } else {
        format!("{hours:.1}h")
    }
}

fn metric_u64(metrics: &HashMap<String, Value>, key: &str) -> Option<u64> {
    let value = metrics.get(key)?;
    value
        .as_u64()
        .or_else(|| value.as_f64().filter(|v| v.is_finite() && *v >= 0.0).map(|v| v.round() as u64))
}

fn metric_f64(metrics: &HashMap<String, Value>, key: &str) -> Option<f64> {
    metrics.get(key).and_then(Value::as_f64).filter(|v| v.is_finite())
}

fn checkpoint_metrics_label(metrics: &HashMap<String, Value>) -> String {
    let views = metric_u64(metrics, "views")
        .or_else(|| metric_u64(metrics, "analytics_views"))
        .unwrap_or(0);
    let ctr = metric_f64(metrics, "ctr_pct")
        .map(|v| format!("{v:.1}%"))
        .unwrap_or_else(|| "—".to_string());
    let retention = metric_f64(metrics, "avg_view_pct")
        .map(|v| format!("{v:.1}%"))
        .unwrap_or_else(|| "—".to_string());
    format!("{} view · CTR {} · giữ {}", compact_views(views), ctr, retention)
}

fn production_mode_label(mode: &str) -> String {
    match mode.trim().to_ascii_lowercase().as_str() {
        "flow" => "Mode A · Flow".to_string(),
        "code" => "Mode B · Code".to_string(),
        "gemini" => "Gemini".to_string(),
        "" => "—".to_string(),
        _ => "Mode khác".to_string(),
    }
}

fn strategy_rows(strategy: &Option<HashMap<String, Value>>) -> Vec<(String, String)> {
    let Some(outer) = strategy else {
        return Vec::new();
    };
    let Some(inner) = outer.get("strategy").filter(|v| v.is_object()) else {
        return Vec::new();
    };
    let text_of = |key: &str| {
        inner
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let mut rows = Vec::new();
    if let Some(mode) = text_of("default_production_mode") {
        rows.push(("Chế độ mặc định".to_string(), production_mode_label(mode)));
    }
    if let Some(model) = text_of("mode_a_image_model") {
        rows.push(("Model ảnh Mode A".to_string(), model.to_string()));
    }
    if let Some(model) = text_of("mode_a_video_model") {
        rows.push(("Model video Mode A".to_string(), model.to_string()));
    }
    if let Some(duration) = inner.get("mode_a_video_duration").and_then(Value::as_u64) {
        rows.push(("Thời lượng video Mode A".to_string(), format!("{duration} giây")));
    }
    if let Some(volume) = inner.get("bgm_volume").and_then(Value::as_f64) {
        rows.push(("Âm lượng nhạc nền".to_string(), format!("{volume:.2}")));
    }
    rows
}

// ── UI state bundles ────────────────────────────────────────────────────────

#[derive(Clone)]
struct BibleCtx {
    editing: UseStateHandle<bool>,
    draft: UseStateHandle<String>,
    saving: UseStateHandle<bool>,
    err: UseStateHandle<String>,
    on_edit: Callback<MouseEvent>,
    on_cancel: Callback<MouseEvent>,
    on_save: Callback<MouseEvent>,
}

#[derive(Clone)]
struct AnalyticsCtx {
    err: UseStateHandle<String>,
    wd_busy: UseStateHandle<bool>,
    bm_busy: UseStateHandle<bool>,
    on_watchdog: Callback<MouseEvent>,
    on_benchmarks: Callback<MouseEvent>,
    learning_cat: UseStateHandle<String>,
    learning_text: UseStateHandle<String>,
    learning_busy: UseStateHandle<bool>,
    learning_err: UseStateHandle<String>,
    on_add_learning: Callback<MouseEvent>,
    cp_all: UseStateHandle<bool>,
    learn_all: UseStateHandle<bool>,
}

#[derive(Serialize)]
struct PatchLoreBody<'a> {
    brand_bible: &'a str,
}

#[derive(Serialize)]
struct AddLearningBody {
    category: String,
    lesson: String,
}

// ── component ───────────────────────────────────────────────────────────────

#[function_component(ChannelView)]
pub fn channel_view() -> Html {
    let navigator = use_navigator();
    let q_tab = use_query_param("tab");
    let q_project = use_query_param("project");
    let tab = Tab::from_param(&q_tab);

    let projects = use_resource::<Vec<Project>>(Some("projects".to_string()), Some(60_000));
    let plist: &[Project] = projects.data.as_deref().unwrap_or(&[]);
    let active_project = resolve_project(plist, &q_project);
    let pid = active_project.map(|p| p.id.clone()).unwrap_or_default();

    let bible = use_resource::<BiblePayload>(
        (tab == Tab::Bible && !pid.is_empty()).then(|| format!("projects/{pid}/bible")),
        Some(30_000),
    );
    let library = use_resource::<LibraryPayload>(
        (tab == Tab::Library).then(|| "library".to_string()),
        Some(30_000),
    );
    let analytics = use_resource::<AnalyticsPayload>(
        (tab == Tab::Analytics).then(|| "analytics".to_string()),
        Some(60_000),
    );
    let control = use_resource::<ControlPayload>(
        (tab == Tab::Bible).then(|| "control".to_string()),
        Some(60_000),
    );

    // Bible: lore editor state.
    let lore_editing = use_state(|| false);
    let lore_draft = use_state(String::new);
    let lore_saving = use_state(|| false);
    let lore_error = use_state(String::new);
    let notice = use_state(String::new);

    // Analytics: action + form state.
    let wd_busy = use_state(|| false);
    let bm_busy = use_state(|| false);
    let an_error = use_state(String::new);
    let learning_cat = use_state(|| "general".to_string());
    let learning_text = use_state(String::new);
    let learning_busy = use_state(|| false);
    let learning_err = use_state(String::new);
    let cp_all = use_state(|| false);
    let learn_all = use_state(|| false);

    // Đổi tab hoặc đổi kênh: bỏ thông báo/lỗi cũ và đóng form sửa lore.
    {
        let notice = notice.clone();
        let an_error = an_error.clone();
        let learning_err = learning_err.clone();
        let lore_error = lore_error.clone();
        let lore_editing = lore_editing.clone();
        use_effect_with((tab, pid.clone()), move |_| {
            if !notice.is_empty() {
                notice.set(String::new());
            }
            if !an_error.is_empty() {
                an_error.set(String::new());
            }
            if !learning_err.is_empty() {
                learning_err.set(String::new());
            }
            if !lore_error.is_empty() {
                lore_error.set(String::new());
            }
            if *lore_editing {
                lore_editing.set(false);
            }
        });
    }

    let on_project_change = {
        let navigator = navigator.clone();
        Callback::from(move |e: Event| {
            let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() else {
                return;
            };
            let value = sel.value();
            if value.is_empty() {
                return;
            }
            if let Some(nav) = &navigator {
                let q: Vec<(&str, &str)> = vec![("tab", tab.slug()), ("project", value.as_str())];
                let _ = nav.push_with_query(&Route::Channel, &q);
            }
        })
    };

    // ── Bible callbacks ─────────────────────────────────────────────────────
    let current_lore = bible
        .data
        .as_ref()
        .map(|d| lore_source(d).0.to_string())
        .unwrap_or_default();

    let on_edit_lore = {
        let lore_editing = lore_editing.clone();
        let lore_draft = lore_draft.clone();
        let lore_error = lore_error.clone();
        let notice = notice.clone();
        let text = current_lore.clone();
        Callback::from(move |_: MouseEvent| {
            lore_draft.set(text.clone());
            lore_error.set(String::new());
            notice.set(String::new());
            lore_editing.set(true);
        })
    };
    let on_cancel_lore = {
        let lore_editing = lore_editing.clone();
        let lore_error = lore_error.clone();
        Callback::from(move |_: MouseEvent| {
            lore_editing.set(false);
            lore_error.set(String::new());
        })
    };
    let on_save_lore = {
        let lore_editing = lore_editing.clone();
        let lore_draft = lore_draft.clone();
        let lore_saving = lore_saving.clone();
        let lore_error = lore_error.clone();
        let notice = notice.clone();
        let refresh_bible = bible.refresh.clone();
        let pid = pid.clone();
        Callback::from(move |_: MouseEvent| {
            if *lore_saving {
                return;
            }
            if pid.is_empty() {
                lore_error.set("Chưa chọn kênh để lưu lore.".to_string());
                return;
            }
            let text = lore_draft.trim().to_string();
            if text.is_empty() {
                lore_error.set("Lore không được để trống.".to_string());
                return;
            }
            if text.chars().count() > LORE_MAX_CHARS {
                lore_error.set(format!("Lore tối đa {LORE_MAX_CHARS} ký tự."));
                return;
            }
            lore_saving.set(true);
            lore_error.set(String::new());
            let lore_editing = lore_editing.clone();
            let lore_saving = lore_saving.clone();
            let lore_error = lore_error.clone();
            let notice = notice.clone();
            let refresh_bible = refresh_bible.clone();
            let pid = pid.clone();
            spawn_local(async move {
                let body = PatchLoreBody {
                    brand_bible: &text,
                };
                match patch_json::<_, Value>(&format!("projects/{pid}/bible"), &body).await {
                    Ok(_) => {
                        lore_editing.set(false);
                        notice.set("Đã lưu lore kênh.".to_string());
                        refresh_bible.emit(());
                    }
                    Err(msg) => lore_error.set(if msg.is_empty() {
                        "Không lưu được lore kênh.".to_string()
                    } else {
                        msg
                    }),
                }
                lore_saving.set(false);
            });
        })
    };

    // ── Analytics callbacks ─────────────────────────────────────────────────
    let on_watchdog = {
        let wd_busy = wd_busy.clone();
        let an_error = an_error.clone();
        let notice = notice.clone();
        let refresh = analytics.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if *wd_busy {
                return;
            }
            wd_busy.set(true);
            an_error.set(String::new());
            notice.set(String::new());
            let wd_busy = wd_busy.clone();
            let an_error = an_error.clone();
            let notice = notice.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match post_json::<_, Value>("analytics/watchdog/run", &json!({})).await {
                    Ok(_) => {
                        notice.set("Đã chạy canh gác tự động.".to_string());
                        refresh.emit(());
                    }
                    Err(msg) => an_error.set(if msg.is_empty() {
                        "Không chạy được canh gác tự động.".to_string()
                    } else {
                        msg
                    }),
                }
                wd_busy.set(false);
            });
        })
    };
    let on_benchmarks = {
        let bm_busy = bm_busy.clone();
        let an_error = an_error.clone();
        let notice = notice.clone();
        let refresh = analytics.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if *bm_busy {
                return;
            }
            bm_busy.set(true);
            an_error.set(String::new());
            notice.set(String::new());
            let bm_busy = bm_busy.clone();
            let an_error = an_error.clone();
            let notice = notice.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match post_empty_json::<Value>("analytics/benchmarks/refresh").await {
                    Ok(_) => {
                        notice.set("Đã làm mới kênh tham chiếu.".to_string());
                        refresh.emit(());
                    }
                    Err(msg) => an_error.set(if msg.is_empty() {
                        "Không làm mới được kênh tham chiếu.".to_string()
                    } else {
                        msg
                    }),
                }
                bm_busy.set(false);
            });
        })
    };
    let on_add_learning = {
        let learning_cat = learning_cat.clone();
        let learning_text = learning_text.clone();
        let learning_busy = learning_busy.clone();
        let learning_err = learning_err.clone();
        let notice = notice.clone();
        let refresh = analytics.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if *learning_busy {
                return;
            }
            let lesson = learning_text.trim().to_string();
            if lesson.is_empty() {
                learning_err.set("Nhập nội dung bài học trước khi lưu.".to_string());
                return;
            }
            let category = {
                let raw = learning_cat.trim();
                if raw.is_empty() {
                    "general".to_string()
                } else {
                    raw.to_string()
                }
            };
            learning_busy.set(true);
            learning_err.set(String::new());
            notice.set(String::new());
            let learning_busy = learning_busy.clone();
            let learning_err = learning_err.clone();
            let learning_text = learning_text.clone();
            let notice = notice.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let body = AddLearningBody { category, lesson };
                match post_json::<_, Value>("analytics/learnings", &body).await {
                    Ok(_) => {
                        learning_text.set(String::new());
                        notice.set("Đã thêm bài học.".to_string());
                        refresh.emit(());
                    }
                    Err(msg) => learning_err.set(if msg.is_empty() {
                        "Không lưu được bài học.".to_string()
                    } else {
                        msg
                    }),
                }
                learning_busy.set(false);
            });
        })
    };

    let off = local_offset_minutes();

    let head_title = active_project
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "Kênh".to_string());
    let head_sub = active_project
        .map(|p| truncate_chars(&p.description, 140))
        .filter(|s| !s.is_empty());

    let head = html! {
        <PageHead
            eyebrow={Some(AttrValue::from("Kênh"))}
            title={AttrValue::from(head_title)}
            sub={head_sub.map(AttrValue::from)}
        >
            { if !plist.is_empty() {
                html! {
                    <select
                        class="ns-p-select"
                        aria-label="Chọn kênh"
                        value={pid.clone()}
                        onchange={on_project_change}
                    >
                        { for plist.iter().map(|p| html! {
                            <option key={p.id.clone()} value={p.id.clone()} selected={p.id == pid}>
                                { &p.name }
                            </option>
                        })}
                    </select>
                }
            } else {
                html! {}
            }}
        </PageHead>
    };

    let lib_count = if tab == Tab::Library {
        library
            .data
            .as_ref()
            .and_then(|l| l.rendered_episodes.as_ref())
            .map(|v| v.len() as u64)
    } else {
        None
    };
    let tabs = html! {
        <>
            <div class="ns-wide-tabs" role="tablist" aria-label="Khu vực kênh">
                { for Tab::ALL.iter().map(|t| tab_link(
                    *t,
                    tab,
                    &pid,
                    if *t == Tab::Library { lib_count } else { None },
                    navigator.clone(),
                )) }
            </div>
            <span class="ns-swipe-hint" aria-hidden="true">{ "vuốt ngang →" }</span>
        </>
    };

    let mut errs: Vec<String> = Vec::new();
    if !projects.error.is_empty() {
        errs.push(projects.error.clone());
    }
    match tab {
        Tab::Bible => {
            if !bible.error.is_empty() {
                errs.push(bible.error.clone());
            }
            if !control.error.is_empty() {
                errs.push(control.error.clone());
            }
        }
        Tab::Library => {
            if !library.error.is_empty() {
                errs.push(library.error.clone());
            }
        }
        Tab::Analytics => {
            if !analytics.error.is_empty() {
                errs.push(analytics.error.clone());
            }
        }
    }

    let content = match tab {
        Tab::Bible => {
            if let Some(data) = bible.data.as_ref() {
                let ctx = BibleCtx {
                    editing: lore_editing.clone(),
                    draft: lore_draft.clone(),
                    saving: lore_saving.clone(),
                    err: lore_error.clone(),
                    on_edit: on_edit_lore.clone(),
                    on_cancel: on_cancel_lore.clone(),
                    on_save: on_save_lore.clone(),
                };
                let eps: &[EpisodeBrief] = control
                    .data
                    .as_ref()
                    .map(|c| c.episodes.as_slice())
                    .unwrap_or(&[]);
                render_bible(&pid, data, eps, control.loading, &ctx, off)
            } else if projects.loading || bible.loading || (!pid.is_empty() && bible.loading) {
                html! { <LoadingNote /> }
            } else if plist.is_empty() && projects.error.is_empty() {
                html! {
                    <EmptyNote
                        title="Chưa có kênh nào"
                        hint={Some(AttrValue::from("Thêm dự án trong Cài đặt để bắt đầu xây bible kênh."))}
                    />
                }
            } else {
                html! {}
            }
        }
        Tab::Library => {
            if let Some(data) = library.data.as_ref() {
                render_library(data, off)
            } else if library.loading {
                html! { <LoadingNote /> }
            } else if library.error.is_empty() {
                html! {
                    <EmptyNote
                        title="Thư viện trống"
                        hint={Some(AttrValue::from("Chưa có dữ liệu thư viện để hiển thị."))}
                    />
                }
            } else {
                html! {}
            }
        }
        Tab::Analytics => {
            if let Some(data) = analytics.data.as_ref() {
                let ctx = AnalyticsCtx {
                    err: an_error.clone(),
                    wd_busy: wd_busy.clone(),
                    bm_busy: bm_busy.clone(),
                    on_watchdog: on_watchdog.clone(),
                    on_benchmarks: on_benchmarks.clone(),
                    learning_cat: learning_cat.clone(),
                    learning_text: learning_text.clone(),
                    learning_busy: learning_busy.clone(),
                    learning_err: learning_err.clone(),
                    on_add_learning: on_add_learning.clone(),
                    cp_all: cp_all.clone(),
                    learn_all: learn_all.clone(),
                };
                render_analytics(data, &ctx, off)
            } else if analytics.loading {
                html! { <LoadingNote /> }
            } else if analytics.error.is_empty() {
                html! {
                    <EmptyNote
                        title="Chưa có dữ liệu phân tích"
                        hint={Some(AttrValue::from("Dữ liệu sẽ xuất hiện sau khi kênh đăng tập đầu tiên."))}
                    />
                }
            } else {
                html! {}
            }
        }
    };

    html! {
        <>
            { head }
            { for errs.iter().map(|e| html! { <ErrorNote message={AttrValue::from(e.clone())} /> }) }
            { tabs }
            { if !notice.is_empty() {
                html! { <p class="ns-notice" role="status">{ (*notice).clone() }</p> }
            } else {
                html! {}
            }}
            { content }
        </>
    }
}

fn tab_link(
    tab: Tab,
    active: Tab,
    project: &str,
    count: Option<u64>,
    navigator: Option<Navigator>,
) -> Html {
    let is_on = tab == active;
    let href = channel_href(tab, project);
    let onclick = {
        let project = project.to_string();
        let nav = navigator.clone();
        Callback::from(move |e: MouseEvent| {
            if e.button() != 0
                || e.meta_key()
                || e.ctrl_key()
                || e.shift_key()
                || e.alt_key()
            {
                return;
            }
            if let Some(nav) = &nav {
                e.prevent_default();
                let mut q: Vec<(&str, &str)> = vec![("tab", tab.slug())];
                let p = project.trim();
                if !p.is_empty() {
                    q.push(("project", p));
                }
                let _ = nav.push_with_query(&Route::Channel, &q);
            }
        })
    };
    html! {
        <a
            key={tab.slug()}
            href={href}
            class={classes!(is_on.then_some("ns-on"))}
            role="tab"
            aria-selected={is_on.to_string()}
            onclick={onclick}
        >
            { tab.label() }
            { if let Some(n) = count {
                html! { <small>{ n }</small> }
            } else {
                html! {}
            }}
        </a>
    }
}

// ── Bible tab ───────────────────────────────────────────────────────────────

fn render_bible(
    pid: &str,
    data: &BiblePayload,
    control_eps: &[EpisodeBrief],
    control_loading: bool,
    ctx: &BibleCtx,
    off: i64,
) -> Html {
    let (lore, lore_src) = lore_source(data);
    let editing = *ctx.editing;
    let on_lore_input = {
        let draft = ctx.draft.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(area) = e.target_dyn_into::<web_sys::HtmlTextAreaElement>() {
                draft.set(area.value());
            }
        })
    };

    let lore_card = html! {
        <section class="ns-card ns-card-pad">
            <div class="ns-section-head">
                <h3 class="ns-h2">{ "Lore kênh" }</h3>
                { if !editing {
                    html! {
                        <button type="button" class="ns-btn ns-ghost ns-sm" onclick={ctx.on_edit.clone()}>
                            { if lore.is_empty() { "Viết lore" } else { "Sửa lore" } }
                        </button>
                    }
                } else {
                    html! {}
                }}
            </div>
            { if editing {
                html! {
                    <div class="ns-lore-edit">
                        <textarea
                            class="ns-note-input ns-lore-input"
                            rows="14"
                            aria-label="Lore kênh"
                            placeholder="Mô tả kênh, phong cách kể, nhân vật trung tâm…"
                            spellcheck="false"
                            value={(*ctx.draft).clone()}
                            oninput={on_lore_input}
                        ></textarea>
                        <div class="ns-lore-edit-foot">
                            <span class="ns-edit-hint">
                                { format!("{} / {} ký tự", ctx.draft.chars().count(), LORE_MAX_CHARS) }
                            </span>
                            { if !ctx.err.is_empty() {
                                html! { <span class="ns-lore-err" role="alert">{ (*ctx.err).clone() }</span> }
                            } else {
                                html! {}
                            }}
                        </div>
                        <div class="ns-actions">
                            <button
                                type="button"
                                class="ns-btn ns-primary ns-sm"
                                disabled={*ctx.saving || ctx.draft.trim().is_empty()}
                                onclick={ctx.on_save.clone()}
                            >
                                { if *ctx.saving { "Đang lưu…" } else { "Lưu" } }
                            </button>
                            <button
                                type="button"
                                class="ns-btn ns-ghost ns-sm"
                                disabled={*ctx.saving}
                                onclick={ctx.on_cancel.clone()}
                            >
                                { "Huỷ" }
                            </button>
                        </div>
                    </div>
                }
            } else if lore.is_empty() {
                html! {
                    <p class="ns-note">{ "Chưa có lore cho kênh này. Bấm “Viết lore” để thêm." }</p>
                }
            } else {
                html! {
                    <>
                        { render_lore(lore) }
                        <div class="ns-hero-meta">
                            <span>{ "Cập nhật " }<b>{ stamp(Some(data.project.updated_at.as_str())) }</b></span>
                            <span>{ "Nguồn " }<b>{ lore_source_label(lore_src) }</b></span>
                        </div>
                    </>
                }
            }}
        </section>
    };

    let chars = &data.characters;
    let chars_section = if chars.is_empty() {
        html! {
            <EmptyNote
                title="Chưa có nhân vật"
                hint={Some(AttrValue::from("Thêm nhân vật trong giao diện bible cũ."))}
            />
        }
    } else {
        let roster_text = if data.roster.target_total > 0 {
            format!("{} / {} mục tiêu", data.roster.total, data.roster.target_total)
        } else {
            format!("{} nhân vật", data.roster.total.max(chars.len() as u64))
        };
        html! {
            <section>
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Nhân vật" }</h3>
                    <div class="ns-head-right">
                        <Chip tone="muted">{ roster_text }</Chip>
                    </div>
                </div>
                <div class="ns-chars">
                    { for chars.iter().enumerate().map(|(i, ch)| {
                        let excerpt = ch.profile.as_deref().map(|p| truncate_chars(p, 150)).unwrap_or_default();
                        html! {
                            <div class="ns-char" key={ch.id.clone()}>
                                <div class={classes!("ns-ava", (!ava_variant(i).is_empty()).then(|| ava_variant(i)))} aria-hidden="true">
                                    <span class="ns-ava-l">{ initial_of(&ch.name) }</span>
                                </div>
                                <div class="ns-char-body">
                                    <b>{ &ch.name }</b>
                                    <div class="ns-role">{ role_label(ch) }</div>
                                    { if !excerpt.is_empty() {
                                        html! { <p>{ excerpt }</p> }
                                    } else {
                                        html! {}
                                    }}
                                </div>
                            </div>
                        }
                    })}
                </div>
                { render_relationships(data.relationships.as_deref().unwrap_or(&[])) }
            </section>
        }
    };

    let env = data.environments.as_ref();
    let tiles = env.map(|e| asset_tiles(e, ENV_PER_KIND)).unwrap_or_default();
    let env_card = if tiles.is_empty() {
        html! {
            <EmptyNote
                title="Chưa có bối cảnh & đạo cụ"
                hint={Some(AttrValue::from("Ảnh nền và đạo cụ thật từ các tập đã dựng sẽ xuất hiện ở đây."))}
            />
        }
    } else {
        let loc_total = env.and_then(|e| e.locations.as_ref()).map(|v| v.len()).unwrap_or(0);
        let prop_total = env.and_then(|e| e.props.as_ref()).map(|v| v.len()).unwrap_or(0);
        let detail = env
            .and_then(|e| e.detail.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Bối cảnh & đạo cụ" }</h3>
                    <a href={Tab::Library.href(pid)} class="ns-link">{ "Tất cả trong thư viện →" }</a>
                </div>
                { if let Some(detail) = detail {
                    html! { <p class="ns-note">{ detail }</p> }
                } else {
                    html! {}
                }}
                <div class="ns-scene-grid ns-four">
                    { for tiles.iter().enumerate().map(|(i, (label, image))| html! {
                        <div
                            key={format!("{i}-{label}")}
                            class={classes!(
                                "ns-frame",
                                (!image.is_empty()).then_some("ns-has-img"),
                                (!frame_tone(i).is_empty()).then(|| frame_tone(i)),
                            )}
                        >
                            { if !image.is_empty() {
                                html! { <img src={image.clone()} alt="" loading="lazy" /> }
                            } else {
                                html! {}
                            }}
                            <span>{ label }</span>
                        </div>
                    })}
                </div>
                <p class="ns-note ns-env-foot">
                    { format!(
                        "{loc_total} bối cảnh · {prop_total} đạo cụ — hiển thị {} mẫu đầu",
                        tiles.len()
                    ) }
                </p>
            </section>
        }
    };

    let recent = episodes_for_project(control_eps, pid, EP_PREVIEW_LIMIT);
    let total = episodes_for_project(control_eps, pid, usize::MAX).len();
    let recent_card = html! {
        <section class="ns-card ns-card-pad">
            <div class="ns-section-head">
                <h3 class="ns-h2">{ "Tập gần đây của kênh" }</h3>
                <AppLink route={Route::Episodes} class="ns-link">
                    { format!("Tất cả {total} tập →") }
                </AppLink>
            </div>
            { if recent.is_empty() {
                if control_loading {
                    html! { <LoadingNote /> }
                } else {
                    html! { <p class="ns-note">{ "Kênh này chưa có tập nào." }</p> }
                }
            } else {
                html! {
                    <>
                        { for recent.iter().map(|ep| html! {
                            <AppLink
                                key={ep.id.clone()}
                                route={Route::EpisodeDetail { id: ep.id.clone() }}
                                class="ns-mini-row"
                            >
                                <b>{ &ep.title }</b>
                                <em>{ date_cell(&ep.updated_at, off) }</em>
                                <StatusChip
                                    status={AttrValue::from(ep.status.clone())}
                                    blocked_reason={AttrValue::from(ep.blocked_reason.clone())}
                                />
                            </AppLink>
                        })}
                    </>
                }
            }}
        </section>
    };

    let art = data.art_direction.as_ref();
    let art_card = render_art(art);
    let voice_card = render_voice(art);

    html! {
        <div class="ns-grid-2">
            <div class="ns-stack">
                { lore_card }
                { chars_section }
                { env_card }
                { recent_card }
            </div>
            <div class="ns-stack">
                { art_card }
                { voice_card }
            </div>
        </div>
    }
}

fn relationship_chips(edges: &[crate::types::RelationshipEdge], limit: usize) -> Vec<(String, String, String)> {
    edges
        .iter()
        .take(limit)
        .map(|edge| {
            (
                edge.source.clone(),
                edge.target.clone(),
                truncate_chars(&edge.relation, 70),
            )
        })
        .collect()
}

fn render_relationships(edges: &[crate::types::RelationshipEdge]) -> Html {
    if edges.is_empty() {
        return html! {};
    }
    let shown = relationship_chips(edges, REL_LIMIT);
    html! {
        <div class="ns-relations">
            <div class="ns-section-head">
                <h4 class="ns-h3">{ "Quan hệ" }</h4>
                <span class="ns-eyebrow">{ format!("{} liên kết", edges.len()) }</span>
            </div>
            <div class="ns-rel-list">
                { for shown.into_iter().map(|(source, target, relation)| html! {
                    <span class="ns-rel-chip" key={format!("{source}-{target}")}>
                        <b>{ source }</b>
                        { " → " }
                        <b>{ target }</b>
                        { format!(" · {relation}") }
                    </span>
                })}
                { if edges.len() > REL_LIMIT {
                    html! { <span class="ns-rel-more">{ format!("+{} quan hệ khác", edges.len() - REL_LIMIT) }</span> }
                } else {
                    html! {}
                }}
            </div>
        </div>
    }
}

fn render_art(art: Option<&BibleArtDirection>) -> Html {
    let Some(art) = art else {
        return html! { <EmptyNote title="Chưa có chỉ đạo nghệ thuật" /> };
    };
    let mut rows: Vec<(&'static str, String, bool)> = Vec::new();
    if let Some(mode_b) = art.mode_b_code.as_ref() {
        let summary = mode_b.summary.trim();
        if !summary.is_empty() {
            rows.push(("Phong cách", summary.to_string(), true));
        }
    }
    if let Some(mode_a) = art.mode_a_flow.as_ref() {
        if !mode_a.image_model.trim().is_empty() {
            rows.push(("Model ảnh", mode_a.image_model.trim().to_string(), false));
        }
        if !mode_a.video_model.trim().is_empty() {
            rows.push(("Model video", mode_a.video_model.trim().to_string(), false));
        }
        if !mode_a.resolution.trim().is_empty() {
            rows.push(("Tỉ lệ", mode_a.resolution.trim().to_string(), false));
        }
    }
    if let Some(mode_b) = art.mode_b_code.as_ref() {
        if !mode_b.rig_modes.is_empty() {
            rows.push(("Rig Mode B", mode_b.rig_modes.join(", "), false));
        }
    }
    if let Some(style) = art.thumbnail_style.as_ref() {
        let layout = style
            .get("required_layout")
            .and_then(Value::as_str)
            .map(humanize_key)
            .unwrap_or_default();
        let width = style.get("required_width").and_then(Value::as_u64).unwrap_or(0);
        let height = style.get("required_height").and_then(Value::as_u64).unwrap_or(0);
        let max_words = style.get("max_words").and_then(Value::as_u64).unwrap_or(0);
        let mut parts: Vec<String> = Vec::new();
        if !layout.is_empty() {
            parts.push(layout);
        }
        if width > 0 && height > 0 {
            parts.push(format!("{width}×{height}"));
        }
        if max_words > 0 {
            parts.push(format!("≤\u{a0}{max_words}\u{a0}từ"));
        }
        if !parts.is_empty() {
            rows.push(("Thumbnail", parts.join(" · "), false));
        }
    }
    let swatches = palette_swatches(art);
    let detail = art.detail.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if rows.is_empty() && swatches.is_empty() && detail.is_none() {
        return html! { <EmptyNote title="Chưa có chỉ đạo nghệ thuật" /> };
    }
    html! {
        <section class="ns-card ns-card-pad">
            <div class="ns-section-head">
                <h3 class="ns-h2">{ "Chỉ đạo nghệ thuật" }</h3>
                <span class="ns-eyebrow">{ "Mode A + B" }</span>
            </div>
            { if let Some(detail) = detail {
                html! { <p class="ns-note">{ detail }</p> }
            } else {
                html! {}
            }}
            { if !swatches.is_empty() {
                html! {
                    <div class="ns-swatches" aria-label="Bảng màu">
                        { for swatches.iter().enumerate().map(|(i, (name, color))| html! {
                            <span class="ns-sw-pill" key={format!("{i}-{name}")}>
                                <i style={format!("background:{color}")}></i>
                                { name }
                            </span>
                        })}
                    </div>
                }
            } else {
                html! {}
            }}
            { if !rows.is_empty() {
                html! {
                    <ul class="ns-kv ns-kv-gap">
                        { for rows.iter().map(|(label, value, wrap)| html! {
                            <li>
                                <span>{ *label }</span>
                                <b class={classes!((*wrap).then_some("ns-kv-wrap"))}>{ value }</b>
                            </li>
                        })}
                    </ul>
                }
            } else {
                html! {}
            }}
        </section>
    }
}

fn render_voice(art: Option<&BibleArtDirection>) -> Html {
    let Some(voice) = art.and_then(|a| a.narrator_voice.as_ref()) else {
        return html! {};
    };
    let preset = voice.preset.trim();
    let perspective = humanize_key(&voice.perspective);
    let mut rows: Vec<(&'static str, String)> = Vec::new();
    if !preset.is_empty() {
        rows.push(("Preset", preset.to_string()));
    }
    if voice.speed.is_finite() && voice.speed > 0.0 {
        rows.push(("Tốc độ", format_speed(voice.speed)));
    }
    if !perspective.is_empty() {
        rows.push(("Góc kể", perspective));
    }
    if !voice.stages.is_empty() {
        rows.push(("Số chặng xử lý", voice.stages.len().to_string()));
    }
    if rows.is_empty() {
        return html! {};
    }
    html! {
        <section class="ns-card ns-card-pad">
            <div class="ns-section-head">
                <h3 class="ns-h2">{ "Giọng đọc" }</h3>
                { if !preset.is_empty() {
                    html! { <Chip tone="sage" dot={true}>{ "Sẵn sàng" }</Chip> }
                } else {
                    html! {}
                }}
            </div>
            <ul class="ns-kv">
                { for rows.iter().map(|(label, value)| html! {
                    <li><span>{ *label }</span><b>{ value }</b></li>
                })}
            </ul>
        </section>
    }
}

// ── Library tab ─────────────────────────────────────────────────────────────

fn render_library(data: &LibraryPayload, off: i64) -> Html {
    let episodes = data.rendered_episodes.as_deref().unwrap_or(&[]);
    let templates = data.templates.as_deref().unwrap_or(&[]);
    let tracks = data.music_tracks.as_deref().unwrap_or(&[]);
    let published = episodes.iter().filter(|e| e.status == "published").count();
    let action_templates = templates.iter().filter(|t| t.is_action).count();
    let total_mb = if episodes.iter().any(|e| e.size_mb.is_some()) {
        Some(episodes.iter().filter_map(|e| e.size_mb).sum::<f64>())
    } else {
        None
    };

    let kpis = html! {
        <div class="ns-kpis">
            <div class="ns-card ns-kpi">
                <div class="ns-k-label">{ "Tập đã render" }</div>
                <div class="ns-k-val">
                    <b>{ format_vn_int(episodes.len()) }</b>
                    <small>{ "tập" }</small>
                </div>
                <div class="ns-k-foot">{ format!("{published} đã đăng") }</div>
            </div>
            <div class="ns-card ns-kpi ns-gold">
                <div class="ns-k-label">{ "Tổng dung lượng" }</div>
                <div class="ns-k-val">
                    <b>{ format_size_mb(total_mb) }</b>
                </div>
                <div class="ns-k-foot">{ "Video master trên ổ đĩa" }</div>
            </div>
            <div class="ns-card ns-kpi">
                <div class="ns-k-label">{ "Mẫu dựng" }</div>
                <div class="ns-k-val">
                    <b>{ format_vn_int(templates.len()) }</b>
                    <small>{ "mẫu" }</small>
                </div>
                <div class="ns-k-foot">{ format!("{action_templates} mẫu hành động") }</div>
            </div>
            // FIX-17: ẩn KPI "Nhạc nền" khi chưa có bản nào; chỉ hiện tên thư mục cuối.
            { if !tracks.is_empty() {
                let full_dir = data.music_dir.clone().unwrap_or_default();
                let short_dir = last_path_segment(&full_dir);
                html! {
                    <div class="ns-card ns-kpi">
                        <div class="ns-k-label">{ "Nhạc nền" }</div>
                        <div class="ns-k-val">
                            <b>{ format_vn_int(tracks.len()) }</b>
                            <small>{ "bản" }</small>
                        </div>
                        <div class="ns-k-foot ns-ellipsis" title={full_dir.clone()}>
                            { if short_dir.is_empty() { String::new() } else { format!("Thư mục: {short_dir}") } }
                        </div>
                    </div>
                }
            } else {
                html! {}
            }}
        </div>
    };

    let episodes_block = if episodes.is_empty() {
        html! {
            <EmptyNote
                title="Chưa có tập nào render xong"
                hint={Some(AttrValue::from("Khi pipeline xuất master, tập sẽ xuất hiện ở đây."))}
            />
        }
    } else {
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Tập đã render" }</h3>
                    <span class="ns-eyebrow">{ format!("{} tập", episodes.len()) }</span>
                </div>
                <div class="ns-table" role="table" aria-label="Tập đã render">
                    <div class="ns-row ns-lib-row ns-head" role="row">
                        <span>{ "Tập" }</span>
                        <span class="ns-c-status">{ "Trạng thái" }</span>
                        <span class="ns-c-scene">{ "Scene · thời lượng" }</span>
                        <span class="ns-c-size">{ "Dung lượng" }</span>
                        <span class="ns-c-updated">{ "Cập nhật" }</span>
                        <span class="ns-c-links">{ "Tệp" }</span>
                    </div>
                    { for episodes.iter().map(|ep| {
                        let meta = media_meta_label(ep.scene_count, ep.duration_seconds);
                        let size = format_size_mb(ep.size_mb);
                        let updated = date_cell(&ep.updated_at, off);
                        let video = ep.master_video_url.as_deref().map(str::trim).filter(|s| !s.is_empty());
                        let subs = ep.subtitles_url.as_deref().map(str::trim).filter(|s| !s.is_empty());
                        html! {
                            <div class="ns-row ns-lib-row" role="row" key={ep.id.clone()}>
                                <span class="ns-t-title">
                                    <AppLink
                                        route={Route::EpisodeDetail { id: ep.id.clone() }}
                                        class="ns-t-link"
                                    >
                                        <b>{ &ep.title }</b>
                                    </AppLink>
                                    <span>{ format!("{} · {}", short_id(&ep.id), status_label(ep.status.as_str())) }</span>
                                </span>
                                <span class="ns-c-status">
                                    <StatusChip status={AttrValue::from(ep.status.clone())} />
                                </span>
                                <span class="ns-c-scene ns-mono">{ meta }</span>
                                <span class="ns-c-size ns-mono">{ size }</span>
                                <span class="ns-c-updated ns-mono">{ updated }</span>
                                <span class="ns-c-links ns-link-cell">
                                    { if let Some(url) = video {
                                        html! {
                                            <a class="ns-btn ns-ghost ns-sm" href={url.to_string()} target="_blank" rel="noopener noreferrer">
                                                { "Video" }
                                            </a>
                                        }
                                    } else {
                                        html! {}
                                    }}
                                    { if let Some(url) = subs {
                                        html! {
                                            <a class="ns-btn ns-ghost ns-sm" href={url.to_string()} target="_blank" rel="noopener noreferrer">
                                                { "Phụ đề" }
                                            </a>
                                        }
                                    } else {
                                        html! {}
                                    }}
                                    { if video.is_none() && subs.is_none() {
                                        html! { <span class="ns-dim">{"—"}</span> }
                                    } else {
                                        html! {}
                                    }}
                                </span>
                            </div>
                        }
                    })}
                </div>
            </section>
        }
    };

    let templates_block = if templates.is_empty() {
        html! { <EmptyNote title="Chưa có mẫu dựng" /> }
    } else {
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Mẫu dựng" }</h3>
                    <span class="ns-eyebrow">{ format!("{} mẫu", templates.len()) }</span>
                </div>
                <div class="ns-table" role="table" aria-label="Mẫu dựng">
                    <div class="ns-row ns-tpl-row ns-head" role="row">
                        <span>{ "Mẫu" }</span>
                        <span class="ns-c-kind">{ "Loại" }</span>
                        <span class="ns-tpl-ph">{ "Chỗ trống" }</span>
                    </div>
                    { for templates.iter().map(|tpl| html! {
                        <div class="ns-row ns-tpl-row" role="row" key={tpl.template.clone()}>
                            <span class="ns-tpl-name">{ &tpl.template }</span>
                            <span class="ns-c-kind">
                                { if tpl.is_action {
                                    html! { <Chip tone="ember">{ "Hành động" }</Chip> }
                                } else {
                                    html! { <Chip tone="muted">{ "Prompt" }</Chip> }
                                }}
                            </span>
                            <span class="ns-tpl-ph">
                                { format!("{} ảnh · {} biến", tpl.asset_placeholders.len(), tpl.variable_placeholders.len()) }
                            </span>
                        </div>
                    })}
                </div>
            </section>
        }
    };

    let music_block = if tracks.is_empty() {
        let hint = data
            .music_dir
            .as_deref()
            .map(last_path_segment)
            .filter(|d| !d.is_empty())
            .map(|d| format!("Thả tệp nhạc vào thư mục: {d}"))
            .unwrap_or_else(|| "Chưa cấu hình thư mục nhạc nền.".to_string());
        html! {
            <EmptyNote title="Chưa có nhạc nền" hint={Some(AttrValue::from(hint))} />
        }
    } else {
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Nhạc nền" }</h3>
                    <span class="ns-eyebrow">{ format!("{} bản", tracks.len()) }</span>
                </div>
                { for tracks.iter().map(|track| html! {
                    <div class="ns-track" key={track.name.clone()}>
                        <div class="ns-track-head">
                            <b>{ &track.name }</b>
                            <span class="ns-dim">{ format!("{:.0} KB", track.size_kb) }</span>
                        </div>
                        { if !track.audio_url.is_empty() {
                            html! {
                                <audio class="ns-audio" controls=true preload="none" src={track.audio_url.clone()}></audio>
                            }
                        } else {
                            html! {}
                        }}
                    </div>
                })}
            </section>
        }
    };

    html! {
        <div class="ns-stack">
            { if let Some(detail) = data.detail.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                html! { <p class="ns-note">{ detail }</p> }
            } else {
                html! {}
            }}
            { kpis }
            { episodes_block }
            <div class="ns-grid-2">
                { templates_block }
                { music_block }
            </div>
        </div>
    }
}

// ── Analytics tab ───────────────────────────────────────────────────────────

fn render_analytics(data: &AnalyticsPayload, ctx: &AnalyticsCtx, off: i64) -> Html {
    // ── top strip: YouTube + watchdog + actions ─────────────────────────────
    let yt_configured = data.youtube.configured.unwrap_or(false);
    let yt_mode = data.youtube.mode.as_deref().unwrap_or("");
    let watchdog = data.watchdog.as_ref();
    let wd_auto = watchdog.and_then(|w| w.auto_enabled).unwrap_or(false);
    let wd_meta = watchdog.map(|w| {
        let mut parts: Vec<String> = Vec::new();
        if let Some(interval) = w.interval_minutes.filter(|m| *m > 0) {
            parts.push(format!("mỗi {interval} phút"));
        }
        if let Some(scan) = w.last_scan_at.as_deref().filter(|s| !s.trim().is_empty()) {
            parts.push(format!("quét lần cuối {}", stamp(Some(scan))));
        }
        if let Some(count) = w.last_checked_count.filter(|c| *c > 0) {
            parts.push(format!("{count} video"));
        }
        parts.join(" · ")
    });
    let wd_error = watchdog
        .and_then(|w| w.last_error.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let top_strip = html! {
        <section class="ns-card ns-card-pad ns-an-top">
            <div class="ns-an-status">
                <div class="ns-an-chips">
                    { if yt_configured {
                        html! { <Chip tone="sage" dot={true}>{ format!("YouTube: {}", youtube_mode_label(yt_mode)) }</Chip> }
                    } else {
                        html! { <Chip tone="muted">{ "YouTube chưa cấu hình" }</Chip> }
                    }}
                    { if watchdog.is_some() {
                        html! {
                            <Chip tone={if wd_auto { "sage" } else { "muted" }} dot={wd_auto}>
                                { if wd_auto { "Canh gác tự động" } else { "Canh gác đang tắt" } }
                            </Chip>
                        }
                    } else {
                        html! { <Chip tone="muted">{ "Chưa có canh gác tự động" }</Chip> }
                    }}
                </div>
                { if let Some(meta) = wd_meta.filter(|m| !m.is_empty()) {
                    html! { <p class="ns-an-meta">{ meta }</p> }
                } else {
                    html! {}
                }}
                { if let Some(err) = wd_error {
                    html! { <p class="ns-an-wderr">{ format!("Lỗi gần nhất: {err}") }</p> }
                } else {
                    html! {}
                }}
            </div>
            <div class="ns-an-actions">
                <button
                    type="button"
                    class="ns-btn ns-primary ns-sm"
                    disabled={*ctx.wd_busy}
                    onclick={ctx.on_watchdog.clone()}
                >
                    { if *ctx.wd_busy { "Đang chạy…" } else { "Chạy canh gác tự động" } }
                </button>
                <button
                    type="button"
                    class="ns-btn ns-ghost ns-sm"
                    disabled={*ctx.bm_busy}
                    onclick={ctx.on_benchmarks.clone()}
                >
                    { if *ctx.bm_busy { "Đang làm mới…" } else { "Làm mới kênh tham chiếu" } }
                </button>
            </div>
            { if !ctx.err.is_empty() {
                html! { <p class="ns-an-err" role="alert">{ (*ctx.err).clone() }</p> }
            } else {
                html! {}
            }}
        </section>
    };

    // ── learnings ───────────────────────────────────────────────────────────
    let learnings = data.learnings.as_deref().unwrap_or(&[]);
    let mut sorted_learnings: Vec<&AnalyticsLearning> = learnings.iter().collect();
    sorted_learnings.sort_by(|a, b| {
        let ka = parse_iso_epoch_secs(&a.created_at).unwrap_or(i64::MIN);
        let kb = parse_iso_epoch_secs(&b.created_at).unwrap_or(i64::MIN);
        kb.cmp(&ka)
    });
    // FIX-18: gộp bài học trùng category + gần nội dung thành 1 dòng kèm "×N".
    let lesson_groups = group_learnings(&sorted_learnings);
    let learn_limit = if *ctx.learn_all {
        lesson_groups.len()
    } else {
        LEARN_PREVIEW_LIMIT.min(lesson_groups.len())
    };
    let mut categories: Vec<String> = sorted_learnings
        .iter()
        .map(|l| category_label(&l.category))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    categories.retain(|c| c != "general");

    let on_cat_input = {
        let learning_cat = ctx.learning_cat.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(input) = e.target_dyn_into::<web_sys::HtmlInputElement>() {
                learning_cat.set(input.value());
            }
        })
    };
    let on_lesson_input = {
        let learning_text = ctx.learning_text.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(area) = e.target_dyn_into::<web_sys::HtmlTextAreaElement>() {
                learning_text.set(area.value());
            }
        })
    };
    let on_toggle_learn = {
        let learn_all = ctx.learn_all.clone();
        Callback::from(move |_: MouseEvent| learn_all.set(!*learn_all))
    };

    let learnings_card = html! {
        <section class="ns-card ns-card-pad">
            <div class="ns-section-head">
                <h3 class="ns-h2">{ "Bài học rút ra" }</h3>
                <span class="ns-eyebrow">{ format!("{} bài học", learnings.len()) }</span>
            </div>
            <div class="ns-learn-form">
                <textarea
                    class="ns-note-input"
                    rows="2"
                    aria-label="Nội dung bài học"
                    placeholder="Điều rút ra từ tập vừa đăng…"
                    value={(*ctx.learning_text).clone()}
                    oninput={on_lesson_input}
                ></textarea>
                <div class="ns-learn-form-row">
                    <label class="ns-edit-inline">
                        { "Nhóm " }
                        <input
                            type="text"
                            class="ns-edit-input ns-learn-cat"
                            list="ns-cat-list"
                            aria-label="Nhóm bài học"
                            placeholder="general"
                            spellcheck="false"
                            value={(*ctx.learning_cat).clone()}
                            oninput={on_cat_input}
                        />
                    </label>
                    <datalist id="ns-cat-list">
                        { for categories.iter().map(|c| html! { <option value={c.clone()}></option> }) }
                    </datalist>
                    <button
                        type="button"
                        class="ns-btn ns-primary ns-sm"
                        disabled={*ctx.learning_busy || ctx.learning_text.trim().is_empty()}
                        onclick={ctx.on_add_learning.clone()}
                    >
                        { if *ctx.learning_busy { "Đang lưu…" } else { "Thêm bài học" } }
                    </button>
                </div>
                { if !ctx.learning_err.is_empty() {
                    html! { <p class="ns-learn-err" role="alert">{ (*ctx.learning_err).clone() }</p> }
                } else {
                    html! {}
                }}
            </div>
            { if lesson_groups.is_empty() {
                html! { <p class="ns-note">{ "Chưa có bài học nào. Thêm bài học đầu tiên ở trên." }</p> }
            } else {
                html! {
                    <>
                        { for lesson_groups.iter().take(learn_limit).map(|group| {
                            let item = group.item;
                            html! {
                                <div class="ns-feed-item" key={item.id.clone()}>
                                    <div class="ns-feed-head">
                                        <Chip tone={category_tone(&item.category)}>{ category_label(&item.category) }</Chip>
                                        { if group.count > 1 {
                                            html! { <span class="ns-learn-count" title={format!("Bài học lặp lại {} lần", group.count)}>{ format!("×{}", group.count) }</span> }
                                        } else {
                                            html! {}
                                        }}
                                        <em class="ns-feed-date">{ date_cell(&item.created_at, off) }</em>
                                        { if !item.episode_id.trim().is_empty() {
                                            html! {
                                                <AppLink
                                                    route={Route::EpisodeDetail { id: item.episode_id.clone() }}
                                                    class="ns-link"
                                                >
                                                    { format!("Tập {} →", short_id(&item.episode_id)) }
                                                </AppLink>
                                            }
                                        } else {
                                            html! {}
                                        }}
                                    </div>
                                    <p class="ns-feed-text">{ &item.lesson }</p>
                                </div>
                            }
                        })}
                        { if lesson_groups.len() > LEARN_PREVIEW_LIMIT {
                            html! {
                                <button type="button" class="ns-link-btn" onclick={on_toggle_learn}>
                                    { if *ctx.learn_all {
                                        "Thu gọn".to_string()
                                    } else {
                                        format!("Xem tất cả {} bài học", lesson_groups.len())
                                    } }
                                </button>
                            }
                        } else {
                            html! {}
                        }}
                    </>
                }
            }}
        </section>
    };

    // ── checkpoints ─────────────────────────────────────────────────────────
    let mut cps: Vec<&AnalyticsCheckpoint> = data.checkpoints.as_deref().unwrap_or(&[]).iter().collect();
    cps.sort_by(|a, b| {
        let ka = parse_iso_epoch_secs(&a.captured_at).unwrap_or(i64::MIN);
        let kb = parse_iso_epoch_secs(&b.captured_at).unwrap_or(i64::MIN);
        kb.cmp(&ka)
    });
    let cp_limit = if *ctx.cp_all {
        cps.len()
    } else {
        CP_PREVIEW_LIMIT.min(cps.len())
    };
    let on_toggle_cp = {
        let cp_all = ctx.cp_all.clone();
        Callback::from(move |_: MouseEvent| cp_all.set(!*cp_all))
    };
    let checkpoints_card = html! {
        <section class="ns-card ns-card-pad">
            <div class="ns-section-head">
                <h3 class="ns-h2">{ "Chẩn đoán giữ chân" }</h3>
                <span class="ns-eyebrow">{ format!("{} checkpoint", cps.len()) }</span>
            </div>
            { if cps.is_empty() {
                html! { <p class="ns-note">{ "Chưa có checkpoint nào (12h / 24h / 48h sau khi đăng)." }</p> }
            } else {
                html! {
                    <>
                        <div class="ns-table" role="table" aria-label="Chẩn đoán giữ chân">
                            <div class="ns-row ns-cp-row ns-head" role="row">
                                <span>{ "Tập · chỉ số · chẩn đoán" }</span>
                                <span class="ns-c-hours">{ "Mốc" }</span>
                                <span class="ns-c-health">{ "Sức khoẻ" }</span>
                                <span class="ns-c-date">{ "Ngày" }</span>
                            </div>
                            { for cps.iter().take(cp_limit).map(|cp| {
                                let (health_label, health_tone) = health_display(cp.diagnosis.health.as_deref());
                                let metrics = checkpoint_metrics_label(&cp.metrics);
                                let summary = cp
                                    .diagnosis
                                    .learning_summary
                                    .as_deref()
                                    .map(learning_summary_label)
                                    .filter(|s| !s.is_empty())
                                    .or_else(|| {
                                        cp.diagnosis
                                            .recommended_action
                                            .as_deref()
                                            .map(recommended_action_label)
                                            .filter(|s| !s.is_empty())
                                    });
                                let title = cp
                                    .episode_title
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("Tập {}", short_id(&cp.episode_id)));
                                html! {
                                    <div class="ns-row ns-cp-row" role="row" key={cp.id.clone()}>
                                        <span class="ns-t-title">
                                            { if !cp.episode_id.trim().is_empty() {
                                                html! {
                                                    <AppLink
                                                        route={Route::EpisodeDetail { id: cp.episode_id.clone() }}
                                                        class="ns-t-link"
                                                    >
                                                        <b>{ title }</b>
                                                    </AppLink>
                                                }
                                            } else {
                                                html! { <b>{ title }</b> }
                                            }}
                                            <span>{ metrics }</span>
                                            { if let Some(summary) = summary {
                                                html! { <span class="ns-ellipsis" title={summary.clone()}>{ summary }</span> }
                                            } else {
                                                html! {}
                                            }}
                                        </span>
                                        <span class="ns-c-hours ns-mono">{ checkpoint_hours_label(cp.checkpoint_hours) }</span>
                                        <span class="ns-c-health">
                                            <Chip tone={health_tone} dot={health_tone != "muted"}>{ health_label }</Chip>
                                        </span>
                                        <span class="ns-c-date ns-mono">{ date_cell(&cp.captured_at, off) }</span>
                                    </div>
                                }
                            })}
                        </div>
                        { if cps.len() > CP_PREVIEW_LIMIT {
                            html! {
                                <button type="button" class="ns-link-btn" onclick={on_toggle_cp}>
                                    { if *ctx.cp_all {
                                        "Thu gọn".to_string()
                                    } else {
                                        format!("Xem tất cả {} checkpoint", cps.len())
                                    } }
                                </button>
                            }
                        } else {
                            html! {}
                        }}
                    </>
                }
            }}
        </section>
    };

    // ── published videos ────────────────────────────────────────────────────
    let published = data.published_videos.as_deref().unwrap_or(&[]);
    let published_card = if published.is_empty() {
        html! { <EmptyNote title="Chưa có video nào đã đăng" /> }
    } else {
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Video đã đăng" }</h3>
                    <span class="ns-eyebrow">{ format!("{} video", published.len()) }</span>
                </div>
                <div class="ns-table" role="table" aria-label="Video đã đăng">
                    <div class="ns-row ns-pub-row ns-head" role="row">
                        <span>{ "Video" }</span>
                        <span class="ns-c-priv">{ "Quyền riêng tư" }</span>
                        <span class="ns-c-when">{ "Đăng lúc" }</span>
                        <span class="ns-c-var">{ "Biến thể" }</span>
                    </div>
                    { for published.iter().map(|video| {
                        let title = video
                            .title
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(video.episode_title.as_str());
                        let (privacy_label, privacy_tone) =
                            privacy_display(video.privacy.as_deref().unwrap_or(""));
                        let when = publish_cell(video.publish_at.as_deref(), off);
                        let variants = variants_label(
                            video.thumbnail_variant.as_deref(),
                            video.title_variant.as_deref(),
                        );
                        let watch = video.watch_url.as_deref().map(str::trim).filter(|s| !s.is_empty());
                        html! {
                            <div class="ns-row ns-pub-row" role="row" key={video.episode_id.clone()}>
                                <span class="ns-t-title">
                                    <span class="ns-pub-line">
                                        { if !video.episode_id.trim().is_empty() {
                                            html! {
                                                <AppLink
                                                    route={Route::EpisodeDetail { id: video.episode_id.clone() }}
                                                    class="ns-t-link"
                                                >
                                                    <b>{ title }</b>
                                                </AppLink>
                                            }
                                        } else {
                                            html! { <b>{ title }</b> }
                                        }}
                                        { if let Some(url) = watch {
                                            html! {
                                                <a class="ns-ext" href={url.to_string()} target="_blank" rel="noopener noreferrer" title="Mở trên YouTube" aria-label="Mở trên YouTube (tab mới)">{"↗"}</a>
                                            }
                                        } else {
                                            html! {}
                                        }}
                                    </span>
                                </span>
                                <span class="ns-c-priv"><Chip tone={privacy_tone}>{ privacy_label }</Chip></span>
                                <span class="ns-c-when ns-mono">{ when }</span>
                                <span class="ns-c-var ns-mono">{ variants }</span>
                            </div>
                        }
                    })}
                </div>
            </section>
        }
    };

    // ── benchmarks ──────────────────────────────────────────────────────────
    let benchmarks = data.benchmarks.as_deref().unwrap_or(&[]);
    let benchmarks_card = if benchmarks.is_empty() {
        html! {
            <EmptyNote
                title="Chưa có kênh tham chiếu"
                hint={Some(AttrValue::from("Bấm “Làm mới kênh tham chiếu” để tải danh sách."))}
            />
        }
    } else {
        let generated = data
            .benchmarks_generated_at
            .as_deref()
            .map(|s| when_cell(s, off))
            .filter(|s| !s.is_empty())
            .map(|s| format!("Cập nhật {s}"))
            .unwrap_or_default();
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Kênh tham chiếu" }</h3>
                    <span class="ns-eyebrow">{ generated }</span>
                </div>
                { for benchmarks.iter().map(|ch| {
                    let name = ch
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(ch.handle.as_str());
                    let url = ch.channel_url.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    let subs = ch.subscribers.filter(|n| *n > 0).map(compact_views);
                    let meta = format!(
                        "{} lượt xem · {} video",
                        compact_count(ch.total_views),
                        compact_count(ch.video_count),
                    );
                    let focus = ch.focus.trim();
                    html! {
                        <div class="ns-bench-row" key={ch.handle.clone()}>
                            <div class="ns-bench-top">
                                { if let Some(href) = url {
                                    html! {
                                        <a class="ns-bench-name" href={href.to_string()} target="_blank" rel="noopener noreferrer">
                                            { name }<span aria-hidden="true">{" ↗"}</span>
                                        </a>
                                    }
                                } else {
                                    html! { <b class="ns-bench-name">{ name }</b> }
                                }}
                                { if let Some(subs) = subs {
                                    html! { <em class="ns-feed-date">{ format!("{subs} người đăng ký") }</em> }
                                } else {
                                    html! {}
                                }}
                            </div>
                            <div class="ns-bench-meta">
                                { if !ch.handle.trim().is_empty() && ch.title.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some() {
                                    html! { <span class="ns-mono">{ &ch.handle }</span> }
                                } else {
                                    html! {}
                                }}
                                <span class="ns-mono">{ meta }</span>
                            </div>
                            { if !focus.is_empty() {
                                html! { <p class="ns-bench-focus">{ focus }</p> }
                            } else {
                                html! {}
                            }}
                        </div>
                    }
                })}
            </section>
        }
    };

    // ── packaging reviews ───────────────────────────────────────────────────
    let packaging = data.packaging_reviews.as_deref().unwrap_or(&[]);
    let packaging_card = if packaging.is_empty() {
        html! {}
    } else {
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Đánh giá đóng gói" }</h3>
                    <span class="ns-eyebrow">{ format!("{} đánh giá", packaging.len()) }</span>
                </div>
                { for packaging.iter().map(|review: &AnalyticsPackagingReview| {
                    let (verdict_label, verdict_tone) = verdict_display(&review.verdict);
                    let notes = truncate_chars(&review.critique_notes, 200);
                    let title = review.episode_title.trim();
                    html! {
                        <div class="ns-feed-item" key={format!("{}-{}", review.episode_id, review.verdict)}>
                            <div class="ns-feed-head">
                                { if !review.episode_id.trim().is_empty() {
                                    html! {
                                        <AppLink
                                            route={Route::EpisodeDetail { id: review.episode_id.clone() }}
                                            class="ns-feed-title"
                                        >
                                            { title }
                                        </AppLink>
                                    }
                                } else {
                                    html! { <b class="ns-feed-title">{ title }</b> }
                                }}
                                <Chip tone={verdict_tone} dot={verdict_tone != "muted"}>{ verdict_label }</Chip>
                                <em class="ns-feed-date">{ format!("{:.1}", review.score) }</em>
                            </div>
                            { if !notes.is_empty() {
                                html! { <p class="ns-feed-text">{ notes }</p> }
                            } else {
                                html! {}
                            }}
                        </div>
                    }
                })}
            </section>
        }
    };

    // ── decisions ───────────────────────────────────────────────────────────
    let mut decisions: Vec<&crate::types::Decision> = data.decisions.iter().collect();
    decisions.sort_by(|a, b| {
        let ka = parse_iso_epoch_secs(&a.created_at).unwrap_or(i64::MIN);
        let kb = parse_iso_epoch_secs(&b.created_at).unwrap_or(i64::MIN);
        kb.cmp(&ka)
    });
    let decisions_card = if decisions.is_empty() {
        html! {}
    } else {
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Quyết định gần đây" }</h3>
                    <span class="ns-eyebrow">{ format!("{} quyết định", decisions.len()) }</span>
                </div>
                { for decisions.iter().take(DECISION_LIMIT).map(|dec| {
                    let (rationale, raw_detail) = rationale_display(&dec.rationale);
                    html! {
                        <div class="ns-feed-item" key={dec.id.clone()}>
                            <div class="ns-feed-head">
                                <Chip tone="violet">{ decision_type_label(&dec.decision_type) }</Chip>
                                <em class="ns-feed-date">{ date_cell(&dec.created_at, off) }</em>
                                { if let Some(ep) = dec.episode_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                                    html! {
                                        <AppLink
                                            route={Route::EpisodeDetail { id: ep.to_string() }}
                                            class="ns-link"
                                        >
                                            { format!("Tập {} →", short_id(ep)) }
                                        </AppLink>
                                    }
                                } else {
                                    html! {}
                                }}
                            </div>
                            { if !rationale.is_empty() {
                                html! { <p class="ns-feed-text">{ rationale }</p> }
                            } else {
                                html! {}
                            }}
                            { if let Some(raw) = raw_detail {
                                html! {
                                    <details class="ns-details">
                                        <summary>{ "Chi tiết kỹ thuật" }</summary>
                                        <p class="ns-details-body">{ raw }</p>
                                    </details>
                                }
                            } else {
                                html! {}
                            }}
                        </div>
                    }
                })}
            </section>
        }
    };

    // ── strategy ────────────────────────────────────────────────────────────
    let strat_rows = strategy_rows(&data.strategy);
    let strategy_card = if strat_rows.is_empty() {
        html! {
            <EmptyNote
                title="Chưa có chiến lược"
                hint={Some(AttrValue::from("Chiến lược sẽ được ghi lại khi bạn lưu Cài đặt hoặc đổi hướng sản xuất."))}
            />
        }
    } else {
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Chiến lược hiện tại" }</h3>
                </div>
                <ul class="ns-kv">
                    { for strat_rows.iter().map(|(label, value)| html! {
                        <li><span>{ label }</span><b>{ value }</b></li>
                    })}
                </ul>
            </section>
        }
    };

    // ── retention & competitors ─────────────────────────────────────────────
    let retention = data.retention.as_ref();
    let competitors = data.competitors.as_ref();
    let (ret_label, ret_tone) = state_label(retention.map(|r| r.state.as_str()).unwrap_or(""));
    let (cmp_label, cmp_tone) = state_label(competitors.map(|c| c.state.as_str()).unwrap_or(""));
    let ret_detail = retention
        .and_then(|r| r.detail.as_deref())
        .map(strip_decision_refs)
        .filter(|s| !s.is_empty())
        .map(|s| humanize_retention_detail(&s))
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(&s, 180));
    let cmp_detail = competitors
        .and_then(|c| c.detail.as_deref())
        .map(strip_decision_refs)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(&s, 180))
        .or_else(|| {
            let count = competitors
                .and_then(|c| c.channels.as_ref())
                .map(|list| list.len())
                .unwrap_or(0);
            (count > 0).then(|| format!("Đang theo dõi {count} kênh tham chiếu."))
        });
    let state_card = html! {
        <section class="ns-card ns-card-pad">
            <div class="ns-section-head">
                <h3 class="ns-h2">{ "Giữ chân & đối thủ" }</h3>
            </div>
            <div class="ns-an-state">
                <div class="ns-an-state-head">
                    <span>{ "Giữ chân người xem" }</span>
                    <Chip tone={ret_tone} dot={ret_tone != "muted"}>{ ret_label }</Chip>
                </div>
                { if let Some(detail) = ret_detail {
                    html! { <p class="ns-note">{ detail }</p> }
                } else {
                    html! {}
                }}
            </div>
            <div class="ns-an-state">
                <div class="ns-an-state-head">
                    <span>{ "Đối thủ" }</span>
                    <Chip tone={cmp_tone} dot={cmp_tone != "muted"}>{ cmp_label }</Chip>
                </div>
                { if let Some(detail) = cmp_detail {
                    html! { <p class="ns-note">{ detail }</p> }
                } else {
                    html! {}
                }}
            </div>
        </section>
    };

    html! {
        <div class="ns-stack">
            { top_strip }
            <div class="ns-grid-2">
                <div class="ns-stack">
                    { learnings_card }
                    { checkpoints_card }
                    { published_card }
                </div>
                <div class="ns-stack">
                    { benchmarks_card }
                    { packaging_card }
                    { decisions_card }
                    { strategy_card }
                    { state_card }
                </div>
            </div>
        </div>
    }
}

// ── tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        BibleArtDirection, BibleEnvironments, BibleProject, EnvironmentAsset, RelationshipEdge,
    };

    fn project(id: &str, name: &str) -> Project {
        Project {
            id: id.to_string(),
            name: name.to_string(),
            description: String::new(),
            episode_count: None,
        }
    }

    fn episode(id: &str, project_id: &str, updated_at: &str) -> EpisodeBrief {
        EpisodeBrief {
            id: id.to_string(),
            project_id: project_id.to_string(),
            title: format!("Tập {id}"),
            updated_at: updated_at.to_string(),
            ..Default::default()
        }
    }

    fn map(value: Value) -> HashMap<String, Value> {
        serde_json::from_value(value).expect("json object")
    }

    #[test]
    fn parses_tab_param_with_default_and_unknown_fallback() {
        assert_eq!(Tab::from_param(""), Tab::Bible);
        assert_eq!(Tab::from_param("bible"), Tab::Bible);
        assert_eq!(Tab::from_param("library"), Tab::Library);
        assert_eq!(Tab::from_param("  Analytics "), Tab::Analytics);
        assert_eq!(Tab::from_param("wat"), Tab::Bible);
    }

    #[test]
    fn tab_paths() {
        assert_eq!(Tab::Bible.href("p1"), "/channel?tab=bible&project=p1");
        assert_eq!(Tab::Library.href(""), "/channel?tab=library");
        assert_eq!(Tab::Analytics.href("p1"), "/channel?tab=analytics&project=p1");
    }

    #[test]
    fn channel_href_keeps_tab_and_encodes_project() {
        assert_eq!(channel_href(Tab::Bible, ""), "/channel?tab=bible");
        assert_eq!(
            channel_href(Tab::Library, "abc-123"),
            "/channel?tab=library&project=abc-123"
        );
        assert_eq!(
            channel_href(Tab::Analytics, "a b"),
            "/channel?tab=analytics&project=a%20b"
        );
    }

    #[test]
    fn resolves_project_and_falls_back_to_first() {
        let projects = vec![project("p1", "Một"), project("p2", "Hai")];
        assert_eq!(resolve_project(&projects, "").map(|p| p.id.as_str()), Some("p1"));
        assert_eq!(resolve_project(&projects, "p2").map(|p| p.id.as_str()), Some("p2"));
        assert_eq!(resolve_project(&projects, "missing").map(|p| p.id.as_str()), Some("p1"));
        assert!(resolve_project(&[], "p1").is_none());
    }

    #[test]
    fn truncates_multibyte_text_with_ellipsis() {
        assert_eq!(truncate_chars("ngắn", 10), "ngắn");
        assert_eq!(truncate_chars("Xin chào thế giới", 8), "Xin chào…");
        assert_eq!(truncate_chars("abc", 0), "");
    }

    #[test]
    fn humanize_key_replaces_underscores() {
        assert_eq!(humanize_key("first_person_victor_kane"), "first person victor kane");
        assert_eq!(humanize_key("  needs_hook_fix "), "needs hook fix");
        assert_eq!(humanize_key(""), "");
    }

    #[test]
    fn strips_internal_decision_refs_from_copy() {
        let raw = "Đã nối khép kín vào prompt kịch bản Mode C (D-127). YouTube Analytics trả biểu đồ.";
        assert_eq!(
            strip_decision_refs(raw),
            "Đã nối khép kín vào prompt kịch bản Mode C. YouTube Analytics trả biểu đồ."
        );
        assert_eq!(strip_decision_refs("Không có nhãn (D-9)."), "Không có nhãn.");
        assert_eq!(strip_decision_refs("giữ nguyên"), "giữ nguyên");
    }

    #[test]
    fn lore_source_prefers_brand_bible_then_description() {
        let mut payload = BiblePayload::default();
        payload.project = BibleProject {
            brand_bible: "  ".to_string(),
            description: "Mô tả kênh".to_string(),
            ..Default::default()
        };
        assert_eq!(lore_source(&payload), ("Mô tả kênh", "description"));
        payload.project.brand_bible = "Lore chính".to_string();
        assert_eq!(lore_source(&payload), ("Lore chính", "brand_bible"));
    }

    #[test]
    fn role_labels_follow_flags_then_role_text() {
        let mut ch = Character::default();
        assert_eq!(role_label(&ch), "Phụ");
        ch.role = Some("người_trung_gian".to_string());
        assert_eq!(role_label(&ch), "người trung gian");
        ch.is_primary_antagonist = true;
        assert_eq!(role_label(&ch), "Phản diện");
        ch.is_protagonist = true;
        assert_eq!(role_label(&ch), "Nhân vật chính");
    }

    #[test]
    fn avatar_initials_and_variant_cycle() {
        assert_eq!(initial_of("Victor Kane"), "V");
        assert_eq!(initial_of("  the sea entity"), "T");
        assert_eq!(initial_of(""), "?");
        assert_eq!(ava_variant(0), "");
        assert_eq!(ava_variant(1), "ns-v2");
        assert_eq!(ava_variant(4), "");
        assert_eq!(frame_tone(3), "ns-f5");
    }

    #[test]
    fn filters_episodes_by_project_sorted_and_limited() {
        let eps = vec![
            episode("e1", "pA", "2026-12-01T10:00:00Z"),
            episode("e2", "pB", "2026-12-20T10:00:00Z"),
            episode("e3", "pA", "2026-12-10T10:00:00Z"),
        ];
        let ids = |v: Vec<&EpisodeBrief>| v.into_iter().map(|e| e.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(episodes_for_project(&eps, "pA", 10)), vec!["e3", "e1"]);
        assert_eq!(ids(episodes_for_project(&eps, "pA", 1)), vec!["e3"]);
        assert!(episodes_for_project(&eps, "pZ", 5).is_empty());
    }

    #[test]
    fn formats_sizes_durations_and_media_meta() {
        assert_eq!(format_size_mb(Some(11072.4)), "10.81 GB");
        assert_eq!(format_size_mb(Some(513.2)), "513 MB");
        assert_eq!(format_size_mb(Some(9.84)), "9.8 MB");
        assert_eq!(format_size_mb(None), "—");
        assert_eq!(format_size_mb(Some(-1.0)), "—");
        assert_eq!(format_duration(Some(1122.0)).as_deref(), Some("18:42"));
        assert_eq!(format_duration(Some(3725.0)).as_deref(), Some("1:02:05"));
        assert_eq!(format_duration(Some(0.0)), None);
        assert_eq!(media_meta_label(Some(155), Some(1122.0)), "155 scene · 18:42");
        assert_eq!(media_meta_label(None, None), "—");
    }

    #[test]
    fn date_and_publish_cells_handle_local_time() {
        assert_eq!(date_cell("2026-12-30T13:46:38+00:00", 420), "30/12");
        assert_eq!(date_cell("", 420), "—");
        assert_eq!(date_cell("not-a-date", 420), "not-a-date");
        assert_eq!(
            publish_cell(Some("2027-01-01T10:00:00Z"), 420),
            "01/01 17:00"
        );
        assert_eq!(publish_cell(None, 420), "—");
        assert_eq!(when_cell("2026-12-30T13:46:38+00:00", 420), "30/12 20:46");
        assert_eq!(when_cell("not-a-date", 420), "");
    }

    #[test]
    fn palette_swatches_normalizes_strings_and_objects() {
        let mut style = HashMap::new();
        style.insert(
            "palette".to_string(),
            json!(["#E5563B", "Ember:#D9A441", {"name": "Bone", "hex": "#E8DCC6"}, {"hex": "#123456"}, 42]),
        );
        let art = BibleArtDirection {
            thumbnail_style: Some(style),
            ..Default::default()
        };
        assert_eq!(
            palette_swatches(&art),
            vec![
                ("#E5563B".to_string(), "#E5563B".to_string()),
                ("Ember".to_string(), "#D9A441".to_string()),
                ("Bone".to_string(), "#E8DCC6".to_string()),
                ("#123456".to_string(), "#123456".to_string()),
            ]
        );
        assert!(palette_swatches(&BibleArtDirection::default()).is_empty());
    }

    #[test]
    fn asset_tiles_take_locations_then_props() {
        let env = BibleEnvironments {
            locations: Some(vec![
                EnvironmentAsset {
                    name: "Cellar".to_string(),
                    image_url: "/bg.png".to_string(),
                    ..Default::default()
                },
                EnvironmentAsset {
                    name: "Attic".to_string(),
                    image_url: "/bg2.png".to_string(),
                    ..Default::default()
                },
            ]),
            props: Some(vec![EnvironmentAsset {
                name: "Pocket Watch".to_string(),
                image_url: "/prop.png".to_string(),
                ..Default::default()
            }]),
            ..Default::default()
        };
        assert_eq!(
            asset_tiles(&env, 1),
            vec![
                ("bg · Cellar".to_string(), "/bg.png".to_string()),
                ("prop · Pocket Watch".to_string(), "/prop.png".to_string()),
            ]
        );
        assert!(asset_tiles(&BibleEnvironments::default(), 4).is_empty());
    }

    #[test]
    fn compact_counts_and_speed_formatting() {
        assert_eq!(compact_views(0), "0");
        assert_eq!(compact_count(Some(7_170_000)), "7.17M");
        assert_eq!(compact_count(Some(915_000)), "915.0K");
        assert_eq!(compact_count(Some(0)), "—");
        assert_eq!(compact_count(None), "—");
        assert_eq!(format_speed(1.0), "1.0");
        assert_eq!(format_speed(0.88), "0.88");
        assert_eq!(format_speed(1.25), "1.25");
    }

    #[test]
    fn youtube_privacy_and_variant_labels() {
        assert_eq!(youtube_mode_label("manual approval required"), "Duyệt thủ công");
        assert_eq!(youtube_mode_label(""), "Chưa rõ");
        assert_eq!(youtube_mode_label("semi_auto"), "Bán tự động");
        assert_eq!(privacy_display("public"), ("Công khai".to_string(), "sage"));
        assert_eq!(privacy_display("unlisted"), ("Không công khai".to_string(), "gold"));
        assert_eq!(privacy_display("private"), ("Riêng tư".to_string(), "muted"));
        assert_eq!(variants_label(Some("a"), Some("a")), "Biến A");
        assert_eq!(variants_label(Some("a"), Some("b")), "Ảnh A · Tiêu đề B");
        assert_eq!(variants_label(None, None), "—");
    }

    #[test]
    fn learnings_categories_and_tones() {
        assert_eq!(category_label(""), "Chung");
        assert_eq!(category_label("needs_hook_fix"), "Cần sửa mở đầu");
        assert_eq!(category_label("needs hook fix"), "Cần sửa mở đầu");
        assert_eq!(category_label("low_distribution"), "Phân phối thấp");
        assert_eq!(category_label("weak response"), "Phản hồi yếu");
        assert_eq!(category_label("weak_response"), "Phản hồi yếu");
        assert_eq!(category_label("retention"), "Giữ chân");
        assert_eq!(category_tone("cadence"), "steel");
        assert_eq!(category_tone("content_strategy"), "violet");
        assert_eq!(category_tone("packaging"), "gold");
        assert_eq!(category_tone("retention"), "sage");
        assert_eq!(category_tone("needs_hook_fix"), "ember");
        assert_eq!(category_tone("weak response"), "ember");
        assert_eq!(category_tone("other"), "muted");
    }

    #[test]
    fn verdicts_decisions_and_states_have_vietnamese_copy() {
        assert_eq!(verdict_display("pass"), ("Đạt".to_string(), "sage"));
        assert_eq!(verdict_display("approve"), ("Đạt".to_string(), "sage"));
        assert_eq!(verdict_display("warning"), ("Cần chỉnh".to_string(), "gold"));
        assert_eq!(verdict_display("fail"), ("Chưa đạt".to_string(), "ember"));
        assert_eq!(decision_type_label("strategy_update"), "Cập nhật chiến lược");
        assert_eq!(decision_type_label(""), "Quyết định");
        assert_eq!(state_label("monitoring"), ("Đang theo dõi".to_string(), "steel"));
        assert_eq!(state_label("ok").0, "Ổn");
        assert_eq!(state_label("weird_state").0, "Chưa rõ");
        assert_eq!(health_display(Some("monitoring")), ("Đang theo dõi".to_string(), "steel"));
        assert_eq!(health_display(Some("needs_hook_fix")), ("Cần sửa mở đầu".to_string(), "ember"));
        assert_eq!(health_display(Some("low_distribution")), ("Phân phối thấp".to_string(), "gold"));
        assert_eq!(health_display(Some("weak response")), ("Phản hồi yếu".to_string(), "ember"));
        assert_eq!(health_display(None), ("—".to_string(), "muted"));
    }

    #[test]
    fn lore_blocks_parse_headings_paragraphs_lists_quotes_tables() {
        let raw = "# Kênh kinh dị\n\nGiới thiệu **đậm** và *nghiêng*.\nDòng nối tiếp.\n\n- Một\n- Hai\n\n1. Đầu\n2. Sau\n\n> Trích dẫn\n> Dòng hai\n\n| Tên | Vai |\n|---|:---:|\n| Victor | Chính |\n| Mara | Phụ |\n";
        let blocks = parse_lore_blocks(raw);
        assert_eq!(
            blocks,
            vec![
                LoreBlock::Heading { level: 1, text: "Kênh kinh dị".to_string() },
                LoreBlock::Para("Giới thiệu **đậm** và *nghiêng*. Dòng nối tiếp.".to_string()),
                LoreBlock::Bullet(vec!["Một".to_string(), "Hai".to_string()]),
                LoreBlock::Numbered(vec!["Đầu".to_string(), "Sau".to_string()]),
                LoreBlock::Quote(vec!["Trích dẫn".to_string(), "Dòng hai".to_string()]),
                LoreBlock::Table(vec![
                    vec!["Tên".to_string(), "Vai".to_string()],
                    vec!["Victor".to_string(), "Chính".to_string()],
                    vec!["Mara".to_string(), "Phụ".to_string()],
                ]),
            ]
        );
        assert!(parse_lore_blocks("").is_empty());
        assert!(parse_lore_blocks("  \n\n ").is_empty());
        assert_eq!(
            parse_lore_blocks("### Sub ###"),
            vec![LoreBlock::Heading { level: 3, text: "Sub".to_string() }]
        );
        // Không phải bảng khi thiếu separator.
        assert_eq!(
            parse_lore_blocks("a | b\nc | d"),
            vec![LoreBlock::Para("a | b c | d".to_string())]
        );
    }

    #[test]
    fn inline_segments_handle_bold_italic_code_and_snake_case() {
        assert_eq!(
            inline_segments("A **B** *C* `D` _E_ snake_case"),
            vec![
                InlineSeg::Text("A ".to_string()),
                InlineSeg::Bold("B".to_string()),
                InlineSeg::Text(" ".to_string()),
                InlineSeg::Italic("C".to_string()),
                InlineSeg::Text(" ".to_string()),
                InlineSeg::Code("D".to_string()),
                InlineSeg::Text(" ".to_string()),
                InlineSeg::Italic("E".to_string()),
                InlineSeg::Text(" snake_case".to_string()),
            ]
        );
        assert_eq!(inline_segments("**mở**"), vec![InlineSeg::Bold("mở".to_string())]);
        assert_eq!(inline_segments("a ** b"), vec![InlineSeg::Text("a ** b".to_string())]);
        assert_eq!(inline_segments(""), Vec::<InlineSeg>::new());
    }

    #[test]
    fn rationale_and_retention_detail_are_humanised() {
        assert_eq!(
            rationale_display("Operator updated studio configuration via /settings UI"),
            (
                "Nguồn: thao tác cấu hình".to_string(),
                Some("Operator updated studio configuration via /settings UI".to_string())
            )
        );
        assert_eq!(rationale_display("  "), (String::new(), None));
        assert_eq!(
            rationale_display("Đổi hướng hình ảnh"),
            ("Ghi chú: Đổi hướng hình ảnh".to_string(), None)
        );
        let detail = "Đã nối khép kín vào prompt kịch bản Mode C (D-127). YouTube Analytics trả biểu đồ audienceWatchRatio sau ~24h Public.";
        let out = humanize_retention_detail(&strip_decision_refs(detail));
        assert!(!out.contains("audienceWatchRatio"), "{out}");
        assert!(!out.contains("Public"), "{out}");
        assert!(out.contains("tỷ lệ xem trung bình mỗi khán giả"), "{out}");
        assert!(out.contains("24h công khai"), "{out}");
    }

    #[test]
    fn checkpoint_action_and_summary_labels_are_vietnamese() {
        assert_eq!(
            recommended_action_label("continue_monitoring_next_checkpoint"),
            "Tiếp tục theo dõi ở checkpoint sau"
        );
        assert_eq!(
            recommended_action_label("refresh_packaging_and_topic_seo"),
            "Làm mới đóng gói & SEO chủ đề"
        );
        assert_eq!(recommended_action_label("audit_opening_hook_30s"), "Rà soát 30 giây mở đầu");
        assert_eq!(
            learning_summary_label("At 12h, collected baseline metrics (0 views); re-evaluate at next checkpoint."),
            "Đã thu chỉ số nền; đánh giá lại ở checkpoint sau."
        );
        assert!(learning_summary_label("At 24h public, video stalled at 0 views (0 tracked impressions) -> rework thumbnail contrast, title hook & SEO keywords.").contains("chững lại"));
        assert!(learning_summary_label("At 48h, severe early drop-off (AVP 4.9% across 6 views) -> tighten opening 15-30s hook & visual motion.").contains("mở đầu"));
        assert_eq!(learning_summary_label("Đã ổn định."), "Đã ổn định.");
        assert!(!learning_summary_label("Some unknown English sentence").contains("English"));
        assert_eq!(learning_summary_label(""), "");
    }

    #[test]
    fn lesson_groups_merge_duplicates_and_near_matches() {
        let mk = |id: &str, cat: &str, lesson: &str, at: &str| AnalyticsLearning {
            id: id.to_string(),
            episode_id: "e1".to_string(),
            category: cat.to_string(),
            lesson: lesson.to_string(),
            created_at: at.to_string(),
        };
        let a = mk("1", "low_distribution", "Rework thumbnail contrast; title hook & SEO keywords.", "2026-12-30T10:00:00Z");
        let b = mk("2", "low_distribution", "rework thumbnail contrast, title hook & SEO keywords", "2026-12-29T10:00:00Z");
        let c = mk("3", "retention", "AVP 4.9% across 6 views", "2026-12-28T10:00:00Z");
        let d = mk("4", "retention", "AVP 5.3% across 9 views", "2026-12-27T10:00:00Z");
        let e = mk("5", "retention", "AVP 4.9% across 6 views", "2026-12-26T10:00:00Z");
        let all = [&a, &b, &c, &d, &e];
        let groups = group_learnings(&all);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].item.id, "1");
        assert_eq!(groups[0].count, 2);
        assert_eq!(groups[1].item.id, "3");
        assert_eq!(groups[1].count, 3);
        assert!(group_learnings(&[]).is_empty());
    }

    #[test]
    fn last_path_segment_handles_windows_and_unix_paths() {
        assert_eq!(last_path_segment(r"F:\truyen_ma\nightmare_studio\assets\music"), "music");
        assert_eq!(last_path_segment("/var/lib/music/"), "music");
        assert_eq!(last_path_segment("music"), "music");
        assert_eq!(last_path_segment(""), "");
        assert_eq!(lore_source_label("description"), "Mô tả kênh");
        assert_eq!(lore_source_label("brand_bible"), "Lore kênh");
    }

    #[test]
    fn checkpoint_labels_read_metrics_map() {
        assert_eq!(checkpoint_hours_label(12.0), "12h");
        assert_eq!(checkpoint_hours_label(24.5), "24.5h");
        let filled = map(json!({"views": 1234, "ctr_pct": 4.25, "avg_view_pct": 38.0}));
        assert_eq!(checkpoint_metrics_label(&filled), "1.2K view · CTR 4.2% · giữ 38.0%");
        let empty = map(json!({"views": 0, "ctr_pct": null, "avg_view_pct": 0.0}));
        assert_eq!(checkpoint_metrics_label(&empty), "0 view · CTR — · giữ 0.0%");
        let legacy = map(json!({"analytics_views": 6}));
        assert_eq!(checkpoint_metrics_label(&legacy), "6 view · CTR — · giữ —");
    }

    #[test]
    fn strategy_rows_reads_nested_strategy_object() {
        let strat = Some(map(json!({
            "strategy": {
                "default_production_mode": "flow",
                "mode_a_image_model": "flow-image",
                "mode_a_video_model": "flow-video",
                "mode_a_video_duration": 6,
                "bgm_volume": 0.22
            }
        })));
        let rows = strategy_rows(&strat);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0], ("Chế độ mặc định".to_string(), "Mode A · Flow".to_string()));
        assert_eq!(rows[3], ("Thời lượng video Mode A".to_string(), "6 giây".to_string()));
        assert_eq!(rows[4], ("Âm lượng nhạc nền".to_string(), "0.22".to_string()));
        assert!(strategy_rows(&None).is_empty());
        assert!(strategy_rows(&Some(map(json!({"created_at": "x"})))).is_empty());
    }

    #[test]
    fn relationship_chips_truncate_relation_and_limit() {
        let edges: Vec<RelationshipEdge> = (0..10)
            .map(|i| RelationshipEdge {
                source: format!("A{i}"),
                target: format!("B{i}"),
                relation: "x".repeat(100),
            })
            .collect();
        let chips = relationship_chips(&edges, REL_LIMIT);
        assert_eq!(chips.len(), REL_LIMIT);
        assert_eq!(chips[0].0, "A0");
        assert_eq!(chips[0].1, "B0");
        assert_eq!(chips[0].2.chars().count(), 71);
        assert!(relationship_chips(&[], REL_LIMIT).is_empty());
    }
}
