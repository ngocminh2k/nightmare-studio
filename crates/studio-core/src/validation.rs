//! Per-step production quality validation engine for Nightmare Studio.
//!
//! Mirrors `app/validation.py`.
//! Content rules come from `config/rules/*.yaml` via [`RuleSet`] (D-96, D-98).

use crate::config_loader::ConfigError;
use crate::rules::{load_rule_set, Finding, RuleSet};
use md5::{Digest, Md5};
use serde_json::json;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const IMAGE_FORMAT_STAGE: &str = "image_prompt";
pub const IMAGE_STAGE: &str = "image";
pub const MOTION_STAGE: &str = "storyboard";

pub const CHARACTER_RULE_ID: &str = "CHAR-001-reference-identity";
pub const MOTION_CAMERA_RULE_ID: &str = "MOTION-001-camera-language";
pub const MOTION_MAX_CHARS_RULE_ID: &str = "MOTION-002-max-chars";

pub const KNOWN_REFERENCE_MD5: &str = "bb091a37d85c2987aa418b6c746eb1ea";
pub const REFERENCE_WIDTH: u32 = 1672;
pub const REFERENCE_HEIGHT: u32 = 941;
pub const MIN_ASPECT_RATIO: f64 = 1.5;
pub const MAX_ASPECT_RATIO: f64 = 1.95;

fn split_findings(findings: &[Finding]) -> (Vec<String>, Vec<String>) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    for f in findings {
        if f.severity == "block" {
            errors.push(f.message.clone());
        } else {
            warnings.push(f.message.clone());
        }
    }
    (errors, warnings)
}

pub fn validate_image_prompt_with_rules(prompt: &str, rule_set: &RuleSet) -> Vec<String> {
    let p = prompt.trim();
    if p.is_empty() {
        return vec!["Image prompt cannot be empty.".to_string()];
    }
    let ctx = json!({ "prompt": p });
    let mut findings = rule_set.evaluate(IMAGE_FORMAT_STAGE, &ctx);
    findings.extend(rule_set.evaluate(IMAGE_STAGE, &ctx));
    let (errors, _) = split_findings(&findings);
    errors
}

pub fn validate_image_prompt(prompt: &str) -> Result<Vec<String>, ConfigError> {
    let p = prompt.trim();
    if p.is_empty() {
        return Ok(vec!["Image prompt cannot be empty.".to_string()]);
    }
    let rs = load_rule_set(None)?;
    Ok(validate_image_prompt_with_rules(p, &rs))
}

pub fn validate_image_prompt_findings(prompt: &str) -> Result<Vec<Finding>, ConfigError> {
    let p = prompt.trim();
    if p.is_empty() {
        return Ok(Vec::new());
    }
    let rs = load_rule_set(None)?;
    let ctx = json!({ "prompt": p });
    let mut findings = rs.evaluate(IMAGE_FORMAT_STAGE, &ctx);
    findings.extend(rs.evaluate(IMAGE_STAGE, &ctx));
    Ok(findings)
}

pub fn validate_motion_prompt_with_rules(motion_prompt: &str, rule_set: &RuleSet) -> Vec<String> {
    let mp = motion_prompt.trim();
    if mp.is_empty() {
        return vec!["Motion prompt cannot be empty.".to_string()];
    }
    let findings = rule_set.evaluate(MOTION_STAGE, &json!({ "motion_prompt": mp }));
    let (errors, _) = split_findings(&findings);
    errors
}

pub fn validate_motion_prompt(motion_prompt: &str) -> Result<Vec<String>, ConfigError> {
    let mp = motion_prompt.trim();
    if mp.is_empty() {
        return Ok(vec!["Motion prompt cannot be empty.".to_string()]);
    }
    let rs = load_rule_set(None)?;
    Ok(validate_motion_prompt_with_rules(mp, &rs))
}

pub fn validate_motion_prompt_warnings(motion_prompt: &str) -> Result<Vec<String>, ConfigError> {
    let mp = motion_prompt.trim();
    if mp.is_empty() {
        return Ok(Vec::new());
    }
    let rs = load_rule_set(None)?;
    let findings = rs.evaluate(MOTION_STAGE, &json!({ "motion_prompt": mp }));
    let (_, warnings) = split_findings(&findings);
    Ok(warnings)
}

pub fn validate_motion_prompt_findings(motion_prompt: &str) -> Result<Vec<Finding>, ConfigError> {
    let mp = motion_prompt.trim();
    if mp.is_empty() {
        return Ok(Vec::new());
    }
    let rs = load_rule_set(None)?;
    Ok(rs.evaluate(MOTION_STAGE, &json!({ "motion_prompt": mp })))
}

fn read_header(path: &Path, len: usize) -> std::io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let mut buf = vec![0u8; len];
    let n = file.read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

fn default_reference_candidate() -> Option<PathBuf> {
    let local = PathBuf::from("assets/mrkane-flow-reference.png");
    if local.is_file() {
        return Some(local);
    }
    let repo =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/mrkane-flow-reference.png");
    if repo.is_file() {
        return Some(repo);
    }
    None
}

fn pixel_md5(img: &image::DynamicImage) -> String {
    let mut hasher = Md5::new();
    hasher.update(img.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn validate_reference_image(reference_path: &Path) -> Vec<String> {
    if !reference_path.is_file() {
        return vec![format!(
            "Reference image does not exist: {}",
            reference_path.display()
        )];
    }
    let mut errors = Vec::new();
    let size = fs::metadata(reference_path).map(|m| m.len()).unwrap_or(0);
    if size < 10_000 {
        errors.push(format!(
            "Reference image file size too small ({size} bytes, expected >= 10KB)."
        ));
    }
    match read_header(reference_path, 8) {
        Ok(header) => {
            if header != b"\x89PNG\r\n\x1a\n" {
                errors.push("Reference image is not a valid PNG file.".to_string());
            }
        }
        Err(e) => errors.push(format!("Cannot read reference image: {e}")),
    }
    errors
}

/// Validate a generated scene image: exists, >= 20KB, recognized format header,
/// not 1672x941, aspect ratio inside `1.5..=1.95`, MD5 != known ref hash and != `reference_path`.
pub fn validate_generated_image(image_path: &Path, reference_path: Option<&Path>) -> Vec<String> {
    if !image_path.is_file() {
        return vec![format!(
            "Generated image does not exist: {}",
            image_path.display()
        )];
    }
    let mut errors = Vec::new();
    let size = fs::metadata(image_path).map(|m| m.len()).unwrap_or(0);
    if size < 20_000 {
        errors.push(format!(
            "Generated image size ({size} bytes) is suspiciously small (expected >= 20KB)."
        ));
    }

    let file_name = image_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image");
    match read_header(image_path, 16) {
        Ok(header) => {
            let is_png = header.starts_with(b"\x89PNG");
            let is_jpg = header.starts_with(b"\xff\xd8\xff");
            let is_webp = header.windows(4).any(|w| w == b"WEBP");
            if !(is_png || is_jpg || is_webp) {
                errors.push(format!("Generated image format unrecognized: {file_name}"));
            }
        }
        Err(e) => {
            errors.push(format!("Failed to read image header: {e}"));
            return errors;
        }
    }

    let ref_path = reference_path
        .filter(|p| p.is_file())
        .map(Path::to_path_buf)
        .or_else(default_reference_candidate);

    if let Ok(im) = image::open(image_path) {
        let (w, h) = (im.width(), im.height());
        if (w, h) == (REFERENCE_WIDTH, REFERENCE_HEIGHT) {
            errors.push(format!(
                "Generated image matches reference image dimensions ({w}x{h}); must be scene render."
            ));
        }
        let ratio = if h > 0 { w as f64 / h as f64 } else { 0.0 };
        if !(MIN_ASPECT_RATIO..=MAX_ASPECT_RATIO).contains(&ratio) {
            errors.push(format!(
                "Generated image aspect ratio ({w}x{h}, {ratio:.2}) deviates from expected 16:9."
            ));
        }

        let h_img = pixel_md5(&im);
        if h_img == KNOWN_REFERENCE_MD5 {
            errors.push("Generated image matches known reference asset pixel hash.".to_string());
        }

        if let Some(ref rp) = ref_path {
            if let Ok(ref_im) = image::open(rp) {
                if (w, h) == (ref_im.width(), ref_im.height()) && h_img == pixel_md5(&ref_im) {
                    let ref_name = rp
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("reference");
                    errors.push(format!(
                        "Generated image is identical to character reference image ({ref_name})."
                    ));
                }
            }
        }
    }

    errors
}

/// Validate a generated scene video clip: exists, >= 50KB, valid MP4 (`ftyp`) or WebM (`1A 45 DF A3`) header.
pub fn validate_generated_video(video_path: &Path) -> Vec<String> {
    if !video_path.is_file() {
        return vec![format!(
            "Generated video does not exist: {}",
            video_path.display()
        )];
    }
    let mut errors = Vec::new();
    let size = fs::metadata(video_path).map(|m| m.len()).unwrap_or(0);
    if size < 50_000 {
        errors.push(format!(
            "Generated video size ({size} bytes) is suspiciously small (expected >= 50KB)."
        ));
    }
    match read_header(video_path, 64) {
        Ok(header) => {
            let is_mp4 = header.windows(4).any(|w| w == b"ftyp");
            let is_webm = header.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]);
            if !is_mp4 && !is_webm {
                errors.push(
                    "Generated video does not have valid MP4/WebM container headers.".to_string(),
                );
            }
        }
        Err(e) => errors.push(format!("Failed to read video header: {e}")),
    }
    errors
}

/// Validate a generated audio clip: exists, >= 1KB, valid MP3 (`ID3`/`FF FB`/`FF F3`) or WAV (`RIFF`) header.
pub fn validate_generated_audio(audio_path: &Path) -> Vec<String> {
    if !audio_path.is_file() {
        return vec![format!(
            "Generated audio does not exist: {}",
            audio_path.display()
        )];
    }
    let mut errors = Vec::new();
    let size = fs::metadata(audio_path).map(|m| m.len()).unwrap_or(0);
    if size < 1_000 {
        errors.push(format!(
            "Generated audio size ({size} bytes) is suspiciously small (expected >= 1KB)."
        ));
    }
    let file_name = audio_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("audio");
    match read_header(audio_path, 16) {
        Ok(header) => {
            let is_mp3 = header.starts_with(b"ID3")
                || header.starts_with(&[0xff, 0xfb])
                || header.starts_with(&[0xff, 0xf3]);
            let is_wav = header.starts_with(b"RIFF");
            if !is_mp3 && !is_wav {
                errors.push(format!("Generated audio format unrecognized: {file_name}"));
            }
        }
        Err(e) => errors.push(format!("Failed to read audio header: {e}")),
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};
    use tempfile::TempDir;

    fn write_png(path: &Path, w: u32, h: u32, seed: u8) {
        let img = ImageBuffer::from_fn(w, h, |x, y| {
            Rgb([
                ((x.wrapping_mul(3).wrapping_add(y) as u8).wrapping_add(seed)),
                ((x.wrapping_add(y.wrapping_mul(7)) as u8).wrapping_add(seed)),
                ((x ^ y) as u8).wrapping_add(seed),
            ])
        });
        img.save(path).unwrap();
    }

    #[test]
    fn validates_image_and_motion_prompts_via_yaml_rules() {
        let valid_img = "16:9 full-bleed frame of a Victorian manor in moonlight, charcoal palette, STYLE LOCK: 2.5D dark comic-book illustration.";
        assert!(validate_image_prompt(valid_img).unwrap().is_empty());

        let bad_victor = "16:9 frame of Victor standing in moonlight, charcoal palette, STYLE LOCK: 2.5D dark comic-book illustration.";
        let errs = validate_image_prompt(bad_victor).unwrap();
        assert_eq!(errs.len(), 1);
        assert!(errs[0].contains("reference image"));

        assert!(validate_image_prompt("   ").unwrap().len() == 1);

        // Missing camera language is warn-only (D-98), not a blocking error.
        assert!(validate_motion_prompt("a quiet fog drifting? no just fog")
            .unwrap()
            .is_empty());
        assert_eq!(
            validate_motion_prompt_warnings("a still hallway")
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            validate_motion_prompt(&"slow ".repeat(1100)).unwrap().len(),
            1
        );
    }

    #[test]
    fn validates_generated_images_rejecting_ref_dims_ratio_and_duplicates() {
        let tmp = TempDir::new().unwrap();
        let good = tmp.path().join("good.png");
        write_png(&good, 640, 360, 1);
        assert!(
            validate_generated_image(&good, None).is_empty(),
            "good: {:?}",
            validate_generated_image(&good, None)
        );

        let ref_dims = tmp.path().join("ref_dims.png");
        write_png(&ref_dims, 1672, 941, 2);
        let ref_errs = validate_generated_image(&ref_dims, None);
        assert!(
            ref_errs.iter().any(|e| e.contains("1672x941")),
            "got {ref_errs:?}"
        );

        let square = tmp.path().join("square.png");
        write_png(&square, 400, 400, 3);
        let sq_errs = validate_generated_image(&square, None);
        assert!(
            sq_errs.iter().any(|e| e.contains("aspect ratio")),
            "got {sq_errs:?}"
        );

        let dup = tmp.path().join("dup.png");
        write_png(&dup, 640, 360, 1);
        let dup_errs = validate_generated_image(&dup, Some(&good));
        assert!(
            dup_errs.iter().any(|e| e.contains("identical")),
            "got {dup_errs:?}"
        );
    }

    #[test]
    fn validates_video_and_audio_containers() {
        let tmp = TempDir::new().unwrap();

        let small_mp4 = tmp.path().join("small.mp4");
        fs::write(&small_mp4, b"\x00\x00\x00\x18ftypmp42").unwrap();
        assert!(!validate_generated_video(&small_mp4).is_empty());

        let mut valid_mp4_bytes = b"\x00\x00\x00\x18ftypmp42".to_vec();
        valid_mp4_bytes.resize(60_000, 0);
        let good_mp4 = tmp.path().join("good.mp4");
        fs::write(&good_mp4, valid_mp4_bytes).unwrap();
        assert!(validate_generated_video(&good_mp4).is_empty());

        let mut valid_webm_bytes = vec![0x1a, 0x45, 0xdf, 0xa3];
        valid_webm_bytes.resize(60_000, 0);
        let good_webm = tmp.path().join("good.webm");
        fs::write(&good_webm, valid_webm_bytes).unwrap();
        assert!(validate_generated_video(&good_webm).is_empty());

        let mut bad_bytes = vec![0u8; 60_000];
        bad_bytes[0] = 0x99;
        let bad_vid = tmp.path().join("bad.mp4");
        fs::write(&bad_vid, bad_bytes).unwrap();
        assert!(validate_generated_video(&bad_vid)
            .iter()
            .any(|e| e.contains("container")));

        let mut mp3_bytes = b"ID3\x04\x00".to_vec();
        mp3_bytes.resize(2_000, 0);
        let good_mp3 = tmp.path().join("good.mp3");
        fs::write(&good_mp3, mp3_bytes).unwrap();
        assert!(validate_generated_audio(&good_mp3).is_empty());

        let mut wav_bytes = b"RIFF".to_vec();
        wav_bytes.resize(2_000, 0);
        let good_wav = tmp.path().join("good.wav");
        fs::write(&good_wav, wav_bytes).unwrap();
        assert!(validate_generated_audio(&good_wav).is_empty());

        let bad_audio = tmp.path().join("bad.mp3");
        fs::write(&bad_audio, vec![0u8; 2_000]).unwrap();
        assert!(!validate_generated_audio(&bad_audio).is_empty());
    }
}
