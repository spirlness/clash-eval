//! cnodes-core：与 Python `cnodes` 包对等的核心库。
//!
//! 模块划分与 `docs/ARCHITECTURE.md` 的分层一致；所有共享类型在
//! [`types`] 中定义，配置与运行目录分别见 [`config`] 和 [`state`]。
//! 对等实现的约定：
//!
//! - 节点统一用 `serde_json::Map`（保留任意协议字段与插入顺序）；
//! - 相对路径相对仓库根（`CNODES_ROOT`，否则当前工作目录）；
//! - 网络与子进程是同步阻塞的，并发用 rayon 线程池（与 Python 的
//!   `ThreadPoolExecutor` 一一对应）。

pub mod build_pc;
pub mod build_phone;
pub mod bypass;
pub mod config;
pub mod core;
pub mod daemon;
mod delay;
pub mod geo;
pub mod init;
pub mod interrupt;
pub mod mmdb;
pub mod net;
pub mod ops;
pub mod parsing;
pub mod phone_output;
pub mod pool;
pub mod protocols;
pub mod result;
pub mod sanitize;
pub mod scan;
pub mod scheduler;
pub mod schema;
pub mod select;
pub mod server;
pub mod sources;
pub mod state;
pub mod status;
pub mod transaction;
pub mod tun;
pub mod types;
pub mod util;
pub mod verify;

pub mod pipeline;
mod progress;
mod workers;

pub mod metrics;
