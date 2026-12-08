//! 策略配置 domain 门面：接收 handler 请求，转发到写侧 DAL。
//!
//! ⚠️ 本层刻意不含业务校验 / 审计 / DAO 调用——这些全部收在
//! [`PolicyDal`](crate::service::dal::policy::PolicyDal)。
//! 原因：策略写路径不止一条（配置 handler、启动 seed、未来的反射技能 DAL），
//! 校验若留在 domain，反射 DAL 复用就得反向依赖 domain（红线禁止），
//! 或各自调 pkg 散装校验导致口径漂移。domain 在这里只做「门面」——
//! 稳定 trait 给 handler，实现是纯转发。
//!
//! 归属 system domain：策略是全局系统配置（与 cron triggers、内置工具 seed 同类），
//! runtime 只是按名消费的那一侧。

use crate::models::policy::{PolicyDefinitionPo, PolicySetPo, RuleFragmentPo};
use crate::pkg::RequestContext;
use crate::service::dal::policy::PolicyDal;
use crate::service::dao::policy::PolicyConfigSnapshot;
use async_trait::async_trait;
use common::error::Result;
use std::sync::Arc;

/// 策略配置管理入口（供配置 handler / 启动 seed 调用）
#[async_trait]
pub trait PolicyConfigManager: Send + Sync {
    /// 三类配置一起取，供配置页一次渲染（只含启用记录）
    async fn list_snapshot(&self, ctx: RequestContext) -> Result<PolicyConfigSnapshot>;

    async fn get_definition(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<Option<PolicyDefinitionPo>>;
    async fn get_fragment(&self, ctx: RequestContext, name: &str)
    -> Result<Option<RuleFragmentPo>>;
    async fn get_set(&self, ctx: RequestContext, name: &str) -> Result<Option<PolicySetPo>>;

    /// 按 name 幂等 upsert；version 由 DAO 自增，调用方传的版本不参与覆盖
    async fn save_definition(&self, ctx: RequestContext, po: &PolicyDefinitionPo) -> Result<()>;
    async fn save_fragment(&self, ctx: RequestContext, po: &RuleFragmentPo) -> Result<()>;
    async fn save_set(&self, ctx: RequestContext, po: &PolicySetPo) -> Result<()>;

    /// 软删（status=0），返回是否确实发生了变更（重复停用返回 false）
    async fn disable_definition(&self, ctx: RequestContext, name: &str) -> Result<bool>;
    async fn disable_fragment(&self, ctx: RequestContext, name: &str) -> Result<bool>;
    async fn disable_set(&self, ctx: RequestContext, name: &str) -> Result<bool>;

    /// 启动时同步内置策略资产（只补缺失、不覆盖），返回本次新增条数
    async fn seed_builtin(&self, ctx: RequestContext) -> Result<usize>;
}

pub fn new(dal: PolicyDal) -> Arc<dyn PolicyConfigManager> {
    Arc::new(PolicyConfigServiceImpl { dal })
}

/// 启动 / 重载入口：把配置中心里 `kind='script'` 的资产编译进进程注册表。
///
/// 由 `system::init_base_data` 在 seed 之后调用；坏脚本只告警跳过，
/// 不阻断启动（对应引擎会按各自的安全默认运行）。
pub async fn reload_script_registry(ctx: &RequestContext) {
    let domain = super::domain();
    match domain.policy_config().list_snapshot(ctx.clone()).await {
        Ok(snapshot) => install_script_sets(&snapshot),
        Err(e) => sys_warn!("策略脚本装载失败：{}", e),
    }
}

/// 全量替换注册表；编译失败的脚本逐个告警。
fn install_script_sets(snapshot: &PolicyConfigSnapshot) {
    let sources = snapshot
        .sets
        .iter()
        .filter(|set| set.kind == "script")
        .map(|set| (set.name.clone(), set.tree_json.clone()))
        .collect::<Vec<_>>();
    let failures = crate::pkg::policy::script_registry::replace_from_sources(sources);
    for (name, error) in failures {
        sys_warn!("策略脚本 {} 编译失败，已跳过：{}", name, error);
    }
}

struct PolicyConfigServiceImpl {
    dal: PolicyDal,
}

impl PolicyConfigServiceImpl {
    /// 写侧变更后重载脚本注册表，保证「改脚本即改行为」。
    async fn reload_scripts(&self, ctx: &RequestContext) {
        match self.dal.list_snapshot(ctx.clone()).await {
            Ok(snapshot) => install_script_sets(&snapshot),
            Err(e) => sys_warn!("策略脚本重载失败：{}", e),
        }
    }
}

#[async_trait]
impl PolicyConfigManager for PolicyConfigServiceImpl {
    async fn list_snapshot(&self, ctx: RequestContext) -> Result<PolicyConfigSnapshot> {
        self.dal.list_snapshot(ctx).await
    }

    async fn get_definition(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<Option<PolicyDefinitionPo>> {
        self.dal.get_definition(ctx, name).await
    }

    async fn get_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<Option<RuleFragmentPo>> {
        self.dal.get_fragment(ctx, name).await
    }

    async fn get_set(&self, ctx: RequestContext, name: &str) -> Result<Option<PolicySetPo>> {
        self.dal.get_set(ctx, name).await
    }

    async fn save_definition(&self, ctx: RequestContext, po: &PolicyDefinitionPo) -> Result<()> {
        self.dal.save_definition(ctx, po).await
    }

    async fn save_fragment(&self, ctx: RequestContext, po: &RuleFragmentPo) -> Result<()> {
        self.dal.save_fragment(ctx, po).await
    }

    async fn save_set(&self, ctx: RequestContext, po: &PolicySetPo) -> Result<()> {
        self.dal.save_set(ctx.clone(), po).await?;
        self.reload_scripts(&ctx).await;
        Ok(())
    }

    async fn disable_definition(&self, ctx: RequestContext, name: &str) -> Result<bool> {
        self.dal.disable_definition(ctx, name).await
    }

    async fn disable_fragment(&self, ctx: RequestContext, name: &str) -> Result<bool> {
        self.dal.disable_fragment(ctx, name).await
    }

    async fn disable_set(&self, ctx: RequestContext, name: &str) -> Result<bool> {
        let changed = self.dal.disable_set(ctx.clone(), name).await?;
        if changed {
            self.reload_scripts(&ctx).await;
        }
        Ok(changed)
    }

    async fn seed_builtin(&self, ctx: RequestContext) -> Result<usize> {
        self.dal.seed_builtin(ctx).await
    }
}

#[cfg(test)]
#[path = "policy_config_tests.rs"]
mod tests;
