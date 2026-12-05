//! Policy DAO seed 同步测试：只补缺失、不覆盖。
//!
//! 与内置工具的「代码字段强制覆盖」语义相反——DB 是策略的源头，
//! 用户/Agent 手改过的规则必须在重启同步后原样保留。

use super::*;
use crate::pkg::request_context_test_support::new_test_ctx;
use crate::service::dao::policy::seed::builtin_policies;
use sqlx::SqlitePool;

fn sys_ctx(pool: SqlitePool) -> RequestContext {
    new_test_ctx("system", pool)
}

#[sqlx::test]
async fn seed_if_absent_inserts_all_builtins_on_first_run(pool: SqlitePool) -> Result<()> {
    let dao = PolicyDaoSqliteImpl;
    let seeds = builtin_policies();
    let expected = seeds.definitions.len() + seeds.fragments.len() + seeds.sets.len();

    let inserted = dao.seed_if_absent(sys_ctx(pool.clone()), &seeds).await?;
    assert_eq!(inserted, expected, "首次启动应插入全部内置片段");

    let snapshot = dao.load_snapshot(sys_ctx(pool)).await?;
    assert_eq!(snapshot.definitions.len(), 2);
    assert_eq!(snapshot.fragments.len(), 4);
    assert_eq!(snapshot.sets.len(), 1);
    Ok(())
}

#[sqlx::test]
async fn seed_if_absent_is_idempotent_on_restart(pool: SqlitePool) -> Result<()> {
    let dao = PolicyDaoSqliteImpl;
    let seeds = builtin_policies();
    let ctx = sys_ctx(pool.clone());

    dao.seed_if_absent(ctx.clone(), &seeds).await?;
    let second = dao.seed_if_absent(ctx, &seeds).await?;
    assert_eq!(second, 0, "重复启动不应再插入任何记录");

    let snapshot = dao.load_snapshot(sys_ctx(pool)).await?;
    assert_eq!(
        snapshot.definitions.len() + snapshot.fragments.len() + snapshot.sets.len(),
        7
    );
    Ok(())
}

#[sqlx::test]
async fn disable_is_soft_delete_and_idempotent(pool: SqlitePool) -> Result<()> {
    let dao = PolicyDaoSqliteImpl;
    let ctx = sys_ctx(pool);
    dao.seed_if_absent(ctx.clone(), &builtin_policies()).await?;

    assert!(
        dao.disable_definition(ctx.clone(), "builtin.user_cancel", Some("tester"))
            .await?
    );
    assert!(
        dao.get_definition(ctx.clone(), "builtin.user_cancel")
            .await?
            .is_none()
    );
    assert!(
        dao.disable_fragment(ctx.clone(), "builtin.guard_timeout", Some("tester"))
            .await?
    );
    assert!(
        dao.get_fragment(ctx.clone(), "builtin.guard_timeout")
            .await?
            .is_none()
    );
    assert!(
        dao.disable_set(ctx.clone(), "think_exit", Some("tester"))
            .await?
    );
    assert!(dao.get_set(ctx.clone(), "think_exit").await?.is_none());
    assert!(
        !dao.disable_set(ctx, "think_exit", Some("tester")).await?,
        "重复停用幂等"
    );
    Ok(())
}

#[sqlx::test]
async fn seed_if_absent_preserves_user_modified_rule(pool: SqlitePool) -> Result<()> {
    let dao = PolicyDaoSqliteImpl;
    let seeds = builtin_policies();
    let ctx = sys_ctx(pool.clone());

    dao.seed_if_absent(ctx.clone(), &seeds).await?;

    // 模拟用户/Agent 手改规则：把 think_exit 根树换成最小树
    let custom = "{\"Select\":[{\"Sequence\":[{\"Action\":{\"Act\":\"UserCancel\"}}]}]}";
    let mut modified = seeds.sets[0].clone();
    modified.tree_json = custom.to_string();
    modified.version = 9;
    dao.upsert_set(ctx.clone(), &modified).await?;

    // 再次启动 seed：手改必须保留，不能被代码常量覆盖回去
    let inserted = dao.seed_if_absent(ctx.clone(), &seeds).await?;
    assert_eq!(inserted, 0);

    let stored = dao.get_set(ctx, "think_exit").await?.expect("set 应存在");
    assert_eq!(stored.tree_json, custom, "用户手改的规则树不得被 seed 覆盖");
    // upsert 自身把 version +1（seed 的 1 → 2）；再次 seed 不覆盖，version 保持
    assert_eq!(stored.version, 2, "seed 不应再次 bump version");
    Ok(())
}
