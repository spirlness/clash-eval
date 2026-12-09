//! 统一解析：Clash YAML / base64 订阅 / 节点 URI → 统一节点。
//!
//! 支持协议：vless（reality/ws/grpc/tcp）、vmess、trojan、ss、hysteria2、tuic。
//! 输出字段与 mihomo 的 `proxies` 项一致，另加 `_src` 记录来源。
//!
//! 由 U1 实现。

use std::path::Path;

use anyhow::Result;

use crate::types::{Node, ParseStats};

/// 宽松 base64 解码：去空白、`-_` 换 `+/`、补齐 `=`。
pub fn b64decode_any(_text: &str) -> Result<Vec<u8>> {
    unimplemented!()
}

/// 解析单条 URI；不支持的 scheme 或非法内容返回 `None`。
pub fn parse_uri(_uri: &str) -> Option<Node> {
    unimplemented!()
}

/// 基础合法性过滤：公网主机、端口、协议必填项。
///
/// `allow_insecure` 为真时放行 `skip-cert-verify`（扫描已有订阅节点用）。
pub fn is_valid(_node: &Node, _allow_insecure: bool) -> bool {
    unimplemented!()
}

/// 解析一段订阅文本（自动识别 YAML / base64 / URI 列表）。
pub fn parse_text(_text: &str, _src: &str) -> Vec<Node> {
    unimplemented!()
}

/// 解析单个文件；读取失败返回空列表。
pub fn parse_file(_path: &Path, _src: Option<&str>) -> Vec<Node> {
    unimplemented!()
}

/// 解析目录下所有文本文件，返回（节点列表，统计）。
pub fn parse_dir(_directory: &Path, _recursive: bool) -> (Vec<Node>, ParseStats) {
    unimplemented!()
}

/// 按凭据维度去重，返回（去重结果，重复数）。
pub fn merge_unique(_nodes: Vec<Node>) -> (Vec<Node>, usize) {
    unimplemented!()
}
