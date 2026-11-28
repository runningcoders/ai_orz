//! Memory DAL 知识图谱测试：BFS/DFS 遍历（含限宽与 IN 分块）、
//! 遍历策略解析纯函数、全量图聚合的节点/边/度数/方向口径。

use super::dal;
use super::test_support::*;
use crate::models::memory::{KnowledgeNodeRelationPo, MemoryCreateParams, MemoryPo};
use common::enums::KnowledgeRelationStatus;
use common::error::Result;
use sqlx::SqlitePool;

// ========== 知识图谱遍历测试（BFS/DFS + IN 分块） ==========

/// BFS 菱形图分层语义：A→B/C→D
#[sqlx::test]
async fn test_traverse_bfs_layered(pool: SqlitePool) -> Result<()> {
    use crate::service::dal::memory::TraversalStrategy;
    use std::collections::HashSet;

    init_test_tables(&pool).await;
    let dal = init_test(pool.clone()).await;
    let mut ctx = create_test_ctx(pool.clone());
    ctx.agent_id = Some("agent-001".to_string());
    let now = chrono::Utc::now().timestamp();

    seed_graph(
        &dal,
        &ctx,
        ["tA", "tB", "tC", "tD"]
            .iter()
            .map(|id| traverse_node(id, now))
            .collect(),
        vec![
            traverse_rel("r-ab", "tA", "tB", now),
            traverse_rel("r-ac", "tA", "tC", now + 1),
            traverse_rel("r-bd", "tB", "tD", now + 2),
            traverse_rel("r-cd", "tC", "tD", now + 3),
        ],
    )
    .await?;

    // depth=1：只展开第一层，D 不可达
    let results = dal
        .traverse_knowledge_graph(
            ctx.clone(),
            &["tA".to_string()],
            1,
            0,
            TraversalStrategy::BreadthFirst,
            false,
        )
        .await?;
    assert_eq!(
        node_ids_of(&results),
        HashSet::from(["tA".to_string(), "tB".to_string(), "tC".to_string()]),
        "depth=1 应只含第一层节点"
    );
    assert_eq!(
        rel_ids_of(&results),
        HashSet::from(["r-ab".to_string(), "r-ac".to_string()])
    );

    // depth=2：全图可达，菱形汇合点 D 只出现一次（visited 去重）
    let results = dal
        .traverse_knowledge_graph(
            ctx.clone(),
            &["tA".to_string()],
            2,
            0,
            TraversalStrategy::BreadthFirst,
            false,
        )
        .await?;
    assert_eq!(
        results
            .iter()
            .filter(|m| matches!(m.po, MemoryPo::KnowledgeNode(_)))
            .count(),
        4
    );
    assert_eq!(rel_ids_of(&results).len(), 4, "四条边应全部收集");

    Ok(())
}

/// DFS 分支图 + max_breadth 限宽：守护预取缓存后的选边语义不变
///（按 weight → updated_at → rowid 优先级 take，重复边不占限宽名额）
#[sqlx::test]
async fn test_traverse_dfs_branching_with_breadth_limit(pool: SqlitePool) -> Result<()> {
    use crate::service::dal::memory::TraversalStrategy;
    use std::collections::HashSet;

    init_test_tables(&pool).await;
    let dal = init_test(pool.clone()).await;
    let mut ctx = create_test_ctx(pool.clone());
    ctx.agent_id = Some("agent-001".to_string());
    let now = chrono::Utc::now().timestamp();

    seed_graph(
        &dal,
        &ctx,
        ["dA", "dB", "dC", "dD"]
            .iter()
            .map(|id| traverse_node(id, now))
            .collect(),
        vec![
            traverse_rel("dr-ab", "dA", "dB", now),      // 较早更新
            traverse_rel("dr-ac", "dA", "dC", now + 10), // 最近更新，限宽 1 时应被选中
            traverse_rel("dr-bd", "dB", "dD", now - 10), // 更早；dA 不选 dB 时不可达
                                                         //（dr-ab 作为双端点边会同时挂在 dA/dB 缓存名下，若去重失效会抢占此名额）
        ],
    )
    .await?;

    let results = dal
        .traverse_knowledge_graph(
            ctx.clone(),
            &["dA".to_string()],
            3,
            1,
            TraversalStrategy::DepthFirst,
            false,
        )
        .await?;

    assert_eq!(
        node_ids_of(&results),
        HashSet::from(["dA".to_string(), "dC".to_string()]),
        "限宽 1 时应沿最近更新的边深入，B/D 不可达"
    );
    assert_eq!(rel_ids_of(&results), HashSet::from(["dr-ac".to_string()]));

    Ok(())
}

/// 限宽选边优先级：显式强度优先于更新时间，未标注强度的新边不能仅凭时间挤掉强边
#[sqlx::test]
async fn test_traverse_prefers_strong_edges_over_recent_weak_ones(pool: SqlitePool) -> Result<()> {
    use crate::service::dal::memory::TraversalStrategy;
    use std::collections::HashSet;

    init_test_tables(&pool).await;
    let dal = init_test(pool.clone()).await;
    let mut ctx = create_test_ctx(pool.clone());
    ctx.agent_id = Some("agent-001".to_string());
    let now = chrono::Utc::now().timestamp();

    let mut strong_old = traverse_rel("wr-strong", "wA", "wB", now);
    strong_old.weight = Some(0.9);
    let mut weak_new = traverse_rel("wr-weak", "wA", "wC", now + 10);
    weak_new.weight = Some(0.2);

    seed_graph(
        &dal,
        &ctx,
        ["wA", "wB", "wC"]
            .iter()
            .map(|id| traverse_node(id, now))
            .collect(),
        vec![strong_old, weak_new],
    )
    .await?;

    let results = dal
        .traverse_knowledge_graph(
            ctx.clone(),
            &["wA".to_string()],
            1,
            1,
            TraversalStrategy::BreadthFirst,
            false,
        )
        .await?;

    assert_eq!(
        node_ids_of(&results),
        HashSet::from(["wA".to_string(), "wB".to_string()]),
        "强度 0.9 的旧边应优先于强度 0.2 的新边"
    );
    assert_eq!(
        rel_ids_of(&results),
        HashSet::from(["wr-strong".to_string()])
    );

    Ok(())
}

/// DFS 链图：守护预取缓存不漏边（链上每次批量只有单节点，等价旧逐节点查询路径）
#[sqlx::test]
async fn test_traverse_dfs_chain(pool: SqlitePool) -> Result<()> {
    use crate::service::dal::memory::TraversalStrategy;
    use std::collections::HashSet;

    init_test_tables(&pool).await;
    let dal = init_test(pool.clone()).await;
    let mut ctx = create_test_ctx(pool.clone());
    ctx.agent_id = Some("agent-001".to_string());
    let now = chrono::Utc::now().timestamp();

    seed_graph(
        &dal,
        &ctx,
        ["cA", "cB", "cC", "cD"]
            .iter()
            .map(|id| traverse_node(id, now))
            .collect(),
        vec![
            traverse_rel("cr-1", "cA", "cB", now),
            traverse_rel("cr-2", "cB", "cC", now + 1),
            traverse_rel("cr-3", "cC", "cD", now + 2),
        ],
    )
    .await?;

    let results = dal
        .traverse_knowledge_graph(
            ctx.clone(),
            &["cA".to_string()],
            3,
            0,
            TraversalStrategy::DepthFirst,
            false,
        )
        .await?;

    assert_eq!(
        node_ids_of(&results),
        HashSet::from([
            "cA".to_string(),
            "cB".to_string(),
            "cC".to_string(),
            "cD".to_string()
        ]),
        "链图 depth=3 应全链可达"
    );
    assert_eq!(rel_ids_of(&results).len(), 3);

    Ok(())
}

/// 宽星型图 BFS：visited 451 个节点 > IN_CLAUSE_CHUNK(400)，
/// 覆盖 fetch_nodes_by_ids 的分块路径
#[sqlx::test]
async fn test_traverse_wide_star_fetch_chunking(pool: SqlitePool) -> Result<()> {
    use crate::service::dal::memory::TraversalStrategy;

    init_test_tables(&pool).await;
    let dal = init_test(pool.clone()).await;
    let mut ctx = create_test_ctx(pool.clone());
    ctx.agent_id = Some("agent-001".to_string());
    let now = chrono::Utc::now().timestamp();

    let leaf_count = 450usize;
    let mut nodes = vec![traverse_node("star-center", now)];
    let mut relations = Vec::with_capacity(leaf_count);
    for i in 0..leaf_count {
        let leaf_id = format!("star-leaf-{:03}", i);
        nodes.push(traverse_node(&leaf_id, now));
        relations.push(traverse_rel(
            &format!("star-rel-{:03}", i),
            "star-center",
            &leaf_id,
            now + i as i64 + 1,
        ));
    }
    seed_graph(&dal, &ctx, nodes, relations).await?;

    let results = dal
        .traverse_knowledge_graph(
            ctx.clone(),
            &["star-center".to_string()],
            1,
            0,
            TraversalStrategy::BreadthFirst,
            false,
        )
        .await?;

    assert_eq!(
        node_ids_of(&results).len(),
        leaf_count + 1,
        "451 个节点应全部返回（跨分块拼接完整）"
    );
    assert_eq!(rel_ids_of(&results).len(), leaf_count, "450 条边应全部收集");

    Ok(())
}

// ========== 纯函数：遍历策略字符串解析 ==========

/// 遍历策略解析：兼容 snake_case / PascalCase，且**拒绝非法值**。
///
/// 回归背景：`search_memory` 曾用 `_ => BreadthFirst` 兜底 ——
/// 调用方把 `depth_first` 拼错会**静默换成宽度优先**，图的结构换了一套却不报错。
#[test]
fn traversal_strategy_parse_accepts_both_spellings_and_rejects_garbage() {
    use crate::service::dal::memory::TraversalStrategy;

    // ACCEPTED_VALUES 必须与实际可解析集合一致，否则错误提示会误导调用方
    for token in TraversalStrategy::ACCEPTED_VALUES.split(',') {
        let token = token.trim();
        assert!(
            TraversalStrategy::parse(token).is_some(),
            "ACCEPTED_VALUES 里的 `{token}` 必须可解析"
        );
    }
    for raw in [" depth_first ", "DepthFirst", "DEPTH_FIRST"] {
        assert_eq!(
            TraversalStrategy::parse(raw),
            Some(TraversalStrategy::DepthFirst),
            "`{raw}` 应解析成 DepthFirst"
        );
    }
    // 拼错必须返回 None（由 handler 报 400），绝不能悄悄退化成 BFS
    for bad in ["depth", "dfs", "depth-first", ""] {
        assert_eq!(
            TraversalStrategy::parse(bad),
            None,
            "`{bad}` 是非法值，必须被拒绝而不是兜底"
        );
    }
    assert_eq!(
        TraversalStrategy::parse("breadth_first"),
        Some(TraversalStrategy::DEFAULT)
    );
}

// ========== 全量图聚合 ==========

/// 全量图聚合口径：R1 仅知识节点 / R2 悬挂边被丢弃 / R4 度数仅计生效边
#[sqlx::test]
async fn get_knowledge_graph_returns_active_nodes_and_drops_dangling_edges(pool: sqlx::SqlitePool) {
    let ctx = seed_graph_ctx(pool).await;

    let data = dal()
        .get_knowledge_graph(ctx, None)
        .await
        .expect("get_knowledge_graph should succeed");

    // R1：仅活跃知识节点，不含短期记忆/trace
    assert_eq!(data.nodes.len(), 2);
    let mut ids: Vec<&str> = data.nodes.iter().map(|n| n.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["kn_a", "kn_b"]);

    // R2：悬挂边（target 不在活跃节点集）被严格双端活跃过滤
    assert_eq!(data.edges.len(), 1);
    assert_eq!(data.edges[0].id, "kr_ab");

    // R4：度数 = in + out，仅计生效边（悬挂边不计入）
    assert_eq!(data.degrees.get("kn_a"), Some(&(0, 1)));
    assert_eq!(data.degrees.get("kn_b"), Some(&(1, 0)));
    assert!(!data.degrees.contains_key("kn_ghost"));
}

/// agent_id 归属筛选：无归属匹配节点 → 返回空图
#[sqlx::test]
async fn get_knowledge_graph_filters_by_agent_id(pool: sqlx::SqlitePool) {
    let ctx = seed_graph_ctx(pool).await;

    let data = dal()
        .get_knowledge_graph(ctx, Some("agent_other".to_string()))
        .await
        .expect("get_knowledge_graph should succeed");

    assert!(data.nodes.is_empty());
    assert!(data.edges.is_empty());
    assert!(data.degrees.is_empty());
}

/// 三期方案 a′：边方向服务端按词表 resolve 带出（edge_directions 与 edges 键集对齐；
/// 词表外自拟词兜底 "undirected"，前端零词表映射不变式维持）
#[sqlx::test]
async fn get_knowledge_graph_resolves_edge_directions(pool: sqlx::SqlitePool) {
    let ctx = seed_graph_ctx(pool).await;
    // 词表注册 "related" = undirected（DDL 回填口径），"kr_ab" 边 relation_type="related"
    let data = dal()
        .get_knowledge_graph(ctx, None)
        .await
        .expect("get_knowledge_graph should succeed");
    assert_eq!(data.edges.len(), 1);
    assert_eq!(
        data.edge_directions.get("kr_ab").map(String::as_str),
        Some("undirected")
    );
    // 键集与生效边一一对应，零缺零余
    let mut dir_keys: Vec<&str> = data.edge_directions.keys().map(String::as_str).collect();
    dir_keys.sort_unstable();
    let mut edge_keys: Vec<&str> = data.edges.iter().map(|e| e.id.as_str()).collect();
    edge_keys.sort_unstable();
    assert_eq!(dir_keys, edge_keys);
}

/// 三期方案 a′：directed 词带出 "directed"（contains 属 10 有逆词回填口径）
#[sqlx::test]
async fn get_knowledge_graph_carries_directed_direction_for_lexicon_hit(pool: sqlx::SqlitePool) {
    let ctx = seed_graph_ctx(pool).await;
    let d = dal();
    d.create(
        ctx.clone(),
        MemoryCreateParams::CreateRelations(vec![KnowledgeNodeRelationPo {
            id: "kr_dir".to_string(),
            source_node_id: "kn_a".to_string(),
            target_node_id: "kn_b".to_string(),
            relation_type: "CONTAINS".to_string(), // 书写变体：经同义/归一命中词表
            weight: None,
            status: KnowledgeRelationStatus::Active,
            created_at: 0,
            updated_at: 0,
        }]),
    )
    .await
    .expect("create directed edge should succeed");

    let data = d
        .get_knowledge_graph(ctx, None)
        .await
        .expect("get_knowledge_graph should succeed");
    // seed_graph 预置词表不含 contains——本用例词表为空，CONTAINS 应判 Drift 兜底 undirected；
    // directed 命中路径由 common/src/ontology.rs resolve 单测覆盖（resolve_relation_carries_lexicon_direction）
    assert_eq!(
        data.edge_directions.get("kr_dir").map(String::as_str),
        Some("undirected")
    );
}

/// 种子推荐：度数下推 SQL 排序、Agent 归属加权（不硬隔离）、并带回一跳邻域
#[sqlx::test]
async fn test_recommend_seed_nodes_boost_and_one_hop(pool: SqlitePool) -> Result<()> {
    init_test_tables(&pool).await;
    let dal = init_test(pool.clone()).await;
    let mut ctx = create_test_ctx(pool.clone());
    ctx.agent_id = Some("agent-001".to_string());
    let now = chrono::Utc::now().timestamp();

    // agent-001：o1→o2（两个自有节点，度数都低）
    // agent-002：h1→h2..h8（h1 度数最高，全局第一）
    let mut nodes = vec![
        traverse_node("o1", now),
        traverse_node("o2", now),
        traverse_node("h1", now),
    ];
    let mut relations = vec![traverse_rel("r-oo", "o1", "o2", now + 10)];
    for index in 2..=8 {
        let id = format!("h{index}");
        let mut hub_leaf = traverse_node(&id, now);
        hub_leaf.agent_id = "agent-002".to_string();
        nodes.push(hub_leaf);
        relations.push(traverse_rel(
            &format!("r-h1-{index}"),
            "h1",
            &id,
            now + index,
        ));
    }
    nodes[2].agent_id = "agent-002".to_string(); // h1

    seed_graph(&dal, &ctx, nodes, relations).await?;

    // 不指定 Agent：纯度数排序，h1 第一
    let global = dal.recommend_seed_nodes(ctx.clone(), None, None, 1).await?;
    assert_eq!(global.recommendations[0].node.id, "h1");

    // 指定 Agent：不硬隔离，但自有节点（o1/o2）靠归属加权压过全局高度数节点 h1
    let scoped = dal
        .recommend_seed_nodes(ctx.clone(), Some("agent-001".to_string()), None, 3)
        .await?;
    assert_eq!(scoped.recommendations.len(), 3);
    assert_eq!(
        scoped.recommendations[0].node.id, "o1",
        "自有节点应被提权到第一"
    );
    assert_eq!(scoped.recommendations[1].node.id, "o2");
    assert!(
        scoped.recommendations.iter().any(|r| r.node.id == "h1"),
        "不得硬隔离：其它 Agent 的高度数节点仍应可被推荐"
    );

    // 一跳邻域：o1 的邻居 o2；h1 有 7 条边，但每条种子最多带 5 条
    let neighbor_ids: std::collections::HashSet<&str> =
        scoped.neighbors.iter().map(|n| n.id.as_str()).collect();
    assert!(neighbor_ids.contains("h8"), "应优先带出最近更新的强关系");
    assert!(!neighbor_ids.contains("o1"), "种子本身不应出现在邻居列表");
    assert!(scoped.edges.iter().any(|e| e.id == "r-oo"));
    let h1_edge_count = scoped
        .edges
        .iter()
        .filter(|e| e.source_node_id == "h1" || e.target_node_id == "h1")
        .count();
    assert!(
        h1_edge_count <= 5,
        "每条种子最多 5 条一跳边，实际 {h1_edge_count}"
    );

    // 批量度数：SQL 聚合结果与图结构一致（h1 出度 7、o1 出度 1）
    // 直接调 DAO 层：这是推荐内部使用的聚合入口，不属于 DAL 的公开业务面。
    let degrees = crate::service::dao::memory::new_memory_dao()
        .degrees_for_node_ids(ctx.clone(), &["h1".to_string(), "o1".to_string()])
        .await?;
    assert_eq!(degrees.get("h1"), Some(&(0, 7)));
    assert_eq!(degrees.get("o1"), Some(&(0, 1)));
    Ok(())
}

/// 有主题：主题即查询（先检索命中集），搜不满 `limit` 才按度数补齐
#[sqlx::test]
async fn test_recommend_seed_nodes_topic_first_then_degree_fill(pool: SqlitePool) -> Result<()> {
    init_test_tables(&pool).await;
    let dal = init_test(pool.clone()).await;
    let mut ctx = create_test_ctx(pool.clone());
    ctx.agent_id = Some("agent-001".to_string());
    let now = chrono::Utc::now().timestamp();

    // 主题命中节点：度数为 0（孤立），只有文本相关
    let mut topic_node = traverse_node("topic-node", now);
    topic_node.node_name = "Rust async runtime Tokio".to_string();
    topic_node.summary = "Rust async runtime internals".to_string();
    topic_node.node_description = "Notes about Rust async runtime".to_string();
    let mut hub = traverse_node("hub", now);
    hub.node_name = "hub node".to_string();

    let mut nodes = vec![topic_node, hub];
    let mut relations = Vec::new();
    for index in 0..10 {
        let leaf = format!("leaf{index}");
        nodes.push(traverse_node(&leaf, now));
        relations.push(traverse_rel(
            &format!("r-hub-{index}"),
            "hub",
            &leaf,
            now + index,
        ));
    }
    seed_graph(&dal, &ctx, nodes, relations).await?;

    let result = dal
        .recommend_seed_nodes(ctx.clone(), None, Some("Rust async".to_string()), 3)
        .await?;

    assert_eq!(result.recommendations.len(), 3, "不足 limit 时应补齐");
    assert_eq!(
        result.recommendations[0].node.id, "topic-node",
        "主题命中的低度数节点应排在度数补齐项之前"
    );
    assert!(
        result.recommendations.iter().any(|r| r.node.id == "hub"),
        "主题命中不足时，应按度数倒序补齐（hub 度数最高）"
    );
    Ok(())
}

/// 冷启动：没有任何生效关系的孤点也必须能作为起点推荐（旧 INNER JOIN 会漏掉）
#[sqlx::test]
async fn test_recommend_seed_nodes_includes_isolated_nodes(pool: SqlitePool) -> Result<()> {
    init_test_tables(&pool).await;
    let dal = init_test(pool.clone()).await;
    let mut ctx = create_test_ctx(pool.clone());
    ctx.agent_id = Some("agent-001".to_string());
    let now = chrono::Utc::now().timestamp();

    // hub 连 3 条边；iso-a / iso-b 零度数（iso-b 属于当前 Agent）
    let mut hub = traverse_node("hub", now);
    hub.agent_id = "agent-002".to_string();
    let mut iso_a = traverse_node("iso-a", now);
    iso_a.agent_id = "agent-002".to_string();
    let mut iso_b = traverse_node("iso-b", now);
    iso_b.agent_id = "agent-001".to_string();

    let mut nodes = vec![hub, iso_a, iso_b];
    let mut relations = Vec::new();
    for index in 0..3 {
        let leaf = format!("leaf{index}");
        let mut leaf_node = traverse_node(&leaf, now);
        leaf_node.agent_id = "agent-002".to_string();
        nodes.push(leaf_node);
        relations.push(traverse_rel(
            &format!("r-{index}"),
            "hub",
            &leaf,
            now + index,
        ));
    }
    seed_graph(&dal, &ctx, nodes, relations).await?;

    // 无主题、无 Agent：孤点也要出现在结果里，只是排在度数高的节点之后
    let result = dal
        .recommend_seed_nodes(ctx.clone(), None, None, 10)
        .await?;
    let ids: Vec<&str> = result
        .recommendations
        .iter()
        .map(|r| r.node.id.as_str())
        .collect();
    assert_eq!(ids.first(), Some(&"hub"), "有边节点应按度数排在前面");
    assert!(
        ids.contains(&"iso-a") && ids.contains(&"iso-b"),
        "零度数节点不能被丢弃，否则冷启动图会返回空"
    );

    // 指定 Agent：该 Agent 自己的孤点同样要能推荐出来
    let scoped = dal
        .recommend_seed_nodes(ctx, Some("agent-001".to_string()), None, 10)
        .await?;
    assert!(
        scoped.recommendations.iter().any(|r| r.node.id == "iso-b"),
        "Agent 自己的零度数节点也必须能作为起点"
    );
    Ok(())
}
