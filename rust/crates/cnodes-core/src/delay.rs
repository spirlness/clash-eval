//! Interpret only known mihomo delay replies. Unknown responses cannot justify removal.
use reqwest::blocking::Response;
use serde_json::Value;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Observation {
    Measured(i64),
    Unreachable,
    Timeout,
}
impl Observation {
    pub(crate) fn ms(self) -> i64 {
        match self {
            Self::Measured(n) => n,
            _ => -1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DelayError {
    Indeterminate { status: u16, detail: String },
    ControllerFault(String),
    Cancelled,
}

impl fmt::Display for DelayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Indeterminate { detail, .. } => write!(f, "{detail}"),
            Self::ControllerFault(detail) => write!(f, "控制器或进程故障：{detail}"),
            Self::Cancelled => write!(f, "延迟探测已取消"),
        }
    }
}

impl std::error::Error for DelayError {}

pub(crate) fn decode(response: Response) -> std::result::Result<Observation, DelayError> {
    let status = response.status().as_u16();
    let body = response
        .text()
        .map_err(|err| DelayError::ControllerFault(err.to_string()))?;
    classify(status, &body)
}

fn classify(status: u16, body: &str) -> std::result::Result<Observation, DelayError> {
    let data: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    match (status, data["message"].as_str()) {
        (200, _) => match data["delay"]
            .as_i64()
            .or_else(|| data["delay"].as_str()?.parse().ok())
        {
            Some(n) if n > 0 => Ok(Observation::Measured(n)),
            _ => Err(DelayError::Indeterminate {
                status,
                detail: "控制器 delay 响应缺少有效延迟".into(),
            }),
        },
        (503, Some("An error occurred in the delay test")) => Ok(Observation::Unreachable),
        (504, Some("Timeout")) => Ok(Observation::Timeout),
        _ => Err(DelayError::Indeterminate {
            status,
            detail: format!("无法确认节点状态，控制器 delay HTTP {status}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinguishes_node_failure_from_controller_fault() {
        assert_eq!(classify(200, r#"{"delay":"123"}"#).unwrap().ms(), 123);
        assert_eq!(
            classify(504, r#"{"message":"Timeout"}"#).unwrap(),
            Observation::Timeout
        );
        assert_eq!(
            classify(503, r#"{"message":"An error occurred in the delay test"}"#).unwrap(),
            Observation::Unreachable
        );
        for (status, body) in [
            (503, ""),
            (503, r#"{"message":"busy"}"#),
            (504, ""),
            (401, ""),
            (200, "{}"),
            (200, "not json"),
            (200, r#"{"delay":null}"#),
            (200, r#"{"delay":0}"#),
        ] {
            let err = classify(status, body).unwrap_err();
            assert!(
                matches!(err, DelayError::Indeterminate { status: s, .. } if s == status),
                "unexpected error for ({status}, {body}): {err:?}"
            );
        }
        assert_eq!(DelayError::Cancelled.to_string(), "延迟探测已取消");
        assert!(DelayError::ControllerFault("exited".into())
            .to_string()
            .contains("exited"));
    }
}
