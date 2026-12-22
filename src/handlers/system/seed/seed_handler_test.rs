//! Seed Handler 集成测试
//!
//! 测试 handler 层的跨 domain 编排逻辑：
//! - assemble_snapshot_from_db: 各 domain 拉数据组装快照
//! - apply_snapshot_to_db: 各 domain upsert
//! - 往返一致性：导出 → 修改 → 导入 → 重新导出，验证字段更新

use crate::pkg::request_context_test_support::{init_service_for_test, new_test_ctx};
use common::enums::UserRole;
use sqlx::SqlitePool;
use std::collections::HashMap;

/// 初始化所有 domain（统一业务层初始化入口）
async fn init_test_env(pool: SqlitePool) -> crate::pkg::RequestContext {
    // 统一业务层初始化（config + ToolCallLogger + dao/dal/domain init_all）
    init_service_for_test();

    // 注意：Seed Handler 在生产中始终由管理员或 System 启动器调用（含创建/覆盖 TEMPLATE 内容），
    // 因此测试 ctx 直接赋予 SuperAdmin 角色，避免 HR 域资源级权限守卫拒绝写入跨用户的 TEMPLATE_* 技能等。
    let mut ctx = new_test_ctx("test-seed-handler-user", pool);
    ctx.user_role = Some(UserRole::SuperAdmin as i32);
    ctx
}

/// 把快照里的技能导出成技能包 map（导入侧按 `SkillDef.package` 取包）
async fn export_packages(
    ctx: crate::pkg::RequestContext,
    snapshot: &crate::service::domain::system::seed::defs::SeedSnapshot,
) -> HashMap<String, Vec<u8>> {
    super::export_packages(ctx, snapshot)
        .await
        .unwrap()
        .into_iter()
        .map(|p| (p.name, p.bytes))
        .collect()
}

/// 准备测试数据：1 个组织 + 1 个 SuperAdmin + 1 个 chat provider + 1 个 embedding provider + 1 个 Agent
async fn prepare_test_data(ctx: &crate::pkg::RequestContext) -> String {
    use crate::models::agent::{Agent, AgentPo};
    use crate::models::model_provider::ModelProvider;
    use crate::models::organization::OrganizationPo;
    use crate::models::user::UserPo;
    use common::enums::{AgentStatus, ModelCapability, ProviderType, UserRole};

    let org_dal = crate::service::dal::organization::dal();
    let user_dal = crate::service::dal::user::dal();
    let provider_dal = crate::service::dal::model_provider::dal();
    let agent_dal = crate::service::dal::agent::dal();

    let org_id = "TESTORG0001".to_string();
    let org = OrganizationPo::new(
        org_id.clone(),
        "测试组织".to_string(),
        "测试用组织".to_string(),
        None,
        org_id.clone(),
    );
    org_dal.create(ctx.clone(), &org).await.unwrap();

    let user_id = "TESTUSER000000001".to_string();
    let user = UserPo::new(
        user_id.clone(),
        org_id.clone(),
        "admin".to_string(),
        "管理员".to_string(),
        "admin@test.com".to_string(),
        "hashed_pwd".to_string(),
        UserRole::SuperAdmin,
        user_id.clone(),
    );
    user_dal.create(ctx.clone(), &user).await.unwrap();

    let mut chat_provider = ModelProvider::new(
        "OpenAI Chat".to_string(),
        ProviderType::OpenAI,
        ModelCapability::Agent,
        "gpt-4o".to_string(),
        String::new(),
        None,
        Some("对话模型".to_string()),
        user_id.clone(),
    );
    // 对话模型必须带上下文长度：seed 导入会拒绝缺失该字段的快照
    // （validate_provider_context_length），测试数据需与之对齐。
    chat_provider
        .po
        .set_config(&crate::models::model_provider::ModelProviderConfig {
            max_context_length: Some(128_000),
            ..Default::default()
        });
    provider_dal
        .create(ctx.clone(), &chat_provider)
        .await
        .unwrap();

    let embedding_provider = ModelProvider::new(
        "OpenAI Embedding".to_string(),
        ProviderType::OpenAI,
        ModelCapability::Embedding,
        "text-embedding-3-small".to_string(),
        String::new(),
        None,
        Some("向量模型".to_string()),
        user_id.clone(),
    );
    provider_dal
        .create(ctx.clone(), &embedding_provider)
        .await
        .unwrap();

    let mut agent_po = AgentPo::new(
        "前台 Agent".to_string(),
        vec!["feishu_reception".to_string()],
        "前台接待".to_string(),
        vec!["chat".to_string()],
        "测试灵魂".to_string(),
        chat_provider.po.id.clone(),
        user_id.clone(),
    );
    agent_po.id = format!("reception-{}", uuid::Uuid::now_v7());
    agent_po.status = AgentStatus::Onboarded;
    let agent = Agent::from_po(agent_po);
    agent_dal.create(ctx.clone(), &agent).await.unwrap();

    org_id
}

#[sqlx::test]
async fn test_assemble_snapshot_from_db_returns_valid_structure(pool: SqlitePool) {
    let ctx = init_test_env(pool).await;
    let org_id = prepare_test_data(&ctx).await;

    let snapshot = super::assemble_snapshot_from_db(ctx, &org_id, Some("测试".to_string()))
        .await
        .unwrap();

    assert_eq!(
        snapshot.version,
        crate::service::domain::system::seed::defs::SeedSnapshot::CURRENT_VERSION
    );
    assert_eq!(snapshot.organization.id, org_id);
    assert_eq!(snapshot.users.len(), 1);
    assert_eq!(snapshot.model_providers.len(), 2);
    assert_eq!(snapshot.agents.len(), 1);
    // 词表段接线：测试库无词表数据 → 空词表（export_lexicon 查询走通即通过）
    assert!(snapshot.ontology.is_empty());
    assert_eq!(
        snapshot.users[0].password_ref,
        crate::service::domain::system::seed::defs::PENDING_INPUT
    );
}

#[sqlx::test]
async fn test_apply_snapshot_with_preserve_ids_round_trip(pool: SqlitePool) {
    let ctx = init_test_env(pool).await;
    let org_id = prepare_test_data(&ctx).await;

    // 导出
    let snapshot = super::assemble_snapshot_from_db(ctx.clone(), &org_id, None)
        .await
        .unwrap();

    // 提供敏感字段
    let mut sensitive = HashMap::new();
    for u in &snapshot.users {
        sensitive.insert(
            format!("user:{}:password", u.id),
            "new_hashed_pwd".to_string(),
        );
    }
    for p in &snapshot.model_providers {
        sensitive.insert(format!("model_provider:{}:api_key", p.id), String::new());
    }

    // 修改快照模拟配置更新
    let mut modified = snapshot.clone();
    modified.agents[0].name = "修改后的 Agent".to_string();

    // 导入（技能包随快照一起走：主文件只有元信息）
    let packages = export_packages(ctx.clone(), &modified).await;
    let result = super::apply_snapshot_to_db(
        ctx,
        &modified,
        common::api::seed::ImportStrategy::PreserveIds,
        &sensitive,
        &packages,
    )
    .await
    .unwrap();

    // apply_snapshot_to_db 对快照中每个已存在的实体执行 upsert，
    // 因此 1 user + 2 providers + 1 agent = 4 个 updated 起步；
    // 策略 / MCP / 工具 / 渠道等全局段位若目标环境已存在同键记录，也各自计一次 updated。
    assert!(
        result.updated >= 4,
        "至少 4 个已存在实体被 upsert，实际 {}",
        result.updated
    );
    assert_eq!(result.created, 0);
}

#[sqlx::test]
async fn test_apply_snapshot_uses_target_org_and_keeps_agent_bindings(pool: SqlitePool) {
    let ctx = init_test_env(pool).await;
    let org_id = prepare_test_data(&ctx).await;

    // 给 Agent 配上小脑 / 耳朵 / 嘴巴（用户个性化配置，迁移必须带走）
    let hr = crate::service::domain::hr::domain();
    let provider_id = crate::service::domain::finance::domain()
        .model_provider_manage()
        .list_model_providers(ctx.clone())
        .await
        .unwrap()[0]
        .po
        .id
        .clone();
    let agent = hr
        .agent_manage()
        .get_agent(ctx.clone(), &agent_id(&ctx).await, Default::default())
        .await
        .unwrap()
        .unwrap();
    let mut agent_po = agent.po.clone();
    agent_po.cerebellum_provider_id = Some(provider_id.clone());
    agent_po.ear_provider_id = Some(provider_id.clone());
    agent_po.mouth_provider_id = Some(provider_id.clone());
    hr.agent_manage()
        .update_agent(ctx.clone(), &crate::models::agent::Agent::from_po(agent_po))
        .await
        .unwrap();

    // 导出：三个绑定必须进快照
    let mut snapshot = super::assemble_snapshot_from_db(ctx.clone(), &org_id, None)
        .await
        .unwrap();
    assert_eq!(
        snapshot.agents[0].cerebellum_provider_id.as_deref(),
        Some(provider_id.as_str())
    );
    assert_eq!(
        snapshot.agents[0].ear_provider_id.as_deref(),
        Some(provider_id.as_str())
    );
    assert_eq!(
        snapshot.agents[0].mouth_provider_id.as_deref(),
        Some(provider_id.as_str())
    );

    // 模拟目标环境：本地三项绑定是空的（新机器没有这些绑定）
    let mut local = hr
        .agent_manage()
        .get_agent(ctx.clone(), &agent_id(&ctx).await, Default::default())
        .await
        .unwrap()
        .unwrap();
    local.po.cerebellum_provider_id = None;
    local.po.ear_provider_id = None;
    local.po.mouth_provider_id = None;
    hr.agent_manage()
        .update_agent(ctx.clone(), &crate::models::agent::Agent::from_po(local.po))
        .await
        .unwrap();

    // 快照里换一个组织名，验证「组织资料按快照覆盖当前组织」
    snapshot.organization.name = "迁移后的组织".to_string();

    // 带组织上下文的 ctx：导入应把用户归到当前实例组织，而不是快照源组织
    let org_ctx = ctx
        .clone()
        .to_builder()
        .organization_id(org_id.clone())
        .build();
    super::apply_snapshot_to_db(
        org_ctx,
        &snapshot,
        common::api::seed::ImportStrategy::PreserveIds,
        &HashMap::new(),
        &HashMap::new(),
    )
    .await
    .unwrap();

    let org = crate::service::domain::organization::domain()
        .organization_manage()
        .get_by_id(ctx.clone(), &org_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(org.name, "迁移后的组织", "组织资料应被快照覆盖");

    let user = crate::service::domain::organization::domain()
        .user_manage()
        .get_user_by_id(ctx.clone(), &snapshot.users[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.organization_id, org_id, "用户必须归到当前实例组织");

    let restored = hr
        .agent_manage()
        .get_agent(ctx.clone(), &snapshot.agents[0].id, Default::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        restored.po.cerebellum_provider_id.as_deref(),
        Some(provider_id.as_str()),
        "小脑绑定应随快照恢复"
    );
    assert_eq!(
        restored.po.ear_provider_id.as_deref(),
        Some(provider_id.as_str())
    );
    assert_eq!(
        restored.po.mouth_provider_id.as_deref(),
        Some(provider_id.as_str())
    );
}

/// 取测试环境里唯一的 Agent ID（prepare_test_data 只建一个）
async fn agent_id(ctx: &crate::pkg::RequestContext) -> String {
    crate::service::domain::hr::domain()
        .agent_manage()
        .list_agents(ctx.clone())
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("prepare_test_data 应已建一个 Agent")
        .po
        .id
}

#[sqlx::test]
async fn test_apply_snapshot_dry_run_returns_diff_without_writing(pool: SqlitePool) {
    let ctx = init_test_env(pool).await;
    let org_id = prepare_test_data(&ctx).await;

    let snapshot = super::assemble_snapshot_from_db(ctx.clone(), &org_id, None)
        .await
        .unwrap();

    // DryRun 只算 diff，不导入技能 ⇒ 空包 map 即可
    let result = super::apply_snapshot_to_db(
        ctx,
        &snapshot,
        common::api::seed::ImportStrategy::DryRun,
        &HashMap::new(),
        &HashMap::new(),
    )
    .await
    .unwrap();

    assert!(result.diff.is_some());
    assert_eq!(result.created, 0); // DryRun 不写入
}

#[sqlx::test]
async fn test_apply_default_template_creates_template_entities(pool: SqlitePool) {
    let ctx = init_test_env(pool).await;
    // 注意：默认模板的 organization_id="TEMPLATE_ORG"，需要先创建组织
    use crate::models::organization::OrganizationPo;
    let org = OrganizationPo::new(
        "TEMPLATE_ORG".to_string(),
        "模板组织".to_string(),
        "测试".to_string(),
        None,
        "TEMPLATE_ORG".to_string(),
    );
    crate::service::dal::organization::dal()
        .create(ctx.clone(), &org)
        .await
        .unwrap();

    let snapshot = crate::service::domain::system::seed::default::embedded_default_snapshot();
    let packages = crate::service::domain::system::seed::default::embedded_default_skill_packages();

    let mut sensitive = HashMap::new();
    sensitive.insert(
        "user:TEMPLATE_ADMIN:password".to_string(),
        "hashed".to_string(),
    );
    // 模板 provider 的 api_key 注入空字符串：测试环境无真实模型凭据，
    // 空 key 会在 cortex DAO 层被前置校验快速拒绝（ConfigInvalid），
    // 向量化作为弱依赖降级，不影响实体创建主流程，也避免发起真实 HTTP 导致长时挂起。
    sensitive.insert(
        "model_provider:TEMPLATE_CHAT_PROVIDER:api_key".to_string(),
        String::new(),
    );
    sensitive.insert(
        "model_provider:TEMPLATE_EMBEDDING_PROVIDER:api_key".to_string(),
        String::new(),
    );

    let result = super::apply_snapshot_to_db(
        ctx.clone(),
        &snapshot,
        common::api::seed::ImportStrategy::PreserveIds,
        &sensitive,
        packages,
    )
    .await
    .unwrap();

    assert!(result.created > 0);

    // 模板里的对话模型必须把 config 一并落库（含 max_context_length）。
    // 漏掉这步会让 seed 导入的 Provider 退化成 threshold=0 —— ContextOverflowPolicy
    // 恒不命中，Agent 永不压缩上下文。
    let created_provider = crate::service::domain::finance::domain()
        .model_provider_manage()
        .get_model_provider(ctx.clone(), "TEMPLATE_CHAT_PROVIDER")
        .await
        .unwrap()
        .expect("TEMPLATE_CHAT_PROVIDER 应已创建");
    assert_eq!(
        created_provider.po.config().max_context_length,
        Some(128_000),
        "默认模板的对话模型应带上 max_context_length"
    );

    // Agent 写入后已调用 train_agent：技能先于 Agent 导入，副本应已复制到 Agent 目录
    let copies = crate::service::domain::hr::domain()
        .skill_manage()
        .list_for_agent(ctx, "TEMPLATE_RECEPTION_AGENT")
        .await
        .unwrap();
    assert!(
        copies
            .iter()
            .any(|s| s.po.parent_skill_id == "TEMPLATE_USER_RECEPTION"),
        "导入的 Onboarded Agent 应已安装 reception 技能副本，实际: {:?}",
        copies
            .iter()
            .map(|s| s.po.parent_skill_id.as_str())
            .collect::<Vec<_>>()
    );
}

/// 应用默认模板（ApplyTemplate）对已存在 Agent：身份字段按模板对齐，
/// 现场配置（模型绑定 / 生命周期状态 / 类型 / 运行时配置 / 三项语音绑定）不得被覆盖
#[sqlx::test]
async fn test_apply_default_template_preserves_existing_agent_config(pool: SqlitePool) {
    let ctx = init_test_env(pool).await;
    use crate::models::organization::OrganizationPo;
    let org = OrganizationPo::new(
        "TEMPLATE_ORG".to_string(),
        "模板组织".to_string(),
        "测试".to_string(),
        None,
        "TEMPLATE_ORG".to_string(),
    );
    crate::service::dal::organization::dal()
        .create(ctx.clone(), &org)
        .await
        .unwrap();

    let snapshot = crate::service::domain::system::seed::default::embedded_default_snapshot();
    let packages = crate::service::domain::system::seed::default::embedded_default_skill_packages();
    let mut sensitive = HashMap::new();
    sensitive.insert(
        "user:TEMPLATE_ADMIN:password".to_string(),
        "hashed".to_string(),
    );
    sensitive.insert(
        "model_provider:TEMPLATE_CHAT_PROVIDER:api_key".to_string(),
        String::new(),
    );
    sensitive.insert(
        "model_provider:TEMPLATE_EMBEDDING_PROVIDER:api_key".to_string(),
        String::new(),
    );

    // 第一次应用模板：创建模板实体
    super::apply_snapshot_to_db_with_progress(
        ctx.clone(),
        &snapshot,
        common::api::seed::ImportStrategy::PreserveIds,
        &sensitive,
        packages,
        super::SeedApplyMode::ApplyTemplate,
        &|_, _| {},
    )
    .await
    .unwrap();

    // 模拟用户现场配置
    let hr = crate::service::domain::hr::domain();
    let mut agent = hr
        .agent_manage()
        .get_agent(ctx.clone(), "TEMPLATE_RECEPTION_AGENT", Default::default())
        .await
        .unwrap()
        .unwrap();
    agent.po.name = "我的前台".to_string();
    agent.po.model_provider_id = "USER_CHAT_PROVIDER".to_string();
    agent.po.status = common::enums::AgentStatus::Incubating;
    agent.po.kind = common::enums::AgentKind::Cli;
    agent.po.cerebellum_provider_id = Some("USER_CHAT_PROVIDER".to_string());
    agent.po.ear_provider_id = Some("USER_CHAT_PROVIDER".to_string());
    agent.po.mouth_provider_id = Some("USER_CHAT_PROVIDER".to_string());
    agent.po.runtime_config = serde_json::json!({
        "max_thinking_depth": 42,
        "thinking_intensity": 80,
        "installed_tags": ["custom_tag"],
        "installed_skill_packs": ["custom_pack"]
    })
    .to_string();
    hr.agent_manage()
        .update_agent(ctx.clone(), &agent)
        .await
        .unwrap();

    // 再次应用模板（覆盖策略）：身份对齐，现场配置保护
    super::apply_snapshot_to_db_with_progress(
        ctx.clone(),
        &snapshot,
        common::api::seed::ImportStrategy::PreserveIds,
        &sensitive,
        packages,
        super::SeedApplyMode::ApplyTemplate,
        &|_, _| {},
    )
    .await
    .unwrap();

    let after = hr
        .agent_manage()
        .get_agent(ctx.clone(), "TEMPLATE_RECEPTION_AGENT", Default::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.po.name, "前台接待", "身份字段仍按模板对齐");
    assert_eq!(
        after.po.model_provider_id, "USER_CHAT_PROVIDER",
        "应用模板不得覆盖用户模型绑定"
    );
    assert_eq!(
        after.po.status,
        common::enums::AgentStatus::Incubating,
        "应用模板不得覆盖生命周期状态"
    );
    assert_eq!(
        after.po.kind,
        common::enums::AgentKind::Cli,
        "应用模板不得覆盖 Agent 类型"
    );
    assert_eq!(
        after.po.cerebellum_provider_id.as_deref(),
        Some("USER_CHAT_PROVIDER")
    );
    assert_eq!(
        after.po.ear_provider_id.as_deref(),
        Some("USER_CHAT_PROVIDER")
    );
    assert_eq!(
        after.po.mouth_provider_id.as_deref(),
        Some("USER_CHAT_PROVIDER")
    );
    let cfg: serde_json::Value = serde_json::from_str(&after.po.runtime_config).unwrap();
    assert_eq!(cfg["max_thinking_depth"], 42, "应用模板不得重置思考深度");
    assert_eq!(cfg["thinking_intensity"], 80, "应用模板不得清空思考强度");
    let tags: Vec<&str> = cfg["installed_tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(tags.contains(&"custom_tag"), "已装自定义工具包应保留");
    assert!(tags.contains(&"neural"), "seed 新增的默认工具包应补齐");
    let packs: Vec<&str> = cfg["installed_skill_packs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(packs.contains(&"custom_pack"), "已装自定义技能包应保留");
    assert!(packs.contains(&"reception"), "seed 新增的默认技能包应补齐");
}

/// 同步预置技能不得改写用户设置的技能状态（草稿/归档的预置技能不能被重新启用，
/// 否则 update_skill 会拒绝「非 Published → Published」跃迁而让同步直接失败）
#[sqlx::test]
async fn test_apply_single_preset_skill_preserves_existing_status(pool: SqlitePool) {
    let ctx = init_test_env(pool).await;
    let snapshot = crate::service::domain::system::seed::default::embedded_default_snapshot();
    let packages = crate::service::domain::system::seed::default::embedded_default_skill_packages();
    let skill_def = &snapshot.skills[0];

    super::apply_single_preset_skill(ctx.clone(), skill_def, None, false, packages)
        .await
        .unwrap();

    // 用户把预置技能改成草稿（非 Published）
    let hr = crate::service::domain::hr::domain();
    let mut skill = hr
        .skill_manage()
        .get_skill(ctx.clone(), &skill_def.id)
        .await
        .unwrap()
        .unwrap();
    skill.po.status = common::enums::SkillStatus::Draft;
    hr.skill_manage()
        .update_skill(
            ctx.clone(),
            crate::service::domain::hr::UpdateSkillParams {
                skill: &skill,
                imports: vec![],
                file_deletes: vec![],
                remote_source: None,
            },
        )
        .await
        .unwrap();

    // 再次同步（覆盖）：不得把状态改回 Published
    let action = super::apply_single_preset_skill(ctx.clone(), skill_def, None, false, packages)
        .await
        .unwrap();
    assert_eq!(action, super::PresetSkillAction::Updated);

    let after = hr
        .skill_manage()
        .get_skill(ctx.clone(), &skill_def.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.po.status,
        common::enums::SkillStatus::Draft,
        "同步不得改写用户设置的技能状态"
    );
}

/// 导入快照时，对话类模型缺 `max_context_length` 必须 fail-fast 拒绝。
///
/// 缺该字段的 Provider 落库后 threshold=0 → Agent 永不压缩上下文，等同模型信息不完整，
/// 因此与"缺敏感字段"同级拦截。
#[sqlx::test]
async fn test_apply_snapshot_rejects_chat_provider_without_context_length(pool: SqlitePool) {
    use common::enums::ModelCapability;

    let ctx = init_test_env(pool).await;
    let org_id = prepare_test_data(&ctx).await;

    let mut snapshot = super::assemble_snapshot_from_db(ctx.clone(), &org_id, None)
        .await
        .unwrap();

    // 抹掉对话模型的 config，模拟外部快照漏填
    for p in &mut snapshot.model_providers {
        if p.capability == ModelCapability::Agent as i32 {
            p.config = "{}".to_string();
        }
    }

    // 注意：此处 sensitive_values 为空——快照中的实体均已存在，敏感字段校验应放行，
    // 从而让失败原因唯一地落在上下文长度校验上（Provider 阶段就失败，够不到技能导入）。
    let err = super::apply_snapshot_to_db(
        ctx,
        &snapshot,
        common::api::seed::ImportStrategy::PreserveIds,
        &HashMap::new(),
        &HashMap::new(),
    )
    .await
    .unwrap_err();

    assert!(
        err.to_string().contains("max_context_length"),
        "应因缺少 max_context_length 被拒绝，实际错误: {}",
        err
    );
}

/// 预置 Agent 同步：缺失新建（不绑模型，停留 Incubating）→ 在用跳过/覆盖（模型绑定保留）
/// → 软删恢复（模型绑定保留本地现值，不被 seed 占位符冲掉）
#[sqlx::test]
async fn test_apply_single_preset_agent(pool: SqlitePool) {
    use crate::handlers::system::seed::{PresetAgentAction, apply_single_preset_agent};
    use crate::service::domain::finance;
    use crate::service::domain::hr;
    use common::enums::AgentStatus;

    let ctx = init_test_env(pool).await;
    let _org_id = prepare_test_data(&ctx).await;

    let snapshot = crate::service::domain::system::seed::default::embedded_default_snapshot();
    let agent_def = snapshot
        .agents
        .iter()
        .find(|a| a.id == "TEMPLATE_RECEPTION_AGENT")
        .expect("seed 应包含 TEMPLATE_RECEPTION_AGENT");

    // 1. 完全缺失 + OnlyMissing → 新建；模型绑定不在同步范围内 → 不绑模型，停留 Incubating
    let action = apply_single_preset_agent(ctx.clone(), agent_def, true)
        .await
        .unwrap();
    assert_eq!(action, PresetAgentAction::Created);
    let agent = hr::domain()
        .agent_manage()
        .get_agent(ctx.clone(), &agent_def.id, Default::default())
        .await
        .unwrap()
        .expect("新建的预置 Agent 应可见");
    assert_eq!(agent.po.status, AgentStatus::Incubating);
    assert!(
        agent.po.model_provider_id.is_empty(),
        "同步不负责模型绑定，新建的 Agent 不应自动绑模型"
    );

    // 2. 在用 + OnlyMissing → 跳过
    let action = apply_single_preset_agent(ctx.clone(), agent_def, true)
        .await
        .unwrap();
    assert_eq!(action, PresetAgentAction::Skipped);

    // 给该 Agent 配一个本地模型（模拟用户自行配置），验证后续覆盖/恢复都不冲掉它
    let chat_provider = finance::domain()
        .model_provider_manage()
        .list_model_providers(ctx.clone())
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.po.capability == common::enums::ModelCapability::Agent)
        .expect("prepare_test_data 应已创建 chat provider");
    let mut with_model = agent.clone();
    with_model.po.model_provider_id = chat_provider.po.id.clone();
    // 小脑 / 耳朵 / 嘴巴也是用户本地配置：同步（全列覆盖）不得清空
    with_model.po.cerebellum_provider_id = Some(chat_provider.po.id.clone());
    with_model.po.ear_provider_id = Some(chat_provider.po.id.clone());
    with_model.po.mouth_provider_id = Some(chat_provider.po.id.clone());
    // Agent 类型也是用户现场配置，同步不得改回 seed 的 Local
    with_model.po.kind = common::enums::AgentKind::Cli;
    // runtime_config 里的用户个性化配置（思考强度 / 思考深度 / 已装自定义包）也不得被覆盖清掉
    with_model.po.runtime_config = serde_json::json!({
        "max_thinking_depth": 42,
        "thinking_intensity": 80,
        "installed_tags": ["custom_tag"],
        "installed_skill_packs": ["custom_pack"]
    })
    .to_string();
    let created_at = with_model.po.created_at;
    let created_by = with_model.po.created_by.clone();
    hr::domain()
        .agent_manage()
        .update_agent(ctx.clone(), &with_model)
        .await
        .unwrap();

    // 3. 在用 + Overwrite → 基础身份字段对齐 seed；生命周期状态与模型绑定不动
    let action = apply_single_preset_agent(ctx.clone(), agent_def, false)
        .await
        .unwrap();
    assert_eq!(action, PresetAgentAction::Updated);
    let agent = hr::domain()
        .agent_manage()
        .get_agent(ctx.clone(), &agent_def.id, Default::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(agent.po.name, agent_def.name);
    assert_eq!(agent.po.soul, agent_def.soul);
    assert_eq!(agent.po.status, AgentStatus::Incubating);
    assert_eq!(
        agent.po.model_provider_id, chat_provider.po.id,
        "覆盖不应冲掉用户本地配置的模型"
    );
    assert_eq!(
        agent.po.cerebellum_provider_id.as_deref(),
        Some(chat_provider.po.id.as_str()),
        "覆盖不应清空小脑（决策）模型绑定"
    );
    assert_eq!(
        agent.po.ear_provider_id.as_deref(),
        Some(chat_provider.po.id.as_str()),
        "覆盖不应清空耳朵（ASR）模型绑定"
    );
    assert_eq!(
        agent.po.mouth_provider_id.as_deref(),
        Some(chat_provider.po.id.as_str()),
        "覆盖不应清空嘴巴（TTS）模型绑定"
    );
    assert_eq!(agent.po.created_at, created_at, "覆盖不应重置创建时间");
    assert_eq!(agent.po.created_by, created_by, "覆盖不应改写创建者");
    assert_eq!(
        agent.po.kind,
        common::enums::AgentKind::Cli,
        "覆盖不应改写用户设置的 Agent 类型"
    );
    // runtime_config 合并：用户配置保留，seed 新增包标签补齐
    let cfg: serde_json::Value = serde_json::from_str(&agent.po.runtime_config).unwrap();
    assert_eq!(
        cfg["max_thinking_depth"], 42,
        "覆盖不应重置用户调过的思考深度"
    );
    assert_eq!(cfg["thinking_intensity"], 80, "覆盖不应清空思考强度配置");
    let tags: Vec<&str> = cfg["installed_tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(tags.contains(&"custom_tag"), "用户后装的工具包标签应保留");
    assert!(
        tags.contains(&"neural"),
        "seed 新增的默认工具包标签应补齐，实际: {tags:?}"
    );
    let packs: Vec<&str> = cfg["installed_skill_packs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(packs.contains(&"custom_pack"), "用户后装的技能包标签应保留");
    assert!(
        packs.contains(&"reception"),
        "seed 新增的默认技能包标签应补齐，实际: {packs:?}"
    );

    // 4. 软删（误删）+ OnlyMissing → 恢复；状态回 seed 定义，模型绑定保留本地现值
    hr::domain()
        .agent_manage()
        .delete_agent(ctx.clone(), &agent)
        .await
        .unwrap();
    assert!(
        hr::domain()
            .agent_manage()
            .get_agent(ctx.clone(), &agent_def.id, Default::default())
            .await
            .unwrap()
            .is_none(),
        "软删后 get_agent 应不可见"
    );
    let action = apply_single_preset_agent(ctx.clone(), agent_def, true)
        .await
        .unwrap();
    assert_eq!(action, PresetAgentAction::Restored);
    let agent = hr::domain()
        .agent_manage()
        .get_agent(ctx.clone(), &agent_def.id, Default::default())
        .await
        .unwrap()
        .expect("恢复后的预置 Agent 应可见");
    assert_eq!(
        agent.po.status,
        AgentStatus::from_i32(agent_def.status),
        "恢复后状态应回到 seed 定义（PendingOnboard）"
    );
    assert_eq!(agent.po.name, agent_def.name);
    assert_eq!(
        agent.po.model_provider_id, chat_provider.po.id,
        "恢复不应冲掉软删行原有的模型绑定"
    );
    assert_eq!(
        agent.po.cerebellum_provider_id.as_deref(),
        Some(chat_provider.po.id.as_str()),
        "恢复不应冲掉软删行原有的小脑绑定"
    );
    assert_eq!(
        agent.po.ear_provider_id.as_deref(),
        Some(chat_provider.po.id.as_str()),
        "恢复不应冲掉软删行原有的耳朵绑定"
    );
    assert_eq!(
        agent.po.mouth_provider_id.as_deref(),
        Some(chat_provider.po.id.as_str()),
        "恢复不应冲掉软删行原有的嘴巴绑定"
    );
    assert_eq!(agent.po.created_at, created_at, "恢复不应重置创建时间");
    assert_eq!(agent.po.created_by, created_by, "恢复不应改写创建者");
    assert_eq!(
        agent.po.kind,
        common::enums::AgentKind::Cli,
        "恢复不应改写软删行原有的 Agent 类型"
    );
    let cfg: serde_json::Value = serde_json::from_str(&agent.po.runtime_config).unwrap();
    assert_eq!(
        cfg["max_thinking_depth"], 42,
        "恢复不应重置用户调过的思考深度"
    );
    assert!(
        cfg["installed_tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "custom_tag"),
        "恢复应保留软删行原有的已装工具包标签"
    );
}

/// 预置词表同步守卫①：Overwrite 覆写生效且永不触碰边界成立
///
/// 覆盖路径逐点断言（TL 裁定口径）：业务字段（display_name / direction）按 seed 覆写；
/// term_key / id / status / created_at 保持本地原值；退役行整体跳过不覆写不复活；
/// updated 计数 = 执行覆写动作的条目数（非实际字段变化数）；preview retired_count
/// 冒烟对账。随 seed 的 21 关系词全量入库后，后续 OnlyMissing 复调 created=0
/// 幂等性同链验证。
#[sqlx::test]
async fn test_sync_preset_ontology_overwrite_strategy(pool: SqlitePool) {
    use crate::handlers::system::seed::sync_preset_ontology::{
        preview_preset_ontology, sync_preset_ontology,
    };
    use crate::service::domain::hr;
    use common::api::ontology::{PresetOntologySyncStrategy, SyncPresetOntologyRequest};

    let ctx = init_test_env(pool).await;
    let _org_id = prepare_test_data(&ctx).await;

    // 注入一版本地值（模拟管理页本地修改），为后续 Overwrite 断言提供基线
    let domain = hr::domain();
    let class_domain = domain.ontology_domain();
    class_domain
        .create_class(
            ctx.clone(),
            &crate::models::ontology::OntologyClass::from_po(
                crate::models::ontology::OntologyClassPo::new(
                    "agent",
                    "本地展示名 Agent",
                    "本地描述（将被 seed 覆写）",
                    "[]",
                ),
            ),
        )
        .await
        .unwrap();

    // Overwrite 全量注入 seed
    let report = sync_preset_ontology(
        ctx.clone(),
        SyncPresetOntologyRequest {
            strategy: PresetOntologySyncStrategy::Overwrite,
        },
    )
    .await
    .unwrap();
    assert!(report.created > 0, "缺失条目应被新建");
    assert!(
        report.updated > 0,
        "本地已有条目应执行覆写动作（updated 计数口径=动作数）"
    );

    // 本地修改被 seed 值覆写 + term_key / created_at / id 保持本地原值
    let class = crate::service::dal::ontology::dal()
        .find_class_by_term_key(ctx.clone(), "agent")
        .await
        .unwrap()
        .expect("agent 应已入库");
    assert_eq!(class.po.display_name, "智能体");
    assert_eq!(class.po.description, "具备大脑与认知能力的自主执行实体");

    // 关系词 direction 随 seed 落库（related=undirected / contains=directed）
    let related = crate::service::dal::ontology::dal()
        .find_relation_type_by_term_key(ctx.clone(), "related")
        .await
        .unwrap()
        .expect("related 应已入库");
    assert_eq!(related.po.direction, "undirected");
    let contains = crate::service::dal::ontology::dal()
        .find_relation_type_by_term_key(ctx.clone(), "contains")
        .await
        .unwrap()
        .expect("contains 应已入库");
    assert_eq!(contains.po.direction, "directed");
    // seed 展示名同步覆写（contains 本地原为「包含」，仅补缺注入不产生差异）
    assert_eq!(contains.po.display_name, "包含");

    // 退役行整体跳过：retire 后再次 Overwrite，updated 不含该行且状态保持 Retired
    hr::domain()
        .ontology_domain()
        .retire_relation_type(ctx.clone(), &related.po.id)
        .await
        .unwrap();
    let before = crate::service::dal::ontology::dal()
        .find_relation_type_by_term_key(ctx.clone(), "related")
        .await
        .unwrap()
        .unwrap();
    let report2 = sync_preset_ontology(
        ctx.clone(),
        SyncPresetOntologyRequest {
            strategy: PresetOntologySyncStrategy::Overwrite,
        },
    )
    .await
    .unwrap();
    let after = crate::service::dal::ontology::dal()
        .find_relation_type_by_term_key(ctx.clone(), "related")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.po.status, common::enums::OntologyStatus::Retired);
    assert_eq!(after.po.display_name, before.po.display_name);
    assert_eq!(after.po.direction, before.po.direction);

    // preview retired_count 冒烟：seed 21 词中仅 related 退役
    let preview = preview_preset_ontology(ctx.clone(), Default::default())
        .await
        .unwrap();
    assert_eq!(preview.retired_count, 1);

    // 同链幂等性：同一策略复调，created=0（缺失条目上一轮已建齐）
    assert_eq!(report2.created, 0, "重复 Overwrite 不应重复新建");
}

/// 预置词表同步守卫②：缺省（不传 strategy）与历史行为逐字节一致
///
/// serde default=OnlyMissing 兼容守卫：空请求体走仅补缺路径，已存在条目
/// 跳过、无覆写动作（updated=0），审计与响应计数形态与历史一致。
#[sqlx::test]
async fn test_sync_preset_ontology_default_is_only_missing(pool: SqlitePool) {
    use crate::handlers::system::seed::sync_preset_ontology::sync_preset_ontology;
    use common::api::ontology::SyncPresetOntologyRequest;

    let ctx = init_test_env(pool).await;
    let _org_id = prepare_test_data(&ctx).await;

    // 空请求体（serde default 生效）→ 仅补缺注入 seed
    let report = sync_preset_ontology(ctx.clone(), SyncPresetOntologyRequest::default())
        .await
        .unwrap();
    assert!(report.created > 0);
    assert_eq!(report.updated, 0, "缺省策略不得产生覆写动作");
    assert!(report.skipped == 0, "空库仅补缺首轮无跳过");
    assert_eq!(
        report.created + report.skipped,
        report.total,
        "created + skipped 应对账 seed 总数"
    );

    // 复调幂等：全部计入 skipped，created=updated=0
    let report2 = sync_preset_ontology(ctx.clone(), SyncPresetOntologyRequest::default())
        .await
        .unwrap();
    assert_eq!(report2.created, 0);
    assert_eq!(report2.updated, 0);
    assert_eq!(report2.skipped, report2.total);
}

/// 端到端：导出（主文件只记元信息 + 技能包）→ 打整包 → 拆包 → 导入还原
///
/// 这条把「主文件不再内嵌内容」和「技能包整包搬运」两条约定钉在一起：
/// 只要 assemble 填的 package 名与打包侧不一致，这里就会失败。
#[sqlx::test]
async fn test_skill_content_round_trip_through_bundle(pool: SqlitePool) {
    use crate::models::skill::{SKILL_MAIN_FILE, Skill, SkillFile, SkillPo};
    use crate::service::domain::hr::{CreateSkillParams, SkillFileImport, UpdateSkillParams};
    use crate::service::domain::system::seed::bundle;
    use common::enums::skill::SkillAuthorType;

    let ctx = init_test_env(pool).await;
    let org_id = prepare_test_data(&ctx).await;

    // 1. 建一个带二进制附件 + 可执行脚本的技能
    let skill_id = format!("PKGSRC{}", uuid::Uuid::now_v7());
    let po = SkillPo::new(
        skill_id.clone(),
        "整包往返技能".to_string(),
        "带二进制附件".to_string(),
        vec!["test".to_string()],
        "coding".to_string(),
        String::new(),
        "TEMPLATE_ADMIN".to_string(),
        SkillAuthorType::User,
        format!("skills/{skill_id}"),
    );
    let mut skill = Skill::from_po(po);
    skill.files.push(SkillFile {
        filename: SKILL_MAIN_FILE.to_string(),
        file_size: 8,
        content: Some("# 引导\n".to_string()),
        abs_path: std::path::PathBuf::new(),
        is_main: true,
        executable: false,
    });

    let binary: Vec<u8> = vec![0x00, 0xFF, 0xFE, 0x01, 0x80];
    let hr = crate::service::domain::hr::domain();
    hr.skill_manage()
        .create_skill(ctx.clone(), CreateSkillParams::from_skill(&skill))
        .await
        .unwrap();
    hr.skill_manage()
        .update_skill(
            ctx.clone(),
            UpdateSkillParams {
                skill: &skill,
                imports: vec![
                    SkillFileImport {
                        target_path: Some("scripts/run.sh".to_string()),
                        source_abs_path: None,
                        content_bytes: Some(b"echo hi".to_vec()),
                        suggested_name: None,
                        executable: Some(true),
                    },
                    SkillFileImport {
                        target_path: Some("assets/blob.bin".to_string()),
                        source_abs_path: None,
                        content_bytes: Some(binary.clone()),
                        suggested_name: None,
                        executable: None,
                    },
                ],
                file_deletes: Vec::new(),
                remote_source: None,
            },
        )
        .await
        .unwrap();

    // 2. 导出：主文件只记元信息，内容登记到技能包
    let snapshot = super::assemble_snapshot_from_db(ctx.clone(), &org_id, None)
        .await
        .unwrap();
    let skill_def = snapshot
        .skills
        .iter()
        .find(|s| s.id == skill_id)
        .expect("快照应包含源技能");
    assert_eq!(
        skill_def.package,
        bundle::skill_package_name(&skill_id),
        "package 名必须由 skill_id 推导"
    );

    // 3. 打整包 → 拆包（技能包 + Agent 档案包各随快照走）
    let packages = super::export_packages(ctx.clone(), &snapshot)
        .await
        .unwrap();
    assert_eq!(packages.len(), 2);
    let bundle_bytes = bundle::build_bundle(&snapshot, &packages).unwrap();
    let (loaded, loaded_packages) = bundle::read_bundle(&bundle_bytes).unwrap();

    // 4. 删掉磁盘上的附件，再用包导回（证明内容确实来自包，而不是本来就在）
    hr.skill_manage()
        .update_skill(
            ctx.clone(),
            UpdateSkillParams {
                skill: &skill,
                imports: vec![],
                file_deletes: vec!["scripts/run.sh", "assets/blob.bin"],
                remote_source: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        hr.skill_manage()
            .list_skill_files(ctx.clone(), &skill_id)
            .await
            .unwrap()
            .unwrap()
            .len(),
        1,
        "删附件后应只剩主文件"
    );

    super::apply_snapshot_to_db(
        ctx.clone(),
        &loaded,
        common::api::seed::ImportStrategy::PreserveIds,
        &HashMap::new(),
        &loaded_packages,
    )
    .await
    .unwrap();

    // 5. 校验还原结果：文件齐全、二进制字节一致、可执行位在
    let files = hr
        .skill_manage()
        .list_skill_files(ctx.clone(), &skill_id)
        .await
        .unwrap()
        .unwrap();
    for name in [SKILL_MAIN_FILE, "scripts/run.sh", "assets/blob.bin"] {
        assert!(
            files.iter().any(|f| f.filename == name),
            "整包导入后应存在 {name}"
        );
    }
    assert_eq!(
        hr.skill_manage()
            .read_skill_file_bytes(ctx.clone(), &skill_id, "assets/blob.bin")
            .await
            .unwrap()
            .unwrap(),
        binary,
        "二进制附件必须字节级还原"
    );
    let sh = files
        .iter()
        .find(|f| f.filename == "scripts/run.sh")
        .unwrap();
    assert!(sh.executable, "脚本可执行位必须还原");
}

/// 主文件登记了技能包但压缩包里没有 → 必须明确失败，不能静默导入一个空技能
///
/// 静默降级是旧实现的病根（附件读失败被吞成空内容），这里把兜底堵死。
#[sqlx::test]
async fn test_apply_skill_rejects_missing_package(pool: SqlitePool) {
    use crate::service::domain::system::seed::bundle;
    use crate::service::domain::system::seed::defs::SkillDef;

    let ctx = init_test_env(pool).await;
    let _org_id = prepare_test_data(&ctx).await;

    let skill_def = SkillDef {
        id: "PKGMISSING0001".to_string(),
        name: "缺包技能".to_string(),
        description: String::new(),
        tags: vec![],
        category: "coding".to_string(),
        parent_skill_id: String::new(),
        author_id: "TEMPLATE_ADMIN".to_string(),
        author_type: 0,
        status: 1,
        content_path: "skills/pkgmissing".to_string(),
        package: bundle::skill_package_name("PKGMISSING0001"),
    };

    let err = super::apply_single_preset_skill(ctx, &skill_def, None, false, &HashMap::new())
        .await
        .expect_err("缺包必须失败");
    let msg = format!("{err}");
    assert!(
        msg.contains("缺少技能包"),
        "错误应说明缺的是哪个技能包: {msg}"
    );
}

/// 新段位（策略 / MCP / 自建工具 / 绑定 / 消息渠道）端到端：
/// 导出脱敏 → 打整包 → 拆包 → 导入还原
///
/// 三条硬约束钉在一起：
/// 1. 渠道密钥导出必须脱敏（明文不得出现在主文件里）；
/// 2. MCP 连接 URL 必须**原样**导出（管理面脱敏版导过去会连不通）；
/// 3. 工具借用关系随包往返（解绑后再导入能重建）。
#[sqlx::test]
async fn test_new_segments_round_trip_and_secret_redaction(pool: SqlitePool) {
    use crate::models::mcp_server::{McpServer, McpServerConfig, McpTransport};
    use crate::models::message_channel::{ChannelConfig, MessageChannel, MessageChannelPo};
    use crate::models::policy::PolicyDefinitionPo;
    use crate::models::tool::{Tool, ToolPo};
    use crate::service::domain::system::seed::bundle;
    use common::enums::{ChannelType, ToolProtocol};

    let ctx = init_test_env(pool).await;
    let org_id = prepare_test_data(&ctx).await;
    let user_id = "TESTUSER000000001".to_string();
    let agent_id = crate::service::domain::hr::domain()
        .agent_manage()
        .list_agents(ctx.clone())
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("prepare_test_data 应已建一个 Agent")
        .po
        .id;

    // 策略：一个定义 + 一个内置脚本片段 + 一个内置脚本集
    let builtin = crate::service::dao::policy::seed::builtin_policies();
    let system_domain = crate::service::domain::system::domain();
    let policy = system_domain.policy_config();
    policy
        .save_definition(
            ctx.clone(),
            &PolicyDefinitionPo {
                name: "seed_test_def".to_string(),
                kind: "threshold".to_string(),
                params_json: r#"{"value":1}"#.to_string(),
                status: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let fragment_name = builtin.fragments[0].name.clone();
    let set_name = builtin.sets[0].name.clone();
    policy
        .save_fragment(ctx.clone(), &builtin.fragments[0])
        .await
        .unwrap();
    policy
        .save_set(ctx.clone(), &builtin.sets[0])
        .await
        .unwrap();

    // MCP Server：URL 带 query 密钥，导出必须原样带走（不是管理面的 [REDACTED]）
    let mut mcp_config = McpServerConfig::default_streamable_http();
    mcp_config.url = Some("https://mcp.example.com/sse?key=real-key".to_string());
    crate::service::domain::finance::domain()
        .mcp_server_manage()
        .create_mcp_server(
            ctx.clone(),
            &McpServer::new(
                "MCPSEEDTEST".to_string(),
                "seed-mcp".to_string(),
                McpTransport::StreamableHttp,
                mcp_config,
                Some(user_id.clone()),
            ),
        )
        .await
        .unwrap();

    // 自建 HTTP 工具 + 绑定到 Agent
    let tool_po = ToolPo::new(
        String::new(),
        "seed-http-tool".to_string(),
        "seed 往返测试工具".to_string(),
        ToolProtocol::Http,
        serde_json::json!({
            "actions": [{
                "action": "search",
                "description": "关键词搜索",
                "method": "GET",
                "url": "https://api.example.com/search"
            }],
            "timeout_ms": 1000,
            "response_max_bytes": 1024
        }),
        None,
        vec!["seed_test".to_string()],
        Some(user_id.clone()),
    );
    let tool = Tool::from_po_for_management(tool_po);
    let tool_id = tool.po.id.clone();
    crate::service::domain::finance::domain()
        .tool_provider_manage()
        .create_tool(ctx.clone(), &tool)
        .await
        .unwrap();
    crate::service::domain::finance::domain()
        .tool_provider_manage()
        .bind_tool_to_agent(ctx.clone(), &agent_id, &tool_id)
        .await
        .unwrap();

    // 消息渠道：明文密钥必须被导出脱敏
    let channel_config = ChannelConfig {
        slack_bot_token: Some("xoxb-secret".to_string()),
        ..Default::default()
    };
    let channel = MessageChannel::from_po(MessageChannelPo::new(
        "CHSEEDTEST".to_string(),
        org_id.clone(),
        user_id.clone(),
        None,
        ChannelType::Webhook,
        "seed 测试渠道".to_string(),
        Some("https://example.com/hook".to_string()),
        Some("plain-secret".to_string()),
        Some("plain-sign".to_string()),
        channel_config,
        user_id.clone(),
    ));
    crate::service::domain::finance::domain()
        .message_channel_manage()
        .create_message_channel(ctx.clone(), &channel)
        .await
        .unwrap();

    // 1. 导出：新段位齐全，密钥脱敏、MCP URL 保真
    let snapshot = super::assemble_snapshot_from_db(ctx.clone(), &org_id, None)
        .await
        .unwrap();
    assert_eq!(snapshot.policy.definitions.len(), 1);
    assert!(
        snapshot
            .policy
            .fragments
            .iter()
            .any(|f| f.name == fragment_name)
    );
    assert!(snapshot.policy.sets.iter().any(|s| s.name == set_name));
    assert!(snapshot.mcp_servers.iter().any(|m| m.id == "MCPSEEDTEST"));
    assert!(snapshot.tools.iter().any(|t| t.id == tool_id));
    assert!(
        snapshot
            .agent_tools
            .iter()
            .any(|b| b.agent_id == agent_id && b.tool_id == tool_id)
    );
    let channel_def = snapshot
        .message_channels
        .iter()
        .find(|c| c.id == "CHSEEDTEST")
        .expect("快照应包含测试渠道");
    assert_eq!(channel_def.access_token_ref, super::PENDING_INPUT);
    assert_eq!(channel_def.secret_ref, super::PENDING_INPUT);
    assert_eq!(
        channel_def.config.slack_bot_token.as_deref(),
        Some(super::PENDING_INPUT),
        "配置里的 bot token 也必须脱敏"
    );

    let manifest = serde_json::to_string(&snapshot).unwrap();
    assert!(
        !manifest.contains("plain-secret"),
        "主文件不得出现渠道明文密钥"
    );
    assert!(
        !manifest.contains("xoxb-secret"),
        "主文件不得出现配置明文密钥"
    );
    assert!(
        manifest.contains("real-key"),
        "MCP 连接 URL 必须原样导出（否则目标环境连不通）"
    );

    // 2. 打整包 → 拆包：Agent 灵魂从档案包回填
    let packages = super::export_packages(ctx.clone(), &snapshot)
        .await
        .unwrap();
    let bytes = bundle::build_bundle(&snapshot, &packages).unwrap();
    let (loaded, loaded_packages) = bundle::read_bundle(&bytes).unwrap();
    assert_eq!(
        loaded.agents[0].soul, snapshot.agents[0].soul,
        "Agent 灵魂必须经档案包无损往返"
    );

    // 3. 模拟目标环境：解绑工具、清空渠道密钥
    crate::service::domain::finance::domain()
        .tool_provider_manage()
        .unbind_tool_from_agent(ctx.clone(), &agent_id, &tool_id)
        .await
        .unwrap();
    let mut channel = crate::service::domain::finance::domain()
        .message_channel_manage()
        .get_message_channel(ctx.clone(), "CHSEEDTEST")
        .await
        .unwrap()
        .unwrap();
    channel.po.access_token = None;
    channel.po.secret = None;
    // 推送运行态是本地现场数据：导入不应把它清空
    channel.po.last_pushed_at = Some(1_700_000_000_000);
    channel.po.last_error = Some("last push failed".to_string());
    crate::service::domain::finance::domain()
        .message_channel_manage()
        .update_message_channel(ctx.clone(), &channel)
        .await
        .unwrap();

    // 4. 导入：绑定重建；未补填的渠道密钥保持空（需人工补填）
    let result = super::apply_snapshot_to_db(
        ctx.clone(),
        &loaded,
        common::api::seed::ImportStrategy::PreserveIds,
        &HashMap::new(),
        &loaded_packages,
    )
    .await
    .unwrap();
    assert!(result.created >= 1, "解绑后的借用关系应被重建");

    let bound = crate::service::domain::finance::domain()
        .tool_provider_manage()
        .get_agent_bound_tool_ids(ctx.clone(), &agent_id)
        .await
        .unwrap();
    assert!(bound.contains(&tool_id), "工具借用关系应随快照还原");

    let channel = crate::service::domain::finance::domain()
        .message_channel_manage()
        .get_message_channel(ctx.clone(), "CHSEEDTEST")
        .await
        .unwrap()
        .unwrap();
    assert!(
        channel.po.access_token.is_none(),
        "无补填值时渠道密钥应保持空（占位符不得落库）"
    );
    assert_eq!(
        channel.po.last_pushed_at,
        Some(1_700_000_000_000),
        "导入不应清空渠道最后推送时间"
    );
    assert_eq!(
        channel.po.last_error.as_deref(),
        Some("last push failed"),
        "导入不应清空渠道最后推送错误"
    );

    // MCP 原始 URL 落库保真（导入不走管理面脱敏合并）
    let mcp = crate::service::domain::finance::domain()
        .mcp_server_manage()
        .list_mcp_servers_for_export(ctx.clone())
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.po.id == "MCPSEEDTEST")
        .expect("MCP Server 应仍在");
    assert!(
        mcp.po.config().url.as_deref() == Some("https://mcp.example.com/sse?key=real-key"),
        "MCP 连接 URL 必须原样落库"
    );
}
