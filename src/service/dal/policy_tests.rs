//! 验证策略集 DAL 的缓存失效、软删与配置装载。

use super::*;
use crate::models::policy::{PolicyDefinitionPo, PolicySetPo, RuleFragmentPo};
use crate::pkg::request_context_test_support::new_test_ctx;
use crate::service::dao::policy::{PolicyConfigSnapshot, PolicyDefDao};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum TestAction {
    UserCancel,
    FinalAnswer,
    ContextOverflow,
    MaxRounds,
    Timeout,
    NoProgress,
    TokenBudget,
    LlmErrorBudget,
}

fn sample_set(name: &str) -> PolicySetPo {
    PolicySetPo {
        name: name.to_string(),
        body: r#"{"Select":[{"Act":"UserCancel"}]}"#.to_string(),
        output_kind: "ids".to_string(),
        version: 1,
        status: 1,
        ..Default::default()
    }
}

/// 包装真实 DAO：统计 load_snapshot 次数，并在首次装载时模拟「并发写侧失效」。
struct CountingDao {
    inner: Arc<dyn PolicyDefDao + Send + Sync>,
    reads: AtomicUsize,
    invalidate_once: AtomicBool,
    /// 是否模拟「装载期间写侧失效」（只在竞态测试里打开）
    fire: bool,
}

#[async_trait]
impl PolicyDefDao for CountingDao {
    async fn upsert_definition(&self, ctx: RequestContext, po: &PolicyDefinitionPo) -> Result<()> {
        self.inner.upsert_definition(ctx, po).await
    }
    async fn get_definition(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<Option<PolicyDefinitionPo>> {
        self.inner.get_definition(ctx, name).await
    }
    async fn disable_definition(
        &self,
        ctx: RequestContext,
        name: &str,
        updated_by: Option<&str>,
    ) -> Result<bool> {
        self.inner.disable_definition(ctx, name, updated_by).await
    }
    async fn upsert_fragment(&self, ctx: RequestContext, po: &RuleFragmentPo) -> Result<()> {
        self.inner.upsert_fragment(ctx, po).await
    }
    async fn get_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<Option<RuleFragmentPo>> {
        self.inner.get_fragment(ctx, name).await
    }

    async fn find_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
    ) -> Result<Option<RuleFragmentPo>> {
        self.inner.find_fragment(ctx, name).await
    }

    async fn query_fragments(
        &self,
        ctx: RequestContext,
        kind: &str,
        keyword: Option<&str>,
        pagination: common::api::PaginationParams,
    ) -> Result<common::api::PagedResult<crate::service::dao::policy::PolicyFragmentRow>> {
        self.inner
            .query_fragments(ctx, kind, keyword, pagination)
            .await
    }
    async fn disable_fragment(
        &self,
        ctx: RequestContext,
        name: &str,
        updated_by: Option<&str>,
    ) -> Result<bool> {
        self.inner.disable_fragment(ctx, name, updated_by).await
    }
    async fn upsert_set(&self, ctx: RequestContext, po: &PolicySetPo) -> Result<()> {
        self.inner.upsert_set(ctx, po).await
    }
    async fn get_set(&self, ctx: RequestContext, name: &str) -> Result<Option<PolicySetPo>> {
        self.inner.get_set(ctx, name).await
    }
    async fn disable_set(
        &self,
        ctx: RequestContext,
        name: &str,
        updated_by: Option<&str>,
    ) -> Result<bool> {
        self.inner.disable_set(ctx, name, updated_by).await
    }
    async fn load_snapshot(&self, ctx: RequestContext) -> Result<PolicyConfigSnapshot> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let snapshot = self.inner.load_snapshot(ctx).await?;
        if self.fire && !self.invalidate_once.swap(true, Ordering::SeqCst) {
            invalidate_all_rule_set_caches();
        }
        Ok(snapshot)
    }
    async fn seed_if_absent(
        &self,
        ctx: RequestContext,
        snapshot: &PolicyConfigSnapshot,
    ) -> Result<usize> {
        self.inner.seed_if_absent(ctx, snapshot).await
    }
}

fn counting_dao(inner: Arc<dyn PolicyDefDao + Send + Sync>, fire: bool) -> Arc<CountingDao> {
    Arc::new(CountingDao {
        inner,
        reads: AtomicUsize::new(0),
        invalidate_once: AtomicBool::new(false),
        fire,
    })
}

#[sqlx::test]
async fn stale_snapshot_is_not_cached_after_concurrent_invalidation(
    pool: SqlitePool,
) -> Result<()> {
    let base = crate::service::dao::policy::sqlite::new();
    let ctx = new_test_ctx("system", pool);
    let manager = PolicyDal::new(Arc::clone(&base));
    manager
        .save_set(ctx.clone(), &sample_set("cache_test"))
        .await?;

    let dao = counting_dao(base, true);
    let dal = RuleSetDal::<TestAction>::new(dao.clone());
    // 首次装载期间发生失效 → 返回的蓝图可用，但不能写回缓存
    let first = dal.get(ctx.clone(), "cache_test").await?.unwrap();
    assert_eq!(first.version(), 1);
    assert_eq!(dao.reads.load(Ordering::Relaxed), 1);

    // 写侧更新策略集后，第二次取用必须重新查库，而不是命中第一次的旧蓝图
    let mut po = manager.get_set(ctx.clone(), "cache_test").await?.unwrap();
    po.description = "用户改过".into();
    manager.save_set(ctx.clone(), &po).await?;

    let second = dal.get(ctx, "cache_test").await?.unwrap();
    assert_eq!(second.version(), 2, "失效期间装载的旧快照不得污染缓存");
    assert_eq!(dao.reads.load(Ordering::Relaxed), 2);
    Ok(())
}

#[sqlx::test]
async fn operator_save_clears_all_cached_blueprints(pool: SqlitePool) -> Result<()> {
    let base = crate::service::dao::policy::sqlite::new();
    let ctx = new_test_ctx("system", pool);
    let manager = PolicyDal::new(Arc::clone(&base));
    let definition = PolicyDefinitionPo {
        name: "custom.final".into(),
        kind: "eq".into(),
        params_json: r#"{"metric":"output_kind","value":"final"}"#.into(),
        required_facts: "[]".into(),
        domain_tags: r#"["runtime"]"#.into(),
        description: "自定义完成判断".into(),
        version: 1,
        status: 1,
        ..Default::default()
    };
    manager.save_definition(ctx.clone(), &definition).await?;
    manager
        .save_set(ctx.clone(), &sample_set("cache_test"))
        .await?;

    let dao = counting_dao(base, false);
    let dal = RuleSetDal::<TestAction>::new(dao.clone());
    dal.get(ctx.clone(), "cache_test").await?.unwrap();
    assert_eq!(dao.reads.load(Ordering::Relaxed), 1);

    // 算子改动无法逐名定位引用者 → 全清
    let mut op = manager
        .get_definition(ctx.clone(), "custom.final")
        .await?
        .unwrap();
    op.description = "改过的算子".into();
    manager.save_definition(ctx.clone(), &op).await?;

    dal.get(ctx, "cache_test").await?.unwrap();
    assert_eq!(dao.reads.load(Ordering::Relaxed), 2, "算子写入后应全清缓存");
    Ok(())
}

// ==================== 脚本资产 ====================

#[sqlx::test]
async fn seed_builtin_is_insert_only_and_keeps_manual_edits(pool: SqlitePool) -> Result<()> {
    let ctx = new_test_ctx("system", pool);
    let manager = PolicyDal::new(crate::service::dao::policy::sqlite::new());
    let snapshot = crate::service::dao::policy::seed::builtin_policies();

    assert_eq!(
        manager.seed_builtin(ctx.clone()).await?,
        snapshot.sets.len() + snapshot.fragments.len(),
        "首次 seed 插入全部内置脚本与基础库片段"
    );
    assert_eq!(
        manager.seed_builtin(ctx.clone()).await?,
        0,
        "重复启动不覆盖"
    );

    let mut po = manager
        .get_set(ctx.clone(), "builtin.think_exit.script")
        .await?
        .unwrap();
    assert_eq!(po.kind, "script", "seed 的退出脚本必须是脚本资产");
    assert!(po.body.contains("fn evaluate"), "body 应存脚本源码");

    // 内置片段同样入表，且是可直接 `ns::fn()` 调用的脚本片段
    let grid = manager
        .get_fragment(ctx.clone(), "builtin_grid")
        .await?
        .expect("基础库片段应按 seed 写入");
    assert_eq!(grid.kind, "script");
    assert!(grid.description.contains("关键词"), "说明要能当检索面");

    // 用户 / Agent 手改脚本：DB 是源头，seed 不得覆盖
    po.body = r#"fn evaluate(m) { "user_cancel" }"#.to_string();
    manager.save_set(ctx.clone(), &po).await?;
    assert_eq!(manager.seed_builtin(ctx.clone()).await?, 0);
    let stored = manager
        .get_set(ctx.clone(), "builtin.think_exit.script")
        .await?
        .unwrap();
    assert_eq!(stored.body, r#"fn evaluate(m) { "user_cancel" }"#);

    // 片段同理：手改后不再随版本升级
    let mut edited = grid;
    edited.body = "fn tokens(t, sep) { [t] }".to_string();
    manager.save_fragment(ctx.clone(), &edited).await?;
    assert_eq!(manager.seed_builtin(ctx.clone()).await?, 0);
    assert_eq!(
        manager
            .get_fragment(ctx.clone(), "builtin_grid")
            .await?
            .unwrap()
            .body,
        "fn tokens(t, sep) { [t] }"
    );

    // 停用后 seed 也不会复活（INSERT OR IGNORE 按 name 判重）
    assert!(
        manager
            .disable_set(ctx.clone(), "builtin.think_exit.script")
            .await?
    );
    assert_eq!(manager.seed_builtin(ctx.clone()).await?, 0);
    assert!(
        manager
            .get_set(ctx, "builtin.think_exit.script")
            .await?
            .is_none()
    );
    Ok(())
}

#[sqlx::test]
async fn seed_uses_new_script_id_and_keeps_legacy_ruleset(pool: SqlitePool) -> Result<()> {
    let ctx = new_test_ctx("system", pool);
    let manager = PolicyDal::new(crate::service::dao::policy::sqlite::new());

    // 模拟存量库：老 seed 已经把规则集写进 name='think_exit'
    let mut legacy = sample_set("think_exit");
    legacy.body = r#"{"Select":[{"Act":"UserCancel"}]}"#.into();
    manager.save_set(ctx.clone(), &legacy).await?;

    // 新 seed 必须能插入独立脚本 ID，而不是被老规则集行挡住
    let snapshot = crate::service::dao::policy::seed::builtin_policies();
    assert_eq!(
        manager.seed_builtin(ctx.clone()).await?,
        snapshot.sets.len() + snapshot.fragments.len()
    );
    let script = manager
        .get_set(ctx.clone(), "builtin.think_exit.script")
        .await?
        .expect("脚本资产应按新 ID 写入");
    assert_eq!(script.kind, "script");

    let old = manager.get_set(ctx, "think_exit").await?.unwrap();
    assert_eq!(old.kind, "ruleset", "旧规则集行必须原样保留");
    assert_eq!(old.body, legacy.body);
    Ok(())
}

#[sqlx::test]
async fn seed_upgrades_untouched_system_script(pool: SqlitePool) -> Result<()> {
    let ctx = new_test_ctx("system", pool);
    let base = crate::service::dao::policy::sqlite::new();
    let manager = PolicyDal::new(Arc::clone(&base));
    let mut stale = sample_set(crate::pkg::policy::builtin_scripts::SHELL_POLICY_SCRIPT_NAME);
    stale.id = "stale-system-shell".into();
    stale.kind = "script".into();
    stale.body = r#"fn evaluate(f) { #{ action: "none" } }"#.into();
    stale.created_by = Some("system".into());
    stale.updated_by = None;
    base.upsert_set(ctx.clone(), &stale).await?;

    assert!(
        manager.seed_builtin(ctx.clone()).await? >= 1,
        "未手改的系统脚本应随 seed 升级"
    );
    let stored = manager
        .get_set(
            ctx,
            crate::pkg::policy::builtin_scripts::SHELL_POLICY_SCRIPT_NAME,
        )
        .await?
        .unwrap();
    assert_eq!(
        stored.body,
        crate::pkg::policy::builtin_scripts::SHELL_POLICY_SCRIPT
    );
    Ok(())
}

#[sqlx::test]
async fn seed_upgrades_untouched_system_fragment(pool: SqlitePool) -> Result<()> {
    let ctx = new_test_ctx("system", pool);
    let base = crate::service::dao::policy::sqlite::new();
    let manager = PolicyDal::new(Arc::clone(&base));
    let stale = RuleFragmentPo {
        id: "stale-system-grid".into(),
        name: "builtin_grid".into(),
        kind: "script".into(),
        body: "fn clamp(v, lo, hi) { lo }".into(),
        description: "旧版基础库".into(),
        domain_tags: r#"["shared"]"#.into(),
        version: 1,
        status: 1,
        created_by: Some("system".into()),
        updated_by: None,
        ..Default::default()
    };
    base.upsert_fragment(ctx.clone(), &stale).await?;

    assert!(
        manager.seed_builtin(ctx.clone()).await? >= 1,
        "未手改的系统片段应随 seed 升级"
    );
    let stored = manager
        .get_fragment(ctx, "builtin_grid")
        .await?
        .expect("片段仍在");
    assert!(
        stored.body.contains("fn neighbors4"),
        "应升级为最新基础库正文：{}",
        stored.body
    );
    Ok(())
}

#[sqlx::test]
async fn seed_keeps_user_edited_system_script(pool: SqlitePool) -> Result<()> {
    let ctx = new_test_ctx("system", pool);
    let base = crate::service::dao::policy::sqlite::new();
    let manager = PolicyDal::new(Arc::clone(&base));
    let edited = r#"fn evaluate(f) { #{ action: "none" } }"#;
    let mut stale = sample_set(crate::pkg::policy::builtin_scripts::SHELL_POLICY_SCRIPT_NAME);
    stale.id = "edited-system-shell".into();
    stale.kind = "script".into();
    stale.body = edited.into();
    stale.created_by = Some("system".into());
    stale.updated_by = Some("user-1".into());
    base.upsert_set(ctx.clone(), &stale).await?;

    manager.seed_builtin(ctx.clone()).await?;
    let stored = manager
        .get_set(
            ctx,
            crate::pkg::policy::builtin_scripts::SHELL_POLICY_SCRIPT_NAME,
        )
        .await?
        .unwrap();
    assert_eq!(stored.body, edited, "用户手改必须保留");
    Ok(())
}

#[sqlx::test]
async fn ruleset_dal_rejects_script_assets(pool: SqlitePool) -> Result<()> {
    let base = crate::service::dao::policy::sqlite::new();
    let ctx = new_test_ctx("system", pool);
    PolicyDal::new(Arc::clone(&base))
        .seed_builtin(ctx.clone())
        .await?;

    let dal = RuleSetDal::<TestAction>::new(base);
    assert!(
        dal.get(ctx.clone(), "builtin.think_exit.script")
            .await
            .is_err(),
        "脚本资产不能被 RuleSetDal 当规则树装载"
    );
    let loaded = dal.list_all(ctx).await?;
    assert!(
        loaded
            .iter()
            .all(|(name, _)| name != "builtin.think_exit.script"),
        "批量装载应跳过脚本资产"
    );
    Ok(())
}

#[sqlx::test]
async fn script_set_requires_compilable_source(pool: SqlitePool) -> Result<()> {
    let ctx = new_test_ctx("system", pool);
    let manager = PolicyDal::new(crate::service::dao::policy::sqlite::new());

    let mut po = sample_set("bad_script");
    po.kind = "script".into();
    po.body = "fn evaluate(m) { (((".into();
    assert!(
        manager.save_set(ctx.clone(), &po).await.is_err(),
        "编译失败必须拒绝"
    );

    po.body = r#"fn evaluate(m) { "timeout" }"#.into();
    manager.save_set(ctx.clone(), &po).await?;
    let stored = manager.get_set(ctx, "bad_script").await?.unwrap();
    assert_eq!(stored.kind, "script");
    assert_eq!(stored.body, r#"fn evaluate(m) { "timeout" }"#);
    Ok(())
}
