//! 服务器侧地理标注：域名解析 + ip-api 批量查询。
//!
//! 用于「按服务器所在国筛节点」（例如只扫香港），避免逐条连接测出口。
//! 由 U10 实现。

use anyhow::Result;

use crate::types::{Config, GeoArgs, GeoInfo, Run};

pub fn run(_cfg: &Config, _run: &Run, _args: &GeoArgs) -> Result<GeoInfo> {
    unimplemented!()
}
