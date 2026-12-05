//! 策略配置中心 DAO：三张表的按名取用 + 全量装载。
//!
//! ⚠️ 只做数据存取，不解析规则树、不展开 Ref（那是 `pkg::policy::rule_set` 装载器的职责）。

pub mod seed;
pub mod sqlite;

use crate::models::policy::{PolicyDefinitionPo, PolicySetPo, RuleFragmentPo};
use crate::pkg::RequestContext;
use async_trait::async_trait;
use common::error::Result;

/// 一次性装载的全部配置快照（供装载器展开 Ref 用）
#[derive(Debug, Clone, Default)]
pub struct PolicyConfigSnapshot {
    pub definitions: Vec<PolicyDefinitionPo>,
    pub fragments: Vec<RuleFragmentPo>,
    pub sets: Vec<PolicySetPo>,
}

#[async_trait]
pub trait PolicyDefDao: Send + Sync {
    // ---- 策略定义 ----
    async fn upsert_definition(&self, ctx: RequestContext, po: &PolicyDefinitionPo) -> Result<()>;
    async fn get_definition(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<Option<PolicyDefinitionPo>>;
    /// 软删（status=0）；不物理删，避免 Ref 悬空且保留审计痕迹。返回是否实际停用。
    async fn disable_definition(
        &self,
        ctx: RequestContext,
        name: &str,
        updated_by: Option<&str>,
    ) -> Result<bool>;

    // ---- 规则片段 ----
    async fn upsert_fragment(&self, ctx: RequestContext, po: &RuleFragmentPo) -> Result<()>;
    async fn get_fragment(&self, ctx: RequestContext, name: &str)
    -> Result<Option<RuleFragmentPo>>;
    async fn disable_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
        updated_by: Option<&str>,
    ) -> Result<bool>;

    // ---- 策略集 ----
    async fn upsert_set(&self, ctx: RequestContext, po: &PolicySetPo) -> Result<()>;
    async fn get_set(&self, ctx: RequestContext, name: &str) -> Result<Option<PolicySetPo>>;
    async fn disable_set(
        &self,
        ctx: RequestContext,
        name: &str,
        updated_by: Option<&str>,
    ) -> Result<bool>;

    /// 全量装载（只取 status=1），供装载器一次性展开
    async fn load_snapshot(&self, ctx: RequestContext) -> Result<PolicyConfigSnapshot>;

    /// 启动时同步内置 seed：**只补缺失，不覆盖**（INSERT OR IGNORE by name）。
    /// 已存在的记录（含用户手改过的）一律保留，返回本次新增条数。
    async fn seed_if_absent(
        &self,
        ctx: RequestContext,
        snapshot: &PolicyConfigSnapshot,
    ) -> Result<usize>;
}
