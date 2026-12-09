//! 策略配置 DAL：写侧校验封装 + 读侧蓝图组装，都在这一层。
//!
//! ⚠️ 分层边界（用户拍板）：pkg 不能依赖 DAO；DAL 不依赖 domain。
//! - DAO（`service::dao::policy`）：只管三张表的 CRUD
//! - pkg（`pkg::policy::rule_set` / `config_validate`）：只管对象定义 + 纯展开 + 纯校验
//! - 本 DAL：
//!   - [`PolicyDal`]（非泛型，写侧）：校验 → 审计补齐 → upsert/disable/seed → 失效。
//!     system domain 门面与未来的反射技能 DAL 共用这一个写入口，不再各自调 pkg 散装校验。
//!   - [`RuleSetDal`]（泛型 A，读侧）：调 DAO 取 PO → 转 pkg `ConfigSnapshot` → 纯展开 → 按名缓存蓝图。
//!
//! 持有者自己 new 一个实例（泛型 `A` 无法做全局 static），符合
//! 「注册表由调用方持有、不做全局运行时总线」的约束。

use crate::models::policy::{PolicyDefinitionPo, PolicySetPo, RuleFragmentPo};
use crate::pkg::RequestContext;
use crate::pkg::cache::TtlCache;
use crate::pkg::policy::config_validate::{
    fill_audit, validate_json, validate_name, validate_non_empty, validate_save_status,
    validate_tree_json,
};
use crate::pkg::policy::rule_set::loader::{ConfigSnapshot, DefinitionConfig, TreeConfig, expand};
use crate::pkg::policy::rule_set::{CheckSpec, Comparison, Condition, RuleOutput, RuleSet};
use crate::pkg::policy::script_registry;
use crate::pkg::reflex::script::ScriptProgram;
use crate::service::dao::policy::{PolicyConfigSnapshot, PolicyDefDao, PolicyFragmentRow};
use common::api::{PagedResult, PaginationParams};
use common::error::{Error, Result};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

const CACHE_TTL_SECS: u64 = 300;

/// 策略资产类型：`script` 的 `body` 是脚本源码，其余按规则树处理。
fn is_script(kind: &str) -> bool {
    kind.trim() == "script"
}

/// 空 kind 按规则集处理（兼容旧调用方与 `..Default::default()` 构造的 PO）。
fn normalize_kind(kind: &str) -> &str {
    if kind.trim().is_empty() {
        "ruleset"
    } else {
        kind
    }
}

/// 系统内置资产（脚本 / 片段）是否该随版本升级。
///
/// 只升级「系统写入且从未被改过」的行；用户 / Agent 改过（`updated_by` 非空）
/// 或正文没变的一律不碰——DB 是运行期权威，手改必须保留。
fn should_upgrade_system_asset(
    created_by: Option<&str>,
    updated_by: Option<&str>,
    existing_body: &str,
    seed_body: &str,
) -> bool {
    created_by == Some("system") && updated_by.is_none() && existing_body != seed_body
}

/// 缓存代际：每次失效递增。
///
/// ⚠️ 防 check-then-act 竞态：`get()` 先读缓存未命中，再查库+展开，最后写回。
/// 若这期间配置写侧提交并广播了失效（此时缓存为空，clear 扑空），旧快照
/// 会被写回并驻留整个 TTL。写回前比对代际，变化则只返回、不污染缓存。
static CACHE_GENERATION: AtomicU64 = AtomicU64::new(0);

fn generation() -> u64 {
    CACHE_GENERATION.load(Ordering::Relaxed)
}

/// 缓存失效范围：单个策略集，或全部（算子 / 片段被改动时无法逐一定位引用者）
#[derive(Clone, Copy)]
pub enum RuleSetCacheTarget<'a> {
    One(&'a str),
    All,
}

/// 缓存失效句柄：只持有缓存的 Weak 引用，实例销毁后自动从表中清理。
///
/// ⚠️ 不是 run 级总线：这里只按「策略名」广播缓存失效，与 run_id 无关。
/// 存在的唯一理由是让配置写侧（system domain）无需反向依赖运行时，
/// 也不必等 TTL 300s 就能让已缓存的蓝图立即过期。
type InvalidateHandle = dyn Fn(RuleSetCacheTarget<'_>) + Send + Sync + 'static;

fn invalidators() -> &'static Mutex<Vec<Weak<InvalidateHandle>>> {
    static INVALIDATORS: OnceLock<Mutex<Vec<Weak<InvalidateHandle>>>> = OnceLock::new();
    INVALIDATORS.get_or_init(|| Mutex::new(Vec::new()))
}

fn register_invalidator(handle: Weak<InvalidateHandle>) {
    let mut guard = invalidators().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|weak| weak.strong_count() > 0);
    guard.push(handle);
}

fn notify(target: RuleSetCacheTarget<'_>) -> usize {
    CACHE_GENERATION.fetch_add(1, Ordering::Relaxed);
    let mut guard = invalidators().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|weak| weak.strong_count() > 0);
    let mut notified = 0;
    for weak in guard.iter() {
        if let Some(handle) = weak.upgrade() {
            handle(target);
            notified += 1;
        }
    }
    notified
}

/// 失效某个策略集名的蓝图缓存（所有输出类型 A 一并清）。
/// 由配置写路径在策略集 upsert / 停用成功后调用。
pub fn invalidate_rule_set_cache(name: &str) -> usize {
    notify(RuleSetCacheTarget::One(name))
}

/// 清空全部策略集蓝图缓存：算子 / 片段改动会影响未知数量的引用者，无法逐名失效。
pub fn invalidate_all_rule_set_caches() -> usize {
    notify(RuleSetCacheTarget::All)
}

/// 策略配置写侧 DAL：校验 + 审计补齐 + upsert + 失效的唯一封装口。
///
/// ⚠️ 不依赖 domain：只调 DAO + pkg 纯函数。上层（system domain 门面、反射技能 DAL）
/// 统一走这里，不再各自调 pkg 的散装 `validate_*`，避免口径漂移。
///
/// 非泛型：写侧只操作三类 PO，不做蓝图组装，不需要输出类型 `A`。
pub struct PolicyDal {
    dao: Arc<dyn PolicyDefDao + Send + Sync>,
}

impl PolicyDal {
    pub fn new(dao: Arc<dyn PolicyDefDao + Send + Sync>) -> Self {
        Self { dao }
    }

    pub async fn list_snapshot(&self, ctx: RequestContext) -> Result<PolicyConfigSnapshot> {
        self.dao.load_snapshot(ctx).await
    }

    pub async fn get_definition(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<Option<PolicyDefinitionPo>> {
        self.dao.get_definition(ctx, name).await
    }

    pub async fn get_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<Option<RuleFragmentPo>> {
        self.dao.get_fragment(ctx, name).await
    }

    pub async fn get_set(&self, ctx: RequestContext, name: &str) -> Result<Option<PolicySetPo>> {
        self.dao.get_set(ctx, name).await
    }

    /// 启动时同步内置策略资产：补缺失；**未手改的系统脚本 / 片段**随版本升级，返回变更条数。
    ///
    /// - 记录不存在：插入；
    /// - 系统写入且从未被编辑（`updated_by IS NULL`）：源码变化时更新；
    /// - 用户 / Agent 改过（`updated_by` 非空）或已停用（`status=0`，`get_*` 不可见）：
    ///   一律保留，绝不覆盖。
    pub async fn seed_builtin(&self, ctx: RequestContext) -> Result<usize> {
        let snapshot = crate::service::dao::policy::seed::builtin_policies();
        let inserted = self.dao.seed_if_absent(ctx.clone(), &snapshot).await?;
        let mut upgraded = 0usize;
        for seed in &snapshot.sets {
            if !is_script(&seed.kind) {
                continue;
            }
            let Some(mut existing) = self.get_set(ctx.clone(), &seed.name).await? else {
                // 不存在（已插入）或已停用：都无需升级。
                continue;
            };
            if !should_upgrade_system_asset(
                existing.created_by.as_deref(),
                existing.updated_by.as_deref(),
                &existing.body,
                &seed.body,
            ) {
                continue;
            }
            existing.body = seed.body.clone();
            existing.output_kind = seed.output_kind.clone();
            existing.required_facts = seed.required_facts.clone();
            existing.domain_tags = seed.domain_tags.clone();
            existing.description = seed.description.clone();
            existing.updated_at = common::constants::utils::current_timestamp_ms();
            self.dao.upsert_set(ctx.clone(), &existing).await?;
            invalidate_rule_set_cache(&existing.name);
            upgraded += 1;
        }
        for seed in &snapshot.fragments {
            if !is_script(&seed.kind) {
                continue;
            }
            let Some(mut existing) = self.get_fragment(ctx.clone(), &seed.name).await? else {
                continue;
            };
            if !should_upgrade_system_asset(
                existing.created_by.as_deref(),
                existing.updated_by.as_deref(),
                &existing.body,
                &seed.body,
            ) {
                continue;
            }
            existing.body = seed.body.clone();
            existing.required_facts = seed.required_facts.clone();
            existing.domain_tags = seed.domain_tags.clone();
            existing.description = seed.description.clone();
            existing.updated_at = common::constants::utils::current_timestamp_ms();
            self.dao.upsert_fragment(ctx.clone(), &existing).await?;
            upgraded += 1;
        }
        if upgraded > 0 {
            invalidate_all_rule_set_caches();
            sys_info!(
                "内置策略脚本 / 片段升级 {:?} 条（仅未手改的系统资产）",
                upgraded
            );
        }
        Ok(inserted + upgraded)
    }

    pub async fn save_definition(
        &self,
        ctx: RequestContext,
        po: &PolicyDefinitionPo,
    ) -> Result<()> {
        validate_name(&po.name, "策略定义")?;
        validate_save_status(po.status, "策略定义")?;
        validate_non_empty(&po.kind, "策略定义 kind")?;
        validate_json(&po.params_json, "算子参数")?;
        let mut po = po.clone();
        self.normalize_definition(&ctx, &mut po).await?;
        self.dao.upsert_definition(ctx, &po).await?;
        // 算子可能被任意片段 / 策略集引用，无法逐名失效
        invalidate_all_rule_set_caches();
        Ok(())
    }

    /// 保存片段（按 name 幂等 upsert）。
    ///
    /// ⚠️ **类型冲突直接拒**：同名记录 `kind` 与本次不同即 `Conflict`，调用方换名字。
    /// 否则 `ON CONFLICT(name)` 会把规则树片段静默改写成脚本（或反之），引用方
    /// 按旧类型解析会得到完全不同的结果 —— 这种错很难从日志里看出来。
    pub async fn save_fragment(&self, ctx: RequestContext, po: &RuleFragmentPo) -> Result<()> {
        validate_name(&po.name, "规则片段")?;
        validate_save_status(po.status, "规则片段")?;
        let mut po = po.clone();
        po.kind = normalize_kind(&po.kind).to_string();
        if let Some(old) = self.dao.find_fragment(ctx.clone(), &po.name).await? {
            let old_kind = normalize_kind(&old.kind);
            if old_kind != po.kind.as_str() {
                return Err(Error::conflict(format!(
                    "片段 {} 已存在且类型为 {}，不能改写成 {}；请换一个名字",
                    po.name, old_kind, po.kind
                )));
            }
        }
        if is_script(&po.kind) {
            // 与上层校验同口径：内容不合法属于请求问题（400），不是服务内部错误。
            ScriptProgram::compile(&po.body).map_err(|e| {
                Error::bad_request(format!("规则片段 {} 脚本编译失败：{e}", po.name))
            })?;
        } else {
            validate_tree_json(&po.body, "规则片段")?;
        }
        self.normalize_fragment(&ctx, &mut po).await?;
        self.dao.upsert_fragment(ctx, &po).await?;
        invalidate_all_rule_set_caches();
        Ok(())
    }

    /// 按 kind 分页查询启用中的片段（列表字段，不含源码）。
    ///
    /// 分页在 DAO SQL 里做（`LIMIT/OFFSET` + `COUNT`），不再「全量快照 + 内存切片」。
    pub async fn query_fragments(
        &self,
        ctx: RequestContext,
        kind: &str,
        keyword: Option<&str>,
        pagination: PaginationParams,
    ) -> Result<PagedResult<PolicyFragmentRow>> {
        self.dao
            .query_fragments(ctx, normalize_kind(kind), keyword, pagination)
            .await
    }

    pub async fn save_set(&self, ctx: RequestContext, po: &PolicySetPo) -> Result<()> {
        validate_name(&po.name, "策略集")?;
        validate_save_status(po.status, "策略集")?;
        let mut po = po.clone();
        po.kind = normalize_kind(&po.kind).to_string();
        if is_script(&po.kind) {
            // 脚本资产的合法性 = 能编译；不是 JSON 规则树，不能走 validate_tree_json。
            // 带片段模块校验：脚本可以 `ns::fn()` 引用已启用的片段。
            ScriptProgram::compile_with_shared(&po.body, &script_registry::shared_modules())
                .map_err(|e| Error::bad_request(format!("策略集 {} 脚本编译失败：{e}", po.name)))?;
        } else {
            validate_tree_json(&po.body, "策略集")?;
        }
        self.normalize_set(&ctx, &mut po).await?;
        self.dao.upsert_set(ctx, &po).await?;
        invalidate_rule_set_cache(&po.name);
        Ok(())
    }

    pub async fn disable_definition(&self, ctx: RequestContext, name: &str) -> Result<bool> {
        validate_name(name, "策略定义")?;
        let by = ctx.user_id.clone();
        let changed = self
            .dao
            .disable_definition(ctx, name, by.as_deref())
            .await?;
        if changed {
            invalidate_all_rule_set_caches();
        }
        Ok(changed)
    }

    pub async fn disable_fragment(&self, ctx: RequestContext, name: &str) -> Result<bool> {
        validate_name(name, "规则片段")?;
        let by = ctx.user_id.clone();
        let changed = self.dao.disable_fragment(ctx, name, by.as_deref()).await?;
        if changed {
            invalidate_all_rule_set_caches();
        }
        Ok(changed)
    }

    pub async fn disable_set(&self, ctx: RequestContext, name: &str) -> Result<bool> {
        validate_name(name, "策略集")?;
        let by = ctx.user_id.clone();
        let changed = self.dao.disable_set(ctx, name, by.as_deref()).await?;
        if changed {
            invalidate_rule_set_cache(name);
        }
        Ok(changed)
    }

    // ---- 审计兜底：按 name 查旧记录保留主键/创建信息，再补缺失字段 ----

    async fn normalize_definition(
        &self,
        ctx: &RequestContext,
        po: &mut PolicyDefinitionPo,
    ) -> Result<()> {
        if let Some(old) = self.dao.get_definition(ctx.clone(), &po.name).await? {
            po.id = old.id;
            po.created_at = old.created_at;
            po.created_by = old.created_by;
        }
        fill_audit(
            &mut po.id,
            &mut po.created_at,
            &mut po.created_by,
            &mut po.updated_at,
            &mut po.updated_by,
            ctx,
        );
        Ok(())
    }

    async fn normalize_fragment(
        &self,
        ctx: &RequestContext,
        po: &mut RuleFragmentPo,
    ) -> Result<()> {
        // 用 find_fragment（含停用）：重新保存已停用片段时不能把它当新记录，
        // 否则 created_at / created_by 被重置，审计链断掉。
        if let Some(old) = self.dao.find_fragment(ctx.clone(), &po.name).await? {
            po.id = old.id;
            po.created_at = old.created_at;
            po.created_by = old.created_by;
        }
        fill_audit(
            &mut po.id,
            &mut po.created_at,
            &mut po.created_by,
            &mut po.updated_at,
            &mut po.updated_by,
            ctx,
        );
        Ok(())
    }

    async fn normalize_set(&self, ctx: &RequestContext, po: &mut PolicySetPo) -> Result<()> {
        if let Some(old) = self.dao.get_set(ctx.clone(), &po.name).await? {
            po.id = old.id;
            po.created_at = old.created_at;
            po.created_by = old.created_by;
        }
        fill_audit(
            &mut po.id,
            &mut po.created_at,
            &mut po.created_by,
            &mut po.updated_at,
            &mut po.updated_by,
            ctx,
        );
        Ok(())
    }
}

/// 策略集 DAL（按输出类型 A 泛型）。调用方持有实例。
pub struct RuleSetDal<A: RuleOutput> {
    dao: Arc<dyn PolicyDefDao + Send + Sync>,
    cache: Arc<TtlCache<String, Arc<RuleSet<A>>>>,
    /// 仅用于保活注册到全局表的失效闭包，无业务语义
    _invalidator: Arc<InvalidateHandle>,
}

impl<A: RuleOutput> RuleSetDal<A> {
    pub fn new(dao: Arc<dyn PolicyDefDao + Send + Sync>) -> Self {
        let cache = Arc::new(TtlCache::new(
            "dal.rule_sets",
            Duration::from_secs(CACHE_TTL_SECS),
        ));
        let weak_cache = Arc::downgrade(&cache);
        let invalidator: Arc<InvalidateHandle> = Arc::new(move |target: RuleSetCacheTarget<'_>| {
            if let Some(cache) = weak_cache.upgrade() {
                match target {
                    RuleSetCacheTarget::One(name) => {
                        cache.invalidate(&name.to_string());
                    }
                    RuleSetCacheTarget::All => {
                        cache.clear();
                    }
                }
            }
        });
        register_invalidator(Arc::downgrade(&invalidator));
        Self {
            dao,
            cache,
            _invalidator: invalidator,
        }
    }

    /// 按名取策略集蓝图：缓存未命中才查库 + 展开。
    pub async fn get(&self, ctx: RequestContext, name: &str) -> Result<Option<Arc<RuleSet<A>>>> {
        if let Some(hit) = self.cache.get(&name.to_string()) {
            return Ok(Some(hit));
        }
        let epoch = generation();
        let snapshot = self.dao.load_snapshot(ctx).await?;
        if let Some(po) = snapshot.sets.iter().find(|po| po.name == name)
            && is_script(&po.kind)
        {
            return Err(Error::internal(format!(
                "策略集 {name} 的 kind 是 {}，不是规则树，不能用 RuleSetDal 装载",
                po.kind
            )));
        }
        let config = to_config_snapshot(&snapshot)?;
        let behavior = expand::<A>(name, &config)
            .map_err(|e| Error::internal(format!("策略集 {name} 展开失败：{e}")))?;
        // PO version 原样带进蓝图，供执行统计归因（不改裁决语义）
        let version = snapshot
            .sets
            .iter()
            .find(|po| po.name == name)
            .map(|po| po.version)
            .unwrap_or(0);
        let rule_set = Arc::new(RuleSet::new(behavior).with_version(version));
        // 查库期间发生过失效 → 这份快照可能已过期，只返回给本次调用，不写回缓存
        if generation() == epoch {
            self.cache.insert(name.to_string(), Arc::clone(&rule_set));
        }
        Ok(Some(rule_set))
    }

    /// 一次读快照，展开全部旧规则集（`RuleSetDal` 兼容路径；脚本化后生产不再使用）。
    ///
    /// 只返回能正常展开的策略集；单个坏配置不拖垮整批——缺哪套由调用方处理，
    /// 框架不做隐式兜底。保留它只为 `ruleset_dal_rejects_script_assets` 这类
    /// 兼容性回归测试，新逻辑不要再接这条链路。
    pub async fn list_all(&self, ctx: RequestContext) -> Result<Vec<(String, Arc<RuleSet<A>>)>> {
        let epoch = generation();
        let snapshot = self.dao.load_snapshot(ctx).await?;
        let config = to_config_snapshot(&snapshot)?;
        let mut loaded = Vec::with_capacity(snapshot.sets.len());
        for po in snapshot.sets.iter().filter(|po| !is_script(&po.kind)) {
            let Ok(behavior) = expand::<A>(&po.name, &config) else {
                continue;
            };
            let rule_set = Arc::new(RuleSet::new(behavior).with_version(po.version));
            if generation() == epoch {
                self.cache.insert(po.name.clone(), Arc::clone(&rule_set));
            }
            loaded.push((po.name.clone(), rule_set));
        }
        Ok(loaded)
    }

    /// 清空全部蓝图缓存（含所有持有者的实例），让下一次取用重新装载
    pub async fn reload(&self, ctx: RequestContext) -> Result<()> {
        let _ = ctx;
        invalidate_all_rule_set_caches();
        Ok(())
    }

    /// 主动失效单个策略集（同时推进代际，防止并发读把旧快照写回）
    pub fn invalidate(&self, name: &str) {
        CACHE_GENERATION.fetch_add(1, Ordering::Relaxed);
        self.cache.invalidate(&name.to_string());
    }
}

/// PO → pkg 的中立配置快照；同时解释算子的 `kind + params_json`。
fn to_config_snapshot(snapshot: &PolicyConfigSnapshot) -> Result<ConfigSnapshot> {
    let mut definitions = Vec::new();
    for po in &snapshot.definitions {
        let check = interpret_operator(po)?;
        definitions.push(DefinitionConfig {
            name: po.name.clone(),
            check,
        });
    }
    let fragments = snapshot
        .fragments
        .iter()
        .filter(|po| !is_script(&po.kind))
        .map(|po| TreeConfig {
            name: po.name.clone(),
            body: po.body.clone(),
        })
        .collect();
    let sets = snapshot
        .sets
        .iter()
        .filter(|po| !is_script(&po.kind))
        .map(|po| TreeConfig {
            name: po.name.clone(),
            body: po.body.clone(),
        })
        .collect();
    Ok(ConfigSnapshot {
        definitions,
        fragments,
        sets,
    })
}

/// 算子的 kind + params_json → CheckSpec。
///
/// 内置的通用比较算子（threshold/eq/gte/lt/in）在这里解释；
/// 未知 kind 不报错——保守降级成 `Bool` 读同名 key，交给上层注册新算子。
fn interpret_operator(po: &PolicyDefinitionPo) -> Result<CheckSpec> {
    let params: serde_json::Value = serde_json::from_str(&po.params_json)
        .map_err(|e| Error::internal(format!("算子 {} 参数非法：{e}", po.name)))?;
    let fact = params
        .get("metric")
        .and_then(|v| v.as_str())
        .unwrap_or(&po.name)
        .to_string();

    let op = match po.kind.as_str() {
        "threshold" | "gte" => Comparison::Gte(
            params
                .get("value")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        ),
        "lt" => Comparison::Lt(
            params
                .get("value")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        ),
        "eq" | "field_equals" => Comparison::Eq(
            params
                .get("value")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        ),
        "in" => Comparison::In(
            params
                .get("values")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default(),
        ),
        _ => Comparison::Bool,
    };
    Ok(CheckSpec::Condition(Condition { fact, op }))
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
