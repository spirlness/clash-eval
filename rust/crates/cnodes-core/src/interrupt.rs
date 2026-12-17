//! 进程级 Ctrl-C 分发。
//!
//! `ctrlc` 每个进程只能注册一次处理器；`scan`、`verify`、`serve` 各自需要不同的
//! 清理动作。这里只安装一次真正的处理器，命令通过 [`set_handler`] 放入当前的
//! 清理回调，[`ClearGuard`] 在命令结束时清除，避免残留旧状态。
//!
//! 先通知守护循环，再执行阶段清理。未接管退出时调用 `exit(130)`。
//! 与 Python 的 `KeyboardInterrupt` → `finally` → 退出码 130 对齐。

use std::sync::{Mutex, OnceLock};

type Callback = Box<dyn Fn() + Send + 'static>;
type PersistentHook = Box<dyn Fn(bool) -> bool + Send + Sync + 'static>;

static SLOT: OnceLock<Mutex<Option<Callback>>> = OnceLock::new();
static PERSISTENT_HOOK: OnceLock<Mutex<Option<PersistentHook>>> = OnceLock::new();
static INSTALLED: OnceLock<bool> = OnceLock::new();

fn slot() -> &'static Mutex<Option<Callback>> {
    SLOT.get_or_init(|| Mutex::new(None))
}

fn persistent_hook() -> &'static Mutex<Option<PersistentHook>> {
    PERSISTENT_HOOK.get_or_init(|| Mutex::new(None))
}

fn ensure_installed() -> bool {
    *INSTALLED.get_or_init(|| {
        ctrlc::set_handler(|| {
            let callback = slot().lock().unwrap_or_else(|err| err.into_inner()).take();
            let had_stage = callback.is_some();
            // 先设置停机标志，避免清理时主线程继续进入发布阶段。
            let handled = {
                let guard = persistent_hook()
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                guard.as_ref().is_some_and(|hook| hook(had_stage))
            };
            if let Some(callback) = callback {
                callback();
            }
            if !handled {
                std::process::exit(130);
            }
        })
        .is_ok()
    })
}

/// 注册当前命令的清理回调，覆盖上一个。
///
/// 返回 `false` 表示进程级处理器注册失败（例如已被其他库占用）；此时回调
/// 不会被执行，调用方应提示「仅依赖 RAII 恢复」。
pub fn set_handler(callback: impl Fn() + Send + 'static) -> bool {
    let installed = ensure_installed();
    *slot().lock().unwrap_or_else(|err| err.into_inner()) = Some(Box::new(callback));
    installed
}

/// 注册进程级持久 Ctrl-C 钩子（用于 `daemon` 等长驻模式）。
///
/// 回调接收 `had_stage: bool`（表示触发前是否已有一个阶段清理回调）；
/// 若回调返回 `true`，分发器不会立即调用 `process::exit(130)`，
/// 由主循环优雅退出。
pub fn set_persistent_hook(callback: impl Fn(bool) -> bool + Send + Sync + 'static) -> bool {
    let installed = ensure_installed();
    *persistent_hook()
        .lock()
        .unwrap_or_else(|err| err.into_inner()) = Some(Box::new(callback));
    installed
}

/// 清除持久 Ctrl-C 钩子。
pub fn clear_persistent_hook() {
    *persistent_hook()
        .lock()
        .unwrap_or_else(|err| err.into_inner()) = None;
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

/// 作用域结束时自动清除持久钩子。
pub struct PersistentHookGuard;

impl Drop for PersistentHookGuard {
    fn drop(&mut self) {
        clear_persistent_hook();
    }
}
