//! Shared image asset library — reuse backgrounds & characters across episodes (D-148).
//!
//! Mirrors `app/asset_library.py` and `ascii_slug` from `app/mode_c.py`.
//! Layout: `data/assets/library/<project_id>/<kind>/<slug>.png` + `.json` sidecar metadata.

use crate::config_loader::ConfigError;
use crate::domain::utc_now_py_iso;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

pub const LIBRARY_KINDS: [&str; 3] = ["background", "character", "prop"];
const META_SUFFIX: &str = "json";

pub fn default_library_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/assets/library")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryEntry {
    pub kind: String,
    pub label: String,
    pub slug: String,
    pub path: PathBuf,
    pub prompt: String,
    pub source_episode_id: String,
}

impl LibraryEntry {
    pub fn key(&self) -> String {
        format!("{}_{}", self.kind, self.slug)
    }
}

/// Fold Vietnamese and common Latin diacritics to base ASCII letters without external crates.
fn fold_diacritic(ch: char) -> char {
    match ch {
        'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ' | 'ấ' | 'ẩ'
        | 'ẫ' | 'ậ' | 'ä' | 'å' | 'ā' | 'ą' => 'a',
        'À' | 'Á' | 'Ả' | 'Ã' | 'Ạ' | 'Ă' | 'Ằ' | 'Ắ' | 'Ẳ' | 'Ẵ' | 'Ặ' | 'Â' | 'Ầ' | 'Ấ' | 'Ẩ'
        | 'Ẫ' | 'Ậ' | 'Ä' | 'Å' | 'Ā' | 'Ą' => 'A',
        'đ' | 'ð' => 'd',
        'Đ' | 'Ð' => 'D',
        'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' | 'ë' | 'ē' | 'ę' => {
            'e'
        }
        'È' | 'É' | 'Ẻ' | 'Ẽ' | 'Ẹ' | 'Ê' | 'Ề' | 'Ế' | 'Ể' | 'Ễ' | 'Ệ' | 'Ë' | 'Ē' | 'Ę' => {
            'E'
        }
        'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' | 'î' | 'ï' | 'ī' | 'į' => 'i',
        'Ì' | 'Í' | 'Ỉ' | 'Ĩ' | 'Ị' | 'Î' | 'Ï' | 'Ī' | 'Į' => 'I',
        'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ' | 'ớ' | 'ở'
        | 'ỡ' | 'ợ' | 'ö' | 'ø' | 'ō' => 'o',
        'Ò' | 'Ó' | 'Ỏ' | 'Õ' | 'Ọ' | 'Ô' | 'Ồ' | 'Ố' | 'Ổ' | 'Ỗ' | 'Ộ' | 'Ơ' | 'Ờ' | 'Ớ' | 'Ở'
        | 'Ỡ' | 'Ợ' | 'Ö' | 'Ø' | 'Ō' => 'O',
        'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' | 'û' | 'ü' | 'ū' | 'ů' => {
            'u'
        }
        'Ù' | 'Ú' | 'Ủ' | 'Ũ' | 'Ụ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ử' | 'Ữ' | 'Ự' | 'Û' | 'Ü' | 'Ū' | 'Ů' => {
            'U'
        }
        'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' | 'ÿ' => 'y',
        'Ỳ' | 'Ý' | 'Ỷ' | 'Ỹ' | 'Ỵ' | 'Ÿ' => 'Y',
        'ç' | 'ć' | 'č' => 'c',
        'Ç' | 'Ć' | 'Č' => 'C',
        'ñ' | 'ń' | 'ň' => 'n',
        'Ñ' | 'Ń' | 'Ň' => 'N',
        'ś' | 'š' | 'ş' => 's',
        'Ś' | 'Š' | 'Ş' => 'S',
        'ź' | 'ž' | 'ż' => 'z',
        'Ź' | 'Ž' | 'Ż' => 'Z',
        'ł' => 'l',
        'Ł' => 'L',
        'ř' => 'r',
        'Ř' => 'R',
        other => other,
    }
}

/// Convert text to a compact, accent-free ASCII slug capped at 48 chars (`"asset"` if empty).
pub fn ascii_slug(text: &str) -> String {
    let folded: String = text
        .chars()
        .map(fold_diacritic)
        .filter(|c| !('\u{0300}'..='\u{036f}').contains(c))
        .collect();
    let lower = folded.to_ascii_lowercase();
    let mut normalized = String::with_capacity(lower.len());
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            normalized.push(ch);
        } else {
            normalized.push('_');
        }
    }
    let slug = normalized
        .split('_')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    let truncated: String = slug.chars().take(48).collect();
    if truncated.is_empty() {
        "asset".to_string()
    } else {
        truncated
    }
}

pub fn slug_for(label: &str) -> String {
    ascii_slug(label)
}

pub fn project_library_dir(project_id: &str, root: Option<&Path>) -> PathBuf {
    let base = root
        .map(Path::to_path_buf)
        .unwrap_or_else(default_library_root);
    base.join(project_id)
}

fn read_meta(image_path: &Path) -> JsonValue {
    let meta_path = image_path.with_extension(META_SUFFIX);
    if !meta_path.is_file() {
        return JsonValue::Null;
    }
    let Ok(text) = fs::read_to_string(&meta_path) else {
        return JsonValue::Null;
    };
    serde_json::from_str(&text).unwrap_or(JsonValue::Null)
}

fn match_key(text: &str) -> String {
    ascii_slug(text).replace('_', " ")
}

fn match_words(text: &str) -> BTreeSet<String> {
    match_key(text)
        .split_whitespace()
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn list_library(
    project_id: &str,
    kind: Option<&str>,
    root: Option<&Path>,
) -> Vec<LibraryEntry> {
    let base = project_library_dir(project_id, root);
    if !base.is_dir() {
        return Vec::new();
    }
    let Ok(dir_entries) = fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut kind_dirs: Vec<PathBuf> = dir_entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    kind_dirs.sort();

    let kind_filter = kind.filter(|k| !k.is_empty());
    let mut out = Vec::new();
    for kind_dir in kind_dirs {
        let Some(kind_name) = kind_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(filter) = kind_filter {
            if kind_name != filter {
                continue;
            }
        }
        let Ok(files) = fs::read_dir(&kind_dir) else {
            continue;
        };
        let mut pngs: Vec<PathBuf> = files
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("png"))
            .collect();
        pngs.sort();
        for img in pngs {
            let slug = img
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("asset")
                .to_string();
            let meta = read_meta(&img);
            let label = meta
                .get("label")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&slug)
                .to_string();
            let prompt = meta
                .get("prompt")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            let source_episode_id = meta
                .get("source_episode_id")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            out.push(LibraryEntry {
                kind: kind_name.to_string(),
                label,
                slug,
                path: img,
                prompt,
                source_episode_id,
            });
        }
    }
    out
}

pub fn find_by_label(
    project_id: &str,
    label: &str,
    kind: Option<&str>,
    root: Option<&Path>,
) -> Option<LibraryEntry> {
    let target = match_key(label);
    list_library(project_id, kind, root)
        .into_iter()
        .find(|entry| match_key(&entry.label) == target || entry.slug == target)
}

/// Whole-word hint lookup prioritizing highest word overlap, breaking ties by shorter label.
pub fn find_by_prompt_hint(
    project_id: &str,
    hint: &str,
    kind: &str,
    root: Option<&Path>,
) -> Option<LibraryEntry> {
    let needle_words = match_words(hint);
    if needle_words.is_empty() {
        return None;
    }
    let mut best: Option<(LibraryEntry, usize, usize)> = None;
    for entry in list_library(project_id, Some(kind), root) {
        let label_words = match_words(&entry.label);
        if label_words.is_empty() {
            continue;
        }
        let score = needle_words.intersection(&label_words).count();
        if score == 0 {
            continue;
        }
        let label_len = label_words.len();
        let replace = match &best {
            None => true,
            Some((_, best_score, best_len)) => {
                score > *best_score || (score == *best_score && label_len < *best_len)
            }
        };
        if replace {
            best = Some((entry, score, label_len));
        }
    }
    best.map(|(entry, _, _)| entry)
}

pub fn save_to_library(
    project_id: &str,
    kind: &str,
    label: &str,
    image_path: &Path,
    prompt: &str,
    source_episode_id: &str,
    root: Option<&Path>,
) -> Result<LibraryEntry, ConfigError> {
    if !LIBRARY_KINDS.contains(&kind) {
        return Err(ConfigError::new(format!(
            "unknown library kind '{kind}'; expected one of {LIBRARY_KINDS:?}"
        )));
    }
    let base = project_library_dir(project_id, root);
    let kind_dir = base.join(kind);
    fs::create_dir_all(&kind_dir).map_err(|e| {
        ConfigError::new(format!(
            "Cannot create library dir {}: {e}",
            kind_dir.display()
        ))
    })?;
    let slug = slug_for(label);
    let target = kind_dir.join(format!("{slug}.png"));

    let src_canon = fs::canonicalize(image_path).unwrap_or_else(|_| image_path.to_path_buf());
    let dst_canon = fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
    if src_canon != dst_canon {
        fs::copy(image_path, &target).map_err(|e| {
            ConfigError::new(format!(
                "Cannot copy {} to {}: {e}",
                image_path.display(),
                target.display()
            ))
        })?;
    }

    let meta = json!({
        "label": label,
        "slug": slug,
        "kind": kind,
        "prompt": prompt,
        "source_episode_id": source_episode_id,
        "created_at": utc_now_py_iso(),
    });
    let meta_path = target.with_extension(META_SUFFIX);
    let serialized = serde_json::to_string_pretty(&meta)
        .map_err(|e| ConfigError::new(format!("Failed to serialize library metadata: {e}")))?;
    fs::write(&meta_path, serialized).map_err(|e| {
        ConfigError::new(format!(
            "Cannot write metadata {}: {e}",
            meta_path.display()
        ))
    })?;

    Ok(LibraryEntry {
        kind: kind.to_string(),
        label: label.to_string(),
        slug,
        path: target,
        prompt: prompt.to_string(),
        source_episode_id: source_episode_id.to_string(),
    })
}

pub fn library_catalog(project_id: &str, root: Option<&Path>) -> Vec<JsonValue> {
    list_library(project_id, None, root)
        .into_iter()
        .map(|entry| {
            json!({
                "key": entry.key(),
                "kind": entry.kind,
                "label": entry.label,
                "slug": entry.slug,
                "path": entry.path.to_string_lossy(),
                "prompt": entry.prompt,
                "source_episode_id": entry.source_episode_id,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn vietnamese_slug_folding_matches_python() {
        assert_eq!(slug_for("Hầm bê tông ẩm"), "ham_be_tong_am");
        assert_eq!(slug_for("Đường phố đêm mưa!"), "duong_pho_dem_mua");
        assert_eq!(slug_for("   "), "asset");
        assert_eq!(slug_for(&"a".repeat(80)).len(), 48);
    }

    #[test]
    fn save_list_find_and_catalog_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let src_png = tmp.path().join("src.png");
        fs::write(&src_png, b"\x89PNG\r\n\x1a\nfake").unwrap();
        let lib_root = tmp.path().join("library");

        let e1 = save_to_library(
            "proj1",
            "background",
            "Hầm bê tông",
            &src_png,
            "dark concrete cellar",
            "ep-1",
            Some(&lib_root),
        )
        .unwrap();
        assert_eq!(e1.slug, "ham_be_tong");
        assert_eq!(e1.key(), "background_ham_be_tong");
        assert!(e1.path.is_file());
        assert!(e1.path.with_extension("json").is_file());

        let _e2 = save_to_library(
            "proj1",
            "background",
            "Hầm",
            &src_png,
            "generic cellar",
            "ep-2",
            Some(&lib_root),
        )
        .unwrap();

        assert_eq!(
            list_library("proj1", Some("background"), Some(&lib_root)).len(),
            2
        );
        assert_eq!(
            find_by_label("proj1", "ham be tong", Some("background"), Some(&lib_root))
                .unwrap()
                .slug,
            "ham_be_tong"
        );
        // Hint "hầm bê tông ẩm" overlaps 3 words with "Hầm bê tông" vs 1 word with "Hầm".
        assert_eq!(
            find_by_prompt_hint("proj1", "hầm bê tông ẩm", "background", Some(&lib_root))
                .unwrap()
                .slug,
            "ham_be_tong"
        );
        // Hint "hầm ẩm" ties at 1 word -> picks shorter label "Hầm".
        assert_eq!(
            find_by_prompt_hint("proj1", "hầm ẩm", "background", Some(&lib_root))
                .unwrap()
                .slug,
            "ham"
        );
        assert!(find_by_prompt_hint("proj1", "hầmxyz", "background", Some(&lib_root)).is_none());
        assert_eq!(library_catalog("proj1", Some(&lib_root)).len(), 2);
        assert!(
            save_to_library("proj1", "invalid", "x", &src_png, "", "", Some(&lib_root)).is_err()
        );
    }
}
