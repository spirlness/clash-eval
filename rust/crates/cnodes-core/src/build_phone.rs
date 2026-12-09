//! 手机端产物：Shadowrocket 节点 URI、二维码、订阅页、zip。
//!
//! 输出目录就是 HTTP 服务的根目录，订阅地址形如
//! `http://<局域网IP>:59192/shadowrocket-sub.txt`。
//! 由 U9 实现；6 条 URI 必须与 Python 输出逐字节一致。

use anyhow::Result;

use crate::types::{BuildPhoneArgs, Config, Node, PhoneItem, Run};

/// 生成手机端全部产物，返回条目列表。
pub fn build(_cfg: &Config, _run: &Run, _args: &BuildPhoneArgs) -> Result<Vec<PhoneItem>> {
    unimplemented!()
}

/// `urllib.parse.quote(s, safe="")` 的逐字节复刻。
pub fn q(_s: &str) -> String {
    unimplemented!()
}

/// 局域网 IP（`phone.host=auto` 时探测）。
pub fn lan_ip(_cfg: &Config) -> String {
    unimplemented!()
}

/// 订阅 URL。
pub fn sub_url(_cfg: &Config) -> String {
    unimplemented!()
}

pub fn vless_uri(_node: &Node, _label: &str) -> String {
    unimplemented!()
}

pub fn vmess_uri(_node: &Node, _label: &str) -> String {
    unimplemented!()
}

pub fn trojan_uri(_node: &Node, _label: &str) -> String {
    unimplemented!()
}

pub fn ss_uri(_node: &Node, _label: &str) -> String {
    unimplemented!()
}

pub fn hy2_uri(_node: &Node, _label: &str) -> String {
    unimplemented!()
}
