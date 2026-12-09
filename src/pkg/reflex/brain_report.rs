//! 大脑唤醒判重的会话内状态：按策略产物 `build` 分区，记录本版本**已经反馈过大脑**的情况。
//!
//! ⚠️ 只做判定与留痕，不做 I/O、不建 static 表：句柄由 `ReflexSession` 持有，
//! 快通道决策（拼小脑上下文）与宿主唤醒闸（机械判重 + 记录）共享同一份内存。
//!
//! 判重键 = `场景指纹 | 上次真实动作指纹`：同一策略版本下重复出现的情况不再唤醒大脑；
//! 场景或动作任一变化即视为新情况。`build` 是四份产物的内容摘要，编译发布成功才变，
//! 所以「按 build 分割轮次」天然对齐策略版本——不是按大脑思考次数。
//!
//! ⚠️ 思考失败不是「放开永久重试」而是**冷却退避**：大脑调用失败通常是配置 / 网络 /
//! 长 prompt 这类持续性故障，若失败即清键，下一帧同场景会立刻再入队，形成无退避的
//! 重试风暴（每帧一次完整思考）。这里保留记录、记失败次数，按指数退避放行重试。

use std::collections::VecDeque;

/// 单个 build 内保留的已反馈条目上限：防止长会话无界增长。
///
/// 命中即移到队尾（LRU），所以热场景不会被冷场景挤掉；只有真超过这个数量、
/// 且都在轮换时才会淘汰最早的记录。
pub const MAX_BRAIN_REPORT_ENTRIES: usize = 32;
/// 每条摘要送给小脑的 token 预算，防止把小脑上下文挤爆。
pub const BRAIN_REPORT_SUMMARY_TOKENS: usize = 120;
/// 思考失败后的首次重试间隔；之后按次数翻倍，上限见 [`MAX_RETRY_BACKOFF_MS`]。
pub const RETRY_BACKOFF_MS: i64 = 30_000;
/// 退避上限：超过这个间隔就不再拉长，避免长期故障下「永远不再重试」。
pub const MAX_RETRY_BACKOFF_MS: i64 = 300_000;

/// 一条已反馈记录：判重键 + 介入理由 + 当时发给大脑的正文摘要 + 失败退避状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrainReportEntry {
    pub key: String,
    pub reason: String,
    pub summary: String,
    /// 上次思考失败的时间（毫秒）；`None` = 已成功处理过，同键永久拦。
    pub failed_at_ms: Option<i64>,
    /// 连续失败次数：决定退避长度，成功处理后归零。
    pub attempts: u32,
}

/// 会话内共享的判重状态。
#[derive(Clone, Debug, Default)]
pub struct BrainReportState {
    build: String,
    entries: VecDeque<BrainReportEntry>,
}

impl BrainReportState {
    /// 稳定的判重键。场景 / 动作任一变化都算新情况。
    pub fn fingerprint(scene: &str, action: &str) -> String {
        format!("{scene}|{action}")
    }

    /// 把摘要压到小脑预算内；不猜内容结构，只做纯截断。
    pub fn summary(content: &str) -> String {
        crate::pkg::tokens::truncate_to_tokens(content, BRAIN_REPORT_SUMMARY_TOKENS, "…")
    }

    /// 按 build 对齐：版本变了清空旧版本的记录（新策略值得重新判一次）。
    /// 返回是否发生了版本切换。
    pub fn sync_build(&mut self, build: &str) -> bool {
        if self.build == build {
            return false;
        }
        self.build = build.to_string();
        self.entries.clear();
        true
    }

    pub fn build(&self) -> &str {
        &self.build
    }

    /// 机械判重：同 build 内该键是否已反馈过大脑。零 LLM。
    pub fn contains(&self, key: &str) -> bool {
        self.entries.iter().any(|entry| entry.key == key)
    }

    /// 失败后的退避间隔：`RETRY_BACKOFF_MS << (attempts-1)`，封顶 `MAX_RETRY_BACKOFF_MS`。
    ///
    /// 纯函数，便于单测；`attempts = 0`（未失败）也按首档返回，调用方本不该走到这里。
    pub fn retry_backoff_ms(attempts: u32) -> i64 {
        let shift = attempts.saturating_sub(1).min(8);
        RETRY_BACKOFF_MS
            .saturating_mul(1i64 << shift)
            .min(MAX_RETRY_BACKOFF_MS)
    }

    /// 该键此刻是否应当拦下（零 LLM）。
    ///
    /// - 没记录过：放行（未反馈过）；
    /// - 记录且从未失败（已成功处理过）：拦下，同版本同情况不再唤醒；
    /// - 记录但失败过：冷却期内拦下，冷却结束后放行重试。
    ///
    /// 命中时把条目移到队尾（LRU）：热场景不会被冷场景按创建顺序挤掉。
    pub fn should_block(&mut self, key: &str, now_ms: i64) -> bool {
        let Some(pos) = self.entries.iter().position(|entry| entry.key == key) else {
            return false;
        };
        let entry = &self.entries[pos];
        let blocked = match entry.failed_at_ms {
            None => true,
            Some(failed_at) => {
                let elapsed = now_ms.saturating_sub(failed_at);
                elapsed < Self::retry_backoff_ms(entry.attempts)
            }
        };
        if blocked
            && pos + 1 != self.entries.len()
            && let Some(entry) = self.entries.remove(pos)
        {
            self.entries.push_back(entry);
        }
        blocked
    }

    /// 记录一次「已反馈」；同键已存在时刷新摘要并清掉失败状态（视为新一轮尝试）。
    /// 返回是否真的新增（`false` = 复用了旧条目）。
    pub fn record(&mut self, build: &str, entry: BrainReportEntry) -> bool {
        self.sync_build(build);
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|existing| existing.key == entry.key)
        {
            // 重新入队 = 进入处理中，`failed_at_ms` 清空后按「处理中」拦住重复唤醒。
            // ⚠️ 保留 `attempts`：持续故障时下一次退避要更长，否则每次失败都从
            // 首档重来，长期故障下退避等于没生效。
            existing.reason = entry.reason;
            existing.summary = entry.summary;
            existing.failed_at_ms = None;
            return false;
        }
        self.entries.push_back(entry);
        while self.entries.len() > MAX_BRAIN_REPORT_ENTRIES {
            self.entries.pop_front();
        }
        true
    }

    /// 大脑思考失败：保留记录，记一次失败并进入退避。
    ///
    /// 不删条目——删了就等于放开永久重试，下一帧同场景立刻再入队。
    /// 返回 `false` 表示该键已不在表里（被淘汰 / build 已换），调用方无需处理。
    pub fn mark_failed(&mut self, key: &str, now_ms: i64) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) else {
            return false;
        };
        entry.attempts = entry.attempts.saturating_add(1);
        entry.failed_at_ms = Some(now_ms);
        true
    }

    /// 大脑思考成功：该情况已被处理（策略可能已改），同键不再唤醒。
    pub fn mark_succeeded(&mut self, key: &str) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) {
            entry.failed_at_ms = None;
            entry.attempts = 0;
        }
    }

    /// 本版本没有产出新策略，放开同一情况的重试（整表）：仅在**显式重置**时用，
    /// 思考失败走 [`Self::mark_failed`] 的退避，不要用它。
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 给小脑的「本版本已反馈过大脑的情况」文本行（时间正序）。
    pub fn lines(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|entry| format!("{} [{}] {}", entry.key, entry.reason, entry.summary))
            .collect()
    }
}

#[cfg(test)]
#[path = "brain_report_tests.rs"]
mod tests;
