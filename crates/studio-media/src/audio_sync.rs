//! Master audio synchronization, 2-stage chunked SFX mixing, and auto-ducked BGM beds.
//!
//! Mirrors `app/sfx_mixer.py::mix_sfx_and_bgm_onto_track` and
//! `scripts/build-master-voiceover-sync.py`. Never falls back to pink noise or silence
//! for missing voiceover narration.

use crate::bgm::{build_bgm_ducking_filtergraph, BgmDuckingOptions};
use crate::error::MediaError;
use crate::ffmpeg::{
    clip_duration_seconds, ffmpeg_video_encode_args, format_concat_entry, probe_video_mp4,
    run_command_with_timeout, tail_str, which_bin, AssemblePlanItem,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;

/// Number of SFX inputs mixed per FFmpeg stage-1 chunk (keeps Windows command lines short).
pub const SFX_CHUNK_SIZE: usize = 16;

/// One scene slot on the synchronized episode timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineItem {
    pub scene_number: u32,
    pub start_time: f64,
    pub end_time: f64,
    pub rendered_duration: f64,
    pub edl_duration: f64,
    pub audio_path: PathBuf,
    pub audio_duration: f64,
}

/// One scheduled SFX cue from `sfx_plan.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfxCue {
    pub scene_number: u32,
    pub sfx_id: String,
    #[serde(default)]
    pub offset_s: Option<f64>,
    #[serde(default)]
    pub volume: Option<f64>,
    #[serde(default)]
    pub max_duration_s: Option<f64>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// One audio asset entry in the discovered SFX catalog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfxCatalogEntry {
    pub id: String,
    pub name: String,
    pub category: String,
    pub rel_path: String,
    pub path: PathBuf,
}

/// Sync strategy used by `sync_master_voiceover`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    /// Story mode: untouched voiceover; video slices conform via `tpad` freeze-frame/trim.
    AudioDriven,
    /// Legacy EDL mode: audio segments adjust via `atempo` + `apad` to match fixed EDL video slots.
    VideoDriven,
}

/// Options controlling `sync_master_voiceover`.
#[derive(Debug, Clone)]
pub struct SyncOptions {
    pub mode: Option<SyncMode>,
    pub fast_remix: bool,
    pub bgm_track: Option<PathBuf>,
    pub bgm_volume: f64,
    pub sfx_cues: Vec<SfxCue>,
    pub sfx_catalog: Vec<SfxCatalogEntry>,
    pub sfx_boost: f64,
    pub output_name: String,
    pub audio_dir: PathBuf,
    pub gpu_enabled: bool,
    pub cq: u32,
}

impl SyncOptions {
    pub fn new(audio_dir: PathBuf) -> Self {
        Self {
            mode: None,
            fast_remix: false,
            bgm_track: None,
            bgm_volume: 0.48,
            sfx_cues: Vec::new(),
            sfx_catalog: Vec::new(),
            sfx_boost: 2.85,
            output_name: "final_master_with_voiceover.mp4".to_string(),
            audio_dir,
            gpu_enabled: false,
            cq: 18,
        }
    }
}

/// Result summary returned after `sync_master_voiceover` finishes and verifies the master MP4.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncResult {
    pub output_mp4: PathBuf,
    pub master_track_wav: PathBuf,
    pub timeline: Vec<TimelineItem>,
    pub total_duration_s: f64,
    pub mode: SyncMode,
    pub clips_restored: usize,
}

/// Hard-clamp FFmpeg `atempo` rate into FFmpeg's valid range `[0.5, 2.0]`.
#[inline]
pub fn clamp_atempo(speed: f64) -> f64 {
    if !speed.is_finite() {
        return 1.0;
    }
    speed.clamp(0.5, 2.0)
}

/// Compute the video-driven `atempo` factor matching `scripts/build-master-voiceover-sync.py`.
///
/// Returns `Some(speed)` in `[1.0, 1.35]` (clamped safely within `[0.5, 2.0]`) when natural
/// narration exceeds the clip slot minus 50ms, or `None` when narration already fits.
pub fn compute_video_driven_atempo(audio_dur: f64, rendered_dur: f64) -> Option<f64> {
    if audio_dur > rendered_dur - 0.05 {
        let target_window = (rendered_dur - 0.1).max(0.5);
        let raw = audio_dur / target_window;
        let speed = clamp_atempo(raw.clamp(1.0, 1.35));
        Some(speed)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ActiveSfxCue {
    pub path: PathBuf,
    pub delay_ms: u64,
    pub duration_s: f64,
    pub volume: f64,
}

/// Build the FFmpeg filtergraph for one chunk (up to 16) of `-16 LUFS` normalized SFX cues.
pub fn build_sfx_chunk_filtergraph(chunk_len: usize, cues: &[(u64, f64, f64)]) -> String {
    let mut lines = Vec::with_capacity(chunk_len + 2);
    lines.push("[0:a]aformat=sample_rates=48000:channel_layouts=stereo[vo]".to_string());
    let mut mix_labels = vec!["[vo]".to_string()];

    for (idx, &(delay_ms, dur_s, vol)) in cues.iter().enumerate() {
        let input_idx = idx + 1;
        let fade_out_start = (dur_s - 0.28).max(0.1);
        let label = format!("[sfx{input_idx}]");
        lines.push(format!(
            "[{input_idx}:a]aformat=sample_rates=48000:channel_layouts=stereo,\
silenceremove=start_periods=1:start_threshold=-45dB:start_duration=0.04,\
atrim=0:{dur_s:.3},asetpts=PTS-STARTPTS,\
loudnorm=I=-16:TP=-1.5:LRA=11,\
afade=t=in:st=0:d=0.05,afade=t=out:st={fade_out_start:.3}:d=0.25,\
volume={vol:.3},adelay={delay_ms}|{delay_ms}{label}"
        ));
        mix_labels.push(label);
    }

    lines.push(format!(
        "{}amix=inputs={}:duration=first:normalize=0,\
alimiter=limit=0.92:attack=5:release=50[aout]",
        mix_labels.join(""),
        mix_labels.len()
    ));
    lines.join(";")
}

/// Mix scene-aligned `-16 LUFS` SFX cues (in 16-input chunks) and pre-normalized `-18 LUFS`
/// sidechain-ducked horror BGM onto `voiceover_wav`.
///
/// Mirrors `app/sfx_mixer.py::mix_sfx_and_bgm_onto_track`.
#[allow(clippy::too_many_arguments)]
pub fn mix_sfx_and_bgm_onto_track(
    voiceover_wav: &Path,
    timeline: &[TimelineItem],
    sfx_cues: &[SfxCue],
    catalog: &[SfxCatalogEntry],
    output_wav: &Path,
    bgm_track: Option<&Path>,
    bgm_volume: f64,
    sfx_boost: f64,
) -> Result<PathBuf, MediaError> {
    if !voiceover_wav.is_file() {
        return Err(MediaError::InvalidInput(format!(
            "Voiceover track does not exist: {}",
            voiceover_wav.display()
        )));
    }
    if bgm_track.is_some() && !(bgm_volume.is_finite() && bgm_volume > 0.0 && bgm_volume <= 1.0) {
        return Err(MediaError::InvalidInput(format!(
            "bgm_volume must be in (0.0, 1.0], got {bgm_volume}"
        )));
    }
    let ffmpeg = which_bin("ffmpeg")?;
    let out_parent = output_wav
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(out_parent)?;

    let timeline_by_scene: HashMap<u32, &TimelineItem> = timeline
        .iter()
        .map(|item| (item.scene_number, item))
        .collect();
    let catalog_by_id: HashMap<String, &SfxCatalogEntry> = catalog
        .iter()
        .map(|entry| (entry.id.to_ascii_lowercase(), entry))
        .collect();

    let mut active_cues: Vec<ActiveSfxCue> = Vec::new();
    for cue in sfx_cues {
        let Some(slot) = timeline_by_scene.get(&cue.scene_number) else {
            continue;
        };
        let key = cue.sfx_id.trim().to_ascii_lowercase();
        let Some(entry) = catalog_by_id.get(&key) else {
            continue;
        };
        if !entry.path.is_file() {
            continue;
        }
        let offset = cue.offset_s.unwrap_or(0.0).max(0.0);
        let start_s = slot.start_time + offset;
        let slot_dur = if slot.rendered_duration > 0.0 {
            slot.rendered_duration
        } else {
            5.0
        };
        let max_dur = cue.max_duration_s.unwrap_or(3.5);
        let dur_s = max_dur.min(slot_dur).max(1.0);
        let raw_vol = cue.volume.unwrap_or(0.30);
        let vol = (raw_vol * sfx_boost).clamp(0.55, 1.15);
        let delay_ms = (start_s * 1000.0).round().max(0.0) as u64;
        active_cues.push(ActiveSfxCue {
            path: entry.path.clone(),
            delay_ms,
            duration_s: dur_s,
            volume: vol,
        });
    }

    let tmp = TempDir::new_in(out_parent)?;
    let mut current_track = voiceover_wav.to_path_buf();

    // Stage 1: Mix scheduled SFX cues in chunks of 16, loudnormed to -16 LUFS.
    if !active_cues.is_empty() {
        for (chunk_idx, chunk) in active_cues.chunks(SFX_CHUNK_SIZE).enumerate() {
            let sfx_mixed = tmp.path().join(format!("vo_plus_sfx_{chunk_idx}.wav"));
            let mut cmd = Command::new(&ffmpeg);
            cmd.args(["-y", "-i"]).arg(&current_track);
            let mut specs = Vec::with_capacity(chunk.len());
            for cue in chunk {
                cmd.arg("-i").arg(&cue.path);
                specs.push((cue.delay_ms, cue.duration_s, cue.volume));
            }
            let fg = build_sfx_chunk_filtergraph(chunk.len(), &specs);
            cmd.args([
                "-filter_complex",
                &fg,
                "-map",
                "[aout]",
                "-ar",
                "48000",
                "-ac",
                "2",
            ])
            .arg(&sfx_mixed);

            let out = run_command_with_timeout(
                &mut cmd,
                &format!("ffmpeg sfx mix chunk {chunk_idx}"),
                Duration::from_secs(600),
            )?;
            if !out.status.success() || !sfx_mixed.is_file() {
                return Err(MediaError::CommandFailed {
                    cmd: format!("ffmpeg sfx mix chunk {chunk_idx}"),
                    status: out.status.code(),
                    stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 800),
                });
            }
            current_track = sfx_mixed;
        }
    }

    // Stage 2: Pre-normalize BGM once (-18 LUFS), then loop with gentle sidechain ducking.
    if let Some(bgm_path) = bgm_track.filter(|p| p.is_file()) {
        let bgm_norm = tmp.path().join("bgm_norm.wav");
        let mut norm_cmd = Command::new(&ffmpeg);
        norm_cmd
            .args(["-y", "-i"])
            .arg(bgm_path)
            .args([
                "-af",
                "aformat=sample_rates=48000:channel_layouts=stereo,loudnorm=I=-18:TP=-1.5:LRA=11",
                "-ar",
                "48000",
                "-ac",
                "2",
            ])
            .arg(&bgm_norm);
        let norm_out = run_command_with_timeout(
            &mut norm_cmd,
            "ffmpeg bgm loudnorm",
            Duration::from_secs(180),
        )?;
        let bgm_input = if norm_out.status.success() && bgm_norm.is_file() {
            bgm_norm.as_path()
        } else {
            bgm_path
        };

        let total_dur = timeline
            .iter()
            .map(|item| item.start_time + item.rendered_duration)
            .fold(0.0f64, f64::max);
        let fade_out_start = if total_dur > 8.0 {
            Some((total_dur - 4.0).max(0.0))
        } else {
            None
        };
        let bgm_fg = build_bgm_ducking_filtergraph(&BgmDuckingOptions {
            bgm_volume,
            duck_threshold: 0.055,
            duck_ratio: 2.0,
            attack_ms: 35.0,
            release_ms: 450.0,
            fade_out_start,
            fade_out_duration: 4.0,
            lowpass_hz: 9500,
            normalize_bgm: false,
        })?;

        let mut bgm_cmd = Command::new(&ffmpeg);
        bgm_cmd
            .args(["-y", "-i"])
            .arg(&current_track)
            .args(["-stream_loop", "-1", "-i"])
            .arg(bgm_input)
            .args([
                "-filter_complex",
                &bgm_fg,
                "-map",
                "[mix]",
                "-ar",
                "48000",
                "-ac",
                "2",
                "-shortest",
            ])
            .arg(output_wav);

        let out = run_command_with_timeout(
            &mut bgm_cmd,
            "ffmpeg bgm ducking mix",
            Duration::from_secs(600),
        )?;
        if !out.status.success() || !output_wav.is_file() {
            let _ = std::fs::remove_file(output_wav);
            return Err(MediaError::CommandFailed {
                cmd: "ffmpeg bgm ducking mix".to_string(),
                status: out.status.code(),
                stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 800),
            });
        }
        return Ok(output_wav.to_path_buf());
    }

    std::fs::copy(&current_track, output_wav)?;
    Ok(output_wav.to_path_buf())
}

/// Build an audio-driven continuous Story timeline matching exact chunk/scene timings.
///
/// Mirrors `scripts/build-master-voiceover-sync.py::_build_story_timeline`.
/// Fails closed if any scene's voiceover MP3 is missing (never synthesizes silence).
pub fn build_story_timeline(
    edl: &[AssemblePlanItem],
    audio_dir: &Path,
    alignment_path: Option<&Path>,
) -> Result<Vec<TimelineItem>, MediaError> {
    let mut span_by_scene: HashMap<u32, f64> = HashMap::new();
    if let Some(ap) = alignment_path.filter(|p| p.is_file()) {
        let raw = std::fs::read_to_string(ap)?;
        let parsed: serde_json::Value = serde_json::from_str(&raw)?;
        if let Some(chunks) = parsed.get("chunks").and_then(|c| c.as_array()) {
            for ch in chunks {
                if let Some(spans) = ch.get("spans").and_then(|s| s.as_array()) {
                    for sp in spans {
                        let Some(sn) = sp
                            .get("scene_number")
                            .and_then(|v| v.as_u64())
                            .map(|v| v as u32)
                        else {
                            continue;
                        };
                        let start_s = sp.get("start_s").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let end_s = sp.get("end_s").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let dur = (end_s - start_s).max(0.25);
                        *span_by_scene.entry(sn).or_insert(0.0) += dur;
                    }
                }
            }
        }
    }

    let mut timeline = Vec::with_capacity(edl.len());
    let mut curr_time = 0.0f64;
    for item in edl {
        let num = item.scene_number;
        let audio_path = audio_dir.join(format!("scene-{num:03}.mp3"));
        if !audio_path.is_file() {
            return Err(MediaError::InvalidInput(format!(
                "Missing voiceover audio file for scene {num}: {}",
                audio_path.display()
            )));
        }
        let aud_dur = match span_by_scene.get(&num) {
            Some(&d) if d.is_finite() && d > 0.0 => d,
            _ => clip_duration_seconds(&audio_path)?,
        };
        let edl_dur = item.rendered_duration();
        timeline.push(TimelineItem {
            scene_number: num,
            start_time: curr_time,
            end_time: curr_time + aud_dur,
            rendered_duration: aud_dur,
            edl_duration: edl_dur,
            audio_path,
            audio_duration: aud_dur,
        });
        curr_time += aud_dur;
    }
    Ok(timeline)
}

fn fit_video_to_audio_timeline(
    ffmpeg: &Path,
    final_no_vo: &Path,
    edl: &[AssemblePlanItem],
    timeline: &[TimelineItem],
    temp_dir: &Path,
    out_video: &Path,
    gpu_enabled: bool,
    cq: u32,
) -> Result<PathBuf, MediaError> {
    let mut edl_start = 0.0f64;
    let mut edl_windows: HashMap<u32, (f64, f64)> = HashMap::new();
    for item in edl {
        let dur = item.rendered_duration();
        edl_windows.insert(item.scene_number, (edl_start, dur));
        edl_start += dur;
    }

    let mut vconcat_lines = Vec::with_capacity(timeline.len());
    for item in timeline {
        let sn = item.scene_number;
        let &(src_start, src_dur) = edl_windows.get(&sn).ok_or_else(|| {
            MediaError::InvalidInput(format!("Scene {sn} missing from EDL windows"))
        })?;
        let target_dur = item.rendered_duration;
        let fitted = temp_dir.join(format!("vfit-{sn:03}.mp4"));
        let extra = (target_dur - src_dur).max(0.0);
        let vf = if extra > 0.02 {
            format!(
                "tpad=stop_mode=clone:stop_duration={:.4},fps=30,format=yuv420p",
                extra + 0.25
            )
        } else {
            "fps=30,format=yuv420p".to_string()
        };

        let mut cmd = Command::new(ffmpeg);
        cmd.args([
            "-y",
            "-ss",
            &format!("{src_start:.4}"),
            "-t",
            &format!("{src_dur:.4}"),
            "-i",
        ])
        .arg(final_no_vo)
        .args(["-vf", &vf, "-t", &format!("{target_dur:.4}"), "-an"])
        .args(ffmpeg_video_encode_args(gpu_enabled, cq))
        .arg(&fitted);

        let out = run_command_with_timeout(
            &mut cmd,
            &format!("ffmpeg vfit scene {sn:03}"),
            Duration::from_secs(300),
        )?;
        if !out.status.success() || !fitted.is_file() {
            return Err(MediaError::CommandFailed {
                cmd: format!("ffmpeg vfit scene {sn:03}"),
                status: out.status.code(),
                stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 500),
            });
        }
        let abs_fitted = std::fs::canonicalize(&fitted).unwrap_or(fitted);
        vconcat_lines.push(format_concat_entry(&abs_fitted));
    }

    let vconcat_file = temp_dir.join("concat_video.txt");
    std::fs::write(&vconcat_file, format!("{}\n", vconcat_lines.join("\n")))?;

    let mut concat_cmd = Command::new(ffmpeg);
    concat_cmd
        .args(["-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(&vconcat_file)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(out_video);
    let out = run_command_with_timeout(
        &mut concat_cmd,
        "ffmpeg vconcat story",
        Duration::from_secs(600),
    )?;
    if !out.status.success() || !out_video.is_file() {
        let _ = std::fs::remove_file(out_video);
        return Err(MediaError::CommandFailed {
            cmd: "ffmpeg vconcat story".to_string(),
            status: out.status.code(),
            stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 500),
        });
    }
    Ok(out_video.to_path_buf())
}

/// Synchronize per-scene VoiceStudio voiceovers with `final_no_voiceover.mp4` and optionally
/// mix SFX + auto-ducked BGM and slice voiced scene clips.
///
/// Supports both audio-driven Story sync (zero `atempo`, video conforms to audio) and
/// legacy video-driven sync (`atempo` clamped `[0.5, 2.0]` + `apad`).
pub fn sync_master_voiceover(
    out_dir: &Path,
    edl: &[AssemblePlanItem],
    opts: &SyncOptions,
) -> Result<SyncResult, MediaError> {
    if edl.is_empty() {
        return Err(MediaError::InvalidInput("EDL is empty".to_string()));
    }
    let final_no_vo = out_dir.join("final_no_voiceover.mp4");
    if !final_no_vo.is_file() {
        return Err(MediaError::InvalidInput(format!(
            "Missing master video: {}",
            final_no_vo.display()
        )));
    }
    let ffmpeg = which_bin("ffmpeg")?;
    let clips_dir = out_dir.join("clips");
    std::fs::create_dir_all(&clips_dir)?;

    let master_story_wav = out_dir.join("master_story_voiceover.wav");
    let audio_dir_is_story = opts
        .audio_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n == "audio_story")
        .unwrap_or(false);
    let mode = match opts.mode {
        Some(SyncMode::AudioDriven) => SyncMode::AudioDriven,
        Some(SyncMode::VideoDriven) => SyncMode::VideoDriven,
        None if audio_dir_is_story && master_story_wav.is_file() => SyncMode::AudioDriven,
        None => SyncMode::VideoDriven,
    };

    let temp_dir = TempDir::new_in(out_dir)?;
    let master_track = out_dir.join("master_synchronized_voiceover.wav");
    let timeline: Vec<TimelineItem>;
    let video_source_for_mux: PathBuf;

    if mode == SyncMode::AudioDriven {
        if master_story_wav.is_file() {
            let align_path = out_dir.join("story_alignment.json");
            timeline = build_story_timeline(edl, &opts.audio_dir, Some(&align_path))?;

            let mut prep_cmd = Command::new(&ffmpeg);
            prep_cmd
                .args(["-y", "-i"])
                .arg(&master_story_wav)
                .args(["-ar", "48000", "-ac", "2", "-c:a", "pcm_s16le"])
                .arg(&master_track);
            let out = run_command_with_timeout(
                &mut prep_cmd,
                "ffmpeg story master wav",
                Duration::from_secs(300),
            )?;
            if !out.status.success() || !master_track.is_file() {
                return Err(MediaError::CommandFailed {
                    cmd: "ffmpeg story master wav".to_string(),
                    status: out.status.code(),
                    stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 500),
                });
            }
        } else {
            // Per-scene AudioDriven sync: keep every generated audio clip 100% untouched
            // (zero atempo, zero truncation, zero padding/speed-warping).
            timeline = build_story_timeline(edl, &opts.audio_dir, None)?;
            let mut concat_lines = Vec::with_capacity(timeline.len());
            for item in &timeline {
                let nat_wav = temp_dir
                    .path()
                    .join(format!("nat-{:03}.wav", item.scene_number));
                let mut cmd = Command::new(&ffmpeg);
                cmd.args(["-y", "-i"])
                    .arg(&item.audio_path)
                    .args(["-ar", "48000", "-ac", "2", "-c:a", "pcm_s16le"])
                    .arg(&nat_wav);
                let out = run_command_with_timeout(
                    &mut cmd,
                    &format!("ffmpeg decode natural audio scene {:03}", item.scene_number),
                    Duration::from_secs(120),
                )?;
                if !out.status.success() || !nat_wav.is_file() {
                    return Err(MediaError::CommandFailed {
                        cmd: format!("ffmpeg decode natural audio scene {:03}", item.scene_number),
                        status: out.status.code(),
                        stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 500),
                    });
                }
                let abs_wav = std::fs::canonicalize(&nat_wav).unwrap_or(nat_wav);
                concat_lines.push(format_concat_entry(&abs_wav));
            }
            let concat_list = temp_dir.path().join("concat_natural_audio.txt");
            std::fs::write(&concat_list, format!("{}\n", concat_lines.join("\n")))?;
            let mut concat_cmd = Command::new(&ffmpeg);
            concat_cmd
                .args(["-y", "-f", "concat", "-safe", "0", "-i"])
                .arg(&concat_list)
                .args(["-c", "copy"])
                .arg(&master_track);
            let out = run_command_with_timeout(
                &mut concat_cmd,
                "ffmpeg concat natural audio",
                Duration::from_secs(300),
            )?;
            if !out.status.success() || !master_track.is_file() {
                return Err(MediaError::CommandFailed {
                    cmd: "ffmpeg concat natural audio".to_string(),
                    status: out.status.code(),
                    stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 500),
                });
            }
        }

        let conformed_vid = out_dir.join("final_no_voiceover_story.mp4");
        let conformed_size = std::fs::metadata(&conformed_vid)
            .map(|m| m.len())
            .unwrap_or(0);
        video_source_for_mux = if opts.fast_remix && conformed_size > 1_000_000 {
            conformed_vid
        } else {
            fit_video_to_audio_timeline(
                &ffmpeg,
                &final_no_vo,
                edl,
                &timeline,
                temp_dir.path(),
                &conformed_vid,
                opts.gpu_enabled,
                opts.cq,
            )?
        };
    } else {
        let mut built_timeline = Vec::with_capacity(edl.len());
        let mut curr_time = 0.0f64;
        for item in edl {
            let num = item.scene_number;
            let rend_dur = item.rendered_duration();
            if !rend_dur.is_finite() || rend_dur <= 0.0 {
                return Err(MediaError::InvalidInput(format!(
                    "Scene {num} has invalid rendered duration {rend_dur}"
                )));
            }
            let audio_path = opts.audio_dir.join(format!("scene-{num:03}.mp3"));
            if !audio_path.is_file() {
                return Err(MediaError::InvalidInput(format!(
                    "Missing voiceover audio file for scene {num}: {}",
                    audio_path.display()
                )));
            }
            let audio_dur = clip_duration_seconds(&audio_path)?;
            built_timeline.push(TimelineItem {
                scene_number: num,
                start_time: curr_time,
                end_time: curr_time + rend_dur,
                rendered_duration: rend_dur,
                edl_duration: rend_dur,
                audio_path,
                audio_duration: audio_dur,
            });
            curr_time += rend_dur;
        }
        timeline = built_timeline;

        let mut concat_lines = Vec::with_capacity(timeline.len());
        for item in &timeline {
            let target_seg = temp_dir
                .path()
                .join(format!("seg-{:03}.wav", item.scene_number));
            let filter_str =
                match compute_video_driven_atempo(item.audio_duration, item.rendered_duration) {
                    Some(speed) => format!(
                        "atempo={speed:.4},apad=whole_dur={:.4}",
                        item.rendered_duration
                    ),
                    None => format!("apad=whole_dur={:.4}", item.rendered_duration),
                };
            let mut cmd = Command::new(&ffmpeg);
            cmd.args(["-y", "-i"])
                .arg(&item.audio_path)
                .args([
                    "-filter_complex",
                    &format!("[0:a]{filter_str}[a]"),
                    "-map",
                    "[a]",
                    "-t",
                    &format!("{:.4}", item.rendered_duration),
                    "-ar",
                    "48000",
                    "-ac",
                    "2",
                ])
                .arg(&target_seg);
            let out = run_command_with_timeout(
                &mut cmd,
                &format!("ffmpeg pad audio scene {:03}", item.scene_number),
                Duration::from_secs(120),
            )?;
            if !out.status.success() || !target_seg.is_file() {
                return Err(MediaError::CommandFailed {
                    cmd: format!("ffmpeg pad audio scene {:03}", item.scene_number),
                    status: out.status.code(),
                    stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 500),
                });
            }
            let abs_seg = std::fs::canonicalize(&target_seg).unwrap_or(target_seg);
            concat_lines.push(format_concat_entry(&abs_seg));
        }

        let concat_list = temp_dir.path().join("concat_audio.txt");
        std::fs::write(&concat_list, format!("{}\n", concat_lines.join("\n")))?;

        let mut concat_cmd = Command::new(&ffmpeg);
        concat_cmd
            .args(["-y", "-f", "concat", "-safe", "0", "-i"])
            .arg(&concat_list)
            .args(["-c", "copy"])
            .arg(&master_track);
        let out = run_command_with_timeout(
            &mut concat_cmd,
            "ffmpeg concat voiceover",
            Duration::from_secs(300),
        )?;
        if !out.status.success() || !master_track.is_file() {
            return Err(MediaError::CommandFailed {
                cmd: "ffmpeg concat voiceover".to_string(),
                status: out.status.code(),
                stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 500),
            });
        }
        video_source_for_mux = final_no_vo;
    }

    // Optional Step 2b: mix SFX cues + auto-ducked dark horror BGM bed.
    if !opts.sfx_cues.is_empty() || opts.bgm_track.is_some() {
        let mixed_track = out_dir.join("master_synchronized_with_sfx_bgm.wav");
        mix_sfx_and_bgm_onto_track(
            &master_track,
            &timeline,
            &opts.sfx_cues,
            &opts.sfx_catalog,
            &mixed_track,
            opts.bgm_track.as_deref(),
            opts.bgm_volume,
            opts.sfx_boost,
        )?;
        std::fs::rename(&mixed_track, &master_track)?;
    }

    // Step 3: Mux video + synchronized master audio atomically.
    let master_vo = out_dir.join(&opts.output_name);
    let temp_vo = out_dir.join(format!(".tmp_{}", opts.output_name));
    let mut mux_cmd = Command::new(&ffmpeg);
    mux_cmd
        .args(["-y", "-i"])
        .arg(&video_source_for_mux)
        .args(["-i"])
        .arg(&master_track)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-ar",
            "48000",
            "-shortest",
            "-movflags",
            "+faststart",
        ])
        .arg(&temp_vo);
    let out =
        run_command_with_timeout(&mut mux_cmd, "ffmpeg master mux", Duration::from_secs(600))?;
    if !out.status.success() || !temp_vo.is_file() {
        let _ = std::fs::remove_file(&temp_vo);
        return Err(MediaError::CommandFailed {
            cmd: "ffmpeg master mux".to_string(),
            status: out.status.code(),
            stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 1000),
        });
    }
    std::fs::rename(&temp_vo, &master_vo)?;

    // Step 4: Restore individual scene clips (skipped in fast_remix mode).
    let mut clips_restored = 0usize;
    if !opts.fast_remix {
        for item in &timeline {
            let dest_clip = clips_dir.join(format!("scene-{:03}.mp4", item.scene_number));
            let mut slice_cmd = Command::new(&ffmpeg);
            slice_cmd
                .args([
                    "-y",
                    "-ss",
                    &format!("{:.4}", item.start_time),
                    "-t",
                    &format!("{:.4}", item.rendered_duration),
                    "-i",
                ])
                .arg(&video_source_for_mux)
                .args([
                    "-ss",
                    &format!("{:.4}", item.start_time),
                    "-t",
                    &format!("{:.4}", item.rendered_duration),
                    "-i",
                ])
                .arg(&master_track)
                .args([
                    "-map",
                    "0:v:0",
                    "-map",
                    "1:a:0",
                    "-c:v",
                    "copy",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "192k",
                    "-ar",
                    "48000",
                    "-shortest",
                    "-movflags",
                    "+faststart",
                ])
                .arg(&dest_clip);
            let s_out = run_command_with_timeout(
                &mut slice_cmd,
                &format!("ffmpeg slice clip {:03}", item.scene_number),
                Duration::from_secs(120),
            )?;
            if !s_out.status.success() {
                return Err(MediaError::CommandFailed {
                    cmd: format!("ffmpeg slice clip {:03}", item.scene_number),
                    status: s_out.status.code(),
                    stderr: tail_str(&String::from_utf8_lossy(&s_out.stderr), 500),
                });
            }
            clips_restored += 1;
        }
    }

    let total_duration_s = probe_video_mp4(&master_vo)?;
    Ok(SyncResult {
        output_mp4: master_vo,
        master_track_wav: master_track,
        timeline,
        total_duration_s,
        mode,
        clips_restored,
    })
}
