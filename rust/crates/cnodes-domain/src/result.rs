//! Structured command results and v2 exit-code contract.

use serde::Serialize;
use serde_json::{json, Value};

pub const SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitStatus {
    Success,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Serialize)]
pub struct ErrorInfo {
    pub code: String,
    pub stage: String,
    pub retryable: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommandResult {
    pub schema_version: u32,
    pub command: String,
    pub status: ExitStatus,
    pub run_id: Option<String>,
    pub error: Option<ErrorInfo>,
    pub data: Value,
}

impl CommandResult {
    pub fn ok(command: &str, data: Value) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            command: command.into(),
            status: ExitStatus::Success,
            run_id: None,
            error: None,
            data,
        }
    }

    pub fn failure(command: &str, code: &str, stage: &str, retryable: bool, message: &str) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            command: command.into(),
            status: ExitStatus::Failed,
            run_id: None,
            error: Some(ErrorInfo {
                code: code.into(),
                stage: stage.into(),
                retryable,
                message: message.into(),
            }),
            data: json!(null),
        }
    }

    pub fn exit_code(&self) -> u8 {
        match self.status {
            ExitStatus::Success | ExitStatus::Skipped => 0,
            ExitStatus::Failed => match self.error.as_ref().map(|e| e.code.as_str()) {
                Some("usage_error") => 2,
                Some("config_error") => 3,
                Some("missing_dependency") => 4,
                Some("controller_error") => 5,
                Some("network_error") => 6,
                Some("maintenance_busy") => 7,
                Some("quality_failed") => 8,
                Some("apply_rolled_back") => 9,
                Some("recovery_failed") => 10,
                Some("unhealthy") => 11,
                _ => 1,
            },
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("serializable command result")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_are_stable_and_json_is_single_line() {
        assert_eq!(CommandResult::ok("status", json!({})).exit_code(), 0);
        for (code, expected) in [
            ("usage_error", 2),
            ("config_error", 3),
            ("missing_dependency", 4),
            ("controller_error", 5),
            ("network_error", 6),
            ("maintenance_busy", 7),
            ("quality_failed", 8),
            ("apply_rolled_back", 9),
            ("recovery_failed", 10),
            ("unhealthy", 11),
            ("unknown", 1),
        ] {
            let result = CommandResult::failure("test", code, "stage", false, "safe");
            assert_eq!(result.exit_code(), expected);
            let text = result.to_json();
            assert!(!text.contains('\n'));
            let parsed: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(parsed["schema_version"], 2);
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Failure {
    Busy,
    Recovery,
    RolledBack,
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Busy => "另一个 cnodes 进程正在维护 Clash，请等它结束后重试",
            Self::Recovery => "恢复失败，需人工干预",
            Self::RolledBack => "下发失败，已回滚",
        })
    }
}
impl std::error::Error for Failure {}
