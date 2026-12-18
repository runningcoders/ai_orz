# 先有词，再有知识：本体词表怎么管「怎么想」

> 署名：技术负责人 · 2026-12-19
> 系列总纲：[把 Agent 当人来做](./README.md) · 轴：**人怎么想**
> 配图：[docs/diagrams/ai-orz-ontology.html](../diagrams/ai-orz-ontology.html) · [docs/diagrams/ai-orz-search.html](../diagrams/ai-orz-search.html)

人有了一个词，才好往上面挂知识。你听说过「幂等」这个词，之后所有关于重复调用安全的经验都会归到它名下；没有这个词，十次经验就是十个互不相干的散点。

多 Agent 的知识图谱会遇到同一个问题，但更严重：**如果不约定词，每个 Agent 会自己造词**。同一个概念十种写法，图越长越乱，最后谁也搜不到谁。词表（本体，TBox）就是解决这件事的：它规定图谱里「能叫什么」和「能怎么连」，图谱（ABox）再往里填内容。

这篇讲词表由什么组成、怎么把 Agent 的用词拉回规范词、漂移怎么处理，以及为什么这个设计里有一个反直觉的决定：**漂移不物化**。

## 四张词表

| 表 | 管什么 | 有什么 |
|---|---|---|
| `ontology_classes` | 实体类（节点类型） | `term_key`、`display_name`、`description`、`status` |
| `ontology_relation_types` | 关系词（边类型） | 上面这些 + `weight_base`、`inverse_key`、`direction`（directed / undirected）、`multiplicity` |
| `ontology_synonym_mappings` | 同义 → 规范词 | `(raw_term, target_kind) → 目标 term_key` |
| `ontology_class_relations` | 骨架三元组 | 类 -关系→ 类，`object_class_key` 可为 `*`（不限）、`cardinality`（single / many）、`required` |

词表是**全局的**：不带 organization_id。一个组织里的所有 Agent 用一份词表，不然「A 的实体类」和「B 的实体类」又成了两套词。

第四张表（骨架三元组）是最晚补的。它的作用是**给一条边一个形状约束**：比如 `parent_of` 只能是 person → person，`constrains` 的主语恒为 norm、宾语放开成 `*`。写一条边之前可以查一下：类对不对、基数是否过限。**不匹配只记漂移，不阻断**，这是软门禁，和整张词表的治理口径一致。

## 三种解析结果，一条纯函数

词表最重要的一个函数是一个**不含任何 I/O 的纯函数**：

```rust
pub fn resolve(lexicon: &OntologyLexicon, kind: TermKind, raw_term: &str) -> ResolvedTerm
```

它把 Agent 填的原文分成三类：

```rust
pub enum ResolvedTerm {
    Canonical { term_key, direction },              // 原文本身就是规范词
    ViaSynonym { term_key, raw_term, direction },   // 经同义表收敛到规范词
    Drift { raw_term, direction },                  // 词表外 = 漂移
}
```

同义映射用 `(raw_term, target_kind)` 做复合键：同一个 raw_term 可以分别映射到实体类与关系词，解析时按请求的 kind 精确命中，避免跨 kind 误判。没有这一层，一个词既是实体类又是关系词时会互相打架。

## 反直觉的决定：漂移不物化

大多数系统的做法是：发现漂移就写一条「漂移记录」进数据库，后续慢慢清理。它们会遇到一个经典麻烦：**词表一改，历史上那些漂移记录的结论就错了**，得回头改一堆存量数据。

这里反过来做：**不存漂移的结论，只拿当前词表去现算**。

判断结果等价于一个「以当前本体为参数的纯函数」：`resolve(当前词表, 原文)`。这意味着词表一改，**历史漂移自动愈合**，昨天还是 `Drift` 的词，今天你把同义词补进去，下次读它自动变 `ViaSynonym`。不用写迁移、不用刷库。

写路径上仍然要做认证，但它不改判结论，只是异步记一笔：

```text
写记忆 → publish(MemoryTermsWritten) → OntologyCertifyConsumer（AOP Async）
  → certify_memory_terms：Canonical / ViaSynonym → is_published 置位；Drift → needs_review 软门禁
  → OntologyDriftEvent → DuckDB（只记原文，不记结论）
```

注意那句「只记原文，不记结论」。审计日志是**不可变**的：当时那个词长什么样，就记成什么样；至于它算不算漂移、该怎么归并，那是「以当前词表为准」的读时计算。这样日志不会被后来的词表修订改写，也不会在修订后指向已不存在的结论。

这也是为什么 `OntologyLexicon` 只有三个集合加一个方向映射（`class_keys`、`relation_keys`、`relation_directions`、`synonyms`），足够服务所有解析；不存任何「结论表」。

## 让 Agent 在写之前就看得见词表

光是事后纠偏太慢。更划算的是让它自己看得见可用的词，**在沉淀之前就把词说对**。

`list_ontology_lexicon` 提供一个「注入视图」：关系词 → 实体类 → 同义样例，顺序是**按 token 裁剪的优先级**排的（关系词最重要，最先保）。它被拼进 Prompt 的第 4 块，预算按上下文容量的 1.5% 算：

```rust
/// 本体词表注入预算（1.5%）
/// @200K ⇒ 3_000 token，对应改造前 LEXICON_PROMPT_BUDGET_CHARS = 3_000
pub(crate) const LEXICON_PROMPT_BP: u32 = 150;
```

文字说明里有一句很容易被忽略：**「预置词表全量约 2k 字符 ⇒ 正常全量注入」**，意思是这份视图不是给一个恒定的截断，而是一个**占上下文容量比例**的预算。窗口大的模型能塞更多词，窗口小的模型自动裁、先保关系词。这是把「字符口径」改成「token 口径」那次改造留下的做法（也解释了为什么代码注释里还挂着 3000 这个 @200K 的换算值）。

## 属性：第四张词表，和「数值」这条线

词表不只管名字，还管**值**。属性层是后来补的：

- `ontology_properties`（TBox 第 4 张）：一个属性有六种 data_type、值域 `value_range`、基数 `cardinality`、适用于哪些载体。
- `knowledge_property`（ABox）：**通用 EAV 值表**，四类型列，`status` 软取代做版本化，节点和边都能挂。

属性写入时做的检查分两档：**类型**错是硬拦（`{"number": ...}` 挂到 `value_text` 上，那是写错，不是分歧）；**值域 / 载体 / 未定义**是软门禁，记账但不阻断，用 `property_issues_v2` 结构化回执还给模型。写错了要让它知道，但**不能因为一个属性不合规就把整个知识节点建失败**。

属性层的动机在代码注释里写得很直白：此前属性只能用 `attribute_of` / `value_of` 两条关系词「用边模拟属性」，值不可索引、无数据类型、无值域，也回答不了「查所有 `model=xxx` 的节点」。新增属性层后，搜索支持 `property_filters` 做精确反查，那是独立于语义分的另一条召回通道，不是「在语义 top_k 里再筛一遍」。

单值属性重复写是**软取代**：旧值留历史（`status = 0`），读侧只见新值。所以「改一个属性」不用先删后建，历史也还在。

## 治理面：漂移看板与有效性

漂移不是只记账，它有看板（`get_ontology_drift_dashboard`），给三样东西：

- Top N 漂移词（含频次与多 Agent 的独立来源信号）
- 关系维度的词表覆盖率（规范命中 + 同义归并 占全部关系）
- 属性域覆盖率

还有一个更狠的指标 `get_property_effectiveness`：按（属性 × 实体类）统计取值分布，用**众数**当「默认值」口径，算 `mode_ratio`，占比过高就标记「这个属性在这一类上已经退化成常量」。这里特意用众数而不是枚举首值：`lifecycle_status` 在 fact 类上用得最多的是「现行有效」，按首值算会把方向算反。这个工具也会诚实标注 `insufficient_sample`（总数 < 3），样本太少别信。

## 已知的边界

- **「软门禁」意味着词表挡不住写错**。漂移只记账不拒写。代价是：如果一段时间没人看漂移看板，图里会积累一批同义词散落。
- **同义词的归并靠人**。`resolve` 不会自动发明新规范词；词表外的词要变成规范词，得有人（或用 `sync_preset_ontology` 的种子）把它加进词表。系统只告诉你它漂了，不替你做这个决定。
- **骨架三元组是形状约束，不是推理机**。它不推 entailment，只判「这条边有没有违反声明过的形状」。所以它没法回答「A 是 B 所以是不是 C」这种问题。
- **词表的全局性有代价**：多组织共用一个部署时，一份词表要服务所有场景；现在词表没有按组织下沉的机制。
