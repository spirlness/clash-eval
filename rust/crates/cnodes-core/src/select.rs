//! 选点策略：电脑订阅的底座/地区直连，手机端的地区配额。
//!
//! 纯策略模块，不碰网络、不写文件。由 U7 实现。

use anyhow::Result;
use serde_json::Value;

use crate::types::{Config, Node, PcInfo, PhonePick};

/// 按地区配额挑选手机节点。
pub fn pick_phone(_cfg: &Config, _verified: &[Node]) -> Vec<PhonePick> {
    unimplemented!()
}

/// 在现有订阅基础上重建电脑端订阅，返回（订阅，统计）。
pub fn compose_pc(_cfg: &Config, _verified: &[Node], _sub: &Value) -> Result<(Value, PcInfo)> {
    unimplemented!()
}

/// 出口国分布摘要。
pub fn summarize_regions(_nodes: &[Node]) -> String {
    unimplemented!()
}
