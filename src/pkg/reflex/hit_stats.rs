//! 反射会话内的规则命中聚合（每帧只改内存，收尾一次性落盘）。
//!
//! ⚠️ 高频刺激下每帧写一条 trace 会把 JSONL 撑大、且每帧一次同步 IO + 索引写，
//! 这正是 `REFLEX_SUMMARY_EVERY` 抽帧要省掉的开销。命中统计走**会话内聚合**：
//! 每次决策只更新内存计数，会话收尾（含异常中断）由 domain 一次性写 fact。
//! 与 `decision_count` 同属「调用方持有的会话内载体」，不进全局登记表。
//!
//! 命中标识只用 `action_key`（协议 binding key）：`RankedHit` 本身没有独立规则 id，
//! 重排规则树会改变 priority，只有 action_key 稳定（同一帧内去重后计数）。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// 一次 reflex 会话的命中聚合句柄，clone 共享同一份计数。
#[derive(Clone, Debug, Default)]
pub struct ReflexHitStats {
    inner: Arc<Mutex<HitStatsInner>>,
}

#[derive(Debug, Default)]
struct HitStatsInner {
    started: Option<Instant>,
    /// action_key -> 命中帧数（同一帧内去重，一帧命中同一动作只 +1）
    hits: BTreeMap<String, usize>,
    /// 已记录的决策帧数
    decisions: usize,
}

impl ReflexHitStats {
    /// 新建聚合器（会话创建时调用，起点时间即此刻）。
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HitStatsInner {
                started: Some(Instant::now()),
                ..Default::default()
            })),
        }
    }

    /// 记录一帧的命中动作集合。锁只包内存写，不碰 IO。
    pub fn record(&self, action_keys: impl IntoIterator<Item = String>) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        inner.decisions += 1;
        for key in action_keys.into_iter().collect::<BTreeSet<_>>() {
            *inner.hits.entry(key).or_insert(0) += 1;
        }
    }

    /// 收尾快照：`(命中计数, 决策帧数, 会话耗时毫秒)`。
    pub fn snapshot(&self) -> (BTreeMap<String, usize>, usize, u64) {
        self.inner
            .lock()
            .map(|inner| {
                (
                    inner.hits.clone(),
                    inner.decisions,
                    inner
                        .started
                        .map(|s| s.elapsed().as_millis() as u64)
                        .unwrap_or(0),
                )
            })
            .unwrap_or_default()
    }
}

/// `ReflexTraceContext` 带 `PartialEq/Eq` derive，聚合器按句柄身份比较即可，
/// 不把实时计数扯进值对象的相等语义。
impl PartialEq for ReflexHitStats {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for ReflexHitStats {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_stats_counts_every_decision_not_only_sampled_frames() {
        let stats = ReflexHitStats::new();
        // 模拟 45 帧：每帧命中不同动作，远超抽样间隔 20
        for i in 0..45 {
            let key = if i % 3 == 0 { "jump" } else { "move" };
            stats.record([key.to_string()]);
        }
        let (hits, decisions, elapsed) = stats.snapshot();
        assert_eq!(decisions, 45, "未抽中的帧也要计入决策数");
        assert_eq!(hits.get("jump"), Some(&15));
        assert_eq!(hits.get("move"), Some(&30));
        let _ = elapsed; // 时间取决于运行快慢，只断言存在
    }

    #[test]
    fn cloned_handles_share_the_same_counters() {
        let stats = ReflexHitStats::new();
        let clone = stats.clone();
        clone.record(["attack".to_string(), "attack".to_string()]);
        let (hits, decisions, _) = stats.snapshot();
        assert_eq!(decisions, 1, "一帧只算一次决策");
        assert_eq!(hits.get("attack"), Some(&1), "同帧重复动作只 +1");
        assert_eq!(stats, clone, "clone 是同一句柄");
    }
}
