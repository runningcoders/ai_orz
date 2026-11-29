---
kind: RAG 原子知识卡
name: recommend_seed_nodes 种子节点推荐：主题融合检索优先 + 度数补齐（含零度数节点）+ Agent 归属加权 + 一跳邻域 hint + KnowledgeGraph 组件两端复用
category: 记忆系统 / 前端组件复用
scope:
  - "src/service/dal/memory/*.rs"
  - "src/service/dao/memory/sqlite/*.rs"
  - "src/handlers/hr/agent/recommend_seed_nodes.rs"
  - "src/models/memory.rs"
  - "src/models/vector.rs"
  - "common/src/api/neural_tools.rs"
  - "frontend/src/pages/hr/knowledge_graph.rs"
  - "frontend/src/pages/hr/agent_detail.rs"
  - "frontend/src/components/graph_canvas.rs"
source_files:
  - src/service/dal/memory/mod.rs#L188-L194 (MemoryDal trait：recommend_seed_nodes(ctx, agent_id: Option<String>, topic: Option<String>, limit: usize) -> SeedNodeRecommendationResult)
  - src/service/dal/memory/graph.rs#L20-L76 (总编排：无 topic → 纯度数；有 topic → 主题检索 + 度数补齐；最后统一挂一跳邻域)
  - src/service/dal/memory/graph.rs#L82-L134 (recommend_by_degree：无 topic 口径；指定 Agent 时「全局 Top + 自有 Top」合并后用归属权重重排)
  - src/service/dal/memory/graph.rs#L140-L177 (recommend_by_topic：topic 即查询，候选上限 max(limit*4,10).min(50)，度数 SQL 聚合后重排)
  - src/service/dal/memory/graph.rs#L181-L234 (load_seed_neighborhood：每种子最多 5 条边，邻居总数封顶 30，排除种子，双端有效过滤)
  - src/service/dal/memory/graph.rs#L242-L301 (seed_topic_hits：一次 search 双通道命中，按节点去重取 fused_score 最高)
  - src/service/dal/memory/graph.rs#L767-L828 (rank_seed_recommendations：topic*0.7 + degree_norm*0.2 + agent*0.3，四段排序)
  - src/service/dao/memory/sqlite/knowledge.rs#L517-L568 (top_seed_nodes_by_degree：nodes LEFT JOIN degree，零度数活跃节点也返回，排最后)
  - src/service/dao/memory/sqlite/knowledge.rs#L457-L508 (degrees_for_node_ids：按 id 集合 SQL 聚合一端二端入/出度)
  - src/service/dao/memory/sqlite/relations.rs#L111-L160 (top_relations_by_seed_ids：ROW_NUMBER 每种子 5 条边)
  - src/handlers/hr/agent/recommend_seed_nodes.rs#L22-L48 (register_handler_tool neural/tags=memory + HTTP 双入口；limit = unwrap_or(5).clamp(1,50))
  - common/src/api/neural_tools.rs#L430-L515 (DTO：Params{agent_id,topic,limit} / Response{recommendations,neighbors,edges,hint} / SeedNeighborNode 截断预览)
  - src/models/memory.rs#L1334-L1357 (领域模型 SeedNodeRecommendation + SeedNodeRecommendationResult)
  - src/models/vector.rs#L398-L412 (融合分 fused_score：向量 0.6 + 关键词 0.4，双路命中相加)
  - frontend/src/pages/hr/knowledge_graph.rs#L273,L1154-L1230 (KnowledgeGraph{agent_id: Option<String>} 子组件 + HrKnowledgeGraph 路由入口)
  - frontend/src/pages/hr/agent_detail.rs#L2050 (Agent 详情页内嵌 KnowledgeGraph{agent_id: Some(id)} —— 两端复用)
  - src/service/dal/memory/graph_test.rs#L544 (回归测试：零度数节点也必须能被推荐)
  - docs/modules/03-记忆系统/B-落地方案/知识图谱推荐起点与组件复用重构.md (历史 Plan 快照，仅供追溯)
  - 【平行卡】docs/modules/08-搜索/C-知识/知识图谱 traverse：BFS levels 深度返回 + DFS 栈批量预取 edge_cache + IN 列表 400 分块防 999 溢出/知识图谱 traverse：BFS levels 深度返回 + DFS 栈批量预取 edge_cache + IN 列表 400 分块防 999 溢出.md (下游：点推荐卡片后调用 traverse_knowledge_graph 展开)
  - 【总卡】docs/modules/08-搜索/C-知识/记忆搜索增强三合一：FTS5 tags 语义过滤 + 图谱 traverse BFS／DFS 遍历 + recommend_seed_nodes 三因子推荐/记忆搜索增强三合一：FTS5 tags 语义过滤 + 图谱 traverse BFS／DFS 遍历 + recommend_seed_nodes 三因子推荐.md (本卡是该总卡「起点推荐」一段的细卡)
---

## §1 概述

**本卡角色**：知识图谱「起步入口」推荐能力的后端算法 + 前端组件综合卡。后端做两件事：给定 `topic` 时把它当成**真正的检索查询**返回相关节点，名额没满再用**度数**补齐；不给 `topic` 时直接按度数推荐。前端用 `KnowledgeGraph { agent_id: Option<String> }` 一个组件同时服务路由页（全域）与 Agent 详情页（单 Agent）。

- **有 topic（语义优先）**：走一次 `search`（向量 + FTS 双通道），同节点双路命中按 `SearchMatchInfo::fused_score()` **加权相加**（语义 0.6 + 关键词 0.4，不是 A 取代 B）；再按 `topic*0.7 + degree_norm*0.2 + agent_owned*0.3` 重排取 Top N。命中不足 `limit` 时，才用「纯度数」补齐。
- **无 topic（度数优先）**：`top_seed_nodes_by_degree` 把聚合下推到 SQLite。**`nodes LEFT JOIN degree`，零度数（无任何生效边）的活跃节点也会返回、只是排最后**——冷启动图（还没建关系）同样能给出起点（旧实现用内连接 `JOIN` 会把零度数节点整批漏掉，已修复并加回归测试）。
- **agent_id 是加权、不是硬过滤**：`None` / 空串 = 蜂巢全域候选；`Some(id)` 时自有节点稳定 +0.3，但公共/他人节点仍可凭主题或度数入选。
- **返回值不只有种子**：`SeedNodeRecommendationResult { recommendations, neighbors, edges }`。`neighbors` 是种子的一跳邻域（轻量字段 + **正文截断预览**），`edges` 是生效边，`hint` 显式告诉模型如何继续展开。这样冷启动时模型不会只拿到几个孤点。
- **神经工具免绑定**：Handler 标 `neural` + `tags = "memory"`，所有 Agent 自动装配；LLM 冷启动可先 `recommend_seed_nodes` 拿种子，再用 `search_memory(seed_node_ids=[...], traversal_depth=1~2)` 展开。
- **历史口径**：卡片路径/标题沿用了早期「三因子打分（0.45 连通度 + 0.35 内容丰富度 + 0.2 分享权重）」命名，该实现已完全废弃；`name` 字段以现行算法为准。路径保留不变以保证全库引用稳定（旧名仍可被检索命中）。

---

## §2 关键文件与职责表

| 文件 | 角色 | 内容摘要 | 锚点 |
|------|------|---------|------|
| dal/memory/mod.rs (trait) | 对外签名 | `recommend_seed_nodes(ctx, agent_id: Option<String>, topic: Option<String>, limit: usize) -> SeedNodeRecommendationResult` | `:L188-L194` |
| dal/memory/graph.rs (总编排) | 算法入口 | 按 topic 分流：无 topic → `recommend_by_degree`；有 topic → `recommend_by_topic`，不足 limit 用 `recommend_by_degree(ctx, None, fill_cap)` 补；最后 `load_seed_neighborhood` 挂邻域 | `:L20-L76` |
| dal/memory/graph.rs (纯度数) | 无 topic 口径 | `Some(agent)`：全局 Top + 自有 Top 合并去重 → `rank_seed_recommendations`；`None`：直接 `top_seed_nodes_by_degree` 映射 | `:L82-L134` |
| dal/memory/graph.rs (主题) | 有 topic 口径 | `seed_topic_hits` 取命中（候选 `max(limit*4,10).min(50)`）→ `degrees_for_node_ids` 聚合 → `rank_seed_recommendations` | `:L140-L177` |
| dal/memory/graph.rs (邻域) | 一跳邻域 | `top_relations_by_seed_ids` 每种子 5 条边 → 邻居节点封顶 30、排除种子 → `fetch_nodes_by_ids(include_retired=false)` → 丢弃双端不全的悬挂边 | `:L181-L234` |
| dal/memory/graph.rs (主题检索) | 融合分 | 一次 `search`（向量 + FTS），同节点按 `fused_score` 取最高；检索失败打 warn 返回空，由度数补齐兜底 | `:L242-L301` |
| dal/memory/graph.rs (重排) | 加权公式 | `topic*0.7 + degree_norm*0.2 + agent_owned*0.3`；排序 score↓ → degree↓ → is_published↓ → id↑ | `:L767-L828` |
| sqlite/knowledge.rs (Top N) | SQL 下推 | `nodes LEFT JOIN degree`，`COALESCE` 度数；`ORDER BY (in+out) DESC, is_published DESC, id ASC LIMIT ?` —— **零度数节点包含在内** | `:L517-L568` |
| sqlite/knowledge.rs (度数聚合) | 批量度数 | `degrees_for_node_ids`：UNION ALL 出边/入边，按 id 集合 GROUP BY | `:L457-L508` |
| sqlite/relations.rs (种子边) | 邻域裁剪 | `top_relations_by_seed_ids(seed_ids, per_seed)`：`ROW_NUMBER() PARTITION BY seed_id ORDER BY weight…` 每种子取前 N 条 | `:L111-L160` |
| handlers/hr/agent/recommend_seed_nodes.rs | 双入口 | `#[register_handler_tool(id="recommend_seed_nodes", neural, tags="memory")]`；`limit = params.limit.unwrap_or(5).clamp(1,50)`；`to_api` 扁平化 + tags JSON 解析 + 邻居正文截断 80 字符 | `:L22-L48` |
| common/src/api/neural_tools.rs | API DTO | `Params{agent_id,topic,limit}` / `Response{recommendations,neighbors,edges,hint}` / `SeedNeighborNode{node_id..tags,summary,node_description(预览)}` / `SeedNeighborEdge` | `:L430-L515` |
| models/memory.rs | 领域模型 | `SeedNodeRecommendation { node, degree, incoming_count, outgoing_count }`、`SeedNodeRecommendationResult { recommendations, neighbors, edges }` | `:L1334-L1357` |
| models/vector.rs | 融合分 | `fused_score()`：向量 `0.6*(1-distance)` + 关键词 `0.4*BM25归一`，LIKE 兜底给 0.5 中性分；双路命中相加 | `:L398-L412` |
| knowledge_graph.rs (子组件) | 前端复用 | `KnowledgeGraph(agent_id: Option<String>)` 单 prop；`use_effect` 监听 agent_id 自动重拉；推荐卡片 → seed_node_ids → traverse → 画布 | `:L273` |
| knowledge_graph.rs (路由页) | 全域入口 | `HrKnowledgeGraph`：AppLayout + Agent 选择器（不选 = None）→ `KnowledgeGraph { agent_id }` | `:L1154-L1230` |
| agent_detail.rs | 两端复用 | Agent 详情页内嵌 `KnowledgeGraph { agent_id: Some(id.clone()) }` | `:L2050` |
| graph_canvas.rs | 画布渲染 | 接收 `nodes + edges + levels`，与推荐算法解耦 | 见文件 |

**章节来源**
- [dal/memory/mod.rs](src/service/dal/memory/mod.rs)
- [dal/memory/graph.rs](src/service/dal/memory/graph.rs)
- [sqlite/knowledge.rs](src/service/dao/memory/sqlite/knowledge.rs)
- [recommend_seed_nodes.rs](src/handlers/hr/agent/recommend_seed_nodes.rs)
- [neural_tools.rs](common/src/api/neural_tools.rs)
- [knowledge_graph.rs](frontend/src/pages/hr/knowledge_graph.rs)

---

## §3 架构约定与扩展模式

**关联声明（Level 4 细卡）**：本卡是【总卡】`记忆搜索增强三合一` 中「起点推荐」一段的分细卡；下游展开见【平行卡】`知识图谱 traverse`。

### 3.1 两条推荐路径

| 输入 | 主路径 | 补齐 | 备注 |
|------|--------|------|------|
| `topic` 为空 | `recommend_by_degree` → `top_seed_nodes_by_degree` | 不需要（Top N 直接取满） | 零度数节点也在候选内，排最后 |
| `topic` 非空 | `seed_topic_hits`（融合分）→ `rank_seed_recommendations` | 命中 < limit 时用 `recommend_by_degree(ctx, None, fill_cap)` 去重补齐 | `fill_cap = limit*4.max(need).min(200)`；补齐不叠加归属偏好 |

`topic` 经 `trim` 后为空串一律视为「无主题」。

### 3.2 打分与排序

1. 主题分：`seed_topic_hits` 返回的 `fused_score`（语义 + 关键词加权相加；同节点双路命中取最高分）。
2. 度数分：`degree_norm = degree / 本批 max_degree`（max_degree = 0 时记 0）。
3. 归属分：`node.agent_id == agent_scope` 时记 1.0，否则 0。
4. 综合分：`topic*0.7 + degree_norm*0.2 + agent*0.3`。
5. 排序：综合分↓ → `degree`↓ → `is_published`↓ → `id`↑（三级决胜保证结果稳定）。
6. 纯度数路径的 SQL 排序：`(incoming+outgoing) DESC, is_published DESC, id ASC`。

### 3.3 数据流

```
Handler / Agent 工具 (neural, tags="memory")
  │ params { agent_id?, topic?, limit? }  limit = unwrap_or(5).clamp(1,50)
  ▼
MemoryDal::recommend_seed_nodes(ctx, agent_id, topic, limit)
  ├─ topic 空 ─→ recommend_by_degree
  │     ├─ agent=None  → top_seed_nodes_by_degree(None, limit)      [LEFT JOIN：零度数也返回]
  │     └─ agent=Some  → global Top + 自有 Top → rank(归属 +0.3)
  └─ topic 有 ─→ recommend_by_topic
        ├─ seed_topic_hits：一次 search（向量+FTS）→ fused_score 去重排序
        ├─ degrees_for_node_ids(ids)：SQL 聚合入/出度
        ├─ rank_seed_recommendations(top*0.7 + deg*0.2 + agent*0.3)
        └─ 不足 limit → recommend_by_degree(None, fill_cap) 去重补齐
  ▼
load_seed_neighborhood(seed_ids)
  ├─ top_relations_by_seed_ids(seed_ids, 5)  [ROW_NUMBER 每种子 5 条]
  ├─ 邻居去重、排除种子、上限 30 → fetch_nodes_by_ids(include_retired=false)
  └─ 丢弃端点不在 {种子 ∪ 邻居} 内的悬挂边
  ▼
SeedNodeRecommendationResult { recommendations, neighbors, edges }
  ▼ to_api：邻居正文截断 80 字符 +「正文已省略」尾巴；响应附 hint
前端：KnowledgeGraph{agent_id} → 卡片点击 → seed_node_ids → traverse → graph_canvas
```

### 3.4 扩展模式

1. **新增排序信号**：优先在 `rank_seed_recommendations` 里加**独立权重项**并把权重写成常量；若要回传前端，在 `SeedNodeRecommendation` 加明确命名字段，不要恢复自由文本 `reasons`。
2. **新增候选来源**：例如项目维度推荐，用 `agent_id` / 新的过滤参数收窄候选，不要把筛选逻辑塞进前端通用组件。
3. **前端新增嵌入点**：直接加一行 `KnowledgeGraph { agent_id: Some(owner_agent_id) }`；组件对外仍只暴露 `agent_id`。
4. **不要复用 `get_knowledge_graph` 做推荐**：它返回全量点线视图（无 LIMIT），推荐必须走 `top_seed_nodes_by_degree` 的 SQL 下推。

---

## §4 硬约束与故障排查

### 4.1 必守红线

1. **零度数节点不得被排除**：纯度数路径必须 `nodes LEFT JOIN degree`（不是内连接），度数用 `COALESCE(...,0)`。冷启动图/孤立节点是最需要被推荐的起点；内连接会让推荐直接为空。回归测试见 `graph_test.rs::test_recommend_seed_nodes_includes_isolated_nodes`。
2. **`published` 只做决胜、绝不做入池门槛**：`is_published` 只参与排序（度数/综合分之后的决胜），不能写成 `WHERE` 条件，否则全域推荐在全库无 published 节点时必然为空。
3. **`limit` 两层保护**：Handler 层 `unwrap_or(5).clamp(1,50)`（对外契约）；DAL 内部候选/补齐上限 `min(200)`（防止大 limit 拉到海量候选）。`clamp` 保证 0 → 1、超 50 → 50，不会「不传就返回全部」。
4. **度数口径必须 `in + out`**：`degree == incoming_count + outgoing_count` 必须自洽；只算单侧会让「被大量引用」或「大量引用他人」的节点排名失真。
5. **归属加权不是硬过滤**：`agent_id` 只提供 +0.3，公共/他人节点仍可凭主题或度数入选。禁止把 `agent_id` 变成 SQL `WHERE` 硬隔离（会破坏蜂巢共享知识与冷启动召回）。
6. **主题检索双路相加、不是互相取代**：同一节点同时命中语义与关键词时，分数是两路贡献之和（`fused_score`），不要退化为「有向量就丢掉关键词」。
7. **邻域必须有上限**：每种子边数 5、邻居节点 30，且边在 SQL 侧裁剪（`ROW_NUMBER`）；否则高度数 hub 会把响应撑爆。
8. **`recommend_seed_nodes` 是纯读操作**：`neural` 免绑定意味着所有 Agent 都会加载，绝不能有写库/改状态副作用。

### 4.2 故障排查路径

| 症状 | 起点锚点 | 次级排查 |
|------|---------|---------|
| 冷启动（图里没有边）推荐为空 | [sqlite/knowledge.rs](src/service/dao/memory/sqlite/knowledge.rs#L517-L568) | 检查是否退化为内连接或 `COALESCE` 缺失；确认节点 `status=1`、未被 `Forgotten` 排除 |
| 传了 topic 但结果与主题无关 | [graph.rs](src/service/dal/memory/graph.rs#L242-L301) `seed_topic_hits` | 主题检索失败会打 `seed_recommend` warn 并退化为度数补齐；另确认 `filters.limit` 已传入（关键词通道靠它限流） |
| 主题命中的节点被高度数节点挤掉 | [graph.rs](src/service/dal/memory/graph.rs#L767-L828) 权重 | 检查 `TOPIC_WEIGHT=0.7` 是否被误改；`max_degree=0` 时 degree 项为 0 属正常 |
| 推荐顺序看起来和关联数不符 | [graph.rs](src/service/dal/memory/graph.rs#L767-L828) / [sqlite/knowledge.rs](src/service/dao/memory/sqlite/knowledge.rs#L517-L568) | 有 topic 时是综合分而非纯度数；纯度数路径核对三级排序键 |
| 邻居为空但种子有边 | [graph.rs](src/service/dal/memory/graph.rs#L181-L234) | 邻居端点可能已 retired/删除 → 悬挂边被丢弃；`top_relations_by_seed_ids` 只取 `status=1` 边 |
| 同一 Agent 在路由页与详情页结果不同 | [knowledge_graph.rs](frontend/src/pages/hr/knowledge_graph.rs#L273) | 两端 `agent_id` 不同或 `limit` 不同；`use_effect` 若每次拿到新 String 会反复重拉，应传稳定值 |
| 新排序信号生效但前端看不到 | [neural_tools.rs](common/src/api/neural_tools.rs#L494-L515) | 只改 DAL 排序键、没在 DTO / `to_api` 补字段；或前端卡片按固定字段渲染 |
