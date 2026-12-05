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
use crate::service::dao::policy::seed::builtin_policies;
use crate::service::dao::policy::{PolicyConfigSnapshot, PolicyDefDao};
use common::error::{Error, Result};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

const CACHE_TTL_SECS: u64 = 300;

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

    pub async fn save_fragment(&self, ctx: RequestContext, po: &RuleFragmentPo) -> Result<()> {
        validate_name(&po.name, "规则片段")?;
        validate_save_status(po.status, "规则片段")?;
        validate_tree_json(&po.tree_json, "规则片段")?;
        let mut po = po.clone();
        self.normalize_fragment(&ctx, &mut po).await?;
        self.dao.upsert_fragment(ctx, &po).await?;
        invalidate_all_rule_set_caches();
        Ok(())
    }

    pub async fn save_set(&self, ctx: RequestContext, po: &PolicySetPo) -> Result<()> {
        validate_name(&po.name, "策略集")?;
        validate_save_status(po.status, "策略集")?;
        validate_tree_json(&po.tree_json, "策略集")?;
        let mut po = po.clone();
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

    /// 启动同步内置策略：只补缺失、不覆盖用户手改（DAO 层 INSERT OR IGNORE）。
    pub async fn seed_builtin(&self, ctx: RequestContext) -> Result<usize> {
        let inserted = self.dao.seed_if_absent(ctx, &builtin_policies()).await?;
        if inserted > 0 {
            invalidate_all_rule_set_caches();
        }
        Ok(inserted)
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
        if let Some(old) = self.dao.get_fragment(ctx.clone(), &po.name).await? {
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
        .map(|po| TreeConfig {
            name: po.name.clone(),
            tree_json: po.tree_json.clone(),
        })
        .collect();
    let sets = snapshot
        .sets
        .iter()
        .map(|po| TreeConfig {
            name: po.name.clone(),
            tree_json: po.tree_json.clone(),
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
