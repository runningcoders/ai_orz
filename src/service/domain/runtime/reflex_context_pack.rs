//! 反射上下文装配器：给旁路大脑和快决策小脑提供同一份「同上下文」取数口径。
//!
//! 边界：
//! - 只做**取数 + 渲染成行**，不写文件、不碰 ThinkBus、不绑 AwakenDeps；
//! - 消息按“发给本 Agent + `(project_id, task_id)`”过滤取最近几条：旁路上下文按
//!   Agent 隔离，别的主体的对话不混进来；需要更早/更多消息由 Agent 自己调
//!   `list_messages` 等 neural 工具按需查询；
//! - 短期记忆走 `MemorySearch` 的 FTS5 + 向量融合召回，替代主唤醒的纯 RecentFirst
//!   时间窗——「最近」不等于「相关」，快决策尤其需要相关片段；
//! - 长期知识按游戏名 / 技能名关键词 + tags 过滤 `KnowledgeNode`，关联知识取
//!   `Relation` 类型；game_id 不在记忆表里，不为此加字段（关键词/tags 已够）。
//!
//! 两条链路消费同一份数据但渲染不同：旁路大脑吃 base 区块 + 专属区块，小脑吃
//! `ContextBundle` 的分块文本并按容量自截（手册是核心判据，注册在最前）。

use crate::models::memory::Memory;
use crate::pkg::RequestContext;
use crate::service::dao::memory::{MemoryQuery, MemorySearch};
use crate::service::domain::runtime::RuntimeDomainImpl;
use common::enums::MemoryType;

/// 同上下文最近消息取数上限
const RECENT_MESSAGES_LIMIT: usize = 6;
/// 相关短期记忆召回宽度（向量路 top_k / FTS 路 limit 必须同时给，否则候选池脱钩）
const SHORT_TERM_RECALL_WIDTH: usize = 20;
/// 短期记忆最终保留条数
const SHORT_TERM_TOP_K: usize = 3;
/// 长期知识 / 关联知识保留条数
const KNOWLEDGE_TOP_K: usize = 5;
/// 关键词最多取几个（再多只会稀释召回）
const MAX_KEYWORDS: usize = 6;

/// 反射上下文数据包：渲染好的行，调用方按场景消费
#[derive(Debug, Default, Clone)]
pub(crate) struct ReflexContextPack {
    /// 发给本 Agent 的同 `(project_id, task_id)` 最近消息（时间正序，渲染成行）
    pub(crate) recent_messages: Vec<String>,
    /// 相关性过滤后的短期记忆（保留原始值，供 base 的记忆索引档位渲染）
    pub(crate) short_term: Vec<Memory>,
    /// 当前游戏 / 技能相关的长期知识行
    pub(crate) knowledge: Vec<String>,
    /// 关联知识（图谱 Relation）行
    pub(crate) related: Vec<String>,
}

impl ReflexContextPack {
    /// 短期记忆的渲染行（供小脑按块注册，容量不足时整块可砍）
    pub(crate) fn short_term_lines(&self) -> Vec<String> {
        memory_lines(&self.short_term, SHORT_TERM_TOP_K)
    }

    /// 渲染成小脑 `state` 可消费的分块文本（不含手册，手册由决策层前置注册）
    pub(crate) fn render_lines(&self) -> String {
        let mut blocks: Vec<(&str, &[String])> = Vec::new();
        if !self.recent_messages.is_empty() {
            blocks.push(("同上下文最近消息", &self.recent_messages));
        }
        let short_lines = self.short_term_lines();
        if !short_lines.is_empty() {
            blocks.push(("相关短期记忆", &short_lines));
        }
        if !self.knowledge.is_empty() {
            blocks.push(("相关长期知识", &self.knowledge));
        }
        if !self.related.is_empty() {
            blocks.push(("关联知识", &self.related));
        }
        blocks
            .into_iter()
            .map(|(title, lines)| format!("## {title}\n{}", lines.join("\n")))
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// 从游戏名 / 技能名 / 刺激文本收集检索关键词，去重、去空、有上限。
///
/// 纯函数，便于锁住「同类词只算一次」与「长文本不会撑出几十个词」的语义。
pub(crate) fn collect_keywords(
    game_name: &str,
    skill_names: &[String],
    extra: &str,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |candidate: &str| {
        let term = candidate.trim();
        if term.is_empty() || out.iter().any(|s| s == term) || out.len() >= MAX_KEYWORDS {
            return;
        }
        out.push(term.to_string());
    };
    push(game_name);
    // 刺激文本是当前态核心，整体作为一个词（FTS5 按分词器拆开），必须优先保住；
    // 技能名只是补充标签，额度不够时被截掉不会丢掉「这一帧发生了什么」。
    push(extra);
    for name in skill_names {
        push(name);
    }
    out
}

/// 把记忆渲染成 `- {摘要}` 行，最多 `limit` 条；空摘要跳过。
pub(crate) fn memory_lines(memories: &[Memory], limit: usize) -> Vec<String> {
    memories
        .iter()
        .filter_map(|m| m.to_prompt_summary())
        .take(limit)
        .map(|line| format!("- {line}"))
        .collect()
}

impl RuntimeDomainImpl {
    /// 取一份反射上下文。任何一路 DAL 失败都只降级为空块，不拖垮快通道。
    pub(crate) async fn collect_reflex_context_pack(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        project_id: &str,
        task_id: &str,
        keywords: &[String],
    ) -> ReflexContextPack {
        let mut pack = ReflexContextPack::default();

        // 1. 发给本 Agent 的同项目 / 任务最近消息（空 id 不加过滤，避免把默认会话筛没）。
        //    `to_id` 是反射上下文的隔离边界：旁路只关心“我收到的”，其余主体之间的
        //    对话不进 Prompt；要更多历史由 Agent 自己调 neural 工具查。
        let mut msg_query = crate::service::dao::message::MessageQuery {
            to_id: Some(agent_id.to_string()),
            order_by: Some("created_at DESC, id DESC".to_string()),
            limit: Some(RECENT_MESSAGES_LIMIT),
            ..Default::default()
        };
        if !project_id.trim().is_empty() {
            msg_query.project_id = Some(project_id.to_string());
        }
        if !task_id.trim().is_empty() {
            msg_query.task_id = Some(task_id.to_string());
        }
        if let Ok(messages) = crate::service::dal::message::dal()
            .query(ctx.clone(), msg_query)
            .await
        {
            pack.recent_messages = messages
                .into_iter()
                .rev() // 倒序取、正序渲染
                .map(|m| m.to_context_line())
                .filter(|line| !line.trim().is_empty())
                .collect();
        }

        // 2. 相关短期记忆：FTS5 + 向量融合召回（关键词命中优先，非纯时间窗）
        let keyword = keywords.join(" ");
        if !keyword.trim().is_empty() {
            let search_ctx = ctx.to_builder().agent_id(agent_id).build();
            if let Ok(memories) = self
                .memory_dal
                .search(
                    search_ctx.clone(),
                    MemorySearch {
                        keyword: Some(keyword.clone()),
                        top_k: Some(SHORT_TERM_RECALL_WIDTH as i32),
                        filters: MemoryQuery {
                            agent_id: Some(agent_id.to_string()),
                            memory_type: Some(MemoryType::ShortTerm),
                            limit: Some(SHORT_TERM_RECALL_WIDTH),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                )
                .await
            {
                pack.short_term = memories;
            }

            // 3. 长期知识 + 4. 关联知识：game 关键词 + 技能名 tags 过滤
            for (memory_type, target) in [
                (MemoryType::KnowledgeNode, &mut pack.knowledge),
                (MemoryType::Relation, &mut pack.related),
            ] {
                if let Ok(memories) = self
                    .memory_dal
                    .search(
                        search_ctx.clone(),
                        MemorySearch {
                            keyword: Some(keyword.clone()),
                            top_k: Some(KNOWLEDGE_TOP_K as i32),
                            filters: MemoryQuery {
                                agent_id: Some(agent_id.to_string()),
                                memory_type: Some(memory_type),
                                tags: Some(keywords.to_vec()),
                                limit: Some(KNOWLEDGE_TOP_K),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                    )
                    .await
                {
                    *target = memory_lines(&memories, KNOWLEDGE_TOP_K);
                }
            }
        }

        pack
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_dedup_trim_and_keep_extra_whole() {
        let skills = vec![
            " game_alpha ".to_string(),
            "".to_string(),
            "game_alpha".to_string(),
            "skill_beta".to_string(),
        ];
        assert_eq!(
            collect_keywords("Alpha", &skills, "  move_up  now  "),
            vec!["Alpha", "move_up  now", "game_alpha", "skill_beta"]
        );
    }

    #[test]
    fn keywords_never_exceed_cap() {
        let skills: Vec<String> = (0..20).map(|i| format!("skill_{i}")).collect();
        let got = collect_keywords("Alpha", &skills, "extra");
        assert_eq!(got.len(), MAX_KEYWORDS);
        assert_eq!(got[1], "extra", "刺激文本即使技能名被截也优先保住");
    }

    #[test]
    fn render_lines_skips_empty_blocks() {
        let pack = ReflexContextPack {
            recent_messages: vec!["- user: 往前走".to_string()],
            short_term: Vec::new(),
            knowledge: vec!["- 知识节点 A".to_string()],
            related: Vec::new(),
        };
        let text = pack.render_lines();
        assert!(text.contains("## 同上下文最近消息"));
        assert!(text.contains("## 相关长期知识"));
        assert!(!text.contains("## 关联知识"), "空块不能产出裸标题");
        assert!(!text.contains("## 相关短期记忆"));
    }
}
