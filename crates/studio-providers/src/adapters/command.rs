//! `command` adapter — execute a local CLI with an argv list (never a shell string).
//!
//! Mirrors `app/platform/adapters/command.py`.

use crate::adapters::base::render_template_str;
use crate::contracts::{ProviderAdapter, ProviderError, ProviderResult};
use async_trait::async_trait;
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// Local CLI adapter invoking `argv` directly without shell interpolation.
#[derive(Debug, Clone)]
pub struct CommandAdapter {
    pub provider_id: String,
    pub argv: Vec<String>,
    pub stdin: Option<String>,
    pub timeout_s: f64,
    pub response: JsonValue,
    pub limits: JsonValue,
    pub cwd: Option<PathBuf>,
}

impl CommandAdapter {
    pub fn new(provider_id: impl Into<String>, argv: Vec<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            argv,
            stdin: None,
            timeout_s: 120.0,
            response: JsonValue::Object(Default::default()),
            limits: JsonValue::Object(Default::default()),
            cwd: None,
        }
    }

    pub fn build_argv(&self, context: &BTreeMap<String, JsonValue>) -> Vec<String> {
        self.argv
            .iter()
            .map(|item| render_template_str(item, context))
            .collect()
    }

    pub fn build_stdin(&self, context: &BTreeMap<String, JsonValue>) -> Option<String> {
        self.stdin
            .as_deref()
            .map(|tmpl| render_template_str(tmpl, context))
    }
}

#[async_trait]
impl ProviderAdapter for CommandAdapter {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    fn kind(&self) -> &str {
        "command"
    }

    fn endpoint(&self) -> String {
        self.argv.join(" ")
    }

    async fn fetch(&self, context: &BTreeMap<String, JsonValue>) -> ProviderResult<Vec<u8>> {
        let out_str = context.get("out").and_then(JsonValue::as_str).unwrap_or("");
        let out_path = Path::new(out_str);
        let argv = self.build_argv(context);
        if argv.is_empty() || argv[0].trim().is_empty() {
            return Err(ProviderError::bad_output(
                &self.provider_id,
                format!(
                    "{}: argv rỗng — không có lệnh nào để chạy.",
                    self.provider_id
                ),
            ));
        }
        let program = &argv[0];
        let mut cmd = Command::new(program);
        cmd.args(&argv[1..])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = &self.cwd {
            cmd.current_dir(dir);
        }
        let stdin_payload = self.build_stdin(context);
        if stdin_payload.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }

        let mut child = cmd.spawn().map_err(|e| {
            ProviderError::unavailable(
                &self.provider_id,
                format!(
                    "{}: không tìm thấy hoặc không chạy được lệnh '{program}' ({e}). \
                     Cách sửa: cài lệnh hoặc sửa `argv` trong config.",
                    self.provider_id
                ),
            )
        })?;

        if let (Some(payload), Some(mut stdin_pipe)) = (stdin_payload, child.stdin.take()) {
            let _ = stdin_pipe.write_all(payload.as_bytes()).await;
            drop(stdin_pipe);
        }

        let timeout = Duration::from_secs_f64(self.timeout_s.max(0.5));
        let output = tokio::time::timeout(timeout, child.wait_with_output())
            .await
            .map_err(|_| {
                ProviderError::unavailable(
                    &self.provider_id,
                    format!(
                        "{}: lệnh '{program}' hết thời gian sau {:.0}s.",
                        self.provider_id, self.timeout_s
                    ),
                )
            })?
            .map_err(|e| {
                ProviderError::unavailable(
                    &self.provider_id,
                    format!("{}: lỗi chờ lệnh '{program}' ({e}).", self.provider_id),
                )
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail: String = stderr
                .trim()
                .chars()
                .rev()
                .take(500)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            return Err(ProviderError::bad_output(
                &self.provider_id,
                format!(
                    "{}: lệnh '{program}' thất bại (exit {:?}). {tail}",
                    self.provider_id,
                    output.status.code()
                ),
            ));
        }

        if !out_path.is_file() {
            return Err(ProviderError::bad_output(
                &self.provider_id,
                format!(
                    "{}: lệnh không tạo ra file {}.",
                    self.provider_id,
                    out_path.display()
                ),
            ));
        }

        std::fs::read(out_path).map_err(|e| {
            ProviderError::bad_output(
                &self.provider_id,
                format!(
                    "{}: không đọc được output {}: {e}",
                    self.provider_id,
                    out_path.display()
                ),
            )
        })
    }

    async fn fetch_to_file(
        &self,
        context: &BTreeMap<String, JsonValue>,
        out_path: &Path,
    ) -> ProviderResult<PathBuf> {
        let mut ctx = context.clone();
        ctx.insert(
            "out".to_string(),
            JsonValue::String(out_path.to_string_lossy().into_owned()),
        );
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let payload = self.fetch(&ctx).await?;
        if !out_path.is_file() {
            std::fs::write(out_path, payload)?;
        }
        Ok(out_path.to_path_buf())
    }
}
