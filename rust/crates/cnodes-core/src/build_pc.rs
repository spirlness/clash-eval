//! 电脑端订阅构建与下发（Clash Verge / mihomo）。
//!
//! 默认只生成预览（`data/runs/<run>/pc-preview.yaml`），加 `--apply` 才写线上
//! 订阅、同步 profile、热加载并复核；所有写操作前自动备份。
//! 由 U8 实现；测试绝不执行 `--apply`。

use anyhow::Result;

use crate::types::{BuildPcArgs, Config, PcInfo, Run};

pub fn build(_cfg: &Config, _run: &Run, _args: &BuildPcArgs) -> Result<PcInfo> {
    unimplemented!()
}
