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
async fn save_rejects_before_touching_registry(pool: SqlitePool) -> Result<()> {
    let manager = new(PolicyDal::new(crate::service::dao::policy::sqlite::new()));
    let c = ctx(pool);
    for (name, body) in [
        ("builtin.frame", "fn f() { 1 }"),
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
