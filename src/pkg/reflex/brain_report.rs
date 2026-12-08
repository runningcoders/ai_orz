//! 大脑唤醒判重的会话内状态：按策略产物 `build` 分区，记录本版本**已经反馈过大脑**的情况。
//!
//! ⚠️ 只做判定与留痕，不做 I/O、不建 static 表：句柄由 `ReflexSession` 持有，
//! 快通道决策（拼小脑上下文）与宿主唤醒闸（机械判重 + 记录）共享同一份内存。
//!
//! 判重键 = `场景指纹 | 上次真实动作指纹`：同一策略版本下重复出现的情况不再唤醒大脑；
//! 场景或动作任一变化即视为新情况。`build` 是四份产物的内容摘要，编译发布成功才变，
//! 所以「按 build 分割轮次」天然对齐策略版本——不是按大脑思考次数。

use std::collections::VecDeque;

/// 单个 build 内保留的已反馈条目上限：防止长会话无界增长。
pub const MAX_BRAIN_REPORT_ENTRIES: usize = 12;
/// 每条摘要送给小脑的 token 预算，防止把小脑上下文挤爆。
pub const BRAIN_REPORT_SUMMARY_TOKENS: usize = 120;

/// 一条已反馈记录：判重键 + 介入理由 + 当时发给大脑的正文摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrainReportEntry {
    pub key: String,
    pub reason: String,
    pub summary: String,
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

    /// 记录一次「已反馈」；重复键不重复记。返回是否真的新增。
    pub fn record(&mut self, build: &str, entry: BrainReportEntry) -> bool {
        self.sync_build(build);
        if self.contains(&entry.key) {
            return false;
        }
        self.entries.push_back(entry);
        while self.entries.len() > MAX_BRAIN_REPORT_ENTRIES {
            self.entries.pop_front();
        }
        true
    }

    /// 大脑思考失败：只回滚这一条判重键，别把同版本其他场景的“已反馈”一起清掉。
    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.key != key);
        self.entries.len() != before
    }

    /// 大脑思考失败：本版本没有产出新策略，放开同一情况的重试。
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
