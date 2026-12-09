//! 策略配置中心的持久化对象。
//!
//! 三层：策略集（根树）→ 片段（子树）→ 策略定义（算子+参数）。
//! 资产正文统一存 `body`，格式由 `kind` 决定：`ruleset` 是含 `Ref(name)` 的规则树
//! JSON（只在配置态出现，装载期展开成纯 Check/Policy/Act 树），`script` 是脚本源码。

use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// 策略定义：原子判定单元（算子 + 参数），最小复用粒度。
#[derive(Debug, Clone, Serialize, Deserialize, FromRow, Default)]
pub struct PolicyDefinitionPo {
    pub id: String,
    /// 全局唯一名，供 `Ref(name)` 引用
    pub name: String,
    /// 算子类型（开放字符串，由算子注册表决定谁认识它）
    pub kind: String,
    /// 算子参数 JSON
    pub params_json: String,
    /// 所需事实 key 的 JSON 数组（装载期扫描写回，诊断用）
    pub required_facts: String,
    /// 域标签 JSON 数组
    pub domain_tags: String,
    pub description: String,
    pub version: i64,
    /// 1=启用，0=停用
    pub status: i32,
    pub created_at: i64,
    pub updated_at: i64,
    pub created_by: Option<String>,
    pub updated_by: Option<String>,
}

/// 规则片段：可复用子树。
#[derive(Debug, Clone, Serialize, Deserialize, FromRow, Default)]
pub struct RuleFragmentPo {
    pub id: String,
    pub name: String,
    /// 记录类型：`ruleset`=规则树，`script`=动态脚本（空串按 ruleset 处理）
    #[serde(default)]
    pub kind: String,
    /// 资产正文：`kind=ruleset` 时是子树 JSON（组合节点 + Ref + Act）
    pub body: String,
    pub required_facts: String,
    pub domain_tags: String,
    pub description: String,
    pub version: i64,
    pub status: i32,
    pub created_at: i64,
    pub updated_at: i64,
    pub created_by: Option<String>,
    pub updated_by: Option<String>,
}

/// 策略集：根树，调用方按 name 取用执行。
#[derive(Debug, Clone, Serialize, Deserialize, FromRow, Default)]
pub struct PolicySetPo {
    pub id: String,
    pub name: String,
    /// 记录类型：`ruleset`=规则树，`script`=动态脚本（空串按 ruleset 处理）
    #[serde(default)]
    pub kind: String,
    /// 资产正文：`kind=ruleset` 时是根树 JSON，`kind=script` 时是脚本源码
    pub body: String,
    /// 输出契约提示：bool / actions / ids
    pub output_kind: String,
    pub required_facts: String,
    pub domain_tags: String,
    pub description: String,
    pub version: i64,
    pub status: i32,
    pub created_at: i64,
    pub updated_at: i64,
    pub created_by: Option<String>,
    pub updated_by: Option<String>,
}
