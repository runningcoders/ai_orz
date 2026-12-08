//! 策略配置 domain 门面：接收写侧请求，转发到 DAL。
//!
//! ⚠️ 本层刻意不含业务校验 / 审计 / DAO 调用——这些全部收在
//! [`PolicyDal`](crate::service::dal::policy::PolicyDal)。
//! 原因：策略写路径不止一条（启动 seed、反射技能写脚本、未来的配置 handler），
//! 校验若留在 domain，反射 DAL 复用就得反向依赖 domain（红线禁止），
//! 或各自调 pkg 散装校验导致口径漂移。domain 在这里只做「门面」——
//! 稳定 trait 给调用方，实现是纯转发。
//!
//! 归属 system domain：策略是全局系统配置（与 cron triggers、内置工具 seed 同类），
//! runtime 只是按名消费的那一侧。
//!
//! ⚠️ 当前**没有 HTTP handler / 配置页**：外部可见面只有启动 seed、重载注册表、
//! 反射技能写脚本三条写路径；`list_snapshot` 只供装载器与重载使用。

use crate::models::policy::{PolicyDefinitionPo, PolicySetPo, RuleFragmentPo};
use crate::pkg::RequestContext;
use crate::pkg::reflex::script::ScriptProgram;
use crate::service::dal::policy::PolicyDal;
use crate::service::dao::policy::PolicyConfigSnapshot;
use async_trait::async_trait;
use common::api::policy::{
    DisablePolicyFragmentResponse, ListPolicyFragmentsRequest, ListPolicyFragmentsResponse,
    PolicyFragmentDetail, PolicyFragmentSummary, SavePolicyFragmentRequest,
    SavePolicyFragmentResponse, validate_fragment_namespace,
};
use common::error::{Error, Result};
use std::sync::Arc;

/// 策略配置管理入口（供启动 seed / 重载 / 技能写脚本调用）
#[async_trait]
pub trait PolicyConfigManager: Send + Sync {
    /// 三类配置一起取，供装载器一次展开（只含启用记录）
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

    /// 启动时同步内置策略资产：补缺失 + 升级未手改的系统脚本，返回变更条数
    async fn seed_builtin(&self, ctx: RequestContext) -> Result<usize>;

    // ---- 可复用脚本片段（`rule_fragments.kind='script'`）----

    /// 列出启用中的脚本片段（不带正文）
    async fn list_script_fragments(
        &self,
        ctx: RequestContext,
        params: ListPolicyFragmentsRequest,
    ) -> Result<ListPolicyFragmentsResponse>;

    /// 读取单个片段（含源码）；停用 / 不存在都按 NotFound 返回
    async fn get_script_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<PolicyFragmentDetail>;

    /// 保存片段（按 name 幂等 upsert），成功后立即重载脚本注册表
    async fn save_script_fragment(
        &self,
        ctx: RequestContext,
        params: SavePolicyFragmentRequest,
    ) -> Result<SavePolicyFragmentResponse>;

    /// 停用片段：从注册表移除，引用它的脚本下次编译会失效
    async fn disable_script_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<DisablePolicyFragmentResponse>;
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

/// 全量替换注册表；编译失败的脚本 / 片段逐个告警。
fn install_script_sets(snapshot: &PolicyConfigSnapshot) {
    let sources = snapshot
        .sets
        .iter()
        .filter(|set| set.kind == "script")
        .map(|set| (set.name.clone(), set.body.clone()))
        .collect::<Vec<_>>();
    // 片段只认 kind=script（空串按 ruleset 处理）：它们编译成静态模块供脚本 `ns::fn()` 调用。
    let fragments = snapshot
        .fragments
        .iter()
        .filter(|fragment| fragment.kind == "script")
        .map(|fragment| (fragment.name.clone(), fragment.body.clone()))
        .collect::<Vec<_>>();
    let failures = crate::pkg::policy::script_registry::replace_from_sources(sources, fragments);
    for (name, error) in failures {
        sys_warn!("策略脚本 / 片段 {} 编译失败，已跳过：{}", name, error);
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

    async fn list_script_fragments(
        &self,
        ctx: RequestContext,
        params: ListPolicyFragmentsRequest,
    ) -> Result<ListPolicyFragmentsResponse> {
        let snapshot = self.dal.list_snapshot(ctx).await?;
        let keyword = params
            .keyword
            .as_deref()
            .map(str::trim)
            .filter(|keyword| !keyword.is_empty())
            .map(str::to_lowercase);
        let mut items = snapshot
            .fragments
            .iter()
            .filter(|fragment| fragment.kind == "script")
            .filter(|fragment| match keyword.as_deref() {
                Some(keyword) => {
                    fragment.name.to_lowercase().contains(keyword)
                        || fragment.description.to_lowercase().contains(keyword)
                }
                None => true,
            })
            .map(fragment_summary)
            .collect::<Vec<_>>();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        let total = items.len();
        let offset = params.pagination.offset.unwrap_or(0);
        let limit = params.pagination.limit.unwrap_or(50);
        Ok(ListPolicyFragmentsResponse {
            items: items.into_iter().skip(offset).take(limit).collect(),
            total,
        })
    }

    async fn get_script_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<PolicyFragmentDetail> {
        let po = self
            .dal
            .get_fragment(ctx, name)
            .await?
            .filter(|fragment| fragment.kind == "script")
            .ok_or_else(|| Error::not_found(format!("脚本片段不存在或已停用: {name}")))?;
        Ok(PolicyFragmentDetail {
            builtin: po
                .name
                .starts_with(common::api::policy::POLICY_BUILTIN_PREFIX),
            name: po.name,
            body: po.body,
            description: po.description,
            domain_tags: parse_tags(&po.domain_tags),
            status: po.status,
            version: po.version,
            updated_at: po.updated_at,
        })
    }

    async fn save_script_fragment(
        &self,
        ctx: RequestContext,
        params: SavePolicyFragmentRequest,
    ) -> Result<SavePolicyFragmentResponse> {
        validate_fragment_namespace(&params.name).map_err(Error::bad_request)?;
        // 片段自包含：用空共享表编译，禁止片段之间互相引用（避免隐式顺序依赖）。
        ScriptProgram::compile(&params.body)
            .map_err(|e| Error::bad_request(format!("脚本片段 {} 编译失败：{e}", params.name)))?;
        let tags = params.domain_tags.unwrap_or_default();
        let po = RuleFragmentPo {
            name: params.name.clone(),
            kind: "script".to_string(),
            body: params.body,
            description: params.description.unwrap_or_default(),
            domain_tags: serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_string()),
            status: 1,
            ..Default::default()
        };
        self.dal.save_fragment(ctx.clone(), &po).await?;
        // 写侧变更后立即重载，保证「改片段即改行为」。
        self.reload_scripts(&ctx).await;
        let version = self
            .dal
            .get_fragment(ctx, &po.name)
            .await?
            .map(|saved| saved.version)
            .unwrap_or(1);
        Ok(SavePolicyFragmentResponse {
            name: po.name,
            version,
        })
    }

    async fn disable_script_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<DisablePolicyFragmentResponse> {
        let changed = self.dal.disable_fragment(ctx.clone(), name).await?;
        if changed {
            self.reload_scripts(&ctx).await;
        }
        Ok(DisablePolicyFragmentResponse { changed })
    }
}

/// 片段 PO → 列表项（不带正文，避免列表一次拉全量源码）。
fn fragment_summary(po: &RuleFragmentPo) -> PolicyFragmentSummary {
    PolicyFragmentSummary {
        builtin: po
            .name
            .starts_with(common::api::policy::POLICY_BUILTIN_PREFIX),
        name: po.name.clone(),
        description: po.description.clone(),
        domain_tags: parse_tags(&po.domain_tags),
        status: po.status,
        version: po.version,
        updated_at: po.updated_at,
    }
}

/// 域标签列存 JSON 数组；脏数据按空数组处理，不影响列表可用性。
fn parse_tags(raw: &str) -> Vec<String> {
    serde_json::from_str(raw).unwrap_or_default()
}

#[cfg(test)]
#[path = "policy_config_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "policy_fragment_tests.rs"]
mod fragment_tests;
