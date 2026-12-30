//! Reusable Horror Background Music (BGM) auto-ducking mixer (D-126).

use crate::error::MediaError;
use crate::ffmpeg::{clip_duration_seconds, run_command_with_timeout, tail_str, which_bin};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Supported audio extensions for reusable BGM tracks.
pub const AUDIO_EXTENSIONS: &[&str] = &["mp3", "wav", "m4a", "flac", "ogg"];

/// Tuning parameters for voice-driven sidechain ducking of background music.
#[derive(Debug, Clone)]
pub struct BgmDuckingOptions {
    pub bgm_volume: f64,
    pub duck_threshold: f64,
    pub duck_ratio: f64,
    pub attack_ms: f64,
    pub release_ms: f64,
    pub fade_out_start: Option<f64>,
    pub fade_out_duration: f64,
    pub lowpass_hz: u32,
    pub normalize_bgm: bool,
}

impl Default for BgmDuckingOptions {
    fn default() -> Self {
        Self {
            bgm_volume: 0.22,
            duck_threshold: 0.035,
            duck_ratio: 5.0,
            attack_ms: 25.0,
            release_ms: 350.0,
            fade_out_start: None,
            fade_out_duration: 4.0,
            lowpass_hz: 3600,
            normalize_bgm: false,
        }
    }
}

/// Return sorted reusable horror BGM audio files inside `bgm_dir`.
pub fn list_music_tracks(bgm_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(bgm_dir) else {
        return Vec::new();
    };
    let mut tracks: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| AUDIO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
                    .unwrap_or(false)
        })
        .collect();
    tracks.sort();
    tracks
}

/// Deterministically pick a reusable BGM track by rotating index.
pub fn select_bgm_track(bgm_dir: &Path, index: usize) -> Option<PathBuf> {
    let tracks = list_music_tracks(bgm_dir);
    if tracks.is_empty() {
        return None;
    }
    Some(tracks[index % tracks.len()].clone())
}

/// Pick the preferred dark horror ambient bed from `music_dir`.
///
/// Mirrors `app/sfx_mixer.py::resolve_default_bgm`.
pub fn resolve_default_bgm(music_dir: &Path) -> Option<PathBuf> {
    let tracks = list_music_tracks(music_dir);
    if tracks.is_empty() {
        return None;
    }
    for preferred in ["es_ambient horror", "00_starter_abyss_drone"] {
        if let Some(track) = tracks.iter().find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.to_ascii_lowercase().contains(preferred))
                .unwrap_or(false)
        }) {
            return Some(track.clone());
        }
    }
    Some(tracks[0].clone())
}

/// Build an FFmpeg filtergraph that loops BGM and ducks it smoothly under voiceover.
///
/// Input `[0:a]` is voiceover+SFX; input `[1:a]` is looped horror BGM.
/// Mirrors `app/bgm.py::build_bgm_ducking_filtergraph`.
pub fn build_bgm_ducking_filtergraph(opts: &BgmDuckingOptions) -> Result<String, MediaError> {
    if !(opts.bgm_volume.is_finite() && opts.bgm_volume > 0.0 && opts.bgm_volume <= 1.0) {
        return Err(MediaError::InvalidInput(format!(
            "bgm_volume must be in (0.0, 1.0], got {}",
            opts.bgm_volume
        )));
    }
    let fade_clause = match opts.fade_out_start {
        Some(start) if start > 0.0 && start.is_finite() => {
            format!(",afade=t=out:st={start:.2}:d={:.2}", opts.fade_out_duration)
        }
        _ => String::new(),
    };
    let norm_clause = if opts.normalize_bgm {
        "loudnorm=I=-18:TP=-1.5:LRA=11,"
    } else {
        ""
    };
    Ok(format!(
        "[0:a]aformat=sample_rates=48000:channel_layouts=stereo,asplit=2[vo_main][vo_sc];\
[1:a]aformat=sample_rates=48000:channel_layouts=stereo,\
{norm_clause}highpass=f=45,lowpass=f={},volume={:.3}{fade_clause}[bgm_shaped];\
[bgm_shaped][vo_sc]sidechaincompress=threshold={}:ratio={}:attack={}:release={}:makeup=1[bgm_ducked];\
[vo_main][bgm_ducked]amix=inputs=2:duration=first:normalize=0,\
alimiter=limit=0.90:attack=3:release=40[mix]",
        opts.lowpass_hz,
        opts.bgm_volume,
        opts.duck_threshold,
        opts.duck_ratio,
        opts.attack_ms,
        opts.release_ms,
    ))
}

/// Mix a looped horror BGM track under `input_mp4` with `-c:v copy` (lossless video).
///
/// Mirrors `app/bgm.py::apply_bgm_to_video`.
pub fn apply_bgm_to_video(
    input_mp4: &Path,
    bgm_track: &Path,
    output_mp4: &Path,
    bgm_volume: f64,
) -> Result<PathBuf, MediaError> {
    if !input_mp4.is_file() {
        return Err(MediaError::InvalidInput(format!(
            "Input video does not exist: {}",
            input_mp4.display()
        )));
    }
    if !bgm_track.is_file() {
        return Err(MediaError::InvalidInput(format!(
            "BGM track does not exist: {}",
            bgm_track.display()
        )));
    }
    let dur = clip_duration_seconds(input_mp4)?;
    let opts = BgmDuckingOptions {
        bgm_volume,
        fade_out_start: Some((dur - 4.0).max(0.0)),
        fade_out_duration: 4.0,
        ..BgmDuckingOptions::default()
    };
    let fg = build_bgm_ducking_filtergraph(&opts)?;
    let ffmpeg = which_bin("ffmpeg")?;
    if let Some(parent) = output_mp4.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-y", "-i"])
        .arg(input_mp4)
        .args(["-stream_loop", "-1", "-i"])
        .arg(bgm_track)
        .args([
            "-filter_complex",
            &fg,
            "-map",
            "0:v:0",
            "-map",
            "[mix]",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-shortest",
            "-movflags",
            "+faststart",
        ])
        .arg(output_mp4);

    let out = run_command_with_timeout(&mut cmd, "ffmpeg apply_bgm", Duration::from_secs(600))?;
    if !out.status.success() || !output_mp4.is_file() {
        let _ = std::fs::remove_file(output_mp4);
        return Err(MediaError::CommandFailed {
            cmd: "ffmpeg apply_bgm".to_string(),
            status: out.status.code(),
            stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 1000),
        });
    }
    Ok(output_mp4.to_path_buf())
}

/// Synthesize a seamless eerie minor-second dark horror drone loop MP3.
///
/// Matches `app/bgm.py::generate_starter_dark_drone`. Note: only for BGM bed testing;
/// never used as a narration/voiceover fallback.
pub fn generate_starter_dark_drone(out_mp3: &Path, duration_s: f64) -> Result<PathBuf, MediaError> {
    if !duration_s.is_finite() || duration_s <= 0.0 {
        return Err(MediaError::InvalidInput(format!(
            "duration_s must be finite and > 0, got {duration_s}"
        )));
    }
    let ffmpeg = which_bin("ffmpeg")?;
    if let Some(parent) = out_mp3.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let fade_out_st = (duration_s - 3.0).max(1.0);
    let fc = format!(
        "sine=frequency=55:duration={duration_s}:sample_rate=48000,volume=0.22[d1];\
sine=frequency=58.27:duration={duration_s}:sample_rate=48000,volume=0.14[d2];\
sine=frequency=110:duration={duration_s}:sample_rate=48000,tremolo=f=0.14:d=0.65,volume=0.08[d3];\
sine=frequency=164.81:duration={duration_s}:sample_rate=48000,tremolo=f=0.18:d=0.80,volume=0.04[d4];\
anoisesrc=color=brown:duration={duration_s}:sample_rate=48000,bandpass=f=220:width_type=q:w=1.2,volume=0.08[w];\
[d1][d2][d3][d4][w]amix=inputs=5:duration=first:normalize=0,\
lowpass=f=1800,afade=t=in:d=3.0,afade=t=out:st={fade_out_st:.2}:d=3.0[out]"
    );

    let mut cmd = Command::new(&ffmpeg);
    cmd.args([
        "-y",
        "-filter_complex",
        &fc,
        "-map",
        "[out]",
        "-c:a",
        "libmp3lame",
        "-b:a",
        "192k",
        "-ar",
        "48000",
        "-ac",
        "2",
    ])
    .arg(out_mp3);

    let out = run_command_with_timeout(
        &mut cmd,
        "ffmpeg starter_dark_drone",
        Duration::from_secs(120),
    )?;
    if !out.status.success() || !out_mp3.is_file() {
        let _ = std::fs::remove_file(out_mp3);
        return Err(MediaError::CommandFailed {
            cmd: "ffmpeg starter_dark_drone".to_string(),
            status: out.status.code(),
            stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 1000),
        });
    }
    Ok(out_mp3.to_path_buf())
}
