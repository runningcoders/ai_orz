//! 知识图谱聚合与遍历（推荐起点 / 全局点线视图 / BFS·DFS 展开）

use super::{MemoryDalImpl, TraversalStrategy, TraverseState, drop_dangling_relations};
use crate::models::memory::{
    KnowledgeGraphData, KnowledgeNodeRelationPo, LongTermKnowledgeNodePo, Memory, MemoryPo,
    SeedNodeRecommendation, SeedNodeRecommendationResult,
};
use crate::pkg::RequestContext;
use crate::service::dao::memory::{MemoryQuery, MemorySearch};
use common::enums::{MemoryStatus, MemoryType};
use common::error::Result;
use std::collections::{HashMap, HashSet, VecDeque};

/// 每条种子最多带回的一跳边数
const SEED_NEIGHBOR_BREADTH: usize = 5;
/// 一跳邻居节点总数上限（防止高度数种子把响应撑爆）
const SEED_NEIGHBOR_NODE_CAP: usize = 30;

impl MemoryDalImpl {
    pub(super) async fn recommend_seed_nodes(
        &self,
        ctx: RequestContext,
        agent_id: Option<String>,
        topic: Option<String>,
        limit: usize,
    ) -> Result<SeedNodeRecommendationResult> {
        // 归属口径：指定 Agent 时**不硬隔离**池子，而是给该 Agent 自有节点加权；
        // 公共/他人节点仍可能因主题相关或连接度高被推荐，只是排在自有节点之后。
        let agent_scope = agent_id.filter(|s| !s.is_empty());
        let topic_keyword = topic.as_deref().map(str::trim).filter(|s| !s.is_empty());

        // 主题是一个明确查询：先用主题做语义检索，取相关性高的节点；
        // 只有搜不满 limit 时，才用「按边数倒序」补足。Agent 归属始终是加权项。
        let recommendations: Vec<SeedNodeRecommendation> = match topic_keyword {
            None => {
                self.recommend_by_degree(ctx.clone(), agent_scope.as_deref(), limit)
                    .await?
            }
            Some(topic) => {
                let mut picked = self
                    .recommend_by_topic(ctx.clone(), topic, agent_scope.as_deref(), limit)
                    .await?;
                if picked.len() < limit {
                    let existing: HashSet<String> =
                        picked.iter().map(|r| r.node.id.clone()).collect();
                    let need = limit - picked.len();
                    // 补齐按「无主题、无 Agent」的纯度数口径：主题是明确查询，
                    // 搜不满时才用连接度倒序填坑，不再叠加归属偏好。
                    let fill_cap = limit.saturating_mul(4).max(need).min(200);
                    let fill = self
                        .recommend_by_degree(ctx.clone(), None, fill_cap)
                        .await?;
                    picked.extend(
                        fill.into_iter()
                            .filter(|r| !existing.contains(&r.node.id))
                            .take(need),
                    );
                }
                picked
            }
        };

        // 只给种子会停在孤点：把种子的一跳邻域（节点 + 边）一并带出，
        // 用于冷启动时引导 Agent 认识图的局部结构。
        let seed_ids: Vec<String> = recommendations.iter().map(|r| r.node.id.clone()).collect();
        let (neighbors, edges) = self.load_seed_neighborhood(ctx, &seed_ids).await?;

        Ok(SeedNodeRecommendationResult {
            recommendations,
            neighbors,
            edges,
        })
    }

    /// 无主题推荐：把「按关系度数倒序」下推到关系表。
    ///
    /// 指定 Agent 时取「全局高连接度」+「自有高连接度」两份候选合并，
    /// 再用归属加权重排——只取全局 Top N 会漏掉度数偏低的自有节点。
    async fn recommend_by_degree(
        &self,
        ctx: RequestContext,
        agent_scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SeedNodeRecommendation>> {
        match agent_scope {
            Some(agent) => {
                let candidate_cap = limit.saturating_mul(4).max(limit).min(200);
                let global = self
                    .memory_dao
                    .top_seed_nodes_by_degree(ctx.clone(), None, candidate_cap)
                    .await?;
                let own = self
                    .memory_dao
                    .top_seed_nodes_by_degree(ctx.clone(), Some(agent.to_string()), candidate_cap)
                    .await?;

                let mut seen = HashSet::new();
                let mut degree_map: HashMap<String, (usize, usize)> = HashMap::new();
                let mut nodes: Vec<LongTermKnowledgeNodePo> = Vec::new();
                for (node, incoming, outgoing) in global.into_iter().chain(own) {
                    if seen.insert(node.id.clone()) {
                        degree_map.insert(node.id.clone(), (incoming, outgoing));
                        nodes.push(node);
                    }
                }
                Ok(rank_seed_recommendations(
                    nodes,
                    &degree_map,
                    &HashMap::new(),
                    Some(agent),
                    limit,
                ))
            }
            None => Ok(self
                .memory_dao
                .top_seed_nodes_by_degree(ctx, None, limit)
                .await?
                .into_iter()
                .map(|(node, incoming, outgoing)| SeedNodeRecommendation {
                    degree: incoming + outgoing,
                    incoming_count: incoming,
                    outgoing_count: outgoing,
                    node,
                })
                .collect()),
        }
    }

    /// 有主题推荐：主题即查询，先检索相关节点，再用度数/归属加分重排。
    ///
    /// 不再「先拉 500 个任意候选、再用主题打分」——那样主题相关但不在候选里的
    /// 节点会被直接丢掉。
    async fn recommend_by_topic(
        &self,
        ctx: RequestContext,
        topic: &str,
        agent_scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SeedNodeRecommendation>> {
        // 取比 limit 略多的命中，给归属/度数重排留余量；不做全图扫描。
        let candidate_cap = limit.saturating_mul(4).clamp(10, 50);
        let hits = self
            .seed_topic_hits(ctx.clone(), topic, candidate_cap)
            .await;
        if hits.is_empty() {
            return Ok(Vec::new());
        }

        let node_ids: Vec<String> = hits.iter().map(|(node, _)| node.id.clone()).collect();
        // 度数在 SQL 里聚合，只回传值；命中里即使有高度数 hub，
        // 也不会把它的全部边拉回内存。
        let degree_map = self.memory_dao.degrees_for_node_ids(ctx, &node_ids).await?;

        let mut similarity: HashMap<String, f32> = HashMap::new();
        let mut nodes: Vec<LongTermKnowledgeNodePo> = Vec::new();
        for (node, score) in hits {
            similarity.insert(node.id.clone(), score);
            nodes.push(node);
        }
        Ok(rank_seed_recommendations(
            nodes,
            &degree_map,
            &similarity,
            agent_scope,
            limit,
        ))
    }

    /// 取种子节点的一跳邻域：每条种子最多 `SEED_NEIGHBOR_BREADTH` 条边，
    /// 邻居节点总数封顶 `SEED_NEIGHBOR_NODE_CAP`，避免高度数节点把响应撑爆。
    async fn load_seed_neighborhood(
        &self,
        ctx: RequestContext,
        seed_ids: &[String],
    ) -> Result<(Vec<LongTermKnowledgeNodePo>, Vec<KnowledgeNodeRelationPo>)> {
        if seed_ids.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        // 每条种子最多取 SEED_NEIGHBOR_BREADTH 条边：裁剪在 SQL 侧完成，
        // 避免高度数种子把全部关系先拉回内存。
        let edges = self
            .memory_dao
            .top_relations_by_seed_ids(ctx.clone(), seed_ids, SEED_NEIGHBOR_BREADTH)
            .await?;

        let seed_set: HashSet<&str> = seed_ids.iter().map(String::as_str).collect();
        let mut seen = HashSet::new();
        let mut neighbor_ids: Vec<String> = Vec::new();
        for rel in &edges {
            for id in [&rel.source_node_id, &rel.target_node_id] {
                if seed_set.contains(id.as_str()) {
                    continue;
                }
                if seen.insert(id.clone()) {
                    neighbor_ids.push(id.clone());
                    if neighbor_ids.len() >= SEED_NEIGHBOR_NODE_CAP {
                        break;
                    }
                }
            }
            if neighbor_ids.len() >= SEED_NEIGHBOR_NODE_CAP {
                break;
            }
        }
        let neighbor_id_set: HashSet<String> = neighbor_ids.into_iter().collect();
        let neighbors = self
            .fetch_nodes_by_ids(ctx, &neighbor_id_set, false)
            .await?;

        // 丢弃悬挂边：邻居节点可能已 retired/删除，边不能指向响应里不存在的节点。
        let valid: HashSet<&str> = seed_ids
            .iter()
            .map(String::as_str)
            .chain(neighbors.iter().map(|n| n.id.as_str()))
            .collect();
        let edges = edges
            .into_iter()
            .filter(|rel| {
                valid.contains(rel.source_node_id.as_str())
                    && valid.contains(rel.target_node_id.as_str())
            })
            .collect();
        Ok((neighbors, edges))
    }

    /// 主题检索：返回命中的知识节点及其**融合相关性分数**
    ///（语义 + 关键词加权相加，双路命中叠加；与通用混合检索共用
    /// `SearchMatchInfo::fused_score` 口径）
    ///
    /// 主题按一次真正的搜索处理（支持整句/多关键词），命中集直接作为候选；
    /// 检索失败返回空表，由调用方用度数补齐，不阻断推荐。
    async fn seed_topic_hits(
        &self,
        ctx: RequestContext,
        keyword: &str,
        top_k: usize,
    ) -> Vec<(LongTermKnowledgeNodePo, f32)> {
        let search = MemorySearch {
            keyword: Some(keyword.to_string()),
            query_vector: None,
            top_k: Some(top_k as i32),
            vector_distance_threshold: None,
            filters: MemoryQuery {
                memory_type: Some(MemoryType::KnowledgeNode),
                agent_id: None,
                status: Some(MemoryStatus::Active),
                exclude_status: Some(MemoryStatus::Forgotten),
                // 关键词通道的 LIMIT 取 `filters.limit`（`top_k` 只作用于向量通道），
                // 不设就会默认放行 50 条，超出本方法承诺的候选上限。
                limit: Some(top_k),
                ..Default::default()
            },
        };
        let hits = match self.search(ctx.clone(), search).await {
            Ok(hits) => hits,
            Err(e) => {
                // 主题检索失败不阻断推荐：退化为纯度数补齐，但必须留痕便于排查
                log_warn!(ctx, "seed_recommend", "主题检索失败，退化为度数补齐: {}", e);
                return Vec::new();
            }
        };
        // 同一条节点可能被向量与关键词各命中一次，按节点去重取最高分。
        // 用与通用记忆检索一致的融合分：语义与关键词加权相加，
        // 双路命中的节点自然更高，而不是只看向量距离、把关键词贡献丢掉。
        let mut by_id: HashMap<String, (LongTermKnowledgeNodePo, f32)> = HashMap::new();
        for hit in hits {
            let MemoryPo::KnowledgeNode(node) = &hit.po else {
                continue;
            };
            let Some(info) = &hit.search_match else {
                continue;
            };
            let score = info.fused_score();
            by_id
                .entry(node.id.clone())
                .and_modify(|(_, best)| {
                    if score > *best {
                        *best = score;
                    }
                })
                .or_insert_with(|| (node.clone(), score));
        }
        let mut hits: Vec<(LongTermKnowledgeNodePo, f32)> = by_id.into_values().collect();
        hits.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        hits
    }

    pub(super) async fn get_knowledge_graph(
        &self,
        ctx: RequestContext,
        agent_id: Option<String>,
    ) -> Result<KnowledgeGraphData> {
        // 1. 全量拉取活跃知识节点（R1：仅知识节点；蜂巢语义与 recommend_seed_nodes 一致）
        let query = MemoryQuery {
            memory_type: Some(MemoryType::KnowledgeNode),
            agent_id: agent_id.clone().filter(|s| !s.is_empty()),
            status: Some(MemoryStatus::Active),
            exclude_status: Some(MemoryStatus::Forgotten),
            // 全量：limit/offset 均为 None 时 SQL 不带 LIMIT 子句
            limit: None,
            ..Default::default()
        };
        let nodes = self
            .memory_dao
            .query_knowledge_nodes(ctx.clone(), query)
            .await?;

        if nodes.is_empty() {
            return Ok(KnowledgeGraphData {
                nodes: Vec::new(),
                edges: Vec::new(),
                degrees: std::collections::HashMap::new(),
                edge_directions: std::collections::HashMap::new(),
            });
        }

        // 2. 全量拉取关系（list_relations_batch 的 SQL 仅返回 Active 边）
        let node_ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let all_relations = self
            .memory_dao
            .list_relations_batch(ctx.clone(), &node_ids)
            .await?;

        // 3. R2：严格双端活跃——只保留两端节点都在活跃节点集内的边
        let active_ids: std::collections::HashSet<&str> =
            nodes.iter().map(|n| n.id.as_str()).collect();
        let edges: Vec<crate::models::memory::KnowledgeNodeRelationPo> = all_relations
            .into_iter()
            .filter(|rel| {
                active_ids.contains(rel.source_node_id.as_str())
                    && active_ids.contains(rel.target_node_id.as_str())
            })
            .collect();

        // 4. R4：度数只按生效边统计（in + out）
        let mut degrees: std::collections::HashMap<String, (usize, usize)> =
            std::collections::HashMap::new();
        for rel in &edges {
            // 出边：rel.source_node_id 指向 rel.target_node_id
            degrees.entry(rel.source_node_id.clone()).or_default().1 += 1;
            // 入边：rel.target_node_id 被 rel.source_node_id 引用
            degrees.entry(rel.target_node_id.clone()).or_default().0 += 1;
        }

        // 5. 三期方案 a′：按本体词表 resolve 逐边带出方向（服务端聚合，
        //    前端零词表映射）。词表三表 try_join 并行拉取，图聚合不串行化。
        //    纪律：DAL 之间禁止互引——此处直接走 OntologyDao 原始行装配词表，
        //    不调用 dal::ontology::load_lexicon（同构口径见 OntologyDalImpl）。
        let (classes, relation_types, synonyms) = tokio::try_join!(
            self.ontology_dao.list_all_classes(ctx.clone()),
            self.ontology_dao.list_all_relation_types(ctx.clone()),
            self.ontology_dao.list_all_synonyms(ctx)
        )?;
        let lexicon = common::ontology::OntologyLexicon {
            class_keys: classes
                .into_iter()
                .map(|po| common::ontology::normalize(&po.term_key))
                .collect(),
            relation_keys: relation_types
                .iter()
                .map(|po| common::ontology::normalize(&po.term_key))
                .collect(),
            relation_directions: relation_types
                .iter()
                .map(|po| {
                    (
                        common::ontology::normalize(&po.term_key),
                        common::ontology::Direction::parse_or_default(&po.direction),
                    )
                })
                .collect(),
            synonyms: synonyms
                .into_iter()
                .filter_map(|po| {
                    // target_kind 解析失败（脏数据）的映射不进词表
                    let kind = po.target_kind.parse().ok()?;
                    Some((
                        (common::ontology::normalize(&po.raw_term), kind),
                        po.target_key,
                    ))
                })
                .collect(),
        };
        let edge_directions: HashMap<String, String> = edges
            .iter()
            .map(|rel| {
                let direction = match common::ontology::resolve(
                    &lexicon,
                    common::ontology::TermKind::Relation,
                    &rel.relation_type,
                ) {
                    common::ontology::ResolvedTerm::Canonical { direction, .. }
                    | common::ontology::ResolvedTerm::ViaSynonym { direction, .. } => direction,
                    common::ontology::ResolvedTerm::Drift { .. } => {
                        common::ontology::Direction::Undirected
                    }
                };
                (rel.id.clone(), direction.as_str().to_string())
            })
            .collect();

        Ok(KnowledgeGraphData {
            nodes,
            edges,
            degrees,
            edge_directions,
        })
    }

    /// `include_retired` 是退役节点的**受控出口**：`false`（默认）时取回阶段仍由 DAO
    /// 的 `status != 0` 排除退役节点；`true` 时只放开该谓词，其余不变。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn traverse_knowledge_graph(
        &self,
        ctx: RequestContext,
        seed_node_ids: &[String],
        max_depth: i32,
        max_breadth: i32,
        strategy: TraversalStrategy,
        include_retired: bool,
    ) -> Result<Vec<Memory>> {
        if seed_node_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut visited_nodes: HashSet<String> = HashSet::new();
        let mut visited_relations: HashSet<String> = HashSet::new();
        let mut result_relations: Vec<KnowledgeNodeRelationPo> = Vec::new();

        // 不变量一：种子是被点名的节点，先无条件放入（取回时不施加归属筛选）
        for id in seed_node_ids {
            visited_nodes.insert(id.clone());
        }

        if max_depth <= 0 {
            let nodes = self
                .fetch_nodes_by_ids(ctx.clone(), &visited_nodes, include_retired)
                .await?;
            return Ok(self.build_graph_memories(nodes, result_relations));
        }

        match strategy {
            TraversalStrategy::BreadthFirst => {
                self.traverse_bfs(
                    ctx.clone(),
                    seed_node_ids,
                    max_depth,
                    max_breadth,
                    TraverseState {
                        visited_nodes: &mut visited_nodes,
                        visited_relations: &mut visited_relations,
                        result_relations: &mut result_relations,
                    },
                )
                .await?;
            }
            TraversalStrategy::DepthFirst => {
                self.traverse_dfs(
                    ctx.clone(),
                    seed_node_ids,
                    max_depth,
                    max_breadth,
                    TraverseState {
                        visited_nodes: &mut visited_nodes,
                        visited_relations: &mut visited_relations,
                        result_relations: &mut result_relations,
                    },
                )
                .await?;
            }
        }

        let nodes = self
            .fetch_nodes_by_ids(ctx.clone(), &visited_nodes, include_retired)
            .await?;
        Ok(self.build_graph_memories(nodes, result_relations))
    }

    async fn traverse_bfs(
        &self,
        ctx: RequestContext,
        seed_node_ids: &[String],
        max_depth: i32,
        max_breadth: i32,
        state: TraverseState<'_>,
    ) -> Result<()> {
        let TraverseState {
            visited_nodes,
            visited_relations,
            result_relations,
        } = state;
        let mut queue: VecDeque<(String, i32)> = VecDeque::new();
        for id in seed_node_ids {
            queue.push_back((id.clone(), 0));
        }

        let mut current_depth = 0;
        while current_depth < max_depth && !queue.is_empty() {
            let mut current_level_nodes: Vec<String> = Vec::new();
            while let Some((node_id, depth)) = queue.front() {
                if *depth != current_depth {
                    break;
                }
                current_level_nodes.push(node_id.clone());
                queue.pop_front();
            }

            if current_level_nodes.is_empty() {
                break;
            }

            let all_relations = self
                .memory_dao
                .list_relations_batch(ctx.clone(), &current_level_nodes)
                .await?;

            let mut relations_by_node: HashMap<String, Vec<KnowledgeNodeRelationPo>> =
                HashMap::new();
            for rel in &all_relations {
                relations_by_node
                    .entry(rel.source_node_id.clone())
                    .or_default()
                    .push(rel.clone());
                relations_by_node
                    .entry(rel.target_node_id.clone())
                    .or_default()
                    .push(rel.clone());
            }

            for node_id in &current_level_nodes {
                let node_relations = relations_by_node.get(node_id).cloned().unwrap_or_default();
                let limited_relations = if max_breadth > 0 {
                    node_relations
                        .into_iter()
                        .take(max_breadth as usize)
                        .collect::<Vec<_>>()
                } else {
                    node_relations
                };

                for rel in limited_relations {
                    if !visited_relations.insert(rel.id.clone()) {
                        continue;
                    }
                    result_relations.push(rel.clone());

                    let neighbor_id = if rel.source_node_id == *node_id {
                        rel.target_node_id.clone()
                    } else {
                        rel.source_node_id.clone()
                    };

                    if visited_nodes.insert(neighbor_id.clone()) {
                        queue.push_back((neighbor_id, current_depth + 1));
                    }
                }
            }

            current_depth += 1;
        }

        Ok(())
    }

    async fn traverse_dfs(
        &self,
        ctx: RequestContext,
        seed_node_ids: &[String],
        max_depth: i32,
        max_breadth: i32,
        state: TraverseState<'_>,
    ) -> Result<()> {
        let TraverseState {
            visited_nodes,
            visited_relations,
            result_relations,
        } = state;
        let mut stack: Vec<(String, i32)> = Vec::new();
        for id in seed_node_ids.iter().rev() {
            stack.push((id.clone(), 0));
        }

        // 边预取缓存，避免逐节点查询的 N+1：
        // - fetched：已完整拉取过边的节点；batch 预取后所有 batch_ids 均有缓存条目（含空条目），
        //   故 fetched 命中即代表边已拉全，可跳过查询
        // - edge_cache：节点 → 其边（按双端点分组缓存）；注意仅作为边端点出现的节点也会获得
        //   部分边条目，这类节点不在 fetched 中，pop 时仍需预取其自身全部边
        let mut edge_cache: HashMap<String, Vec<KnowledgeNodeRelationPo>> = HashMap::new();
        let mut fetched: HashSet<String> = HashSet::new();

        while let Some((node_id, depth)) = stack.pop() {
            if depth >= max_depth {
                continue;
            }

            if !fetched.contains(&node_id) {
                // 未完整拉取过：当前节点 + 栈上未拉取的待展开节点一次批量预取
                let mut batch_ids: Vec<String> = vec![node_id.clone()];
                let mut seen: HashSet<&str> = HashSet::new();
                seen.insert(node_id.as_str());
                for (id, d) in &stack {
                    if *d < max_depth && !fetched.contains(id) && seen.insert(id.as_str()) {
                        batch_ids.push(id.clone());
                    }
                }
                let batch_relations = self
                    .memory_dao
                    .list_relations_batch(ctx.clone(), &batch_ids)
                    .await?;
                for id in &batch_ids {
                    fetched.insert(id.clone());
                }
                // 本批节点的边已完整拉全：**覆盖**旧的部分缓存（这些节点可能此前只作为
                // 别的批次的边端点出现过），保证 pop 时拿到的是按 SQL 优先级排序的完整
                // 列表，而不是多次 append 拼出来的混合顺序。
                for id in &batch_ids {
                    edge_cache.insert(id.clone(), Vec::new());
                }
                // 每条边挂到双端点名下的缓存；batch 内未被任何边引用的节点已有空条目
                for rel in batch_relations {
                    edge_cache
                        .entry(rel.source_node_id.clone())
                        .or_default()
                        .push(rel.clone());
                    edge_cache
                        .entry(rel.target_node_id.clone())
                        .or_default()
                        .push(rel);
                }
            }

            // batch 内两节点之间的边会挂到双方名下，pop 时可能取到重复边：
            // 保序去重（HashSet 记录已见 id），避免重复边占用 take(max_breadth) 名额。
            // ⚠️ 不能再按 created_at 重排：选边优先级由 DAO 的 RELATION_ORDER_BY 决定
            // （强度 → 最近更新 → 插入顺序），这里重排会把 SQL 语义覆盖掉。
            let mut node_relations = edge_cache.remove(&node_id).unwrap_or_default();
            let mut seen_relation_ids: HashSet<String> = HashSet::new();
            node_relations.retain(|rel| seen_relation_ids.insert(rel.id.clone()));

            let limited_relations: Vec<KnowledgeNodeRelationPo> = if max_breadth > 0 {
                node_relations
                    .into_iter()
                    .take(max_breadth as usize)
                    .collect()
            } else {
                node_relations
            };

            let mut neighbors: Vec<(String, KnowledgeNodeRelationPo)> = Vec::new();
            for rel in limited_relations {
                if !visited_relations.insert(rel.id.clone()) {
                    continue;
                }

                let neighbor_id = if rel.source_node_id == node_id {
                    rel.target_node_id.clone()
                } else {
                    rel.source_node_id.clone()
                };

                neighbors.push((neighbor_id, rel));
            }

            for (neighbor_id, rel) in neighbors.iter().rev() {
                result_relations.push(rel.clone());
                if visited_nodes.insert(neighbor_id.clone()) {
                    stack.push((neighbor_id.clone(), depth + 1));
                }
            }
        }

        Ok(())
    }

    /// 按 ID 批量取回知识节点（遍历用）。
    ///
    /// ⚠️ **不施加归属筛选** —— 这是「种子恒返回 + 蜂巢可见性」两条不变量的落点：
    /// - 种子是调用方点名的节点，无论归属哪个 Agent 都必须取回（否则点击展开缺中心节点）；
    /// - 邻居也是共享知识，不因归属被丢弃。
    ///
    /// 默认仍然受软删除约束：DAO 默认排除 `status = Forgotten`（遗忘的节点不该再出现在图上）。
    /// `include_retired = true` 是**受控出口**（`search_memory` 的 `include_retired` 开关沿
    /// `traverse_graph` 一路透传到这里），只放开退役节点，其余谓词不变。
    async fn fetch_nodes_by_ids(
        &self,
        ctx: RequestContext,
        node_ids: &HashSet<String>,
        include_retired: bool,
    ) -> Result<Vec<LongTermKnowledgeNodePo>> {
        if node_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = node_ids.iter().cloned().collect();
        // 分块：SQLite 绑定参数上限 999，遍历的 visited 集合可能很大
        let mut nodes: Vec<LongTermKnowledgeNodePo> = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(crate::service::dao::memory::sqlite::IN_CLAUSE_CHUNK) {
            let query = MemoryQuery {
                ids: Some(chunk.to_vec()),
                include_retired,
                ..Default::default()
            };
            nodes.extend(
                self.memory_dao
                    .query_knowledge_nodes(ctx.clone(), query)
                    .await?,
            );
        }
        Ok(nodes)
    }

    fn build_memories(
        &self,
        nodes: Vec<LongTermKnowledgeNodePo>,
        relations: Vec<KnowledgeNodeRelationPo>,
    ) -> Vec<Memory> {
        let mut memories = Vec::with_capacity(nodes.len() + relations.len());
        for node in nodes {
            memories.push(Memory {
                po: MemoryPo::KnowledgeNode(node),
                search_match: None,
            });
        }
        for rel in relations {
            memories.push(Memory {
                po: MemoryPo::Relation(rel),
                search_match: None,
            });
        }
        memories
    }

    /// 组装图谱批次（遍历路径），保证**边随其两端节点一起返回**。
    ///
    /// 走的是与 `search` 路径同一道闸 `drop_dangling_relations`：端点没通过可见性过滤
    /// （或没被遍历到）时整条边丢弃，绝不让半条边进入结果。
    fn build_graph_memories(
        &self,
        nodes: Vec<LongTermKnowledgeNodePo>,
        relations: Vec<KnowledgeNodeRelationPo>,
    ) -> Vec<Memory> {
        let mut memories = self.build_memories(nodes, relations);
        drop_dangling_relations(&mut memories);
        memories
    }
}

/// 种子节点综合打分：主题相关 `0.7` + 度数归一化 `0.2` + 归属 `0.3`
///
/// 「或」关系体现在：主题命中与归属命中各自独立加分，不要求同时满足；
/// 归属**不是硬过滤**——公共/他人节点仍可凭主题或度数入榜，只是自有节点
/// 会稳定获得一次加分，在同等主题/度数下优先。
fn rank_seed_recommendations(
    nodes: Vec<LongTermKnowledgeNodePo>,
    degree_map: &HashMap<String, (usize, usize)>,
    topic_similarity: &HashMap<String, f32>,
    agent_scope: Option<&str>,
    limit: usize,
) -> Vec<SeedNodeRecommendation> {
    const TOPIC_WEIGHT: f32 = 0.7;
    const DEGREE_WEIGHT: f32 = 0.2;
    const AGENT_WEIGHT: f32 = 0.3;

    let max_degree = nodes
        .iter()
        .map(|n| degree_map.get(&n.id).copied().unwrap_or((0, 0)))
        .map(|(incoming, outgoing)| incoming + outgoing)
        .max()
        .unwrap_or(0);

    let mut scored: Vec<(f32, SeedNodeRecommendation)> = nodes
        .into_iter()
        .map(|node| {
            let (incoming, outgoing) = degree_map.get(&node.id).copied().unwrap_or((0, 0));
            let degree = incoming + outgoing;
            let topic_score = topic_similarity.get(&node.id).copied().unwrap_or(0.0);
            let degree_score = if max_degree == 0 {
                0.0
            } else {
                degree as f32 / max_degree as f32
            };
            let agent_score = match agent_scope {
                Some(agent) if !agent.is_empty() && node.agent_id.as_str() == agent => 1.0,
                _ => 0.0,
            };
            let score = topic_score * TOPIC_WEIGHT
                + degree_score * DEGREE_WEIGHT
                + agent_score * AGENT_WEIGHT;
            (
                score,
                SeedNodeRecommendation {
                    degree,
                    incoming_count: incoming,
                    outgoing_count: outgoing,
                    node,
                },
            )
        })
        .collect();

    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.degree.cmp(&a.1.degree))
            .then_with(|| b.1.node.is_published.cmp(&a.1.node.is_published))
            .then_with(|| a.1.node.id.cmp(&b.1.node.id))
    });

    scored
        .into_iter()
        .take(limit)
        .map(|(_, recommendation)| recommendation)
        .collect()
}

#[cfg(test)]
mod seed_ranking_tests {
    use super::*;

    fn node(id: &str, agent_id: &str, published: bool) -> LongTermKnowledgeNodePo {
        LongTermKnowledgeNodePo {
            id: id.to_string(),
            agent_id: agent_id.to_string(),
            node_name: id.to_string(),
            node_description: String::new(),
            node_type: "concept".to_string(),
            summary: String::new(),
            tags: "[]".to_string(),
            user_tags: "[]".to_string(),
            status: MemoryStatus::Active,
            is_published: published,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn degrees(entries: &[(&str, usize, usize)]) -> HashMap<String, (usize, usize)> {
        entries
            .iter()
            .map(|(id, incoming, outgoing)| (id.to_string(), (*incoming, *outgoing)))
            .collect()
    }

    /// 不指定主题与 Agent 时，保持旧的「度数倒序 + published 决胜」口径
    #[test]
    fn no_topic_no_agent_keeps_degree_order() {
        let nodes = vec![node("low", "A", false), node("high", "A", false)];
        let ranked = rank_seed_recommendations(
            nodes,
            &degrees(&[("low", 0, 1), ("high", 3, 2)]),
            &HashMap::new(),
            None,
            5,
        );
        assert_eq!(ranked[0].node.id, "high");
        assert_eq!(ranked[0].degree, 5);
        assert_eq!(ranked[1].node.id, "low");
    }

    /// 主题命中的低度数节点应压过未命中的高度数节点
    #[test]
    fn topic_match_outranks_higher_degree_node() {
        let nodes = vec![node("hub", "A", true), node("relevant", "A", false)];
        let topic = HashMap::from([("relevant".to_string(), 0.9f32)]);
        let ranked = rank_seed_recommendations(
            nodes,
            &degrees(&[("hub", 10, 10), ("relevant", 0, 1)]),
            &topic,
            None,
            5,
        );
        assert_eq!(ranked[0].node.id, "relevant");
        assert_eq!(ranked[1].node.id, "hub");
    }

    /// 归属命中单独加分：自有节点在主题/度数持平时优先
    #[test]
    fn agent_ownership_adds_boost() {
        let nodes = vec![node("own", "A", false), node("other", "B", false)];
        let ranked = rank_seed_recommendations(
            nodes,
            &degrees(&[("own", 0, 1), ("other", 0, 1)]),
            &HashMap::new(),
            Some("A"),
            5,
        );
        assert_eq!(ranked[0].node.id, "own");
    }

    /// 只取前 limit 个
    #[test]
    fn truncates_to_limit() {
        let nodes = vec![
            node("a", "A", false),
            node("b", "A", false),
            node("c", "A", false),
        ];
        let ranked = rank_seed_recommendations(
            nodes,
            &degrees(&[("a", 0, 3), ("b", 0, 2), ("c", 0, 1)]),
            &HashMap::new(),
            None,
            2,
        );
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].node.id, "a");
        assert_eq!(ranked[1].node.id, "b");
    }
}
