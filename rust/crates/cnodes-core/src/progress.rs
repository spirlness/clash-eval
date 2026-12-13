use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};
pub(crate) struct Progress {
    start: Instant,
    label: &'static str,
    total: usize,
    done: AtomicUsize,
}
impl Progress {
    pub(crate) fn new(label: &'static str, total: usize) -> Self {
        Self {
            label,
            total,
            start: Instant::now(),
            done: AtomicUsize::new(0),
        }
    }
    pub(crate) fn tick(&self) {
        let n = self.done.fetch_add(1, Ordering::Relaxed) + 1;
        if n == self.total || n.is_multiple_of(self.total.div_ceil(10)) {
            let elapsed = self.start.elapsed().as_secs_f64();
            crate::util::log(format!(
                "{} {n}/{} 已用 {elapsed:.1}s 预计剩余 {:.0}s",
                self.label,
                self.total,
                elapsed * (self.total - n) as f64 / n as f64
            ));
        }
    }
}
