//! FFmpeg / FFprobe helpers, Windows-safe concat path formatting, probing, and clip assembly.

use crate::error::MediaError;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Convert a path to an FFmpeg-safe absolute POSIX-style path.
///
/// On Windows, strips verbatim prefixes (`\\?\` and `\\?\UNC\`) and replaces `\` with `/`.
pub fn to_ffmpeg_posix_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(local) = raw.strip_prefix(r"\\?\") {
        local.to_string()
    } else {
        raw.into_owned()
    };
    stripped.replace('\\', "/")
}

/// Format one `file '...'` line for FFmpeg's concat demuxer using `to_ffmpeg_posix_path`.
pub fn format_concat_entry(path: &Path) -> String {
    let posix = to_ffmpeg_posix_path(path).replace('\'', r"'\''");
    format!("file '{posix}'")
}

/// Locate an executable binary on `PATH`.
pub fn which_bin(name: &str) -> Result<PathBuf, MediaError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(MediaError::BinaryNotFound(name.to_string()));
    }
    which::which(trimmed).map_err(|_| MediaError::BinaryNotFound(trimmed.to_string()))
}

/// Return the tail of stderr/stdout for concise diagnostics without leaking huge logs.
pub(crate) fn tail_str(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.trim().to_string();
    }
    let skip = count.saturating_sub(max_chars);
    text.chars()
        .skip(skip)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Spawn a subprocess and wait with a hard timeout, killing the child on expiration.
pub(crate) fn run_command_with_timeout(
    cmd: &mut Command,
    label: &str,
    timeout: Duration,
) -> Result<Output, MediaError> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|err| MediaError::CommandFailed {
        cmd: label.to_string(),
        status: None,
        stderr: err.to_string(),
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(st) => break st,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(MediaError::CommandTimeout {
                        cmd: label.to_string(),
                        timeout_s: timeout.as_secs_f64(),
                    });
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    };

    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Audio level metrics extracted from FFmpeg's `astats` filter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioStats {
    pub peak_db: Option<f64>,
    pub rms_db: Option<f64>,
    pub dc_offset: Option<f64>,
    pub dynamic_range_db: Option<f64>,
    pub flat_factor: Option<f64>,
}

impl AudioStats {
    /// True when no measurable signal exists above `threshold_db` (e.g. `-60.0` dBFS).
    pub fn is_silent(&self, threshold_db: f64) -> bool {
        match (self.peak_db, self.rms_db) {
            (Some(peak), _) if peak.is_finite() => peak <= threshold_db,
            (_, Some(rms)) if rms.is_finite() => rms <= threshold_db,
            _ => true,
        }
    }
}

/// Parse FFmpeg `astats` stderr output (prefers the `Overall` summary section).
pub fn parse_astats_output(stderr: &str) -> AudioStats {
    static NUM_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let num_re = NUM_RE.get_or_init(|| Regex::new(r":\s*([+-]?(?:inf|\d+(?:\.\d+)?))").ok());

    let extract_num = |line: &str| -> Option<f64> {
        let re = num_re.as_ref()?;
        let caps = re.captures(line)?;
        let raw = caps.get(1)?.as_str();
        if raw.eq_ignore_ascii_case("inf") || raw.eq_ignore_ascii_case("+inf") {
            return Some(f64::INFINITY);
        }
        if raw.eq_ignore_ascii_case("-inf") {
            return None;
        }
        raw.parse::<f64>().ok().filter(|v| v.is_finite())
    };

    let target_slice = if let Some(idx) = stderr.rfind("Overall") {
        &stderr[idx..]
    } else {
        stderr
    };

    let mut stats = AudioStats {
        peak_db: None,
        rms_db: None,
        dc_offset: None,
        dynamic_range_db: None,
        flat_factor: None,
    };

    for line in target_slice.lines() {
        let trimmed = line.trim();
        if trimmed.contains("Peak level dB") {
            stats.peak_db = extract_num(trimmed);
        } else if trimmed.contains("RMS level dB") {
            stats.rms_db = extract_num(trimmed);
        } else if trimmed.contains("DC offset") {
            stats.dc_offset = extract_num(trimmed);
        } else if trimmed.contains("Dynamic range") {
            stats.dynamic_range_db = extract_num(trimmed);
        } else if trimmed.contains("Flat factor") {
            stats.flat_factor = extract_num(trimmed);
        }
    }
    stats
}

/// Probe a media file's peak/RMS audio levels in dBFS via FFmpeg `astats`.
pub fn probe_audio_stats(path: &Path) -> Result<AudioStats, MediaError> {
    if !path.is_file() {
        return Err(MediaError::ProbeFailed {
            path: path.to_path_buf(),
            message: "File does not exist".to_string(),
        });
    }
    let ffmpeg = which_bin("ffmpeg")?;
    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-hide_banner", "-nostats", "-i"])
        .arg(path)
        .args(["-af", "astats=metadata=0:reset=0", "-f", "null", "-"]);
    let out = run_command_with_timeout(&mut cmd, "ffmpeg astats", Duration::from_secs(60))?;
    if !out.status.success() {
        return Err(MediaError::CommandFailed {
            cmd: "ffmpeg astats".to_string(),
            status: out.status.code(),
            stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 800),
        });
    }
    Ok(parse_astats_output(&String::from_utf8_lossy(&out.stderr)))
}

/// Detect whether a clip contains an audio stream.
pub fn clip_has_audio(clip: &Path) -> Result<bool, MediaError> {
    let ffprobe = which_bin("ffprobe")?;
    let mut cmd = Command::new(&ffprobe);
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "a",
        "-show_entries",
        "stream=codec_type",
        "-of",
        "csv=p=0",
    ])
    .arg(clip);
    let out =
        run_command_with_timeout(&mut cmd, "ffprobe clip_has_audio", Duration::from_secs(30))?;
    if !out.status.success() {
        return Err(MediaError::ProbeFailed {
            path: clip.to_path_buf(),
            message: tail_str(&String::from_utf8_lossy(&out.stderr), 500),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).contains("audio"))
}

/// Return a media file's duration in seconds via `ffprobe`.
pub fn clip_duration_seconds(clip: &Path) -> Result<f64, MediaError> {
    let ffprobe = which_bin("ffprobe")?;
    let mut cmd = Command::new(&ffprobe);
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "format=duration",
        "-of",
        "default=noprint_wrappers=1:nokey=1",
    ])
    .arg(clip);
    let out = run_command_with_timeout(&mut cmd, "ffprobe duration", Duration::from_secs(30))?;
    if !out.status.success() {
        return Err(MediaError::ProbeFailed {
            path: clip.to_path_buf(),
            message: tail_str(&String::from_utf8_lossy(&out.stderr), 500),
        });
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let duration = raw
        .trim()
        .parse::<f64>()
        .map_err(|_| MediaError::ProbeFailed {
            path: clip.to_path_buf(),
            message: format!("Could not parse duration '{}'", raw.trim()),
        })?;
    if !duration.is_finite() || duration <= 0.0 {
        return Err(MediaError::ProbeFailed {
            path: clip.to_path_buf(),
            message: format!("Non-positive or non-finite duration {duration}"),
        });
    }
    Ok(duration)
}

/// Parse `ffprobe` JSON output for `probe_video_mp4`.
pub(crate) fn parse_ffprobe_video_duration(stdout: &str, path: &Path) -> Result<f64, MediaError> {
    let payload: serde_json::Value =
        serde_json::from_str(stdout).map_err(|err| MediaError::ProbeFailed {
            path: path.to_path_buf(),
            message: format!("ffprobe returned invalid JSON: {err}"),
        })?;
    let obj = payload.as_object().ok_or_else(|| MediaError::ProbeFailed {
        path: path.to_path_buf(),
        message: "ffprobe JSON payload was not an object".to_string(),
    })?;
    let has_video = obj
        .get("streams")
        .and_then(|s| s.as_array())
        .map(|arr| {
            arr.iter()
                .any(|s| s.get("codec_type").and_then(|c| c.as_str()) == Some("video"))
        })
        .unwrap_or(false);
    if !has_video {
        return Err(MediaError::ProbeFailed {
            path: path.to_path_buf(),
            message: "Rendered MP4 has no video stream".to_string(),
        });
    }
    let raw_dur = obj
        .get("format")
        .and_then(|f| f.get("duration"))
        .ok_or_else(|| MediaError::ProbeFailed {
            path: path.to_path_buf(),
            message: "ffprobe output missing format.duration".to_string(),
        })?;
    let duration = match raw_dur {
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok(),
        serde_json::Value::Number(n) => n.as_f64(),
        _ => None,
    }
    .ok_or_else(|| MediaError::ProbeFailed {
        path: path.to_path_buf(),
        message: format!("Rendered MP4 has non-numeric duration {raw_dur}"),
    })?;
    if !duration.is_finite() || duration <= 0.0 {
        return Err(MediaError::ProbeFailed {
            path: path.to_path_buf(),
            message: format!("Rendered MP4 has non-positive duration {duration}"),
        });
    }
    Ok(duration)
}

/// Verify `mp4_path` is a non-empty file containing a valid video stream and return its duration.
pub fn probe_video_mp4(mp4_path: &Path) -> Result<f64, MediaError> {
    if !mp4_path.is_file() {
        return Err(MediaError::ProbeFailed {
            path: mp4_path.to_path_buf(),
            message: "Rendered MP4 does not exist".to_string(),
        });
    }
    let meta = std::fs::metadata(mp4_path)?;
    if meta.len() == 0 {
        return Err(MediaError::ProbeFailed {
            path: mp4_path.to_path_buf(),
            message: "Rendered MP4 is empty (0 bytes)".to_string(),
        });
    }
    let ffprobe = which_bin("ffprobe")?;
    let mut cmd = Command::new(&ffprobe);
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=codec_type:format=duration",
        "-of",
        "json",
    ])
    .arg(mp4_path);
    let out =
        run_command_with_timeout(&mut cmd, "ffprobe probe_video_mp4", Duration::from_secs(30))?;
    if !out.status.success() {
        return Err(MediaError::ProbeFailed {
            path: mp4_path.to_path_buf(),
            message: format!(
                "ffprobe exited with {:?}: {}",
                out.status.code(),
                tail_str(&String::from_utf8_lossy(&out.stderr), 500)
            ),
        });
    }
    parse_ffprobe_video_duration(&String::from_utf8_lossy(&out.stdout), mp4_path)
}

/// Return `(width, height)` of the primary video stream via `ffprobe`.
pub fn probe_video_dimensions(video_path: &Path) -> Result<(u32, u32), MediaError> {
    if !video_path.is_file() {
        return Err(MediaError::ProbeFailed {
            path: video_path.to_path_buf(),
            message: "Video file does not exist".to_string(),
        });
    }
    let ffprobe = which_bin("ffprobe")?;
    let mut cmd = Command::new(&ffprobe);
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=width,height",
        "-of",
        "csv=p=0:s=x",
    ])
    .arg(video_path);
    let out = run_command_with_timeout(&mut cmd, "ffprobe dimensions", Duration::from_secs(15))?;
    if !out.status.success() {
        return Err(MediaError::ProbeFailed {
            path: video_path.to_path_buf(),
            message: tail_str(&String::from_utf8_lossy(&out.stderr), 500),
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let first_line = stdout.lines().next().unwrap_or("").trim();
    let (w_str, h_str) = first_line
        .split_once('x')
        .ok_or_else(|| MediaError::ProbeFailed {
            path: video_path.to_path_buf(),
            message: format!("Unexpected dimension output '{first_line}'"),
        })?;
    let w = w_str
        .trim()
        .parse::<u32>()
        .map_err(|_| MediaError::ProbeFailed {
            path: video_path.to_path_buf(),
            message: format!("Invalid width '{w_str}'"),
        })?;
    let h = h_str
        .trim()
        .parse::<u32>()
        .map_err(|_| MediaError::ProbeFailed {
            path: video_path.to_path_buf(),
            message: format!("Invalid height '{h_str}'"),
        })?;
    if w == 0 || h == 0 {
        return Err(MediaError::ProbeFailed {
            path: video_path.to_path_buf(),
            message: format!("Non-positive dimensions {w}x{h}"),
        });
    }
    Ok((w, h))
}

/// Return FFmpeg H.264 encoder flags for NVENC GPU (`h264_nvenc`) or CPU (`libx264`).
pub fn ffmpeg_video_encode_args(gpu_enabled: bool, cq: u32) -> Vec<String> {
    let q = cq.to_string();
    if gpu_enabled {
        vec![
            "-c:v".to_string(),
            "h264_nvenc".to_string(),
            "-preset".to_string(),
            "p4".to_string(),
            "-rc".to_string(),
            "vbr".to_string(),
            "-cq".to_string(),
            q,
            "-pix_fmt".to_string(),
            "yuv420p".to_string(),
        ]
    } else {
        vec![
            "-c:v".to_string(),
            "libx264".to_string(),
            "-preset".to_string(),
            "medium".to_string(),
            "-crf".to_string(),
            q,
            "-pix_fmt".to_string(),
            "yuv420p".to_string(),
        ]
    }
}

/// Compute the FFmpeg `delogo` rectangle for the bottom-right Google Flow star watermark.
pub fn compute_video_delogo_box(width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    if width < 8 || height < 8 {
        return None;
    }
    let delogo_w = 30u32
        .max((width as f64 * 0.11) as u32)
        .min(width.saturating_sub(4));
    let delogo_h = 30u32
        .max((height as f64 * 0.19) as u32)
        .min(height.saturating_sub(4));
    let margin_x = 5u32.max((width as f64 * 0.02) as u32);
    let margin_y = 5u32.max((height as f64 * 0.04) as u32);
    let delogo_x = width
        .saturating_sub(delogo_w.saturating_add(margin_x))
        .max(1)
        .min(width.saturating_sub(delogo_w + 1));
    let delogo_y = height
        .saturating_sub(delogo_h.saturating_add(margin_y))
        .max(1)
        .min(height.saturating_sub(delogo_h + 1));
    if delogo_w == 0
        || delogo_h == 0
        || delogo_x + delogo_w >= width
        || delogo_y + delogo_h >= height
    {
        return None;
    }
    Some((delogo_x, delogo_y, delogo_w, delogo_h))
}

/// Remove the Google Flow bottom-right star watermark from a video using FFmpeg `delogo`.
///
/// Matches `app/media.py::remove_video_watermark`: skips gracefully if the file or FFmpeg
/// is absent, and replaces the original file only when the cleaned output is non-empty.
pub fn remove_video_watermark(video_path: &Path) -> Result<PathBuf, MediaError> {
    if !video_path.is_file() {
        return Ok(video_path.to_path_buf());
    }
    let ffmpeg = match which_bin("ffmpeg") {
        Ok(bin) => bin,
        Err(_) => {
            tracing::warn!("Video watermark removal skipped: ffmpeg not found on PATH");
            return Ok(video_path.to_path_buf());
        }
    };
    let (w, h) = probe_video_dimensions(video_path).unwrap_or((640, 360));
    let Some((dx, dy, dw, dh)) = compute_video_delogo_box(w, h) else {
        tracing::warn!("Video watermark removal skipped: video dimensions {w}x{h} too small");
        return Ok(video_path.to_path_buf());
    };

    let stem = video_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let ext = video_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("mp4");
    let parent = video_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temp_cleaned = parent.join(format!("{stem}_cleaned.{ext}"));

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-y", "-i"])
        .arg(video_path)
        .args([
            "-vf",
            &format!("delogo=x={dx}:y={dy}:w={dw}:h={dh}:show=0"),
            "-c:v",
            "libx264",
            "-preset",
            "fast",
            "-crf",
            "18",
            "-c:a",
            "copy",
            "-movflags",
            "+faststart",
        ])
        .arg(&temp_cleaned);

    let res = run_command_with_timeout(&mut cmd, "ffmpeg delogo", Duration::from_secs(60));
    match res {
        Ok(out) if out.status.success() => {
            let size = std::fs::metadata(&temp_cleaned)
                .map(|m| m.len())
                .unwrap_or(0);
            if size > 0 {
                std::fs::rename(&temp_cleaned, video_path)?;
            } else {
                let _ = std::fs::remove_file(&temp_cleaned);
            }
        }
        Ok(out) => {
            let _ = std::fs::remove_file(&temp_cleaned);
            tracing::warn!(
                "Video watermark removal skipped (status={:?}): {}",
                out.status.code(),
                tail_str(&String::from_utf8_lossy(&out.stderr), 300)
            );
        }
        Err(err) => {
            let _ = std::fs::remove_file(&temp_cleaned);
            tracing::warn!("Video watermark removal skipped ({err})");
        }
    }
    Ok(video_path.to_path_buf())
}

/// Editorial cut entry for assembling scene clips.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssemblePlanItem {
    pub scene_number: u32,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub playback_rate: f64,
    #[serde(default = "default_transition")]
    pub transition: String,
}

fn default_transition() -> String {
    "cut".to_string()
}

impl AssemblePlanItem {
    /// Duration of this scene after applying `playback_rate`.
    pub fn rendered_duration(&self) -> f64 {
        (self.end_seconds - self.start_seconds) / self.playback_rate
    }
}

/// Build FFmpeg `-filter_complex` expressions with unified 48kHz stereo audio.
///
/// Mirrors `app/jobs.py::build_assemble_filters`.
pub fn build_assemble_filters(
    plan: &[AssemblePlanItem],
    has_audio_list: &[bool],
) -> Result<Vec<String>, MediaError> {
    if plan.len() != has_audio_list.len() {
        return Err(MediaError::InvalidInput(format!(
            "plan length ({}) does not match has_audio_list length ({})",
            plan.len(),
            has_audio_list.len()
        )));
    }
    let mut filters = Vec::with_capacity(plan.len() * 2);
    for (index, item) in plan.iter().enumerate() {
        let start = item.start_seconds;
        let end = item.end_seconds;
        let rate = item.playback_rate;
        if !start.is_finite() || !end.is_finite() || end <= start || start < 0.0 {
            return Err(MediaError::InvalidInput(format!(
                "Scene {} has invalid trim bounds [{start}, {end}]",
                item.scene_number
            )));
        }
        if !rate.is_finite() || !(0.5..=2.0).contains(&rate) {
            return Err(MediaError::InvalidInput(format!(
                "Scene {} playback_rate {rate} must be within [0.5, 2.0]",
                item.scene_number
            )));
        }
        filters.push(format!(
            "[{index}:v]trim=start={start}:end={end},setpts=PTS-STARTPTS,setpts=PTS/{rate}[v{index}]"
        ));
        if has_audio_list[index] {
            filters.push(format!(
                "[{index}:a]atrim=start={start}:end={end},asetpts=PTS-STARTPTS,atempo={rate},aformat=sample_rates=48000:channel_layouts=stereo[a{index}]"
            ));
        } else {
            let dur = (end - start) / rate;
            filters.push(format!(
                "anullsrc=channel_layout=stereo:sample_rate=48000,atrim=duration={dur},asetpts=PTS-STARTPTS,aformat=sample_rates=48000:channel_layouts=stereo[a{index}]"
            ));
        }
    }
    Ok(filters)
}

/// Build the FFmpeg command arguments for assembling `<= 30` clips via `-filter_complex`.
///
/// Always encodes video via `ffmpeg_video_encode_args(gpu_enabled, cq)` instead of `-c:v copy`
/// because FFmpeg rejects stream-copy when `-filter_complex` is active.
pub fn build_assemble_command_args(
    plan: &[AssemblePlanItem],
    clips: &[PathBuf],
    has_audio_list: &[bool],
    output_mp4: &Path,
    gpu_enabled: bool,
    cq: u32,
) -> Result<Vec<String>, MediaError> {
    if plan.is_empty() || plan.len() != clips.len() {
        return Err(MediaError::InvalidInput(
            "assemble plan and clips must be non-empty and equal length".to_string(),
        ));
    }
    let mut filters = build_assemble_filters(plan, has_audio_list)?;
    let concat_inputs: String = (0..plan.len()).map(|i| format!("[v{i}][a{i}]")).collect();
    filters.push(format!(
        "{concat_inputs}concat=n={}:v=1:a=1[edited_video][edited_audio]",
        plan.len()
    ));

    let mut args = vec!["-y".to_string()];
    for clip in clips {
        args.push("-i".to_string());
        args.push(clip.to_string_lossy().into_owned());
    }
    args.extend([
        "-filter_complex".to_string(),
        filters.join(";"),
        "-map".to_string(),
        "[edited_video]".to_string(),
        "-map".to_string(),
        "[edited_audio]".to_string(),
    ]);
    args.extend(ffmpeg_video_encode_args(gpu_enabled, cq));
    args.extend([
        "-c:a".to_string(),
        "aac".to_string(),
        "-ar".to_string(),
        "48000".to_string(),
        "-ac".to_string(),
        "2".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        output_mp4.to_string_lossy().into_owned(),
    ]);
    Ok(args)
}

/// Assemble scene clips into `output_mp4` according to `plan`.
///
/// Properly re-encodes with `h264_nvenc` or `libx264` whenever `-filter_complex` is used
/// (fixing the Python bug in `app/jobs.py` that combined `-filter_complex` with `-c:v copy`).
/// For `> 30` clips, encodes 25-clip chunks first and joins them cleanly with the FFmpeg
/// concat demuxer using `to_ffmpeg_posix_path`.
pub fn assemble_clips(
    plan: &[AssemblePlanItem],
    clips: &[PathBuf],
    output_mp4: &Path,
    gpu_enabled: bool,
    cq: u32,
) -> Result<PathBuf, MediaError> {
    if plan.is_empty() {
        return Err(MediaError::InvalidInput(
            "Assemble plan is empty".to_string(),
        ));
    }
    if plan.len() != clips.len() {
        return Err(MediaError::InvalidInput(format!(
            "plan length ({}) does not match clips length ({})",
            plan.len(),
            clips.len()
        )));
    }
    for clip in clips {
        if !clip.is_file() {
            return Err(MediaError::InvalidInput(format!(
                "Scene clip does not exist: {}",
                clip.display()
            )));
        }
    }
    let ffmpeg = which_bin("ffmpeg")?;
    if let Some(parent) = output_mp4.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }

    if plan.len() <= 30 {
        let has_audio: Vec<bool> = clips
            .iter()
            .map(|c| clip_has_audio(c))
            .collect::<Result<_, _>>()?;
        let args =
            build_assemble_command_args(plan, clips, &has_audio, output_mp4, gpu_enabled, cq)?;
        let mut cmd = Command::new(&ffmpeg);
        cmd.args(&args);
        let out = run_command_with_timeout(&mut cmd, "ffmpeg assemble", Duration::from_secs(1800))?;
        if !out.status.success() || !output_mp4.is_file() {
            let _ = std::fs::remove_file(output_mp4);
            return Err(MediaError::CommandFailed {
                cmd: "ffmpeg assemble".to_string(),
                status: out.status.code(),
                stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 1000),
            });
        }
        return Ok(output_mp4.to_path_buf());
    }

    // Chunk >30 clips into 25-clip chunks to avoid OS command-line length limits.
    let parent = output_mp4
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = TempDir::new_in(parent)?;
    let chunk_size = 25usize;
    let mut chunk_files: Vec<PathBuf> = Vec::new();

    for (chunk_idx, (plan_chunk, clip_chunk)) in plan
        .chunks(chunk_size)
        .zip(clips.chunks(chunk_size))
        .enumerate()
    {
        let chunk_video = tmp
            .path()
            .join(format!("assembly_chunk_{chunk_idx:03}.mp4"));
        let has_audio: Vec<bool> = clip_chunk
            .iter()
            .map(|c| clip_has_audio(c))
            .collect::<Result<_, _>>()?;
        let args = build_assemble_command_args(
            plan_chunk,
            clip_chunk,
            &has_audio,
            &chunk_video,
            gpu_enabled,
            cq,
        )?;
        let mut cmd = Command::new(&ffmpeg);
        cmd.args(&args);
        let out = run_command_with_timeout(
            &mut cmd,
            &format!("ffmpeg assemble chunk {chunk_idx}"),
            Duration::from_secs(1800),
        )?;
        if !out.status.success() || !chunk_video.is_file() {
            return Err(MediaError::CommandFailed {
                cmd: format!("ffmpeg assemble chunk {chunk_idx}"),
                status: out.status.code(),
                stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 1000),
            });
        }
        chunk_files.push(chunk_video);
    }

    // Concat identically-encoded chunks via concat demuxer (lossless -c copy, NO -filter_complex!).
    let concat_list_path = tmp.path().join("concat_chunks.txt");
    let concat_body = chunk_files
        .iter()
        .map(|p| {
            let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            format_concat_entry(&abs)
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(&concat_list_path, concat_body)?;

    let mut merge_cmd = Command::new(&ffmpeg);
    merge_cmd
        .args(["-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(&concat_list_path)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(output_mp4);
    let out = run_command_with_timeout(
        &mut merge_cmd,
        "ffmpeg concat chunks",
        Duration::from_secs(600),
    )?;
    if !out.status.success() || !output_mp4.is_file() {
        let _ = std::fs::remove_file(output_mp4);
        return Err(MediaError::CommandFailed {
            cmd: "ffmpeg concat chunks".to_string(),
            status: out.status.code(),
            stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 1000),
        });
    }
    Ok(output_mp4.to_path_buf())
}

/// Concatenate audio files of matching codec/format using FFmpeg's concat demuxer.
pub fn concat_audio_files(inputs: &[PathBuf], output_path: &Path) -> Result<(), MediaError> {
    if inputs.is_empty() {
        return Err(MediaError::InvalidInput(
            "concat_audio_files requires at least one input".to_string(),
        ));
    }
    for path in inputs {
        if !path.is_file() {
            return Err(MediaError::InvalidInput(format!(
                "Audio input does not exist: {}",
                path.display()
            )));
        }
    }
    let ffmpeg = which_bin("ffmpeg")?;
    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let tmp = TempDir::new_in(parent)?;
    let list_path = tmp.path().join("concat_audio.txt");
    let contents = inputs
        .iter()
        .map(|p| {
            let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            format_concat_entry(&abs)
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(&list_path, contents)?;

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(&list_path)
        .args(["-c", "copy"])
        .arg(output_path);
    let out = run_command_with_timeout(&mut cmd, "ffmpeg concat_audio", Duration::from_secs(600))?;
    if !out.status.success() || !output_path.is_file() {
        let _ = std::fs::remove_file(output_path);
        return Err(MediaError::CommandFailed {
            cmd: "ffmpeg concat_audio".to_string(),
            status: out.status.code(),
            stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 1000),
        });
    }
    Ok(())
}

/// Frame-accurately slice a segment (`[start_s, start_s + duration_s]`) from a multi-shot MP4
/// into a normalized `1280x720` 24fps H.264 video-only clip (no `-c copy` keyframe bleed).
pub fn slice_video_segment(
    input_mp4: &Path,
    start_s: f64,
    duration_s: f64,
    output_mp4: &Path,
) -> Result<PathBuf, MediaError> {
    if !input_mp4.is_file() {
        return Err(MediaError::InvalidInput(format!(
            "slice_video_segment input does not exist: {}",
            input_mp4.display()
        )));
    }
    if !start_s.is_finite() || start_s < 0.0 {
        return Err(MediaError::InvalidInput(format!(
            "slice_video_segment invalid start_s: {start_s}"
        )));
    }
    if !duration_s.is_finite() || duration_s <= 0.05 {
        return Err(MediaError::InvalidInput(format!(
            "slice_video_segment invalid duration_s: {duration_s}"
        )));
    }
    let ffmpeg = which_bin("ffmpeg")?;
    let parent = output_mp4
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-y", "-ss", &format!("{start_s:.4}"), "-i"])
        .arg(input_mp4)
        .args([
            "-t",
            &format!("{duration_s:.4}"),
            "-vf",
            "scale=1280:720:force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2,fps=24,format=yuv420p",
            "-c:v",
            "libx264",
            "-preset",
            "fast",
            "-crf",
            "18",
            "-pix_fmt",
            "yuv420p",
            "-an",
            "-movflags",
            "+faststart",
        ])
        .arg(output_mp4);

    let out = run_command_with_timeout(
        &mut cmd,
        "ffmpeg slice_video_segment",
        Duration::from_secs(300),
    )?;
    if !out.status.success() || !output_mp4.is_file() {
        let _ = std::fs::remove_file(output_mp4);
        return Err(MediaError::CommandFailed {
            cmd: "ffmpeg slice_video_segment".to_string(),
            status: out.status.code(),
            stderr: tail_str(&String::from_utf8_lossy(&out.stderr), 1000),
        });
    }
    Ok(output_mp4.to_path_buf())
}
