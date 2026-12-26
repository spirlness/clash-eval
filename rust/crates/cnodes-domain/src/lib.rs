//! clash-eval 领域模型、协议注册、强类型配置和纯领域规则。
//! 本 crate 不包含网络请求、子进程或运行时调度逻辑。

pub mod node;
pub mod parsing;
pub mod protocols;
pub mod quality;
pub mod result;
pub mod sanitize;
pub mod schema;
pub mod select;
pub mod types;
pub mod util;
pub mod validation;
