# rust/ — cnodes 的 Rust 对等实现

状态：foundation（workspace、共享类型、模块签名、CLI 骨架）已建立；各功能模块
由并行单元实现，集成说明在 F4 完成后补齐。

```powershell
cargo build --workspace
cargo test --workspace
cargo run -p cnodes-cli -- --help
```

设计约定见 `docs/RUST-REWRITE.md` 与 `crates/cnodes-core/src/lib.rs`：

- 节点是 `serde_json::Map`，保留任意协议字段与插入顺序；
- 仓库根 = `CNODES_ROOT`，否则当前工作目录；相对路径相对它解析；
- 网络与子进程同步阻塞，并发用 rayon（与 Python 线程池一一对应）；
- Python 版 `cnodes/` 保留为对照，本目录不修改它。
