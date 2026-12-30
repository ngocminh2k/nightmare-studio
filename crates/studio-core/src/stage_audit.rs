//! Structured per-stage input/output audit trail (`stage_audit.json`, D-96).

use crate::domain::utc_now_py_iso;
use crate::rules::Finding;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use std::fs;
use std::path::{Path, PathBuf};

/// One automatic input/output repair applied by a stage quality gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditRepair {
    pub rule_id: String,
    #[serde(default)]
    pub scene_number: Option<i64>,
    pub field: String,
    pub action: String,
}

/// Complete audit snapshot recorded for one pipeline stage run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageAuditReport {
    pub stage: String,
    pub episode_id: String,
    pub job_id: String,
    pub created_at: String,
    #[serde(default)]
    pub input_findings: Vec<Finding>,
    #[serde(default)]
    pub output_findings: Vec<Finding>,
    #[serde(default)]
    pub repairs_applied: Vec<AuditRepair>,
    pub passed: bool,
}

impl StageAuditReport {
    /// Build a new audit report; `passed` is true when no blocking finding remains.
    pub fn new(
        stage: impl Into<String>,
        episode_id: impl Into<String>,
        job_id: impl Into<String>,
        input_findings: Vec<Finding>,
        output_findings: Vec<Finding>,
        repairs_applied: Vec<AuditRepair>,
    ) -> Self {
        let passed = !input_findings
            .iter()
            .chain(output_findings.iter())
            .any(|f| f.severity == "block");
        Self {
            stage: stage.into(),
            episode_id: episode_id.into(),
            job_id: job_id.into(),
            created_at: utc_now_py_iso(),
            input_findings,
            output_findings,
            repairs_applied,
            passed,
        }
    }

    pub fn summary_line(&self) -> String {
        let status = if self.passed { "pass" } else { "fail" };
        format!(
            "Stage '{}' audit {status}: {} input finding(s), {} output finding(s), {} repair(s).",
            self.stage,
            self.input_findings.len(),
            self.output_findings.len(),
            self.repairs_applied.len()
        )
    }
}

/// Atomically append/upsert `report` into `<output_dir>/stage_audit.json`.
pub fn record_stage_audit(
    output_dir: &Path,
    report: &StageAuditReport,
) -> std::io::Result<PathBuf> {
    fs::create_dir_all(output_dir)?;
    let path = output_dir.join("stage_audit.json");
    let mut reports: Vec<StageAuditReport> = if path.is_file() {
        fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<JsonValue>(&raw).ok())
            .and_then(|v| v.get("reports").cloned())
            .and_then(|r| serde_json::from_value::<Vec<StageAuditReport>>(r).ok())
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    if let Some(pos) = reports.iter().position(|r| r.stage == report.stage) {
        reports[pos] = report.clone();
    } else {
        reports.push(report.clone());
    }

    let payload = json!({
        "episode_id": report.episode_id,
        "updated_at": report.created_at,
        "reports": reports,
    });
    let tmp_path = output_dir.join("stage_audit.json.tmp");
    let encoded = serde_json::to_string_pretty(&payload)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp_path, encoded)?;
    fs::rename(&tmp_path, &path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn record_stage_audit_upserts_atomically_and_computes_passed() {
        let dir = TempDir::new().unwrap();
        let warn = Finding {
            rule_id: "AUDIT-TEST".to_string(),
            severity: "warn".to_string(),
            message: "minor warning".to_string(),
            evidence: std::collections::BTreeMap::new(),
        };
        let r1 = StageAuditReport::new("storyboard", "ep1", "j1", vec![], vec![warn], vec![]);
        assert!(r1.passed);
        let path = record_stage_audit(dir.path(), &r1).unwrap();
        assert!(path.is_file());

        let r2 = StageAuditReport::new(
            "storyboard",
            "ep1",
            "j2",
            vec![],
            vec![],
            vec![AuditRepair {
                rule_id: "AUDIT-TEST".to_string(),
                scene_number: Some(1),
                field: "prompt".to_string(),
                action: "repaired".to_string(),
            }],
        );
        record_stage_audit(dir.path(), &r2).unwrap();
        let saved: JsonValue = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let reports = saved["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["job_id"], json!("j2"));
        assert_eq!(reports[0]["repairs_applied"].as_array().unwrap().len(), 1);
    }
}
