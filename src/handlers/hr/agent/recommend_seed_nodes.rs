//! Handler: 推荐知识图谱起点节点
//!
//! 有主题时先按主题检索相关节点（主题即查询），再用度数/归属加分重排；
//! 搜不满 `limit` 才按关联度数（入边 + 出边）倒序补齐。无主题时直接按度数推荐。
//! 响应同时带回种子的一跳邻域（轻量邻居 + 边），用于冷启动时引导模型认识图的局部结构。
//!
//! 语义上属于 memory domain（知识图谱能力），agent_id 只是过滤条件之一。
//! 文件位置与 query_memory/search_memory 等 memory handler 一致，放在 agent/ 下。

use crate::models::memory::SeedNodeRecommendation;
use crate::pkg::RequestContext;
use crate::service::domain::runtime::domain as runtime_domain;
use ai_orz_macros::{generate_http_handler, register_handler_tool};
use common::api::{
    RecommendSeedNodesParams, RecommendSeedNodesResponse, SeedNeighborEdge as ApiSeedNeighborEdge,
    SeedNeighborNode as ApiSeedNeighborNode, SeedNodeRecommendation as ApiSeedNodeRecommendation,
};
use common::error::Result;

/// 推荐知识图谱起点节点（主题 / Agent 相关优先，度数兜底）
#[register_handler_tool(
    id = "recommend_seed_nodes",
    name = "Recommend Graph Seed Nodes",
    description = "Recommend up to `limit` knowledge-graph seed nodes (default 5) as entry points.\n\
Usage:\n\
- When you pass `topic`, it is used as a real semantic search query (a sentence or multiple keywords is fine). Matching nodes are returned first by relevance; if fewer than `limit` match, the remaining slots are filled by highest connection degree.\n\
- Search your OWN knowledge (the usual case): pass `agent_id` = your own Agent ID. Your own nodes get an ownership boost.\n\
- Search the WHOLE hive: only when the user explicitly asks for shared/global knowledge, omit `agent_id`. If you forget to pass it, ranking silently degrades to global and tends to return generic high-degree public nodes.\n\
- Always pass `topic` when you have a subject: topic relevance is the base score and the strongest signal.\n\
- `topic` and `agent_id` are independent (OR) boosts, not filters: topic-relevant public nodes can still appear.\n\
- The response includes each seed's 1-hop neighbors as lightweight entries (id/name/type/tags/summary) plus a TRUNCATED `node_description` preview (marked \"正文已省略\" when cut) and edges. To read a neighbor's full text or expand further, re-run search_memory with seed_node_ids=[that node_id], traversal_depth=1~2 (see `hint` in the response).\n\
Use this for cold start only; for direct semantic lookup use search_memory instead.",
    params = "common::api::RecommendSeedNodesParams",
    neural,
    tags = "memory"
)]
#[generate_http_handler]
pub async fn recommend_seed_nodes(
    ctx: RequestContext,
    params: RecommendSeedNodesParams,
) -> Result<RecommendSeedNodesResponse> {
    let limit = params.limit.unwrap_or(5).clamp(1, 50);
    let result = runtime_domain()
        .memory()
        .recommend_seed_nodes(ctx, params.agent_id, params.topic, limit)
        .await?;

    Ok(RecommendSeedNodesResponse {
        recommendations: result.recommendations.into_iter().map(to_api).collect(),
        neighbors: result.neighbors.into_iter().map(to_neighbor_api).collect(),
        edges: result.edges.into_iter().map(to_edge_api).collect(),
        hint: SEED_NEIGHBOR_HINT.to_string(),
    })
}

/// 邻居只带摘要 + 正文预览，显式提示模型如何继续展开
const SEED_NEIGHBOR_HINT: &str = "neighbors 只返回 ID/名称/类型/标签/摘要 + 正文截断预览（正文超长时末尾标注「正文已省略」）。需要全文或继续扩展时，请以该 node_id 为 seed 再调用 search_memory（seed_node_ids=[...], traversal_depth=1~2）。";

/// 邻居正文预览的最大字符数（按 `char` 计，中文不会被截半）
const SEED_NEIGHBOR_DESCRIPTION_PREVIEW_CHARS: usize = 80;

/// 正文被截断时追加的引导语：让模型明确知道「这是预览，全文还在」
const SEED_NEIGHBOR_DESCRIPTION_OMITTED: &str = "……（正文已省略，需全文请以该 node_id 再检索）";

/// 解析 tags JSON 数组字符串为 Vec<String>，解析失败返回空 Vec
fn parse_tags_json(tags_json: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(tags_json).unwrap_or_default()
}

/// domain 层 SeedNodeRecommendation → API DTO
fn to_api(rec: SeedNodeRecommendation) -> ApiSeedNodeRecommendation {
    ApiSeedNodeRecommendation {
        node_id: rec.node.id.clone(),
        node_name: rec.node.node_name,
        node_description: rec.node.node_description,
        node_type: rec.node.node_type,
        summary: rec.node.summary,
        tags: parse_tags_json(&rec.node.tags),
        degree: rec.degree,
        incoming_count: rec.incoming_count,
        outgoing_count: rec.outgoing_count,
    }
}

/// domain 层一跳邻居节点 → 轻量 API DTO（正文截断为预览）
fn to_neighbor_api(node: crate::models::memory::LongTermKnowledgeNodePo) -> ApiSeedNeighborNode {
    let tags = parse_tags_json(&node.tags);
    ApiSeedNeighborNode {
        node_id: node.id,
        node_name: node.node_name,
        node_type: node.node_type,
        tags,
        summary: node.summary,
        node_description: preview_description(&node.node_description),
    }
}

/// 正文截断预览：按字符截断，超限时追加「正文已省略」引导语。
///
/// 未超限时原样返回（此时预览就是全文，无需提示去别处读）。
fn preview_description(description: &str) -> String {
    let mut chars = description.chars();
    let preview: String = chars
        .by_ref()
        .take(SEED_NEIGHBOR_DESCRIPTION_PREVIEW_CHARS)
        .collect();
    if chars.next().is_some() {
        format!("{preview}{SEED_NEIGHBOR_DESCRIPTION_OMITTED}")
    } else {
        preview
    }
}

/// domain 层邻域边 → API DTO
fn to_edge_api(relation: crate::models::memory::KnowledgeNodeRelationPo) -> ApiSeedNeighborEdge {
    ApiSeedNeighborEdge {
        source_node_id: relation.source_node_id,
        target_node_id: relation.target_node_id,
        relation_type: relation.relation_type,
        weight: relation.weight,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 未超限：预览即全文，不加「已省略」尾巴
    #[test]
    fn preview_keeps_short_description_as_is() {
        let short = "短正文";
        assert_eq!(preview_description(short), short);
        assert_eq!(preview_description(""), "");
    }

    /// 超限：按字符（不是字节）截断，末尾追加取回指引，中文不会被切坏
    #[test]
    fn preview_truncates_long_description_with_hint() {
        let long = "知".repeat(SEED_NEIGHBOR_DESCRIPTION_PREVIEW_CHARS + 20);
        let preview = preview_description(&long);

        let expected_prefix: String = "知".repeat(SEED_NEIGHBOR_DESCRIPTION_PREVIEW_CHARS);
        assert_eq!(
            preview,
            format!("{expected_prefix}{SEED_NEIGHBOR_DESCRIPTION_OMITTED}")
        );
        assert!(preview.ends_with(SEED_NEIGHBOR_DESCRIPTION_OMITTED));
    }

    /// 恰好等于上限：仍是全文，不追加提示
    #[test]
    fn preview_at_limit_is_not_marked_as_omitted() {
        let exact = "知".repeat(SEED_NEIGHBOR_DESCRIPTION_PREVIEW_CHARS);
        assert_eq!(preview_description(&exact), exact);
    }
}
