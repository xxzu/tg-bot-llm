//! 群级节流（对标 gemini `ThrottlingMiddleware`）：限制同一 chat 触发 AI 的最小间隔，
//! 避免高频消息打爆模型。核心判定为纯函数（注入 now_ms），便于单测。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default)]
pub struct ChatThrottle {
    last_ms: Mutex<HashMap<i64, u64>>,
}

impl ChatThrottle {
    pub fn new() -> Self {
        Self::default()
    }

    /// 纯判定：给定上次时间与当前时间，是否允许通过并更新。
    /// 返回 (allowed, next_last_ms)。
    pub fn decide(last_ms: Option<u64>, now_ms: u64, min_interval_ms: u64) -> (bool, u64) {
        match last_ms {
            Some(prev) if now_ms.saturating_sub(prev) < min_interval_ms => (false, prev),
            _ => (true, now_ms),
        }
    }

    /// 实际调用：基于系统时钟，按 chat 维度判定并记录。
    pub fn allow(&self, chat_id: i64, min_interval_ms: u64) -> bool {
        if min_interval_ms == 0 {
            return true;
        }
        let now = now_ms();
        let mut guard = self.last_ms.lock().unwrap_or_else(|e| e.into_inner());
        let (allowed, next) = Self::decide(guard.get(&chat_id).copied(), now, min_interval_ms);
        if allowed {
            guard.insert(chat_id, next);
        }
        allowed
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide_allows_first_and_after_interval() {
        let (allowed, last) = ChatThrottle::decide(None, 1000, 500);
        assert!(allowed);
        assert_eq!(last, 1000);

        let (allowed2, _) = ChatThrottle::decide(Some(1000), 1600, 500);
        assert!(allowed2);
    }

    #[test]
    fn decide_blocks_within_interval() {
        let (allowed, last) = ChatThrottle::decide(Some(1000), 1200, 500);
        assert!(!allowed);
        assert_eq!(last, 1000);
    }

    #[test]
    fn allow_zero_interval_always_true() {
        let t = ChatThrottle::new();
        assert!(t.allow(1, 0));
        assert!(t.allow(1, 0));
    }

    #[test]
    fn allow_blocks_rapid_calls() {
        let t = ChatThrottle::new();
        assert!(t.allow(7, 10_000));
        // 紧接着的第二次应被节流
        assert!(!t.allow(7, 10_000));
        // 不同 chat 不受影响
        assert!(t.allow(8, 10_000));
    }
}
