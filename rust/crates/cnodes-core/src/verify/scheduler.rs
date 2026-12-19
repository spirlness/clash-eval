//! Ready retries take priority. While a retry cools down, service a fresh node.
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

pub(super) struct Job<T> {
    pub item: T,
    pub retry_at: Option<Instant>,
}
impl<T> Job<T> {
    pub fn remaining(&self) -> Option<Duration> {
        self.retry_at
            .and_then(|at| at.checked_duration_since(Instant::now()))
    }
}
struct Queue<T> {
    fresh: Vec<T>,
    delayed: VecDeque<Job<T>>,
}
pub(super) struct ProbeScheduler<T>(Mutex<Queue<T>>);
impl<T> ProbeScheduler<T> {
    pub fn new(fresh: Vec<T>) -> Self {
        Self(Mutex::new(Queue {
            fresh,
            delayed: VecDeque::new(),
        }))
    }
    pub fn next(&self) -> Option<Job<T>> {
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if q.fresh.is_empty() || q.delayed.front().is_some_and(|j| j.remaining().is_none()) {
            return q.delayed.pop_front();
        }
        q.fresh.pop().map(|item| Job {
            item,
            retry_at: None,
        })
    }
    pub fn defer(&self, item: T, delay: Duration, lanes: usize) -> Result<(), T> {
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if lanes <= 1 || q.fresh.len() < lanes || q.delayed.len() >= lanes {
            return Err(item);
        }
        q.delayed.push_back(Job {
            item,
            retry_at: Some(Instant::now() + delay),
        });
        Ok(())
    }
    pub fn requeue(&self, item: T, retry_at: Option<Instant>) {
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if retry_at.is_some() {
            q.delayed.push_front(Job { item, retry_at })
        } else {
            q.fresh.push(item)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn do_not_block_fresh_or_lose_retry_identity() {
        // 单核永不延后重派，避免白白多切换两次 GLOBAL。
        let single = ProbeScheduler::new(vec![1, 2]);
        assert_eq!(single.defer(3, Duration::from_secs(30), 1), Err(3));

        let jobs = ProbeScheduler::new(vec![1, 2, 3]);
        jobs.defer(4, Duration::from_secs(30), 2).unwrap();
        jobs.defer(5, Duration::ZERO, 2).unwrap();
        assert_eq!(jobs.defer(7, Duration::ZERO, 2), Err(7));
        assert_eq!(jobs.next().unwrap().item, 3);
        jobs.requeue(6, Some(Instant::now()));
        let retry = jobs.next().unwrap();
        assert!(retry.retry_at.is_some());
        assert_eq!(retry.item, 6);
        assert_eq!(jobs.next().unwrap().item, 2);
        assert_eq!(jobs.next().unwrap().item, 1);
        assert!(jobs.next().unwrap().remaining().is_some());
        assert!(jobs.next().is_some());
        assert!(jobs.next().is_none());
    }
}
