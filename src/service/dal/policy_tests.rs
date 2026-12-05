//! 验证内置 seed 快照经 DAL 转换 + pkg loader 展开后得到完整可执行树。

use super::*;
use crate::models::policy::{PolicyDefinitionPo, PolicySetPo, RuleFragmentPo};
use crate::pkg::policy::rule_set::loader::collect_reads;
use crate::pkg::request_context_test_support::new_test_ctx;
use crate::service::dao::policy::seed::builtin_policies;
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

fn config_from_builtin() -> ConfigSnapshot {
    to_config_snapshot(&builtin_policies()).expect("内置 seed 转换不应失败")
}

#[test]
fn builtin_seed_expands_to_full_tree() {
    let config = config_from_builtin();
    let behavior =
        expand::<TestAction>("think_exit", &config).expect("内置 seed 的 Ref 应全部可解析、无循环");
    // 根树是 Select，8 个分支（4 个来自 fragment Ref + 4 个内联）
    let bonsai_bt::Behavior::Select(branches) = behavior else {
        panic!("think_exit 根树应为 Select");
    };
    assert_eq!(branches.len(), 8, "应有 8 个退出策略分支");
}

#[test]
fn builtin_seed_reads_include_guarded_fact_keys() {
    let config = config_from_builtin();
    let behavior = expand::<TestAction>("think_exit", &config).expect("展开应成功");
    let reads = collect_reads(&behavior);
    // 阈值守卫的两个 key（cfg.* 与事实 key）都应被扫描到，缺一会导致配置漂移诊断失真
    for key in [
        "user_cancel",
        "output_kind",
        "cfg.context_overflow",
        "context_tokens",
        "cfg.timeout_secs",
        "elapsed_secs",
        "cfg.token_budget",
        "total_tokens",
        "cfg.llm_error_budget",
        "llm_consecutive_errors",
        "max_rounds",
    ] {
        assert!(reads.contains(&key.to_string()), "读取留痕应包含 {key}");
    }
}

#[test]
fn builtin_seed_final_answer_definition_is_eq_operator() {
    let config = config_from_builtin();
    let def = config
        .definitions
        .iter()
        .find(|d| d.name == "builtin.final_answer")
        .expect("final_answer 算子应存在");
    // eq + {"value":"final"} 应被解释成 Eq("final")（而非降级成 Bool）
    assert_eq!(
        def.check,
        CheckSpec::Condition(Condition {
            fact: "output_kind".to_string(),
            op: Comparison::Eq(serde_json::json!("final")),
        })
    );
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
    manager.seed_builtin(ctx.clone()).await?;

    let dao = counting_dao(base, true);
    let dal = RuleSetDal::<TestAction>::new(dao.clone());
    // 首次装载期间发生失效 → 返回的蓝图可用，但不能写回缓存
    let first = dal.get(ctx.clone(), "think_exit").await?.unwrap();
    assert_eq!(first.version(), 1);
    assert_eq!(dao.reads.load(Ordering::Relaxed), 1);

    // 写侧更新策略集后，第二次取用必须重新查库，而不是命中第一次的旧蓝图
    let mut po = manager.get_set(ctx.clone(), "think_exit").await?.unwrap();
    po.description = "用户改过".into();
    manager.save_set(ctx.clone(), &po).await?;

    let second = dal.get(ctx, "think_exit").await?.unwrap();
    assert_eq!(second.version(), 2, "失效期间装载的旧快照不得污染缓存");
    assert_eq!(dao.reads.load(Ordering::Relaxed), 2);
    Ok(())
}

#[sqlx::test]
async fn operator_save_clears_all_cached_blueprints(pool: SqlitePool) -> Result<()> {
    let base = crate::service::dao::policy::sqlite::new();
    let ctx = new_test_ctx("system", pool);
    let manager = PolicyDal::new(Arc::clone(&base));
    manager.seed_builtin(ctx.clone()).await?;

    let dao = counting_dao(base, false);
    let dal = RuleSetDal::<TestAction>::new(dao.clone());
    dal.get(ctx.clone(), "think_exit").await?.unwrap();
    assert_eq!(dao.reads.load(Ordering::Relaxed), 1);

    // 算子改动无法逐名定位引用者 → 全清
    let mut op = manager
        .get_definition(ctx.clone(), "builtin.final_answer")
        .await?
        .unwrap();
    op.description = "改过的算子".into();
    manager.save_definition(ctx.clone(), &op).await?;

    dal.get(ctx, "think_exit").await?.unwrap();
    assert_eq!(dao.reads.load(Ordering::Relaxed), 2, "算子写入后应全清缓存");
    Ok(())
}
