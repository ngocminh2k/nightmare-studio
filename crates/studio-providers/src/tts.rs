//! 4-layer TTS provider stack (TTS_PROVIDER_SPEC §2, D-103, D-104).
//!
//! Mirrors `app/platform/tts.py`:
//! 1. `VoiceRegistry` — reads `config/tts.yaml`: voice -> (adapter, params, dsp, limits)
//! 2. `Chunker`       — splits text <= `max_words_per_request` at sentence/clause edges
//! 3. `Adapter`       — I/O only (`ProviderAdapter`)
//! 4. `PostProcessor` — declared FFmpeg DSP chain + mandatory non-silence check
//!    (`size > 1000` bytes, `duration > 0.3s`, `peak > -60.0 dBFS`).
//!
//! Silent, truncated, or undecodable audio is ALWAYS an error (AGENTS §4.1).

use crate::adapters::build_generic_adapter;
use crate::contracts::{ProviderAdapter, ProviderError, ProviderResult, TtsRequest};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use studio_core::config_loader::{default_config_root, load_config, StudioConfig};
use studio_media::ffmpeg::{
    clip_duration_seconds, concat_audio_files, probe_audio_stats, which_bin,
};
use tokio::process::Command;

/// Synthesized file smaller than this is treated as truncated/corrupt, not audio.
pub const MIN_AUDIO_BYTES: u64 = 1000;
/// Audio shorter than this cannot hold usable narration.
pub const MIN_AUDIO_SECONDS: f64 = 0.3;
/// Plausible narration cadence bounds (seconds per word).
pub const MIN_SECONDS_PER_WORD: f64 = 0.15;
pub const MAX_SECONDS_PER_WORD: f64 = 1.2;
/// Peak threshold in dBFS at or below which audio is rejected as silent.
pub const SILENCE_PEAK_DBFS: f64 = -60.0;

pub const FINDING_DURATION_IMPLAUSIBLE: &str = "TTS-001-duration-implausible";
pub const FINDING_EMPTY_AUDIO: &str = "TTS-002-empty-audio";

fn sentence_end_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?:[.!?…]["')\]]*)\s+"#)
            .unwrap_or_else(|e| panic!("invalid static sentence regex: {e}"))
    })
}

fn clause_end_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[,;:]\s+").unwrap_or_else(|e| panic!("invalid static clause regex: {e}"))
    })
}

/// Split text right after punctuation matches while preserving the punctuation on the preceding piece.
fn split_after_regex(text: &str, re: &Regex) -> Vec<String> {
    let mut parts = Vec::new();
    let mut last = 0usize;
    for m in re.find_iter(text) {
        let piece = text[last..m.end()].trim();
        if !piece.is_empty() {
            parts.push(piece.to_string());
        }
        last = m.end();
    }
    let tail = text[last..].trim();
    if !tail.is_empty() {
        parts.push(tail.to_string());
    }
    parts
}

/// One declared voice from `config/tts.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceSpec {
    pub id: String,
    pub adapter_id: String,
    #[serde(default)]
    pub params: BTreeMap<String, JsonValue>,
    #[serde(default = "default_dsp_name")]
    pub dsp: String,
    #[serde(default = "default_max_words")]
    pub max_words_per_request: usize,
    #[serde(default)]
    pub pause_between_requests_s: f64,
    #[serde(default = "default_true")]
    pub cache: bool,
    #[serde(default)]
    pub limits: JsonMap<String, JsonValue>,
}

fn default_dsp_name() -> String {
    "none".to_string()
}

fn default_max_words() -> usize {
    400
}

fn default_true() -> bool {
    true
}

impl VoiceSpec {
    /// Stable 16-hex-char hash of voice parameters used in `TtsCache` keys.
    pub fn params_hash(&self) -> String {
        let payload = serde_json::to_string(&self.params).unwrap_or_else(|_| "{}".to_string());
        let mut hasher = Sha256::new();
        hasher.update(payload.as_bytes());
        hex::encode(hasher.finalize())[..16].to_string()
    }
}

/// One declared FFmpeg DSP chain from `config/tts.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DspChain {
    pub id: String,
    #[serde(default)]
    pub filters: Vec<String>,
    pub target_lufs: Option<f64>,
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
    pub bitrate: Option<String>,
}

fn default_sample_rate() -> u32 {
    48000
}

impl DspChain {
    pub fn identity() -> Self {
        Self {
            id: "none".to_string(),
            filters: Vec::new(),
            target_lufs: None,
            sample_rate: 48000,
            bitrate: None,
        }
    }

    pub fn active(&self) -> bool {
        !self.filters.is_empty()
    }
}

/// Measurement returned by the mandatory post-adapter audio verification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProbe {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub duration_s: f64,
    pub peak_dbfs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub findings: Vec<String>,
    pub decodable: bool,
}

impl AudioProbe {
    /// True when the audio has no measurable signal above `SILENCE_PEAK_DBFS` (`-60.0` dBFS).
    pub fn silent(&self) -> bool {
        match (self.peak_dbfs, self.rms_dbfs) {
            (Some(peak), _) if peak.is_finite() => peak <= SILENCE_PEAK_DBFS,
            (_, Some(rms)) if rms.is_finite() => rms <= SILENCE_PEAK_DBFS,
            _ => true,
        }
    }
}

/// Splits narration into chunks <= `max_words` words at sentence/clause/word boundaries.
#[derive(Debug, Clone)]
pub struct Chunker {
    pub max_words: usize,
}

impl Chunker {
    pub fn new(max_words: usize) -> Self {
        Self {
            max_words: max_words.max(1),
        }
    }

    pub fn split(&self, text: &str) -> Vec<String> {
        let cleaned = text.trim();
        if cleaned.is_empty() {
            return Vec::new();
        }
        if cleaned.split_whitespace().count() <= self.max_words {
            return vec![cleaned.to_string()];
        }
        let mut chunks = Vec::new();
        let mut current: Vec<String> = Vec::new();
        let mut current_words = 0usize;

        for sentence in split_after_regex(cleaned, sentence_end_regex()) {
            let s_words = sentence.split_whitespace().count();
            if !current.is_empty() && current_words + s_words > self.max_words {
                chunks.push(current.join(" "));
                current.clear();
                current_words = 0;
            }
            if s_words > self.max_words {
                for clause in split_after_regex(&sentence, clause_end_regex()) {
                    let c_words = clause.split_whitespace().count();
                    if !current.is_empty() && current_words + c_words > self.max_words {
                        chunks.push(current.join(" "));
                        current.clear();
                        current_words = 0;
                    }
                    if c_words > self.max_words {
                        tracing::warn!(
                            "Câu dài {} từ > giới hạn {} — tách tại ranh giới từ.",
                            c_words,
                            self.max_words
                        );
                        let words: Vec<&str> = clause.split_whitespace().collect();
                        for slice in words.chunks(self.max_words) {
                            let piece = slice.join(" ");
                            let p_words = slice.len();
                            if !current.is_empty() && current_words + p_words > self.max_words {
                                chunks.push(current.join(" "));
                                current.clear();
                                current_words = 0;
                            }
                            current.push(piece);
                            current_words += p_words;
                        }
                        continue;
                    }
                    current.push(clause);
                    current_words += c_words;
                }
                continue;
            }
            current.push(sentence);
            current_words += s_words;
        }
        if !current.is_empty() {
            chunks.push(current.join(" "));
        }
        chunks
            .into_iter()
            .filter(|c| !c.trim().is_empty())
            .collect()
    }
}

/// Layer 1 — reads `config/tts.yaml` and validates voices, DSP chains, and adapters.
#[derive(Debug, Clone)]
pub struct VoiceRegistry {
    pub config: StudioConfig,
    voices: BTreeMap<String, VoiceSpec>,
    dsp_chains: BTreeMap<String, DspChain>,
    adapters: BTreeMap<String, JsonMap<String, JsonValue>>,
}

impl VoiceRegistry {
    pub fn from_config(config: StudioConfig) -> ProviderResult<Self> {
        let mut reg = Self {
            config,
            voices: BTreeMap::new(),
            dsp_chains: BTreeMap::new(),
            adapters: BTreeMap::new(),
        };
        reg.load_inner()?;
        Ok(reg)
    }

    pub fn from_dir(root: Option<&Path>) -> ProviderResult<Self> {
        let cfg = load_config(root)?;
        Self::from_config(cfg)
    }

    pub fn root(&self) -> &Path {
        &self.config.root
    }

    fn load_inner(&mut self) -> ProviderResult<()> {
        let doc = &self.config.tts;
        let tts_file = self.root().join("tts.yaml");

        if let Some(adapters_val) = doc.get("adapters") {
            let Some(adapters_map) = adapters_val.as_object() else {
                return Err(ProviderError::config(
                    "tts",
                    format!("{}: `adapters` phải là mapping.", tts_file.display()),
                ));
            };
            for (name, block) in adapters_map {
                if let Some(obj) = block.as_object() {
                    self.adapters.insert(name.clone(), obj.clone());
                }
            }
        }

        let chains_val = doc.get("dsp_chains").or_else(|| doc.get("dsp"));
        if let Some(cv) = chains_val {
            let Some(chains_map) = cv.as_object() else {
                return Err(ProviderError::config(
                    "tts",
                    format!("{}: `dsp_chains` phải là mapping.", tts_file.display()),
                ));
            };
            for (name, block) in chains_map {
                let Some(obj) = block.as_object() else {
                    return Err(ProviderError::config(
                        "tts",
                        format!(
                            "{}: `dsp_chains.{name}` phải là mapping.",
                            tts_file.display()
                        ),
                    ));
                };
                let filters = match obj.get("filters") {
                    Some(JsonValue::Array(arr)) => arr
                        .iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::to_string)
                        .collect(),
                    Some(JsonValue::String(s)) if !s.trim().is_empty() => vec![s.clone()],
                    _ => Vec::new(),
                };
                let target_lufs = obj.get("target_lufs").and_then(JsonValue::as_f64);
                let sample_rate = obj
                    .get("sample_rate")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(48000) as u32;
                let bitrate = obj
                    .get("bitrate")
                    .and_then(JsonValue::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                self.dsp_chains.insert(
                    name.clone(),
                    DspChain {
                        id: name.clone(),
                        filters,
                        target_lufs,
                        sample_rate,
                        bitrate,
                    },
                );
            }
        }

        if let Some(voices_val) = doc.get("voices") {
            let Some(voices_map) = voices_val.as_object() else {
                return Err(ProviderError::config(
                    "tts",
                    format!("{}: `voices` phải là mapping.", tts_file.display()),
                ));
            };
            for (name, block) in voices_map {
                let Some(obj) = block.as_object() else {
                    return Err(ProviderError::config(
                        "tts",
                        format!("{}: `voices.{name}` phải là mapping.", tts_file.display()),
                    ));
                };
                let adapter_id = obj
                    .get("adapter")
                    .or_else(|| obj.get("provider"))
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| {
                        ProviderError::config(
                            "tts",
                            format!("{}: `voices.{name}` thiếu `adapter`.", tts_file.display()),
                        )
                    })?;
                if !self.adapters.contains_key(adapter_id) {
                    return Err(ProviderError::config(
                        "tts",
                        format!(
                            "{}: `voices.{name}.adapter` trỏ tới adapter '{adapter_id}' không tồn tại.",
                            tts_file.display()
                        ),
                    ));
                }
                let dsp_id = obj.get("dsp").and_then(JsonValue::as_str).unwrap_or("none");
                if !self.dsp_chains.contains_key(dsp_id) {
                    return Err(ProviderError::config(
                        "tts",
                        format!(
                            "{}: `voices.{name}.dsp` trỏ tới chain '{dsp_id}' không tồn tại.",
                            tts_file.display()
                        ),
                    ));
                }
                let limits = obj
                    .get("limits")
                    .and_then(JsonValue::as_object)
                    .cloned()
                    .unwrap_or_default();
                let max_words = limits
                    .get("max_words_per_request")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(400) as usize;
                let pause_s = limits
                    .get("pause_between_requests_s")
                    .and_then(JsonValue::as_f64)
                    .unwrap_or(0.0);
                let cache = obj
                    .get("cache")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(true);
                let params = obj
                    .get("params")
                    .and_then(JsonValue::as_object)
                    .map(|m| {
                        m.iter()
                            .map(|(k, v)| (k.clone(), Self::expand_env_values(v)))
                            .collect()
                    })
                    .unwrap_or_default();
                self.voices.insert(
                    name.clone(),
                    VoiceSpec {
                        id: name.clone(),
                        adapter_id: adapter_id.to_string(),
                        params,
                        dsp: dsp_id.to_string(),
                        max_words_per_request: max_words.max(1),
                        pause_between_requests_s: pause_s.max(0.0),
                        cache,
                        limits,
                    },
                );
            }
        }
        Ok(())
    }

    /// Expand `${VAR}` / `${VAR:-default}` inside string params, mirroring
    /// `env_pattern()` in `studio_core::config_loader`. Applied to voice params
    /// at parse time so adapters never see raw template syntax.
    fn expand_env_values(value: &JsonValue) -> JsonValue {
        fn expand_str(s: &str) -> String {
            static RE: OnceLock<Regex> = OnceLock::new();
            let re = RE.get_or_init(|| {
                Regex::new(r"\$\{([A-Z][A-Z0-9_]*)(?::-([^}]*))?\}")
                    .expect("invalid env regex")
            });
            re.replace_all(s, |caps: &regex::Captures<'_>| {
                match std::env::var(&caps[1]) {
                    Ok(v) if !v.is_empty() => v,
                    _ => caps
                        .get(2)
                        .map(|m| m.as_str().to_string())
                        .unwrap_or_default(),
                }
            })
            .into_owned()
        }
        match value {
            JsonValue::String(s) => JsonValue::String(expand_str(s)),
            JsonValue::Array(items) => {
                JsonValue::Array(items.iter().map(Self::expand_env_values).collect())
            }
            JsonValue::Object(map) => JsonValue::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), Self::expand_env_values(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    pub fn voice_ids(&self) -> Vec<String> {
        self.voices.keys().cloned().collect()
    }

    pub fn has_voice(&self, voice_id: &str) -> bool {
        self.voices.contains_key(voice_id)
    }

    pub fn voice(&self, voice_id: &str) -> ProviderResult<&VoiceSpec> {
        self.voices.get(voice_id).ok_or_else(|| {
            ProviderError::config(
                "tts",
                format!(
                    "{}: voice '{voice_id}' chưa được khai báo (hiện có: {:?}).",
                    self.root().join("tts.yaml").display(),
                    self.voice_ids()
                ),
            )
        })
    }

    pub fn dsp(&self, chain_id: &str) -> DspChain {
        self.dsp_chains
            .get(chain_id)
            .cloned()
            .unwrap_or_else(DspChain::identity)
    }

    pub fn adapter_spec(&self, adapter_id: &str) -> ProviderResult<&JsonMap<String, JsonValue>> {
        self.adapters.get(adapter_id).ok_or_else(|| {
            ProviderError::config(
                "tts",
                format!(
                    "{}: adapter '{adapter_id}' chưa được khai báo.",
                    self.root().join("tts.yaml").display()
                ),
            )
        })
    }

    pub fn cache_dir(&self) -> PathBuf {
        let declared = self
            .config
            .tts
            .get("cache")
            .and_then(|c| c.get("dir"))
            .and_then(JsonValue::as_str)
            .unwrap_or("data/tts-cache");
        let path = PathBuf::from(declared);
        if path.is_absolute() {
            path
        } else {
            self.root().parent().map(|p| p.join(&path)).unwrap_or(path)
        }
    }

    pub fn cache_enabled(&self) -> bool {
        self.config
            .tts
            .get("cache")
            .and_then(|c| c.get("enabled"))
            .and_then(JsonValue::as_bool)
            .unwrap_or(true)
    }
}

/// Layer 4 — runs declared FFmpeg DSP chain and enforces mandatory non-silence verification.
#[derive(Debug, Clone)]
pub struct PostProcessor {
    pub chain: DspChain,
}

impl PostProcessor {
    pub fn new(chain: DspChain) -> Self {
        Self { chain }
    }

    /// Run FFmpeg filter chain on `source` and write output to `target`.
    pub async fn apply(&self, source: &Path, target: &Path) -> ProviderResult<PathBuf> {
        if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        if !self.chain.active() {
            if source != target {
                std::fs::copy(source, target)?;
            }
            return Ok(target.to_path_buf());
        }

        let ffmpeg = which_bin("ffmpeg").map_err(|_| {
            ProviderError::bad_output(
                "tts",
                format!(
                    "không tìm thấy ffmpeg để chạy DSP chain '{}'. \
                     Cách sửa: cài ffmpeg hoặc đặt `dsp: none` cho voice này.",
                    self.chain.id
                ),
            )
        })?;
        let filters = self.chain.filters.join(",");
        let mut cmd = Command::new(&ffmpeg);
        cmd.args(["-y", "-i"]).arg(source).args(["-af", &filters]);
        if let Some(bitrate) = self.chain.bitrate.as_deref() {
            cmd.args(["-c:a", "libmp3lame", "-b:a", bitrate]);
        }
        cmd.args(["-ar", &self.chain.sample_rate.to_string()])
            .arg(target)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let output = tokio::time::timeout(Duration::from_secs(600), cmd.output())
            .await
            .map_err(|_| ProviderError::bad_output("tts", "FFmpeg mastering timed out after 600s"))?
            .map_err(|e| {
                ProviderError::bad_output("tts", format!("FFmpeg mastering spawn failed: {e}"))
            })?;

        if !output.status.success() || !target.is_file() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail: String = stderr
                .chars()
                .rev()
                .take(300)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            return Err(ProviderError::bad_output(
                "tts",
                format!("FFmpeg mastering thất bại: {tail}"),
            ));
        }
        Ok(target.to_path_buf())
    }

    /// Probe size, duration, and peak/RMS levels using `studio_media::ffmpeg`.
    pub fn probe(&self, path: &Path) -> AudioProbe {
        let mut probe = AudioProbe {
            path: path.to_path_buf(),
            size_bytes: 0,
            duration_s: 0.0,
            peak_dbfs: None,
            rms_dbfs: None,
            findings: Vec::new(),
            decodable: true,
        };
        if !path.is_file() {
            probe.decodable = false;
            probe.findings.push(FINDING_EMPTY_AUDIO.to_string());
            return probe;
        }
        probe.size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if probe.size_bytes <= MIN_AUDIO_BYTES {
            probe.decodable = false;
            probe.findings.push(FINDING_EMPTY_AUDIO.to_string());
            return probe;
        }
        let duration = match clip_duration_seconds(path) {
            Ok(d) if d.is_finite() && d > MIN_AUDIO_SECONDS => d,
            _ => {
                probe.decodable = false;
                probe.findings.push(FINDING_EMPTY_AUDIO.to_string());
                return probe;
            }
        };
        probe.duration_s = duration;
        match probe_audio_stats(path) {
            Ok(stats) => {
                probe.peak_dbfs = stats.peak_db;
                probe.rms_dbfs = stats.rms_db;
                if stats.is_silent(SILENCE_PEAK_DBFS) {
                    probe.findings.push(FINDING_EMPTY_AUDIO.to_string());
                }
            }
            Err(_) => {
                probe.decodable = false;
                probe.findings.push(FINDING_EMPTY_AUDIO.to_string());
            }
        }
        probe
    }

    /// Enforce mandatory invariants: size > 1000B, duration > 0.3s, peak > -60.0 dBFS.
    /// Word-count cadence drift only logs a `TTS-001-duration-implausible` warning.
    pub fn verify(&self, path: &Path, word_count: usize) -> ProviderResult<AudioProbe> {
        let mut probe = self.probe(path);
        if !probe.decodable {
            return Err(ProviderError::bad_output(
                "tts",
                format!(
                    "audio không giải mã được hoặc rỗng ({} bytes): {}",
                    probe.size_bytes,
                    path.display()
                ),
            ));
        }
        if probe.silent() {
            let peak_label = probe
                .peak_dbfs
                .map(|p| format!("{p:.1}"))
                .unwrap_or_else(|| "-inf".to_string());
            return Err(ProviderError::bad_output(
                "tts",
                format!(
                    "audio im lặng (peak {peak_label} dBFS) — KHÔNG được phép đi tiếp (AGENTS §4.1). File: {}",
                    path.display()
                ),
            ));
        }
        if word_count > 0 {
            let per_word = probe.duration_s / word_count as f64;
            if !(MIN_SECONDS_PER_WORD..=MAX_SECONDS_PER_WORD).contains(&per_word) {
                probe
                    .findings
                    .push(FINDING_DURATION_IMPLAUSIBLE.to_string());
                tracing::warn!(
                    "{FINDING_DURATION_IMPLAUSIBLE}: {:.2}s cho {word_count} từ ({per_word:.3}s/từ) — {}",
                    probe.duration_s,
                    path.display()
                );
            }
        }
        Ok(probe)
    }
}

/// Layer 3.5 — raw pre-DSP audio cache keyed by `(sha256(text), voice_id, params_hash)`.
#[derive(Debug, Clone)]
pub struct TtsCache {
    pub directory: PathBuf,
    pub enabled: bool,
}

impl TtsCache {
    pub fn new(directory: PathBuf, enabled: bool) -> Self {
        Self { directory, enabled }
    }

    pub fn key(&self, text: &str, voice_id: &str, params_hash: &str) -> String {
        let text_hash = sha256_hex(text.as_bytes());
        let voice_hash = sha256_hex(voice_id.as_bytes());
        format!("{}-{}-{params_hash}", &text_hash[..32], &voice_hash[..16])
    }

    pub fn path_for(&self, key: &str, suffix: &str) -> PathBuf {
        self.directory.join(format!("{key}.{suffix}"))
    }

    pub fn get(&self, key: &str, suffix: &str) -> Option<PathBuf> {
        if !self.enabled {
            return None;
        }
        let path = self.path_for(key, suffix);
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if path.is_file() && size > MIN_AUDIO_BYTES {
            Some(path)
        } else {
            None
        }
    }

    pub fn store(&self, key: &str, source: &Path, suffix: &str) -> ProviderResult<PathBuf> {
        if !self.enabled {
            return Ok(source.to_path_buf());
        }
        let target = self.path_for(key, suffix);
        if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(source, &target)?;
        Ok(target)
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

type AdapterFactory =
    Arc<dyn Fn(&VoiceSpec) -> ProviderResult<Arc<dyn ProviderAdapter>> + Send + Sync>;

/// High-level 4-layer TTS orchestrator: text in, DSP-processed & verified audio out.
pub struct TtsService {
    pub registry: VoiceRegistry,
    pub cache: TtsCache,
    pub max_retries: usize,
    adapter_factory: Option<AdapterFactory>,
}

impl TtsService {
    pub fn new(registry: VoiceRegistry) -> Self {
        let cache = TtsCache::new(registry.cache_dir(), registry.cache_enabled());
        Self {
            registry,
            cache,
            max_retries: 3,
            adapter_factory: None,
        }
    }

    pub fn with_cache(mut self, cache: TtsCache) -> Self {
        self.cache = cache;
        self
    }

    pub fn with_max_retries(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries.max(1);
        self
    }

    pub fn with_adapter_factory(
        mut self,
        factory: impl Fn(&VoiceSpec) -> ProviderResult<Arc<dyn ProviderAdapter>> + Send + Sync + 'static,
    ) -> Self {
        self.adapter_factory = Some(Arc::new(factory));
        self
    }

    /// Synthesize narration text, run DSP chain, and verify output is non-silent valid audio.
    pub async fn synthesize(&self, request: &TtsRequest) -> ProviderResult<PathBuf> {
        let text = request.text.trim();
        if text.is_empty() {
            return Err(ProviderError::invalid_input(
                "tts",
                "text rỗng — không thể tổng hợp giọng nói.",
            ));
        }
        let voice = self.registry.voice(&request.voice_id)?.clone();
        let chunks = Chunker::new(voice.max_words_per_request).split(text);
        if chunks.is_empty() {
            return Err(ProviderError::invalid_input(
                "tts",
                "text rỗng — không thể tổng hợp giọng nói.",
            ));
        }

        let parent = request
            .out_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let raw_dir = parent.join(".tts-raw");
        let staged_dir = parent.join(".tts-staged");
        std::fs::create_dir_all(&raw_dir)?;
        std::fs::create_dir_all(&staged_dir)?;

        let result = self
            .run_synthesize_pipeline(&voice, &chunks, text, request, &raw_dir, &staged_dir)
            .await;

        let _ = std::fs::remove_dir_all(&raw_dir);
        let _ = std::fs::remove_dir_all(&staged_dir);
        let _ = std::fs::remove_dir_all(parent.join(".tts-merged"));

        if result.is_err() {
            let _ = std::fs::remove_file(&request.out_path);
        }
        result
    }

    async fn run_synthesize_pipeline(
        &self,
        voice: &VoiceSpec,
        chunks: &[String],
        full_text: &str,
        request: &TtsRequest,
        raw_dir: &Path,
        staged_dir: &Path,
    ) -> ProviderResult<PathBuf> {
        let mut raw_paths = Vec::with_capacity(chunks.len());
        for (idx, chunk) in chunks.iter().enumerate() {
            let path = self
                .synthesize_chunk(voice, chunk, request, raw_dir, idx)
                .await?;
            raw_paths.push(path);
            if voice.pause_between_requests_s > 0.0 && idx + 1 < chunks.len() {
                tokio::time::sleep(Duration::from_secs_f64(voice.pause_between_requests_s)).await;
            }
        }

        let merged = self.merge_chunks(&raw_paths, request)?;
        let chain = self.registry.dsp(&voice.dsp);
        let file_name = request
            .out_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("output.mp3");
        let staged = staged_dir.join(file_name);
        let processor = PostProcessor::new(chain);
        processor.apply(&merged, &staged).await?;
        processor.verify(&staged, full_text.split_whitespace().count())?;
        std::fs::copy(&staged, &request.out_path)?;
        Ok(request.out_path.clone())
    }

    async fn synthesize_chunk(
        &self,
        voice: &VoiceSpec,
        chunk: &str,
        request: &TtsRequest,
        raw_dir: &Path,
        index: usize,
    ) -> ProviderResult<PathBuf> {
        let suffix = if request.fmt.is_empty() {
            "mp3"
        } else {
            &request.fmt
        };
        let key = self.cache.key(chunk, &voice.id, &voice.params_hash());
        let target = raw_dir.join(format!("chunk-{index:03}.{suffix}"));

        if voice.cache {
            if let Some(cached) = self.cache.get(&key, suffix) {
                std::fs::copy(&cached, &target)?;
                return Ok(target);
            }
        }

        self.call_adapter(voice, chunk, request, &target).await?;
        if voice.cache {
            let _ = self.cache.store(&key, &target, suffix);
        }
        Ok(target)
    }

    async fn call_adapter(
        &self,
        voice: &VoiceSpec,
        chunk: &str,
        request: &TtsRequest,
        target: &Path,
    ) -> ProviderResult<PathBuf> {
        let adapter = self.build_adapter(voice)?;
        let context = build_tts_context(voice, chunk, request, target);
        let mut last_err: Option<ProviderError> = None;

        for attempt in 0..self.max_retries {
            match adapter.fetch_to_file(&context, target).await {
                Ok(path) => return Ok(path),
                Err(err @ ProviderError::InvalidInput { .. })
                | Err(err @ ProviderError::QuotaExceeded { .. })
                | Err(err @ ProviderError::Throttled { .. })
                | Err(err @ ProviderError::BadOutput { .. }) => return Err(err),
                Err(err) => {
                    tracing::warn!(
                        "TTS provider '{}' không phản hồi (lần {}/{}): {}",
                        voice.adapter_id,
                        attempt + 1,
                        self.max_retries,
                        err
                    );
                    last_err = Some(err);
                    if attempt + 1 < self.max_retries {
                        let wait = (1u64 << attempt.min(3)).min(8);
                        tokio::time::sleep(Duration::from_secs(wait)).await;
                    }
                }
            }
        }

        let detail = last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".to_string());
        Err(ProviderError::unavailable(
            &voice.adapter_id,
            format!(
                "không gọi được provider TTS sau {} lần ({detail}) — voice='{}'",
                self.max_retries, voice.id
            ),
        ))
    }

    fn build_adapter(&self, voice: &VoiceSpec) -> ProviderResult<Arc<dyn ProviderAdapter>> {
        if let Some(factory) = &self.adapter_factory {
            return factory(voice);
        }
        let spec = self.registry.adapter_spec(&voice.adapter_id)?;
        let kind = spec.get("kind").and_then(JsonValue::as_str).unwrap_or("");
        build_generic_adapter(kind, &voice.adapter_id, spec, None)
    }

    fn merge_chunks(&self, parts: &[PathBuf], request: &TtsRequest) -> ProviderResult<PathBuf> {
        if parts.len() == 1 {
            return Ok(parts[0].clone());
        }
        let parent = request
            .out_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let merged_dir = parent.join(".tts-merged");
        std::fs::create_dir_all(&merged_dir)?;
        let suffix = if request.fmt.is_empty() {
            "mp3"
        } else {
            &request.fmt
        };
        let merged = merged_dir.join(format!("merged.{suffix}"));
        concat_audio_files(parts, &merged).map_err(|e| {
            ProviderError::bad_output(
                "tts",
                format!("không ghép được {} đoạn giọng nói: {e}", parts.len()),
            )
        })?;
        let size = std::fs::metadata(&merged).map(|m| m.len()).unwrap_or(0);
        if size <= MIN_AUDIO_BYTES {
            let _ = std::fs::remove_file(&merged);
            return Err(ProviderError::bad_output(
                "tts",
                format!("file ghép quá nhỏ ({size} bytes): {}", merged.display()),
            ));
        }
        Ok(merged)
    }
}

fn build_tts_context(
    voice: &VoiceSpec,
    chunk: &str,
    request: &TtsRequest,
    target: &Path,
) -> BTreeMap<String, JsonValue> {
    let mut ctx = BTreeMap::new();
    ctx.insert("text".to_string(), JsonValue::String(chunk.to_string()));
    ctx.insert(
        "voice".to_string(),
        voice
            .params
            .get("voice")
            .cloned()
            .unwrap_or_else(|| JsonValue::String(String::new())),
    );
    ctx.insert("speed".to_string(), serde_json::json!(request.speed));
    ctx.insert(
        "model".to_string(),
        voice
            .params
            .get("model")
            .cloned()
            .unwrap_or_else(|| JsonValue::String(String::new())),
    );
    let fmt = if !request.fmt.is_empty() {
        request.fmt.clone()
    } else {
        voice
            .params
            .get("format")
            .and_then(JsonValue::as_str)
            .unwrap_or("mp3")
            .to_string()
    };
    ctx.insert("format".to_string(), JsonValue::String(fmt));
    ctx.insert(
        "out".to_string(),
        JsonValue::String(target.to_string_lossy().into_owned()),
    );
    let language = request
        .language
        .clone()
        .or_else(|| {
            voice
                .params
                .get("language")
                .and_then(JsonValue::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    ctx.insert("language".to_string(), JsonValue::String(language.clone()));
    // CeloAI dùng `language_code` trong body và `provider` để chọn elevenlabs/minimax/capcut.
    // `language_code` ưu tiên params.language_code, rơi về language; `provider` từ params.provider.
    let language_code = voice
        .params
        .get("language_code")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(language);
    ctx.insert(
        "language_code".to_string(),
        JsonValue::String(language_code),
    );
    ctx.insert(
        "provider".to_string(),
        voice
            .params
            .get("provider")
            .cloned()
            .unwrap_or_else(|| JsonValue::String(String::new())),
    );
    ctx.insert(
        "seed".to_string(),
        voice
            .params
            .get("seed")
            .cloned()
            .unwrap_or_else(|| JsonValue::String(String::new())),
    );
    ctx
}

/// Build a `TtsService` using the default or specified `config/` directory.
pub fn default_service(root: Option<&Path>) -> ProviderResult<TtsService> {
    let target = root
        .map(Path::to_path_buf)
        .unwrap_or_else(default_config_root);
    Ok(TtsService::new(VoiceRegistry::from_dir(Some(&target))?))
}
