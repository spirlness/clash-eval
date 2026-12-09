//! 订阅 HTTP 服务：把手机端产物目录发布到局域网。
//!
//! 由 F4 实现；e2e 只用 59193，绝不占用 59192。

use anyhow::Result;

use crate::types::{Config, ServeArgs};

pub fn serve(_cfg: &Config, _args: &ServeArgs) -> Result<()> {
    unimplemented!()
}
