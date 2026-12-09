//! 进程级 Ctrl-C 分发。
//!
//! `ctrlc` 每个进程只能注册一次处理器；`scan`、`verify`、`serve` 各自需要不同的
//! 清理动作。这里只安装一次真正的处理器，命令通过 [`set_handler`] 放入当前的
//! 清理回调，[`ClearGuard`] 在命令结束时清除，避免残留旧状态。
//!
//! 处理器执行顺序：调用当前回调（恢复 TUN、关闭临时内核等），然后 `exit(130)`。
//! 与 Python 的 `KeyboardInterrupt` → `finally` → 退出码 130 对齐。

use std::sync::{Mutex, OnceLock};

type Callback = Box<dyn Fn() + Send + 'static>;

static SLOT: OnceLock<Mutex<Option<Callback>>> = OnceLock::new();
static INSTALLED: OnceLock<bool> = OnceLock::new();

fn slot() -> &'static Mutex<Option<Callback>> {
    SLOT.get_or_init(|| Mutex::new(None))
}

/// 注册当前命令的清理回调，覆盖上一个。
///
/// 返回 `false` 表示进程级处理器注册失败（例如已被其他库占用）；此时回调
/// 不会被执行，调用方应提示「仅依赖 RAII 恢复」。
pub fn set_handler(callback: impl Fn() + Send + 'static) -> bool {
    let installed = *INSTALLED.get_or_init(|| {
        ctrlc::set_handler(|| {
            let callback = slot().lock().unwrap_or_else(|err| err.into_inner()).take();
            if let Some(callback) = callback {
                callback();
            }
            std::process::exit(130);
        })
        .is_ok()
    });
    *slot().lock().unwrap_or_else(|err| err.into_inner()) = Some(Box::new(callback));
    installed
}

/// 清除当前回调。
pub fn clear() {
    *slot().lock().unwrap_or_else(|err| err.into_inner()) = None;
}

/// 作用域结束时自动清除回调。
pub struct ClearGuard;

impl Drop for ClearGuard {
    fn drop(&mut self) {
        clear();
    }
}
