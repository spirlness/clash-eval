//! 网络与 Clash 控制面：TUN 开关、控制探测、TCP 探测、HTTP 抓取。
//!
//! 所有对控制器的请求都必须**直连**（绕过系统代理）。
//! 由 U3 实现。

use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use crate::types::{Config, Node};

/// 调用 Clash 控制器 API，返回响应文本。
pub fn api(
    _cfg: &Config,
    _path: &str,
    _method: &str,
    _body: Option<&Value>,
    _timeout: Option<Duration>,
) -> Result<String> {
    unimplemented!()
}

/// 读取 TUN 当前状态；控制器不可达时返回 `None`。
pub fn tun_state(_cfg: &Config) -> Option<bool> {
    unimplemented!()
}

/// 设置 TUN 开关。
pub fn set_tun(_cfg: &Config, _enable: bool) -> Result<bool> {
    unimplemented!()
}

/// 按读到的原状态恢复 TUN；失败只记日志。
pub fn restore_tun(_cfg: &Config, _state: Option<bool>) {
    unimplemented!()
}

/// 控制探测：连接目标并返回耗时（毫秒，失败也返回耗时）。
pub fn control_probe(_target: &str, _timeout: Duration) -> f64 {
    unimplemented!()
}

/// TCP 探测：解析 IPv4，连接两次取最小延迟；全部失败返回 `None`。
/// 返回 `(ip, best_ms)`。
pub fn tcp_probe(_node: &Node, _timeout: Duration) -> Option<(String, i64)> {
    unimplemented!()
}

/// 抓取 URL：优先走本机代理，失败后直连。
pub fn fetch(_url: &str, _cfg: &Config, _timeout: Option<Duration>) -> Result<Vec<u8>> {
    unimplemented!()
}
