//! 真实流量验证：只有 gstatic/google/cloudflare 都通过才算可用。
//!
//! 免费节点里大量「延迟正常但一用就断」的假节点，握手测速无法识别，
//! 所以下发前必须过一次真实 HTTPS 请求。
//! 由 U6 实现。

use anyhow::Result;

use crate::types::{Config, Node, Run, VerifyArgs};

/// 按地区/UDP/最快样本抽样。
pub fn select(_cfg: &Config, _scan: &[Node], _limit: usize) -> Vec<Node> {
    unimplemented!()
}

/// 执行验证，返回带 `_https_ok` 的样本并写 `verified.json`。
pub fn run(_cfg: &Config, _run: &Run, _args: &VerifyArgs) -> Result<Vec<Node>> {
    unimplemented!()
}
