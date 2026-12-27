//! 对齐 Go 的 append_seq。每个请求按序接收消息，已完成的序号只需再次确认。

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, time::Instant};

const RETENTION: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub(crate) struct AppendSequences(Mutex<HashMap<String, Arc<Sequence>>>);

struct Sequence {
    progress: Mutex<Progress>,
    changed: Notify,
}

struct Progress {
    next: u64,
    active: bool,
    updated: Instant,
}

pub(crate) struct Ticket(Arc<Sequence>);

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = self.0.progress.lock().unwrap_or_else(|e| e.into_inner());
        state.active = false;
        state.next += 1;
        state.updated = Instant::now();
        drop(state);
        self.0.changed.notify_waiters();
    }
}

impl AppendSequences {
    fn sequence(&self, id: &str) -> Arc<Sequence> {
        let mut by_id = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        by_id.retain(|_, entry| {
            Arc::strong_count(entry) > 1
                || now.duration_since(
                    entry
                        .progress
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .updated,
                ) < RETENTION
        });
        Arc::clone(by_id.entry(id.into()).or_insert_with(|| {
            Arc::new(Sequence {
                progress: Mutex::new(Progress {
                    next: 1,
                    active: false,
                    updated: now,
                }),
                changed: Notify::new(),
            })
        }))
    }

    /// 调用方在整个处理期间保留凭据，出错或任务取消也能释放后续消息。
    pub(crate) async fn acquire(&self, id: &str, seq: u64) -> Option<Ticket> {
        let entry = self.sequence(id);
        loop {
            // 先注册通知，再检查序号，避免检查和开始等待之间漏掉释放信号。
            let changed = entry.changed.notified();
            {
                let mut state = entry.progress.lock().unwrap_or_else(|e| e.into_inner());
                state.updated = Instant::now();
                if seq < state.next {
                    return None;
                }
                if seq == state.next && !state.active {
                    state.active = true;
                    return Some(Ticket(Arc::clone(&entry)));
                }
            }
            changed.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn keeps_in_flight_requests_and_expires_only_idle_sequences() {
        let sequences = AppendSequences::default();
        let first = sequences.acquire("a", 1).await.unwrap();
        tokio::time::advance(RETENTION).await;
        let mut duplicate = Box::pin(sequences.acquire("a", 1));
        assert!(futures_util::poll!(duplicate.as_mut()).is_pending());
        drop(first);
        assert!(duplicate.await.is_none());
        assert!(sequences.acquire("a", 2).await.is_some());
        tokio::time::advance(RETENTION).await;
        assert!(sequences.acquire("a", 1).await.is_some());
    }
}
