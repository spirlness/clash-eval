//! 一屏状态：运行目录、订阅、Clash 控制面、手机端服务。
//!
//! 只读汇总，不修改任何状态。由 U10 实现。

use anyhow::Result;

use crate::types::{Config, StatusArgs};

pub fn run(_cfg: &Config, _args: &StatusArgs) -> Result<()> {
    unimplemented!()
}
