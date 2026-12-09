//! 脚本片段（`rule_fragments.kind='script'`）的读写往返与前置校验。
//!
//! ⚠️ 这里刻意不调用 `save_script_fragment` 的成功路径：它会重载**进程级**脚本
//! 注册表（清空重装），并行单测下会互相干扰。写入链路用 DAL 直写覆盖，domain 侧
//! 只验证「发号前的前置校验」与只读路径。

use super::*;
use crate::pkg::request_context_test_support::new_test_ctx;
use crate::service::dal::policy::PolicyDal;
use sqlx::SqlitePool;

fn ctx(pool: SqlitePool) -> RequestContext {
    new_test_ctx("system", pool)
}

fn fragment(body: &str) -> RuleFragmentPo {
    RuleFragmentPo {
        name: "frame_lib".into(),
        kind: "script".into(),
        body: body.into(),
        description: "帧解析".into(),
        domain_tags: r#"["reflex"]"#.into(),
        status: 1,
        ..Default::default()
    }
}

#[sqlx::test]
async fn list_and_get_script_fragment(pool: SqlitePool) -> Result<()> {
    let c = ctx(pool);
    let dal = PolicyDal::new(crate::service::dao::policy::sqlite::new());
    dal.save_fragment(c.clone(), &fragment("fn parse(raw) { raw + 1 }"))
        .await?;
    // 规则树片段不应出现在脚本片段列表里
    let mut tree = fragment(r#"{"Select":[]}"#);
    tree.name = "tree_frag".into();
    tree.kind = String::new();
    dal.save_fragment(c.clone(), &tree).await?;

    let manager = new(dal);
    let list = manager
        .list_script_fragments(
            c.clone(),
            ListPolicyFragmentsRequest {
                keyword: None,
                pagination: Default::default(),
            },
        )
        .await?;
    assert_eq!(list.total, 1, "只列 kind=script 的片段");
    assert_eq!(list.items[0].name, "frame_lib");

    let detail = manager.get_script_fragment(c.clone(), "frame_lib").await?;
    assert!(detail.body.contains("fn parse"));
    assert_eq!(detail.domain_tags, vec!["reflex".to_string()]);
    assert!(!detail.builtin);

    assert!(
        manager.get_script_fragment(c, "tree_frag").await.is_err(),
        "规则树片段不能当脚本片段读"
    );
    Ok(())
}

#[sqlx::test]
async fn list_paginates_in_sql_and_counts_after_filter(pool: SqlitePool) -> Result<()> {
    let c = ctx(pool);
    let dal = PolicyDal::new(crate::service::dao::policy::sqlite::new());
    for i in 0..5 {
        let mut item = fragment("fn parse(raw) { raw }");
        item.name = format!("lib_{i}");
        dal.save_fragment(c.clone(), &item).await?;
    }
    let manager = new(dal);
    let page = manager
        .list_script_fragments(
            c.clone(),
            ListPolicyFragmentsRequest {
                keyword: None,
                pagination: common::api::PaginationParams {
                    limit: Some(2),
                    offset: Some(1),
                },
            },
        )
        .await?;
    // total = 过滤后总数（与分页无关）；items = 按 name 升序的第 2、3 条
    assert_eq!(page.total, 5, "total 必须是全量命中数");
    let names: Vec<&str> = page.items.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(names, vec!["lib_1", "lib_2"], "LIMIT/OFFSET 应在 SQL 生效");

    let filtered = manager
        .list_script_fragments(
            c,
            ListPolicyFragmentsRequest {
                keyword: Some("lib_3".into()),
                pagination: Default::default(),
            },
        )
        .await?;
    assert_eq!(filtered.total, 1, "COUNT 与 LIST 共用同一 WHERE");
    assert_eq!(filtered.items[0].name, "lib_3");
    Ok(())
}

/// 同名不同类型必须拒绝：`ON CONFLICT(name)` 会把规则树片段静默改写成脚本，
/// 引用方按旧类型解析会得到完全不同的结果。
#[sqlx::test]
async fn kind_conflict_is_rejected_instead_of_silently_rewritten(pool: SqlitePool) -> Result<()> {
    let c = ctx(pool);
    let dal = PolicyDal::new(crate::service::dao::policy::sqlite::new());
    let mut tree = fragment(r#"{"Select":[]}"#);
    tree.name = "shared_lib".into();
    tree.kind = String::new(); // 空 kind 归一为 ruleset
    dal.save_fragment(c.clone(), &tree).await?;

    let manager = new(dal);
    let err = manager
        .save_script_fragment(
            c,
            SavePolicyFragmentRequest {
                name: "shared_lib".into(),
                body: "fn f() { 1 }".into(),
                ..Default::default()
            },
        )
        .await
        .expect_err("同名规则树片段不能被改写成脚本");
    assert!(err.to_string().contains("已存在且类型为"), "{err}");
    Ok(())
}

/// 重新保存已停用片段不能重置审计：`get_fragment` 看不到 status=0，
/// 改用 `find_fragment` 才能保住 `created_at` / `created_by`。
#[sqlx::test]
async fn resaving_disabled_fragment_keeps_audit(pool: SqlitePool) -> Result<()> {
    let c = ctx(pool);
    let dal = PolicyDal::new(crate::service::dao::policy::sqlite::new());
    dal.save_fragment(c.clone(), &fragment("fn parse(raw) { raw + 1 }"))
        .await?;
    // 人为钉一个可识别的创建时间，避免同毫秒写入导致断言失效
    sqlx::query("UPDATE rule_fragments SET created_at = 1000, created_by = 'seed' WHERE name = ?")
        .bind("frame_lib")
        .execute(c.db_pool())
        .await?;
    assert!(dal.disable_fragment(c.clone(), "frame_lib").await?);

    dal.save_fragment(c.clone(), &fragment("fn parse(raw) { raw + 2 }"))
        .await?;
    let saved = dal
        .get_fragment(c, "frame_lib")
        .await?
        .expect("重新保存后应恢复为启用");
    assert_eq!(saved.status, 1, "重存应重新启用");
    assert_eq!(saved.created_at, 1000, "不能把停用行当新记录");
    assert_eq!(saved.created_by.as_deref(), Some("seed"));
    Ok(())
}

#[sqlx::test]
async fn save_rejects_before_touching_registry(pool: SqlitePool) -> Result<()> {
    let manager = new(PolicyDal::new(crate::service::dao::policy::sqlite::new()));
    let c = ctx(pool);
    for (name, body) in [
        ("builtin.frame", "fn f() { 1 }"),
        ("builtin_value", "fn f() { 1 }"),
        ("frame.lib", "fn f() { 1 }"),
        ("frame_lib", "fn f( {"),
    ] {
        let err = manager
            .save_script_fragment(
                c.clone(),
                SavePolicyFragmentRequest {
                    name: name.into(),
                    body: body.into(),
                    ..Default::default()
                },
            )
            .await
            .expect_err("非法命名空间 / 坏脚本必须拒绝");
        assert!(
            err.to_string().contains(name) || err.to_string().contains("编译失败"),
            "{err}"
        );
    }
    Ok(())
}

/// 内置片段是系统资产：列表 / 详情要标 `builtin: true`（前端只读），
/// 且不受 `save_script_fragment` 改写。
#[sqlx::test]
async fn builtin_fragments_are_flagged_read_only(pool: SqlitePool) -> Result<()> {
    let c = ctx(pool);
    let dal = PolicyDal::new(crate::service::dao::policy::sqlite::new());
    let snapshot = crate::service::dao::policy::seed::builtin_policies();
    for po in &snapshot.fragments {
        dal.save_fragment(c.clone(), po).await?;
    }
    let manager = new(dal);

    let page = manager
        .list_script_fragments(
            c.clone(),
            ListPolicyFragmentsRequest {
                keyword: Some("网格".into()),
                pagination: Default::default(),
            },
        )
        .await?;
    assert_eq!(page.total, 1, "keyword 应能按 description 命中");
    let grid = &page.items[0];
    assert_eq!(grid.name, "builtin_grid");
    assert!(grid.builtin, "系统片段必须标 builtin");
    assert!(grid.description.contains("关键词"), "说明要能当检索面");

    let detail = manager.get_script_fragment(c, "builtin_grid").await?;
    assert!(detail.builtin);
    Ok(())
}
