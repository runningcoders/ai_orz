use super::*;
use crate::pkg::policy::config_validate::{
    validate_json, validate_name, validate_save_status, validate_tree_json,
};
use crate::pkg::request_context_test_support::new_test_ctx;
use crate::service::dal::policy::{PolicyDal, RuleSetDal};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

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

fn ctx(pool: SqlitePool) -> RequestContext {
    new_test_ctx("system", pool)
}

#[test]
fn validates_name_status_and_tree_shape() {
    assert!(validate_name(" spaced", "策略集").is_err());
    assert!(validate_name("", "策略集").is_err());
    assert!(validate_name(&"x".repeat(129), "策略集").is_err());
    assert!(validate_name(&"x".repeat(128), "策略集").is_ok());
    assert!(validate_name("ok", "策略集").is_ok());
    assert!(
        validate_save_status(0, "策略集").is_err(),
        "停用必须走 disable_*"
    );
    assert!(validate_save_status(2, "策略集").is_err());
    assert!(validate_save_status(1, "策略集").is_ok());
    assert!(validate_json("not json", "参数").is_err());
    assert!(validate_tree_json("[]", "策略集").is_err());
    assert!(validate_tree_json(r#"{"Select":[]}"#, "策略集").is_ok());
}

#[sqlx::test]
async fn save_and_disable_set_roundtrip(pool: SqlitePool) -> Result<()> {
    let manager = new(PolicyDal::new(crate::service::dao::policy::sqlite::new()));
    let c = ctx(pool);
    // 只给业务字段，审计字段全空：domain 应兜底生成 id / 时间戳 / 操作者
    let mut po = PolicySetPo {
        name: "custom_exit".into(),
        tree_json: r#"{"Action":{"Act":"UserCancel"}}"#.into(),
        output_kind: "ids".into(),
        version: 1,
        status: 1,
        ..Default::default()
    };

    manager.save_set(c.clone(), &po).await?;
    let stored = manager
        .get_set(c.clone(), "custom_exit")
        .await?
        .expect("保存后应能按名取回");
    assert_eq!(stored.tree_json, po.tree_json);
    assert!(!stored.id.is_empty(), "domain 应为新记录生成 id");
    assert!(stored.created_at > 0 && stored.updated_at > 0);
    assert_eq!(stored.created_by.as_deref(), Some("system"));

    // 再次保存走 upsert：version 由 DAO 自增，调用方传什么都不覆盖
    po.version = 99;
    manager.save_set(c.clone(), &po).await?;
    let stored = manager.get_set(c.clone(), "custom_exit").await?.unwrap();
    assert_eq!(stored.version, 2, "DAO 应自行 bump version");

    assert!(manager.disable_set(c.clone(), "custom_exit").await?);
    assert!(
        manager.get_set(c.clone(), "custom_exit").await?.is_none(),
        "软删后按名读取（status=1）应不可见"
    );
    assert!(
        !manager.disable_set(c, "custom_exit").await?,
        "重复停用幂等"
    );
    Ok(())
}

#[sqlx::test]
async fn seed_builtin_preserves_manual_edit(pool: SqlitePool) -> Result<()> {
    let manager = new(PolicyDal::new(crate::service::dao::policy::sqlite::new()));
    let c = ctx(pool);
    assert_eq!(manager.seed_builtin(c.clone()).await?, 7);

    let mut set = manager.get_set(c.clone(), "think_exit").await?.unwrap();
    set.tree_json = r#"{"Action":{"Act":"UserCancel"}}"#.into();
    manager.save_set(c.clone(), &set).await?;

    assert_eq!(
        manager.seed_builtin(c.clone()).await?,
        0,
        "重复 seed 不应插入"
    );
    let stored = manager.get_set(c, "think_exit").await?.unwrap();
    assert_eq!(stored.tree_json, set.tree_json, "用户手改不得被 seed 覆盖");
    Ok(())
}

#[sqlx::test]
async fn saving_set_invalidates_cached_blueprint(pool: SqlitePool) -> Result<()> {
    let dao = crate::service::dao::policy::sqlite::new();
    let manager = new(PolicyDal::new(Arc::clone(&dao)));
    let c = ctx(pool);
    manager.seed_builtin(c.clone()).await?;

    let dal = RuleSetDal::<TestAction>::new(dao);
    let before = dal
        .get(c.clone(), "think_exit")
        .await?
        .expect("seed 应注册 think_exit");
    assert_eq!(before.version(), 1);

    // 同一 DAL 实例内：写入后不失效的话这里会命中旧蓝图
    let mut po = manager.get_set(c.clone(), "think_exit").await?.unwrap();
    po.description = "用户改过".into();
    manager.save_set(c.clone(), &po).await?;

    let after = dal.get(c, "think_exit").await?.unwrap();
    assert_eq!(
        after.version(),
        before.version() + 1,
        "domain 写后必须让蓝图缓存立即过期"
    );
    Ok(())
}

#[sqlx::test]
async fn disabled_set_is_not_revived_by_seed_and_dal_errors(pool: SqlitePool) -> Result<()> {
    let dao = crate::service::dao::policy::sqlite::new();
    let manager = new(PolicyDal::new(Arc::clone(&dao)));
    let c = ctx(pool);
    manager.seed_builtin(c.clone()).await?;
    assert!(manager.disable_set(c.clone(), "think_exit").await?);

    assert_eq!(
        manager.seed_builtin(c.clone()).await?,
        0,
        "seed 不得复活用户停用的记录"
    );
    assert!(manager.get_set(c.clone(), "think_exit").await?.is_none());

    let dal = RuleSetDal::<TestAction>::new(dao);
    assert!(
        dal.get(c, "think_exit").await.is_err(),
        "DAL 应报错，由 think_loop 回退代码常量"
    );
    Ok(())
}
