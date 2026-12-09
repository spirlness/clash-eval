//! 临时 mihomo 内核：把候选节点装进独立实例做握手/延迟测试。
//!
//! 独立实例使用 `temp_core.port` 控制、`temp_core.mixed_port` 混合端口，
//! 与正在使用的 Clash Verge（9097/7897）互不影响。
//! 由 U4 实现。

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use crate::types::{Config, Node};

/// 运行 `mihomo -t`，返回（是否通过，完整输出）。
pub fn run_config_test(
    _cfg: &Config,
    _path: &Path,
    _data_dir: Option<&Path>,
    _timeout: Duration,
) -> (bool, String) {
    unimplemented!()
}

/// 组装临时内核配置。
pub fn build_config(_cfg: &Config, _nodes: &[Node]) -> Value {
    unimplemented!()
}

/// 用内核 `-t` 逐条剔除订阅里内核拒绝的节点；返回被剔除的名称。
pub fn fix_subscription(
    _cfg: &Config,
    _data: &mut Value,
    _workdir: &Path,
    _tag: &str,
    _max_rounds: usize,
) -> Result<Vec<String>> {
    unimplemented!()
}

/// 临时内核实例，带 `-t` 自动剔除非法节点。
pub struct TempCore {
    nodes: Vec<Node>,
    dropped: Vec<String>,
}

impl TempCore {
    pub fn new(
        _cfg: &Config,
        _nodes: Vec<Node>,
        _tag: &str,
        _workdir: &Path,
        _log_path: &Path,
        _prepare: bool,
    ) -> Result<Self> {
        unimplemented!()
    }

    /// 准备（`-t` 剔除）并启动。
    pub fn ready(
        _cfg: &Config,
        _nodes: Vec<Node>,
        _tag: &str,
        _workdir: &Path,
        _log_path: &Path,
    ) -> Result<Self> {
        unimplemented!()
    }

    /// `-t` 循环剔除内核拒绝的节点。
    pub fn prepare(&mut self) -> Result<()> {
        unimplemented!()
    }

    /// 启动内核并轮询 `/version`。
    pub fn start(&mut self) -> Result<()> {
        unimplemented!()
    }

    pub fn api(
        &self,
        _path: &str,
        _method: &str,
        _body: Option<&Value>,
        _timeout: Option<Duration>,
    ) -> Result<String> {
        unimplemented!()
    }

    /// 多轮延迟测试，返回（各轮结果，最小正值或 -1）。
    pub fn delay(&self, _name: &str, _rounds: usize, _timeout_ms: u64) -> (Vec<i64>, i64) {
        unimplemented!()
    }

    /// 停止内核并关闭日志句柄。
    pub fn close(&mut self) {
        unimplemented!()
    }

    /// 剔除后实际可用的节点。
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// 被内核剔除的节点名称。
    pub fn dropped(&self) -> &[String] {
        &self.dropped
    }
}
