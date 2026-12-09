//! 直连扫描：TCP 可达性 → 临时内核握手 → 复测延迟 → 真实出口。
//!
//! 由 U5 实现。TUN 生命周期必须是「读原状态 → 关 → 探测 → finally 恢复」，
//! 并用 RAII guard + ctrlc 处理器双保险。

use anyhow::Result;

use crate::types::{Config, Node, Run, ScanArgs};

/// 组装候选：当天新增 + 历史池中的 UDP/reality + 当前订阅节点。
pub fn build_candidates(_cfg: &Config, _run: &Run, _args: &ScanArgs) -> Result<Vec<Node>> {
    unimplemented!()
}

/// 执行扫描，返回可用节点并写 `scan.json`。
pub fn run(_cfg: &Config, _run: &Run, _args: &ScanArgs) -> Result<Vec<Node>> {
    unimplemented!()
}
