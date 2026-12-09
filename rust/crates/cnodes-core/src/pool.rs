//! 候选池：解析当天全部源，合并历史基础池，算出当天新增端点。
//!
//! 由 U2 实现。

use anyhow::Result;

use crate::types::{Config, PoolArgs, PoolInfo, Run};

pub fn run(_cfg: &Config, _run: &Run, _args: &PoolArgs) -> Result<PoolInfo> {
    unimplemented!()
}
