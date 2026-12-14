//! HR Domain Agent 管理单元测试

use super::{CreateSkillParams, HrDomain, SkillFileImport, UpdateSkillParams, domain};
use crate::models::agent::{Agent, AgentPo};
use crate::models::skill::{Skill, SkillPo};
use crate::pkg::RequestContext;
use common::enums::AgentStatus;
use common::enums::SkillStatus;
use common::enums::skill::SkillAuthorType;
use sqlx::SqlitePool;
use tempfile::TempDir;
use uuid::Uuid;

fn new_ctx(user_id: &str, pool: sqlx::SqlitePool) -> RequestContext {
    crate::pkg::request_context_test_support::new_test_ctx(user_id, pool)
}

/// 初始化 HR Domain 所有依赖
/// 初始化顺序：dao -> dal -> domain
fn init_test_env(pool: SqlitePool) -> (std::sync::Arc<dyn HrDomain>, RequestContext) {
    // 初始化所有 DAO（memory 最先：本体 DAL 组合依赖 MemoryDao 单例）
    crate::service::dao::memory::init();
    crate::service::dao::ontology::init();
    crate::service::dao::agent::init();
    crate::service::dao::tool::init();
    crate::service::dao::skill::init();
    crate::service::dao::tool_call::init();
    crate::service::dao::model_provider::init();
    crate::service::dao::cortex::init();
    // 组织（HR 入职要读组织级配置 OrganizationConfig.agent_onboard）
    crate::service::dao::organization::init();
    crate::service::dao::organization_link::init();
    crate::service::dao::organization_pairing::init();
    crate::service::dao::federation_contract::init();

    // 初始化所有 DAL
    crate::service::dal::agent::init();
    crate::service::dal::tool::init();
    crate::service::dal::skill::init();
    crate::service::dal::model_provider::init();
    crate::service::dal::organization::init();
    crate::service::dal::ontology::init();

    // 初始化 HR Domain
    super::init();

    let domain = domain();
    let ctx = new_ctx("admin", pool);
    (domain, ctx)
}

/// 创建测试 Agent
fn create_test_agent(name: &str) -> Agent {
    let agent_po = AgentPo::new(
        name.to_string(),
        vec!["worker".to_string()],
        "A helpful agent".to_string(),
        vec!["coding".to_string()],
        "A helpful agent that can code".to_string(),
        "provider-id-1".to_string(),
        "admin".to_string(),
    );
    Agent::from_po(agent_po)
}

#[sqlx::test]
async fn test_create_and_find_by_id(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let agent = create_test_agent("TestAgent");

    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    let found: Option<Agent> = domain
        .agent_manage()
        .get_agent(ctx, agent.id(), Default::default())
        .await
        .unwrap();
    assert_eq!(found.unwrap().name(), "TestAgent");
}

#[sqlx::test]
async fn test_list_agents(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool.clone());

    for i in 0..3 {
        let agent = create_test_agent(&format!("Agent{}", i));
        domain
            .agent_manage()
            .create_agent(ctx.clone(), &agent)
            .await
            .unwrap();
    }

    let agents: Vec<Agent> = domain.agent_manage().list_agents(ctx).await.unwrap();
    assert_eq!(agents.len(), 3);
}

#[sqlx::test]
async fn test_update_agent(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool.clone());

    let agent = create_test_agent("Original");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    let mut updated = agent.clone();
    updated.po.name = "Updated".to_string();
    domain
        .agent_manage()
        .update_agent(new_ctx("editor", pool), &updated)
        .await
        .unwrap();

    let found: Option<Agent> = domain
        .agent_manage()
        .get_agent(ctx, updated.id(), Default::default())
        .await
        .unwrap();
    assert_eq!(found.unwrap().name(), "Updated");
}

#[sqlx::test]
async fn test_delete_agent(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool.clone());

    let agent = create_test_agent("ToDelete");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    domain
        .agent_manage()
        .delete_agent(ctx.clone(), &agent)
        .await
        .unwrap();
    let found: Option<Agent> = domain
        .agent_manage()
        .get_agent(ctx, agent.id(), Default::default())
        .await
        .unwrap();
    assert!(found.is_none());
}

#[sqlx::test]
async fn test_transition_status_persists_valid_agent_lifecycle(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool.clone());

    let mut agent = create_test_agent("LifecycleAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 初创 → 面试中 → 待入职（完整生命周期）
    for status in [AgentStatus::Interviewing, AgentStatus::PendingOnboard] {
        domain
            .agent_manage()
            .transition_status(ctx.clone(), &mut agent, status, None)
            .await
            .unwrap();
    }

    assert_eq!(agent.po.status, AgentStatus::PendingOnboard);

    let found = domain
        .agent_manage()
        .get_agent(ctx, agent.id(), Default::default())
        .await
        .unwrap()
        .expect("transitioned agent should be readable");

    assert_eq!(found.po.status, AgentStatus::PendingOnboard);
}

#[sqlx::test]
async fn test_transition_status_rejects_invalid_agent_lifecycle(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool.clone());

    let mut agent = create_test_agent("InvalidLifecycleAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 初创态不能直接跳到已入职：中间必须走完「职业选择 → 待入职」两步
    let result = domain
        .agent_manage()
        .transition_status(ctx.clone(), &mut agent, AgentStatus::Onboarded, None)
        .await;

    assert!(result.is_err());
    assert_eq!(agent.po.status, AgentStatus::Incubating);

    let found = domain
        .agent_manage()
        .get_agent(ctx, agent.id(), Default::default())
        .await
        .unwrap()
        .expect("rejected transition should keep agent readable");

    assert_eq!(found.po.status, AgentStatus::Incubating);
}

/// 状态机准入：初创态不能直接跳到「待入职」—— 必须先完成职业生涯选择。
///
/// 这条门禁是「状态只是结果」的保障：没走 `Incubating → Interviewing` 这条边，
/// 就拿不到任何角色相关能力，也就没资格进入招聘流程。
#[sqlx::test]
async fn test_incubating_cannot_skip_career_selection(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool.clone());

    let mut agent = create_test_agent("SkipCareerAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();
    assert_eq!(agent.po.status, AgentStatus::Incubating);

    let result = domain
        .agent_manage()
        .transition_status(ctx.clone(), &mut agent, AgentStatus::PendingOnboard, None)
        .await;

    assert!(result.is_err(), "初创态应禁止直接转入待入职");
    assert_eq!(agent.po.status, AgentStatus::Incubating);
}

/// 入职（PendingOnboard → Onboarded）：安装**本次指定**的组织级包。
///
/// `packs` 显式传入时以它为准（组织配置不再叠加），用于入职弹窗选包的场景。
#[sqlx::test]
async fn test_onboard_installs_explicitly_selected_packs(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    // 准备 project_management 已发布技能（库里无对应资源时技能包安装会被跳过）
    let pm_skill = create_published_skill_with_tag("ProjectManagement", "project_management");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&pm_skill))
        .await
        .unwrap();

    let mut agent = create_test_agent("OnboardAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 初创 → 面试中（职业选择）→ 待入职 → 已入职
    for status in [
        AgentStatus::Interviewing,
        AgentStatus::PendingOnboard,
        AgentStatus::Onboarded,
    ] {
        domain
            .agent_manage()
            .transition_status(ctx.clone(), &mut agent, status, None)
            .await
            .unwrap();
    }

    // 组织配置为空时，入职不应装任何组织包（本项目默认不再硬编码包名）
    let found = domain
        .agent_manage()
        .get_agent(ctx.clone(), agent.id(), Default::default())
        .await
        .unwrap()
        .expect("onboarded agent should be readable");
    assert!(
        !found
            .po
            .get_installed_tags()
            .contains(&"project_management".to_string()),
        "组织未配置任何包时，入职不应自行安装 project_management"
    );
}

/// 入职（PendingOnboard → Onboarded）：组织级包落库（同名双重身份，两个字段都要写）。
///
/// 这里显式传入 `packs` 模拟「入职弹窗勾选」；组织配置回退路径见
/// `test_onboard_falls_back_to_org_config`。
#[sqlx::test]
async fn test_onboard_installs_project_management_tag(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    // 准备 project_management 已发布技能（库里无对应资源时技能包安装会被跳过）
    let pm_skill = create_published_skill_with_tag("ProjectManagement", "project_management");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&pm_skill))
        .await
        .unwrap();

    let mut agent = create_test_agent("OnboardAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 初创 → 面试中（职业选择）→ 待入职
    for status in [AgentStatus::Interviewing, AgentStatus::PendingOnboard] {
        domain
            .agent_manage()
            .transition_status(ctx.clone(), &mut agent, status, None)
            .await
            .unwrap();
    }
    // 已入职：本次显式指定组织包
    domain
        .agent_manage()
        .transition_status(
            ctx.clone(),
            &mut agent,
            AgentStatus::Onboarded,
            Some(common::api::AgentPackSelection {
                tool_packs: vec!["project_management".to_string()],
                skill_packs: vec!["project_management".to_string()],
            }),
        )
        .await
        .unwrap();

    // 入职后从 DB 读回校验（project_management 是同名双重身份的包，两个字段都要有）：
    // 1) installed_skill_packs 含 project_management（技能包已真正安装 + 技能副本已建）
    // 2) installed_tags 也须含 project_management：它同时是工具包 tag，23 个项目/任务/
    //    产物工具靠它授权；从 installed_tags 移除会导致这些工具全部被拒 + 技能不进 Prompt
    let found = domain
        .agent_manage()
        .get_agent(ctx, agent.id(), Default::default())
        .await
        .unwrap()
        .expect("onboarded agent should be readable");

    assert!(
        found
            .po
            .get_installed_skill_packs()
            .contains(&"project_management".to_string()),
        "入职后 installed_skill_packs 应含 project_management 技能包"
    );
    assert!(
        found
            .po
            .get_installed_tags()
            .contains(&"project_management".to_string()),
        "入职后 installed_tags 应含 project_management（工具包 tag，是工具授权的唯一依据）"
    );
}

/// 职业选择（初创 → 面试中）：按 `roles ∪ capabilities` 逐 tag 装包。
///
/// 这是「选择职业」这条边，不是入职 —— 能力来自 Agent 自己的身份/能力标签。
///
/// 重点验证「工具看 installed_tags、技能必须有副本」这处不对称 —— 只做一侧都会瘸腿：
/// - 工具授权 = `neural ∪ (tool.tags ∩ installed_tags)`，**不含 roles**；
/// - 技能进 Prompt 只看副本是否进入 Agent 副本池（`author_id = agent_id`），**不看 tags**。
#[sqlx::test]
async fn test_career_selection_binds_role_tagged_packs(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool.clone());
    let finance = init_finance_env(pool.clone());

    // 准备挂 "worker" tag 的资源：1 个已发布技能 + 1 个已启用工具。
    // create_test_agent 的 roles = ["worker"]、capabilities = ["coding"]。
    let skill = create_published_skill_with_tag("WorkerSkill", "worker");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&skill))
        .await
        .unwrap();
    let tool = create_enabled_tool("WorkerTool", vec!["worker"]);
    finance
        .tool_provider_manage()
        .create_tool(ctx.clone(), &tool)
        .await
        .unwrap();

    // 走真实生命周期：create（初创）→ 面试中（职业选择）
    // 关键：职业包在「初创 → 面试中」这条边就装完，不必等到入职
    let mut agent = create_test_agent("PersonalMatchAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();
    domain
        .agent_manage()
        .transition_status(ctx.clone(), &mut agent, AgentStatus::Interviewing, None)
        .await
        .unwrap();

    let found = domain
        .agent_manage()
        .get_agent(ctx.clone(), agent.id(), Default::default())
        .await
        .unwrap()
        .unwrap();
    assert!(
        found
            .po
            .get_installed_tags()
            .contains(&"worker".to_string()),
        "个人匹配：角色 tag 应写入 installed_tags（工具授权不含 roles），实际={:?}",
        found.po.get_installed_tags()
    );
    assert!(
        found
            .po
            .get_installed_skill_packs()
            .contains(&"worker".to_string()),
        "个人匹配：角色 tag 应写入 installed_skill_packs，实际={:?}",
        found.po.get_installed_skill_packs()
    );
    let copies = domain
        .skill_manage()
        .list_for_agent(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert!(
        copies.iter().any(|c| c.po.parent_skill_id == skill.po.id),
        "个人匹配：命中的技能应已建副本（副本池是技能进 Prompt 的前置门）"
    );
}

/// 入职第二阶段守卫：`capabilities` 里的自由关键词若库里没有任何资源挂该 tag，
/// 不得被写成空包脏数据（chat / knowledge 这类词最容易踩到）。
///
/// 注意：公司指定包（`project_management`）是**显式授权声明**，无条件写入 `installed_tags`
/// （工具后续上线即生效），不属于被守卫的「个人匹配」范畴。
#[sqlx::test]
async fn test_onboard_skips_tags_without_resources(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    let mut agent = create_test_agent("NoResourceAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();
    // 职业选择这条边：roles/capabilities 的 worker / coding 库里无资源 → 不得留下脏 tag
    domain
        .agent_manage()
        .transition_status(ctx.clone(), &mut agent, AgentStatus::Interviewing, None)
        .await
        .unwrap();

    let found = domain
        .agent_manage()
        .get_agent(ctx, agent.id(), Default::default())
        .await
        .unwrap()
        .unwrap();
    assert!(
        found.po.get_installed_tags().is_empty(),
        "个人匹配：无资源的 tag 一律不得写入 installed_tags，实际={:?}",
        found.po.get_installed_tags()
    );
    assert!(
        found.po.get_installed_skill_packs().is_empty(),
        "无已发布技能时不应写入空技能包，实际={:?}",
        found.po.get_installed_skill_packs()
    );
}

/// 进修阶段 3 自愈：角色相关包是 Agent 走完职业选择**之后**才发布的 → 进修应补齐。
#[sqlx::test]
async fn test_train_agent_heals_career_bindings(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    // 职业选择时库里还没有 worker 资源 → 未绑定
    let mut agent = create_test_agent("HealAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();
    domain
        .agent_manage()
        .transition_status(ctx.clone(), &mut agent, AgentStatus::Interviewing, None)
        .await
        .unwrap();
    assert!(
        domain
            .agent_manage()
            .list_installed_skill_packs(ctx.clone(), agent.id())
            .await
            .unwrap()
            .is_empty()
    );

    // 职业选择之后才发布「角色相关」技能
    let skill = create_published_skill_with_tag("LateWorkerSkill", "worker");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&skill))
        .await
        .unwrap();

    // 进修 → 阶段 3 重跑职业匹配并补装
    let resp = domain
        .agent_manage()
        .train_agent(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert!(
        resp.installed_skill_packs.contains(&"worker".to_string()),
        "进修应补齐职业选择后才发布的角色相关技能包，实际={:?}",
        resp.installed_skill_packs
    );

    // 幂等：再进修一次无新增
    let resp2 = domain
        .agent_manage()
        .train_agent(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert!(
        resp2.installed_skill_packs.is_empty(),
        "重复进修应幂等，实际={:?}",
        resp2.installed_skill_packs
    );
}

/// 建立测试组织并写入组织级入职配置，返回带 `organization_id` 的 ctx
async fn setup_org_onboard_config(
    ctx: RequestContext,
    org_id: &str,
    required: &[&str],
) -> RequestContext {
    let org_dal = crate::service::dal::organization::dal();
    let org_po = crate::models::organization::OrganizationPo::new(
        org_id.to_string(),
        "测试组织".to_string(),
        String::new(),
        None,
        "admin".to_string(),
    );
    org_dal.create(ctx.clone(), &org_po).await.unwrap();
    org_dal
        .update_org_config(
            ctx.clone(),
            org_id,
            &common::api::OrganizationConfig {
                agent_onboard: common::api::AgentOnboardConfig {
                    required_tool_packs: required.iter().map(|s| s.to_string()).collect(),
                    required_skill_packs: required.iter().map(|s| s.to_string()).collect(),
                },
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // AgentPo 无 organization_id，组织归属一律取自 ctx
    let mut ctx = ctx;
    ctx.organization_id = Some(org_id.to_string());
    ctx
}

/// 入职（待入职 → 已入职）：`packs` 未传时回退**组织级配置**。
///
/// 这是「组织要求你会」的落地路径：包名由组织管理员在组织信息页维护，
/// 代码里不再硬编码任何包名。
#[sqlx::test]
async fn test_onboard_falls_back_to_org_config(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);
    let ctx = setup_org_onboard_config(ctx, "org-onboard-test", &["project_management"]).await;

    let pm_skill = create_published_skill_with_tag("ProjectManagement", "project_management");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&pm_skill))
        .await
        .unwrap();

    let mut agent = create_test_agent("OrgConfigAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();
    for status in [
        AgentStatus::Interviewing,
        AgentStatus::PendingOnboard,
        AgentStatus::Onboarded,
    ] {
        domain
            .agent_manage()
            .transition_status(ctx.clone(), &mut agent, status, None)
            .await
            .unwrap();
    }

    let found = domain
        .agent_manage()
        .get_agent(ctx, agent.id(), Default::default())
        .await
        .unwrap()
        .expect("onboarded agent should be readable");
    assert!(
        found
            .po
            .get_installed_tags()
            .contains(&"project_management".to_string()),
        "组织配置的工具包应在入职时落地，实际={:?}",
        found.po.get_installed_tags()
    );
    assert!(
        found
            .po
            .get_installed_skill_packs()
            .contains(&"project_management".to_string()),
        "组织配置的技能包应在入职时落地，实际={:?}",
        found.po.get_installed_skill_packs()
    );
}

/// 「面试中 → 待入职」这条边无副作用：组织包只在**入职**那条边落地。
///
/// 即使组织已配置 project_management，走到待入职也不该提前装。
#[sqlx::test]
async fn test_pending_onboard_transition_does_not_install_org_packs(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);
    let ctx = setup_org_onboard_config(ctx, "org-pending-test", &["project_management"]).await;

    let mut agent = create_test_agent("NonOnboardAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 初创 → 面试中 → 待入职（故意不走到已入职）
    for status in [AgentStatus::Interviewing, AgentStatus::PendingOnboard] {
        domain
            .agent_manage()
            .transition_status(ctx.clone(), &mut agent, status, None)
            .await
            .unwrap();
    }

    // Verify installed_tags is empty
    assert!(agent.po.get_installed_tags().is_empty());

    // Verify persisted
    let found = domain
        .agent_manage()
        .get_agent(ctx, agent.id(), Default::default())
        .await
        .unwrap()
        .expect("agent should be readable");

    assert!(found.po.get_installed_tags().is_empty());
}

#[sqlx::test]
async fn test_install_tool_pack_installs_tag_idempotently(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool.clone());

    let agent = create_test_agent("ToolPackAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // Install once
    domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "data_analysis")
        .await
        .unwrap();

    // Install same tag again (idempotent)
    domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "data_analysis")
        .await
        .unwrap();

    // Verify installed_tags contains exactly one "data_analysis"
    let installed = domain
        .agent_manage()
        .list_installed_tool_packs(ctx.clone(), agent.id())
        .await
        .unwrap();

    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0], "data_analysis");

    // Verify persisted
    let found = domain
        .agent_manage()
        .get_agent(ctx, agent.id(), Default::default())
        .await
        .unwrap()
        .expect("agent should be readable");

    assert_eq!(found.po.get_installed_tags().len(), 1);
    assert_eq!(found.po.get_installed_tags()[0], "data_analysis");
}

#[sqlx::test]
async fn test_uninstall_tool_pack_removes_tag_idempotently(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool.clone());

    let agent = create_test_agent("UninstallAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // Install two tags
    domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "data_analysis")
        .await
        .unwrap();
    domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "project_management")
        .await
        .unwrap();

    // Uninstall one
    domain
        .agent_manage()
        .uninstall_tool_pack(ctx.clone(), agent.id(), "data_analysis")
        .await
        .unwrap();

    let installed = domain
        .agent_manage()
        .list_installed_tool_packs(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0], "project_management");

    // Uninstall same tag again (idempotent - no error, no change)
    domain
        .agent_manage()
        .uninstall_tool_pack(ctx.clone(), agent.id(), "data_analysis")
        .await
        .unwrap();

    let installed = domain
        .agent_manage()
        .list_installed_tool_packs(ctx, agent.id())
        .await
        .unwrap();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0], "project_management");
}

#[sqlx::test]
async fn test_list_installed_tool_packs_returns_all_tags(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool.clone());

    let agent = create_test_agent("ListPacksAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // Initially empty
    let installed = domain
        .agent_manage()
        .list_installed_tool_packs(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert!(installed.is_empty());

    // Install multiple tags
    domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "data_analysis")
        .await
        .unwrap();
    domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "project_management")
        .await
        .unwrap();
    domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "coding")
        .await
        .unwrap();

    let installed = domain
        .agent_manage()
        .list_installed_tool_packs(ctx, agent.id())
        .await
        .unwrap();
    assert_eq!(installed.len(), 3);
    assert!(installed.contains(&"data_analysis".to_string()));
    assert!(installed.contains(&"project_management".to_string()));
    assert!(installed.contains(&"coding".to_string()));
}

#[sqlx::test]
async fn test_install_tool_pack_returns_error_for_nonexistent_agent(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let result = domain
        .agent_manage()
        .install_tool_pack(ctx, "nonexistent-agent-id", "data_analysis")
        .await;

    assert!(result.is_err());
}

// ==================== 技能包安装/卸载/列表测试 ====================

/// 初始化测试环境（带文件系统支持，用于技能包安装测试）
fn init_test_env_with_fs(
    pool: SqlitePool,
) -> (std::sync::Arc<dyn HrDomain>, RequestContext, TempDir) {
    let temp_dir = TempDir::new().unwrap();
    let base_path = temp_dir.path().to_path_buf();

    unsafe {
        std::env::set_var("AI_ORZ_BASE_PATH", base_path.to_str().unwrap());
    }

    crate::config::init().unwrap();

    // 初始化所有 DAO（memory 最先：本体 DAL 组合依赖 MemoryDao 单例）
    crate::service::dao::memory::init();
    crate::service::dao::ontology::init();
    crate::service::dao::agent::init();
    crate::service::dao::tool::init();
    crate::service::dao::skill::init_vector();
    crate::service::dao::tool_call::init();
    crate::service::dao::model_provider::init();
    crate::service::dao::cortex::init();
    // 组织（HR 入职要读组织级配置 OrganizationConfig.agent_onboard）
    crate::service::dao::organization::init();
    crate::service::dao::organization_link::init();
    crate::service::dao::organization_pairing::init();
    crate::service::dao::federation_contract::init();

    // 初始化所有 DAL
    crate::service::dal::agent::init();
    crate::service::dal::tool::init();
    crate::service::dal::model_provider::init();
    crate::service::dal::organization::init();
    crate::service::dal::ontology::init();
    let skill_dal = crate::service::dal::skill::new(
        crate::service::dao::skill::new_skill_dao_with_base_path(base_path),
        crate::service::dao::skill::vector_dao(),
        crate::service::dao::cortex::dao(),
        crate::service::dao::model_provider::dao(),
    );

    let domain = super::new(
        crate::service::dal::agent::dal(),
        crate::service::dal::tool::dal(),
        skill_dal,
        std::sync::Arc::new(crate::service::dal::agent::AgentRuntimeDalImpl),
        crate::service::dal::organization::dal(),
        crate::service::dal::ontology::dal(),
        crate::service::dal::policy::PolicyDal::new(crate::service::dao::policy::sqlite::new()),
    );
    let ctx = new_ctx("admin", pool);
    (domain, ctx, temp_dir)
}

/// 创建已发布技能（带指定 tag）
fn create_published_skill_with_tag(name: &str, tag: &str) -> Skill {
    let skill_po = SkillPo::new(
        format!(
            "{}--{}",
            name.to_lowercase().replace(" ", "-"),
            Uuid::new_v4()
        ),
        name.to_string(),
        format!("A test skill for {}", tag),
        vec![tag.to_string()],
        "coding".to_string(),
        String::new(),
        "admin".to_string(),
        SkillAuthorType::User,
        format!("skills/{}", name.to_lowercase().replace(" ", "-")),
    );
    let mut skill = Skill::from_po(skill_po);
    skill.po.status = SkillStatus::Published;
    skill
}

#[sqlx::test]
async fn test_install_skill_pack(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    // 创建 Agent
    let agent = create_test_agent("SkillPackAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 创建 2 个带 "coding" tag 的已发布技能
    let skill1 = create_published_skill_with_tag("CodingSkill1", "coding");
    let skill2 = create_published_skill_with_tag("CodingSkill2", "coding");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&skill1))
        .await
        .unwrap();
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&skill2))
        .await
        .unwrap();

    // 安装技能包
    let count = domain
        .agent_manage()
        .install_skill_pack(ctx.clone(), agent.id(), "coding")
        .await
        .unwrap();

    // 验证返回成功安装数量
    assert_eq!(count, 2);

    // 验证 tag 已记录
    let packs = domain
        .agent_manage()
        .list_installed_skill_packs(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0], "coding");

    // 验证技能副本已创建
    let agent_skills = domain
        .skill_manage()
        .list_for_agent(ctx, agent.id())
        .await
        .unwrap();
    assert_eq!(agent_skills.len(), 2);
}

#[sqlx::test]
async fn test_install_skill_pack_idempotent(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    let agent = create_test_agent("IdempotentAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    let skill = create_published_skill_with_tag("UniqueSkill", "writing");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&skill))
        .await
        .unwrap();

    // 第一次安装
    let count1 = domain
        .agent_manage()
        .install_skill_pack(ctx.clone(), agent.id(), "writing")
        .await
        .unwrap();
    assert_eq!(count1, 1);

    // 第二次安装同一 tag（幂等跳过）
    let count2 = domain
        .agent_manage()
        .install_skill_pack(ctx.clone(), agent.id(), "writing")
        .await
        .unwrap();
    assert_eq!(count2, 0);

    // 验证 tag 只记录一次
    let packs = domain
        .agent_manage()
        .list_installed_skill_packs(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert_eq!(packs.len(), 1);

    // 验证技能副本只有 1 个（install_to_agent 幂等）
    let agent_skills = domain
        .skill_manage()
        .list_for_agent(ctx, agent.id())
        .await
        .unwrap();
    assert_eq!(agent_skills.len(), 1);
}

#[sqlx::test]
async fn test_uninstall_skill_pack(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    let agent = create_test_agent("UninstallSkillPackAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    let skill = create_published_skill_with_tag("PersistSkill", "analysis");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&skill))
        .await
        .unwrap();

    // 安装技能包
    domain
        .agent_manage()
        .install_skill_pack(ctx.clone(), agent.id(), "analysis")
        .await
        .unwrap();

    // 验证已安装
    let packs = domain
        .agent_manage()
        .list_installed_skill_packs(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert_eq!(packs.len(), 1);

    // 卸载技能包
    domain
        .agent_manage()
        .uninstall_skill_pack(ctx.clone(), agent.id(), "analysis", false)
        .await
        .unwrap();

    // 验证 tag 已移除
    let packs = domain
        .agent_manage()
        .list_installed_skill_packs(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert!(packs.is_empty());

    // 验证技能副本保留
    let agent_skills = domain
        .skill_manage()
        .list_for_agent(ctx, agent.id())
        .await
        .unwrap();
    assert_eq!(agent_skills.len(), 1);
}

#[sqlx::test]
async fn test_list_installed_skill_packs(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    let agent = create_test_agent("ListSkillPacksAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 初始为空
    let packs = domain
        .agent_manage()
        .list_installed_skill_packs(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert!(packs.is_empty());

    // 创建不同 tag 的已发布技能
    let skill1 = create_published_skill_with_tag("Skill1", "coding");
    let skill2 = create_published_skill_with_tag("Skill2", "writing");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&skill1))
        .await
        .unwrap();
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&skill2))
        .await
        .unwrap();

    // 安装多个技能包
    domain
        .agent_manage()
        .install_skill_pack(ctx.clone(), agent.id(), "coding")
        .await
        .unwrap();
    domain
        .agent_manage()
        .install_skill_pack(ctx.clone(), agent.id(), "writing")
        .await
        .unwrap();

    // 验证列表
    let packs = domain
        .agent_manage()
        .list_installed_skill_packs(ctx, agent.id())
        .await
        .unwrap();
    assert_eq!(packs.len(), 2);
    assert!(packs.contains(&"coding".to_string()));
    assert!(packs.contains(&"writing".to_string()));
}

#[sqlx::test]
async fn test_reinstall_skill_pack_updates_existing_copy(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    let agent = create_test_agent("ReinstallAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 创建已发布技能并安装
    let skill = create_published_skill_with_tag("ReinstallSkill", "coding");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&skill))
        .await
        .unwrap();
    domain
        .agent_manage()
        .install_skill_pack(ctx.clone(), agent.id(), "coding")
        .await
        .unwrap();

    // 验证初始安装
    let agent_skills = domain
        .skill_manage()
        .list_for_agent(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert_eq!(agent_skills.len(), 1);
    let original_name = agent_skills[0].po.name.clone();

    // 更新源技能名称
    let mut updated_source = skill.clone();
    updated_source.po.name = "UpdatedReinstallSkill".to_string();
    domain
        .skill_manage()
        .update_skill(
            ctx.clone(),
            super::UpdateSkillParams {
                skill: &updated_source,
                imports: Vec::new(),
                file_deletes: Vec::new(),
                remote_source: None,
            },
        )
        .await
        .unwrap();

    // 重新安装技能包
    let count = domain
        .agent_manage()
        .reinstall_skill_pack(ctx.clone(), agent.id(), "coding")
        .await
        .unwrap();
    assert_eq!(count, 1);

    // 验证副本名称已更新（而非创建新副本）
    let agent_skills = domain
        .skill_manage()
        .list_for_agent(ctx, agent.id())
        .await
        .unwrap();
    assert_eq!(agent_skills.len(), 1, "重装不应创建新副本");
    assert_eq!(
        agent_skills[0].po.name, "UpdatedReinstallSkill",
        "副本名称应已更新"
    );
    assert_ne!(agent_skills[0].po.name, original_name, "名称应已变化");
}

#[sqlx::test]
async fn test_train_agent_fills_missing_base_and_new_skills(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    let agent = create_test_agent("TrainPacksAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // ① 场景准备：
    // - "coding" 技能包已手动安装（1 个已发布技能 → 1 个副本）
    // - "neural" 基础技能包已发布但未安装（模拟存量 Agent 缺基础包）
    // - 另发布 1 个 "coding" 新技能，Agent 尚未拥有（模拟包内新增）
    let c1 = create_published_skill_with_tag("SyncCoding1", "coding");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&c1))
        .await
        .unwrap();
    domain
        .agent_manage()
        .install_skill_pack(ctx.clone(), agent.id(), "coding")
        .await
        .unwrap();

    let n1 = create_published_skill_with_tag("SyncNeural1", "neural");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&n1))
        .await
        .unwrap();

    let c2 = create_published_skill_with_tag("SyncCoding2", "coding");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&c2))
        .await
        .unwrap();

    // ② 执行进修
    let resp = domain
        .agent_manage()
        .train_agent(ctx.clone(), agent.id())
        .await
        .unwrap();

    // 测试环境无已启用工具 → 工具包补装为空
    assert!(resp.installed_tool_tags.is_empty());
    // 缺失的基础技能包 neural 被补装；coding 已安装故不在补装列表
    assert_eq!(resp.installed_skill_packs, vec!["neural".to_string()]);
    // coding 包检测到新增技能（SyncCoding2）→ 重装补全
    assert_eq!(resp.refreshed_skill_packs, vec!["coding".to_string()]);

    // ③ 验证副本：neural 1 个 + coding 2 个
    let agent_skills = domain
        .skill_manage()
        .list_for_agent(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert_eq!(agent_skills.len(), 3);
    let copy_parents: std::collections::HashSet<String> = agent_skills
        .iter()
        .map(|s| s.po.parent_skill_id.clone())
        .collect();
    assert!(copy_parents.contains(&n1.po.id));
    assert!(copy_parents.contains(&c1.po.id));
    assert!(copy_parents.contains(&c2.po.id));

    // ④ 幂等验证：再次进修应无任何变更
    let resp2 = domain
        .agent_manage()
        .train_agent(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert!(resp2.installed_tool_tags.is_empty());
    assert!(resp2.installed_skill_packs.is_empty());
    assert!(resp2.refreshed_skill_packs.is_empty());

    // ⑤ 不存在的 Agent 返回 NotFound
    let err = domain
        .agent_manage()
        .train_agent(ctx, "nonexistent-agent-id")
        .await
        .unwrap_err();
    assert!(matches!(err.code, common::error::ErrorCode::NotFound));
}

/// 创建指定角色的 Onboarded 测试 Agent（走正常流程：create_agent Interviewing → 入职）
async fn create_onboarded_agent(
    ctx: RequestContext,
    domain: &std::sync::Arc<dyn HrDomain>,
    name: &str,
    roles: Vec<&str>,
) -> String {
    let po = AgentPo::new(
        name.to_string(),
        roles.into_iter().map(|s| s.to_string()).collect(),
        "test agent".to_string(),
        vec!["chat".to_string()],
        "test soul".to_string(),
        "provider-id-1".to_string(),
        "admin".to_string(),
    );
    let agent = Agent::from_po(po);
    let id = agent.po.id.clone();
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();
    let mut agent = domain
        .agent_manage()
        .get_agent(
            ctx.clone(),
            &id,
            crate::service::dal::agent::AgentFetchOptions::default(),
        )
        .await
        .unwrap()
        .unwrap();
    domain
        .agent_manage()
        .transition_status(ctx.clone(), &mut agent, AgentStatus::Interviewing, None)
        .await
        .unwrap();
    domain
        .agent_manage()
        .transition_status(ctx.clone(), &mut agent, AgentStatus::PendingOnboard, None)
        .await
        .unwrap();
    domain
        .agent_manage()
        .transition_status(ctx, &mut agent, AgentStatus::Onboarded, None)
        .await
        .unwrap();
    id
}

/// 渐进式角色匹配：全匹配（tier1）优先于子串层级（tier3）
#[sqlx::test]
async fn test_resolve_agent_progressive_role_tiers(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    // 子串层级 agent：feishu_reception 包含 reception 子串，但无精确命中
    let substring_id =
        create_onboarded_agent(ctx.clone(), &domain, "飞书前台", vec!["feishu_reception"]).await;
    // 无命中 agent
    let worker_id = create_onboarded_agent(ctx.clone(), &domain, "普通员工", vec!["worker"]).await;
    // 全匹配 agent：reception 精确命中（创建最晚，created_at 最大）
    let full_id = create_onboarded_agent(ctx.clone(), &domain, "通用前台", vec!["reception"]).await;

    // 按 reception 匹配：应选中全匹配 agent（即使 created_at 更晚）
    let found = domain
        .resolve_agent(
            ctx.clone(),
            common::api::AgentMatchCriteria::by_role("reception"),
        )
        .await
        .unwrap()
        .expect("应解析到 Agent");
    assert_eq!(found.po.id, full_id, "tier1 全匹配应优先");

    // 全匹配为空（无 reception 精确命中）时，应靠子串层级命中 feishu_reception，
    // 而不是回退到完全无关的 worker（tier3 > 0 分 fallback）
    let mut full_agent = domain
        .agent_manage()
        .get_agent(
            ctx.clone(),
            &found.po.id,
            crate::service::dal::agent::AgentFetchOptions::default(),
        )
        .await
        .unwrap()
        .expect("全匹配 agent 应存在");
    // 在役 Agent 不可直接删除：先完成离职流转（已入职 → 待离职 → 已离职）再软删
    domain
        .agent_manage()
        .transition_status(
            ctx.clone(),
            &mut full_agent,
            AgentStatus::PendingOffboard,
            None,
        )
        .await
        .unwrap();
    domain
        .agent_manage()
        .transition_status(ctx.clone(), &mut full_agent, AgentStatus::Offboarded, None)
        .await
        .unwrap();
    domain
        .agent_manage()
        .delete_agent(ctx.clone(), &full_agent)
        .await
        .unwrap();
    let found = domain
        .resolve_agent(
            ctx.clone(),
            common::api::AgentMatchCriteria::by_role("reception"),
        )
        .await
        .unwrap()
        .expect("应解析到 Agent");
    assert_eq!(found.po.id, substring_id, "tier3 子串层级应命中");
    assert_ne!(found.po.id, worker_id, "不应回退到完全无关的 agent");
}

/// 多角色条件：tier2 部分精确（仅命中一个角色）应低于 tier1 全匹配所有角色
#[sqlx::test]
async fn test_resolve_agent_partial_vs_full_all_roles(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    // 只命中一个角色的 agent（tier2 部分精确）
    let _single_id = create_onboarded_agent(ctx.clone(), &domain, "前台", vec!["reception"]).await;
    // 命中全部两个角色的 agent（tier1 全匹配）
    let both_id =
        create_onboarded_agent(ctx.clone(), &domain, "全能前台", vec!["reception", "hr"]).await;

    let found = domain
        .resolve_agent(
            ctx.clone(),
            common::api::AgentMatchCriteria::by_roles(vec![
                "reception".to_string(),
                "hr".to_string(),
            ]),
        )
        .await
        .unwrap()
        .expect("应解析到 Agent");
    assert_eq!(found.po.id, both_id, "tier1 全匹配所有角色应优先");
}

// ==================== Agent 关联扁平列表单测（后端只去重，分组交给前端） ====================

/// 创建一个启用状态的 Tool（management 路径），方便测试工具分组
fn create_enabled_tool(name: &str, tags: Vec<&str>) -> crate::models::tool::Tool {
    use crate::models::tool::{Tool, ToolPo};
    use common::enums::ToolProtocol;
    use serde_json::json;
    // 注意：这里不能用 ToolProtocol::Builtin —— Builtin 工具需在内置注册表中存在，
    // 否则 tool_dal::get_by_id 会因 assemble_core_tool 失败而返回 None（表现为
    // "Tool not found"），导致后续的 bind_tool_to_agent 失败。
    // 使用 Http 协议时该分支会回落为 from_po_for_management，可正常读取。
    // 协议类型不影响本文件被测的工具/技能分组逻辑。
    let po = ToolPo::new(
        String::new(),
        name.to_string(),
        format!("Tool {}", name),
        ToolProtocol::Http,
        // HTTP 壳：actions 非空且子命令 url 必填，否则 create_tool 校验会拒绝
        json!({
            "actions": [{
                "action": "run",
                "description": "run once",
                "method": "POST",
                "url": "https://example.test/tool"
            }]
        }),
        Some(json!({"type":"object","properties":{}})),
        tags.into_iter().map(|s| s.to_string()).collect(),
        Some("admin".to_string()),
    );
    Tool::from_po_for_management(po)
}

/// 创建 FinanceDomain（统一业务层初始化入口）用于工具创建
fn init_finance_env(
    _pool: SqlitePool,
) -> std::sync::Arc<dyn crate::service::domain::finance::FinanceDomain> {
    // 统一业务层初始化（config + ToolCallLogger + dao/dal/domain init_all）：
    // finance::domain() 构造依赖链深（message_channel → lark/wechat/... 一串），
    // 全量 init 幂等且不会漏依赖。
    crate::pkg::request_context_test_support::init_service_for_test();

    crate::service::domain::finance::domain()
}

/// 验证 install_tool_pack 现在允许安装神经工具包
/// （每个 Agent 显式持有 neural 工具绑定，无需加载侧再兜底）
#[sqlx::test]
async fn test_install_tool_pack_allows_neural_tag(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);
    let agent = create_test_agent("NeuralToolAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 发布一个 neural 工具，确保可安装
    let _t = create_enabled_tool("NeuralToolX", vec!["neural"]);

    domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "neural")
        .await
        .expect("neural 现在应允许通过工具包安装");

    // 已写入 installed_tags
    let packs = domain
        .agent_manage()
        .list_installed_tool_packs(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert!(
        packs.contains(&"neural".to_string()),
        "neural 应已进入 installed_tags"
    );
}

/// 验证 install_skill_pack 现在允许安装神经技能（每个 Agent 拥有自己的神经技能副本以便自我演进）
///
/// 设计背景：之前 neural 被 install_skill_pack 显式拒绝，导致神经技能从未以副本形式进入
/// Agent 目录，既无法加载也无法自我演进。现改为允许安装，并在 create_agent 时默认安装。
#[sqlx::test]
async fn test_install_skill_pack_allows_neural_tag(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);
    let agent = create_test_agent("NeuralSkillAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 发布一份带 neural 标签的技能
    let n = create_published_skill_with_tag("AgentNeural", "neural");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&n))
        .await
        .unwrap();
    let published_ids: std::collections::HashSet<String> = domain
        .skill_manage()
        .list_published_by_tag(ctx.clone(), "neural")
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.po.id)
        .collect();

    // 直接安装 neural 技能包，验证副本确实被装入且不再被拒绝
    let count = domain
        .agent_manage()
        .install_skill_pack(ctx.clone(), agent.id(), "neural")
        .await
        .expect("neural 现在应允许通过技能包安装");
    assert_eq!(count, 1, "应安装 1 份神经技能副本");

    // Agent 目录下应有对应副本（parent 指向发布的神经技能）
    let copies = domain
        .skill_manage()
        .list_for_agent(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert!(
        copies
            .iter()
            .any(|c| published_ids.contains(&c.po.parent_skill_id)),
        "Agent 应持有神经技能副本"
    );
}

/// 验证 tools_overview 分组互不相交（neural 作为普通包 tag 与 search 并列；
/// 每个工具只进首个匹配包组，internal 被过滤，避免出现空包 / 重复计数）
/// 验证 get_agent_tool_list_ids 返回「去重后的工具 ID 全集」：
/// - 直接绑定与已安装包 tag 展开取并集，按 id 唯一（一个工具命中多个包不重复）
/// - internal 标签工具被过滤
#[sqlx::test]
async fn test_agent_tool_list_ids_unique(pool: SqlitePool) {
    let temp_dir = TempDir::new().unwrap();
    unsafe {
        std::env::set_var("AI_ORZ_BASE_PATH", temp_dir.path().to_str().unwrap());
    }
    crate::config::init().unwrap();

    let (hr_domain, ctx) = {
        crate::service::dao::agent::init();
        crate::service::dao::tool::init();
        crate::service::dao::skill::init();
        crate::service::dao::tool_call::init();
        crate::service::dao::model_provider::init();
        crate::service::dao::cortex::init();
        crate::service::dao::organization::init();
        crate::service::dao::organization_link::init();
        crate::service::dao::organization_pairing::init();
        crate::service::dao::federation_contract::init();
        crate::service::dal::agent::init();
        crate::service::dal::tool::init();
        crate::service::dal::skill::init();
        crate::service::dal::model_provider::init();
        crate::service::dal::organization::init();
        super::init();
        (domain(), new_ctx("admin", pool.clone()))
    };
    let finance = init_finance_env(pool.clone());

    let agent = create_test_agent("OverviewAgent");
    hr_domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // T1 = neural，T2 = search+neural，T3 = search，T4 = dev+search（绑定到 Agent），T5 = internal（应被过滤）
    let t1 = create_enabled_tool("NeuralTool1", vec!["neural"]);
    let t2 = create_enabled_tool("SearchNeuralTool", vec!["search", "neural"]);
    let t3 = create_enabled_tool("SearchPackOnly", vec!["search"]);
    let t4 = create_enabled_tool("DevSearchBound", vec!["dev", "search"]);
    let t5 = create_enabled_tool("InternalHidden", vec!["internal", "neural"]);
    for t in [&t1, &t2, &t3, &t4, &t5] {
        finance
            .tool_provider_manage()
            .create_tool(ctx.clone(), t)
            .await
            .unwrap();
    }

    finance
        .tool_provider_manage()
        .bind_tool_to_agent(ctx.clone(), agent.id(), &t4.po.id)
        .await
        .unwrap();

    hr_domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "neural")
        .await
        .unwrap();
    hr_domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "search")
        .await
        .unwrap();

    let agent = hr_domain
        .agent_manage()
        .get_agent(ctx.clone(), agent.id(), Default::default())
        .await
        .unwrap()
        .unwrap();
    let ids = hr_domain
        .agent_manage()
        .get_agent_tool_list_ids(ctx, &agent)
        .await
        .unwrap();

    // T1/T2/T3/T4 全部进入去重全集
    for t in [&t1, &t2, &t3, &t4] {
        assert!(
            ids.contains(&t.po.id),
            "工具 {} 应出现在扁平去重列表中",
            t.po.id
        );
    }
    // internal 工具被过滤
    assert!(
        !ids.contains(&t5.po.id),
        "internal 工具不应出现在扁平列表中"
    );
    // 列表本身按 id 唯一（无重复）
    let unique: std::collections::BTreeSet<_> = ids.iter().cloned().collect();
    assert_eq!(
        unique.len(),
        ids.len(),
        "扁平工具列表必须按 id 去重（命中多个包也不重复）"
    );
}

/// 验证 get_agent(with_tools) 装配出的工具面按 name 升序稳定排序。
///
/// 背景：绑定工具（关联表查询）与 tag 包工具（标签查询）两条来源链的返回顺序
/// 都不稳定，装配侧必须显式排序 —— name 全局唯一，排序结果完全确定，
/// 同一 Agent 每次装配产出一致的 tools 数组（上游 LLM 请求的 tools 前缀缓存依赖它）。
#[sqlx::test]
async fn test_agent_tools_assembly_sorted_by_name(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool.clone());
    let finance = init_finance_env(pool.clone());

    let agent = create_test_agent("SortedToolsAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 三个来源混合：ZebraBound 直接绑定，AlphaPack/MangoPack 走 alpha 包，
    // NeuralZebra 走 neural（tag_filter 固定注入 neural，无需显式装包）
    let t_zebra = create_enabled_tool("ZebraBound", vec!["zebra"]);
    let t_alpha = create_enabled_tool("AlphaPack", vec!["alpha"]);
    let t_mango = create_enabled_tool("MangoPack", vec!["alpha"]);
    let t_neural = create_enabled_tool("NeuralZebra", vec!["neural", "zebra"]);
    for t in [&t_zebra, &t_alpha, &t_mango, &t_neural] {
        finance
            .tool_provider_manage()
            .create_tool(ctx.clone(), t)
            .await
            .unwrap();
    }
    finance
        .tool_provider_manage()
        .bind_tool_to_agent(ctx.clone(), agent.id(), &t_zebra.po.id)
        .await
        .unwrap();
    domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "alpha")
        .await
        .unwrap();

    let loaded = domain
        .agent_manage()
        .get_agent(
            ctx,
            agent.id(),
            crate::service::dal::agent::AgentFetchOptions {
                with_tools: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .expect("agent 应存在");

    let names: Vec<&str> = loaded.tools().iter().map(|t| t.po.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["AlphaPack", "MangoPack", "NeuralZebra", "ZebraBound"],
        "装配出的工具面必须按 name 升序（绑定来源与 tag 来源合并后统一排序）"
    );
}

/// 验证 Agent 技能扁平列表（list_for_agent）按 id 唯一，且一个技能命中多个包标签也不重复安装。
#[sqlx::test]
async fn test_agent_skill_list_unique(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);
    let agent = create_test_agent("SkillOverviewAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // S1 = neural，S2 = neural+coding（应只安装一份副本），S3 = coding，S4 = 无 tag（standalone）
    let s1 = create_published_skill_with_tag("NeuralSkill", "neural");
    let mut s2 = create_published_skill_with_tag("NeuralCodingSkill", "coding");
    let mut s2_po = s2.po.clone();
    use serde_json::json;
    s2_po.tags = json!(["neural", "coding"]).to_string();
    s2 = Skill::from_po(s2_po);
    let s3 = create_published_skill_with_tag("CodingOnly", "coding");
    let s4 = {
        let skill_po = SkillPo::new(
            format!("standalone--{}", Uuid::new_v4()),
            "StandaloneSkill".to_string(),
            "A skill without any pack tag".to_string(),
            vec![],
            "misc".to_string(),
            String::new(),
            "admin".to_string(),
            SkillAuthorType::User,
            "skills/standalone".to_string(),
        );
        let mut skill = Skill::from_po(skill_po);
        skill.po.status = SkillStatus::Published;
        skill
    };
    for s in [&s1, &s2, &s3, &s4] {
        domain
            .skill_manage()
            .create_skill(ctx.clone(), CreateSkillParams::from_skill(s))
            .await
            .unwrap();
    }

    domain
        .agent_manage()
        .install_skill_pack(ctx.clone(), agent.id(), "coding")
        .await
        .unwrap();
    domain
        .skill_manage()
        .install_to_agent(ctx.clone(), &s1.po.id, agent.id())
        .await
        .unwrap();
    domain
        .skill_manage()
        .install_to_agent(ctx.clone(), &s2.po.id, agent.id())
        .await
        .unwrap();
    domain
        .skill_manage()
        .install_to_agent(ctx.clone(), &s4.po.id, agent.id())
        .await
        .unwrap();

    // 扁平列表：Agent 目录下的全部技能副本（即构建 skill_list 的数据源）
    let agent_skills = domain
        .skill_manage()
        .list_for_agent(ctx, agent.id())
        .await
        .unwrap();

    // 四份原始技能均应有对应副本
    let parents: std::collections::BTreeSet<_> = agent_skills
        .iter()
        .map(|s| s.po.parent_skill_id.clone())
        .collect();
    for s in [&s1, &s2, &s3, &s4] {
        assert!(
            parents.contains(&s.po.id),
            "技能 {} 应有对应 Agent 副本",
            s.po.id
        );
    }

    // 唯一性：每个原始技能只对应一份副本（命中多个标签也不重复），整体列表按 id 去重
    for s in [&s1, &s2, &s3, &s4] {
        let copies = agent_skills
            .iter()
            .filter(|c| c.po.parent_skill_id == s.po.id)
            .count();
        assert_eq!(copies, 1, "技能 {} 应只安装一份副本", s.po.id);
    }
    let unique_ids: std::collections::BTreeSet<_> =
        agent_skills.iter().map(|s| s.po.id.clone()).collect();
    assert_eq!(
        unique_ids.len(),
        agent_skills.len(),
        "技能副本列表必须按 id 去重"
    );
}

/// M2 扩围（技术负责人裁定①）：resolve_agent_skills 与修复 A 同谓词——
/// 关联全景/wake 路径（get_agent with_skills 唯一调用点）不出现正式发布版根技能。
#[sqlx::test]
async fn test_resolve_agent_skills_excludes_published_root_skill(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);
    let agent = create_test_agent("ResolveSkillsAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // ① 历史脏数据形态：author_id 指向本 Agent 的共享库正式发布版根技能（应被排除）
    let mut root_po = create_published_skill_with_tag("ResolvePublishedRoot", "search").po;
    root_po.author_id = agent.id().to_string();
    root_po.modifier_id = agent.id().to_string();
    root_po.author_type = SkillAuthorType::Agent;
    let root_id = root_po.id.clone();
    domain
        .skill_manage()
        .create_skill(
            ctx.clone(),
            CreateSkillParams::from_skill(&Skill::from_po(root_po)),
        )
        .await
        .unwrap();

    // ② 正常安装副本（应保留）：从共享库源技能安装
    let source = create_published_skill_with_tag("ResolveSourceSkill", "coding");
    domain
        .skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&source))
        .await
        .unwrap();
    domain
        .skill_manage()
        .install_to_agent(ctx.clone(), &source.po.id, agent.id())
        .await
        .unwrap();

    // ③ 自有草稿根技能（应保留）
    let draft_po = SkillPo::new(
        format!("resolve-draft--{}", Uuid::new_v4()),
        "ResolveDraftRoot".to_string(),
        "Agent draft skill".to_string(),
        vec![],
        "misc".to_string(),
        String::new(),
        agent.id().to_string(),
        SkillAuthorType::Agent,
        "skills/resolve-draft".to_string(),
    );
    let draft_id = draft_po.id.clone();
    domain
        .skill_manage()
        .create_skill(
            ctx.clone(),
            CreateSkillParams::from_skill(&Skill::from_po(draft_po)),
        )
        .await
        .unwrap();

    // 走真实调用路径：get_agent with_skills（resolve_agent_skills 唯一调用点，验收基准 c）
    let loaded = domain
        .agent_manage()
        .get_agent(
            ctx,
            agent.id(),
            crate::service::dal::agent::AgentFetchOptions {
                with_skills: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .expect("agent should exist");

    let skills = loaded.skills();
    assert!(
        !skills.iter().any(|s| s.po.id == root_id),
        "正式发布版根技能不应出现在关联全景/wake 路径"
    );
    assert!(
        skills.iter().any(|s| s.po.parent_skill_id == source.po.id),
        "安装副本应保留"
    );
    assert!(
        skills.iter().any(|s| s.po.id == draft_id),
        "自有草稿根技能应保留"
    );
    assert_eq!(skills.len(), 2, "Agent 持有恰好 2 条：安装副本 + 自有草稿");
}

/// id 维度短路：`by_id` 直查命中即决定性胜出，不受候选集 limit 与 created_at 影响
#[sqlx::test]
async fn test_resolve_agent_id_short_circuit(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    let target_id = create_onboarded_agent(ctx.clone(), &domain, "指定员工", vec!["worker"]).await;
    // 最早创建、且命中 reception 角色：无 id 维度时它会赢
    let _earlier_reception =
        create_onboarded_agent(ctx.clone(), &domain, "前台", vec!["reception"]).await;

    let found = domain
        .resolve_agent(
            ctx.clone(),
            common::api::AgentMatchCriteria::by_id(&target_id),
        )
        .await
        .unwrap()
        .expect("应解析到 Agent");
    assert_eq!(
        found.po.id, target_id,
        "指定 id 必须命中目标，无论角色与创建顺序"
    );

    // 无效 id：不 panic，落回常规打分（无命中 → 兜底任意 Onboarded）
    let missing = domain
        .resolve_agent(ctx, common::api::AgentMatchCriteria::by_id("nonexistent"))
        .await
        .unwrap();
    assert!(
        missing.is_some(),
        "id 无效时应兜底到任意 Onboarded 而非 panic"
    );
}

/// 多条件档位链：首个有命中的档位胜出，弱条件不打折强条件
#[sqlx::test]
async fn test_resolve_agent_multi_tier_chain(pool: SqlitePool) {
    let (domain, ctx) = init_test_env(pool);

    // 通用前台（档位 1 子串命中 1000 + 档位 2 精确命中 10000）
    let general_id =
        create_onboarded_agent(ctx.clone(), &domain, "通用前台", vec!["reception"]).await;
    // 专属前台（档位 1 精确命中 10000）
    let wechat_id =
        create_onboarded_agent(ctx.clone(), &domain, "微信前台", vec!["wechat_reception"]).await;

    // 档位链：[wechat_reception, reception]
    // 若跨条件求和：专属 = 10000 + 0，通用 = 1000 + 10000 = 11000 → 倒挂；
    // 有序档位：档位 1 专属（10000）> 通用（1000），专属胜出，不看档位 2。
    let chain = vec![
        common::api::AgentMatchCriteria::by_role("wechat_reception"),
        common::api::AgentMatchCriteria::by_role("reception"),
    ];
    let found = domain
        .resolve_agent_multi(ctx.clone(), chain)
        .await
        .unwrap()
        .expect("应解析到 Agent");
    assert_eq!(
        found.po.id, wechat_id,
        "档位 1 精确命中应胜出，不被弱档位叠加翻盘"
    );

    // 档位 1 无命中 → 落到档位 2
    let chain = vec![
        common::api::AgentMatchCriteria::by_role("nonexistent_role"),
        common::api::AgentMatchCriteria::by_role("reception"),
    ];
    let found = domain
        .resolve_agent_multi(ctx.clone(), chain)
        .await
        .unwrap()
        .expect("应解析到 Agent");
    assert_eq!(found.po.id, general_id, "档位 1 无命中时档位 2 应生效");

    // 全部档位无命中 → 兜底任意 Onboarded
    let chain = vec![common::api::AgentMatchCriteria::by_role("nonexistent_role")];
    let found = domain.resolve_agent_multi(ctx, chain).await.unwrap();
    assert!(found.is_some(), "兜底应永远成立");
}

// ==================== 技能内容更新传导（同步副本计数 / 进修刷新） ====================

/// 构造单文件导入（notes.md），用于字节级 diff 场景
fn skill_imports(content: &str) -> Vec<SkillFileImport> {
    vec![SkillFileImport {
        target_path: Some("notes.md".to_string()),
        source_abs_path: None,
        content_bytes: Some(content.as_bytes().to_vec()),
        suggested_name: None,
        executable: None,
    }]
}

/// 进修刷新：源技能内容更新（updated_at 推进）后，进修必须重装该技能包刷新已有副本
///
/// 回归背景：进修阶段 2 门禁原先只判「有新增技能」，纯内容更新永远不触发刷新
/// （线上坑：seed 同步更新了源技能，Agent 副本内容一直落后，点进修无效果）。
#[sqlx::test]
async fn test_train_agent_refreshes_stale_copy(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    let agent = create_test_agent("TrainStaleAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 发布技能（带 notes.md v1）并安装到 Agent，生成副本
    let source = create_published_skill_with_tag("StaleSource", "coding");
    domain
        .skill_manage()
        .create_skill(
            ctx.clone(),
            CreateSkillParams {
                skill: &source,
                imports: skill_imports("v1"),
                remote_source: None,
            },
        )
        .await
        .unwrap();
    domain
        .agent_manage()
        .install_skill_pack(ctx.clone(), agent.id(), "coding")
        .await
        .unwrap();

    let before_train_copy_at = domain
        .skill_manage()
        .list_for_agent(ctx.clone(), agent.id())
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.po.parent_skill_id == source.po.id)
        .expect("安装后应有对应副本")
        .po
        .updated_at;

    // 源技能「seed 同步」式更新：内容 v1 → v2 + 描述变更
    // （sleep 跨过毫秒边界，保证 source.updated_at 严格大于副本安装时刻）
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let mut po = source.po.clone();
    po.description = "updated description".to_string();
    let updated = Skill::from_po(po);
    domain
        .skill_manage()
        .update_skill(
            ctx.clone(),
            UpdateSkillParams {
                skill: &updated,
                imports: skill_imports("v2"),
                file_deletes: vec![],
                remote_source: None,
            },
        )
        .await
        .unwrap();

    // 进修：无「新增技能」也必须因「源比副本新」重装刷新
    let resp = domain
        .agent_manage()
        .train_agent(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert_eq!(
        resp.refreshed_skill_packs,
        vec!["coding".to_string()],
        "进修必须刷新内容落后的技能包"
    );

    // 副本确实被刷新：元数据覆盖 + updated_at 推进
    let copy = domain
        .skill_manage()
        .list_for_agent(ctx.clone(), agent.id())
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.po.parent_skill_id == source.po.id)
        .expect("进修后副本仍应存在");
    assert_eq!(copy.po.description, "updated description");
    assert!(
        copy.po.updated_at > before_train_copy_at,
        "刷新后副本 updated_at 必须推进"
    );

    // 幂等：源无变化时再次进修不再触发刷新
    let resp2 = domain
        .agent_manage()
        .train_agent(ctx.clone(), agent.id())
        .await
        .unwrap();
    assert!(resp2.refreshed_skill_packs.is_empty());
}

/// 同步副本计数语义：sync_installed_copies 只统计真实变更的副本
/// （无差异幂等路过不计数，避免前端 toast 虚报「N 个已更新」）
#[sqlx::test]
async fn test_sync_installed_copies_counts_only_real_changes(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);

    let agent = create_test_agent("SyncCountAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    let source = create_published_skill_with_tag("SyncCountSource", "coding");
    domain
        .skill_manage()
        .create_skill(
            ctx.clone(),
            CreateSkillParams {
                skill: &source,
                imports: skill_imports("v1"),
                remote_source: None,
            },
        )
        .await
        .unwrap();
    domain
        .skill_manage()
        .install_to_agent(ctx.clone(), &source.po.id, agent.id())
        .await
        .unwrap();

    // 副本与源完全一致：同步为幂等空过，计数应为 0
    let unchanged = domain
        .skill_manage()
        .sync_installed_copies(ctx.clone(), &source.po.id)
        .await
        .unwrap();
    assert_eq!(unchanged, 0, "无差异的幂等路过不应计数");

    // 更新源技能（内容 v1 → v2 + 描述变更）→ 同步应把这份真实变更计为 1
    let mut po = source.po.clone();
    po.description = "synced description".to_string();
    let updated = Skill::from_po(po);
    domain
        .skill_manage()
        .update_skill(
            ctx.clone(),
            UpdateSkillParams {
                skill: &updated,
                imports: skill_imports("v2"),
                file_deletes: vec![],
                remote_source: None,
            },
        )
        .await
        .unwrap();

    let changed = domain
        .skill_manage()
        .sync_installed_copies(ctx.clone(), &source.po.id)
        .await
        .unwrap();
    assert_eq!(changed, 1, "发生真实变更的副本应计为 1");

    // 同步完成后再同步：又无差异，计数归 0
    let settled = domain
        .skill_manage()
        .sync_installed_copies(ctx.clone(), &source.po.id)
        .await
        .unwrap();
    assert_eq!(settled, 0, "同步完成后的再次同步不应重复计数");
}

/// 护栏：Agent 不能通过出生可达的 `install_tool_pack` 自开受限包。
///
/// 内置工具经 handler 直调核心函数，不经过 axum 中间件——HTTP 侧的角色门闩
/// 拦不住这条链路，主封堵必须落在 domain 并按 caller_type 分叉。
#[sqlx::test]
async fn test_install_tool_pack_rejects_restricted_pack_for_agent_caller(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);
    let agent = create_test_agent("EscalationGuardAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    let agent_ctx = ctx
        .to_builder()
        .caller_type(common::enums::CallerType::Agent)
        .agent_id(agent.id().to_string())
        .build();
    let err = domain
        .agent_manage()
        .install_tool_pack(agent_ctx.clone(), agent.id(), "admin")
        .await
        .unwrap_err();
    assert_eq!(err.code_enum(), common::error::ErrorCode::Forbidden);

    // 大小写 / 空白变体同样被拒（tag 归一化只用于边界判断，不改写写入值）
    let variant_err = domain
        .agent_manage()
        .install_tool_pack(agent_ctx, agent.id(), " ADMIN ")
        .await
        .unwrap_err();
    assert_eq!(variant_err.code_enum(), common::error::ErrorCode::Forbidden);

    // 边界在任何写库动作之前，installed_tags 不得被写入（含变体脏 tag）
    let packs = domain
        .agent_manage()
        .list_installed_tool_packs(ctx, agent.id())
        .await
        .unwrap();
    assert!(
        !packs.iter().any(|p| p.trim().eq_ignore_ascii_case("admin")),
        "Agent 自开 admin 包（含大小写/空白变体）必须被拒且不留痕：{packs:?}"
    );
}

/// 护栏：管理员 HTTP（caller_type=User）仍可显式授权受限包。
///
/// `publish_skill` 等能力刻意依赖「管理员给收口人 Agent 装 admin 包」，
/// 按身份分叉就是为了保住这条链路，不能把 admin 全局禁掉。
#[sqlx::test]
async fn test_install_tool_pack_allows_restricted_pack_for_admin_user(pool: SqlitePool) {
    let (domain, ctx, _temp_dir) = init_test_env_with_fs(pool);
    let agent = create_test_agent("AdminGrantedAgent");
    domain
        .agent_manage()
        .create_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    domain
        .agent_manage()
        .install_tool_pack(ctx.clone(), agent.id(), "admin")
        .await
        .expect("管理员显式授权 admin 包应放行");

    let packs = domain
        .agent_manage()
        .list_installed_tool_packs(ctx, agent.id())
        .await
        .unwrap();
    assert!(packs.contains(&"admin".to_string()));
}
