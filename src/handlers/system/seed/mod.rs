//! Seed 配置迁移 HTTP 接口
//!
//! 路由层 `require_role_middleware(UserRole::Admin)` 已确保 Admin/SuperAdmin 可进入
//! 高危操作（load/apply-default/delete）在 handler 内部二次校验 SuperAdmin
//!
//! Handler 层职责：
//! 1. 编排各 domain 拉取数据组装 SeedSnapshot（导出）
//! 2. 编排各 domain 完成 upsert（导入）
//! 3. 调用 seed 模块的纯函数（diff、validate、resolve）完成算法部分

pub mod apply_default;
pub mod delete_file;
pub mod diff;
pub mod diff_files;
pub mod get_default;
pub mod get_file;
pub mod list;
pub mod load;
pub mod save;
pub mod sync_preset_agents;
pub mod sync_preset_ontology;
pub mod sync_preset_skills;

pub use apply_default::apply_default_handler;
pub use delete_file::delete_seed_file_handler;
pub use diff::diff_handler;
pub use diff_files::diff_files_handler;
pub use get_default::get_default_handler;
pub use get_file::get_seed_file_handler;
pub use list::list_seeds_handler;
pub use load::load_seed_handler;
pub use save::save_seed_handler;
pub use sync_preset_agents::preview_preset_agents_handler;
pub use sync_preset_agents::sync_preset_agents_handler;
pub use sync_preset_ontology::preview_preset_ontology_handler;
pub use sync_preset_ontology::sync_preset_ontology_handler;
pub use sync_preset_skills::preview_preset_skills_handler;
pub use sync_preset_skills::sync_preset_skills_handler;

use crate::pkg::RequestContext;
use crate::service::domain::system::seed::{bundle, defs::*};
use common::error::{Error, Result};
use std::collections::HashMap;

/// 校验当前用户是否为 SuperAdmin
fn check_super_admin(ctx: &RequestContext) -> Result<()> {
    let user_role = ctx
        .user_role()
        .map(common::enums::UserRole::from_i32)
        .unwrap_or(common::enums::UserRole::Member);
    if !common::enums::UserRole::has_permission(user_role, common::enums::UserRole::SuperAdmin) {
        return Err(Error::forbidden("权限不足，仅 SuperAdmin 可执行此操作"));
    }
    Ok(())
}

/// 统计 diff 列表中 New 条目数量
fn count_new<T>(entries: &[DiffEntry<T>]) -> usize {
    entries
        .iter()
        .filter(|e| matches!(e, DiffEntry::New { .. }))
        .count()
}

/// 统计 diff 列表中 Updated 条目数量
fn count_updated<T>(entries: &[DiffEntry<T>]) -> usize {
    entries
        .iter()
        .filter(|e| matches!(e, DiffEntry::Updated { .. }))
        .count()
}

/// 技能导入结果统计
#[derive(Debug, Default, Clone, Copy)]
pub struct SkillApplyResult {
    pub created: usize,
    pub updated: usize,
    pub skipped: usize,
}

/// 单个预置 Agent 的导入动作
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetAgentAction {
    /// 新建（库中不存在，已走完状态机入职或停留在 Incubating）
    Created,
    /// 覆盖更新（在用 Agent 的身份字段被覆写，生命周期状态不变）
    Updated,
    /// 恢复（同 ID Agent 已被软删，覆写回 seed 定义并补装能力包）
    Restored,
    /// 跳过（在用且 skip_existing=true）
    Skipped,
}

/// 导入单个预置 Agent（预置 Agent 同步的核心，后台任务逐 Agent 执行以便上报进度）
///
/// 语义（与技能同步对齐，匹配键为 seed Agent ID）：
/// - **模型绑定不在同步范围内**：一律以用户本地配置为准（在用/恢复的 Agent 保留其现有
///   `model_provider_id`），seed 里的 `TEMPLATE_CHAT_PROVIDER` 只是占位符、不参与解析；
/// - 完全缺失 → 走 `create_agent`（不绑模型，停留 Incubating），用户配置对话模型后
///   自行走职业匹配与入职（状态机/进修的职责，同步不越界）；
/// - 已软删（误删场景）→ 覆写回 seed 定义（含状态）后调 `train_agent` 补装
///   角色/组织能力包（覆写不触发状态机边，进修阶段 3 负责补齐，语义同 seed 导入）；
/// - 在用 → 仅 Overwrite 策略覆写基础身份字段，**生命周期状态与模型绑定不动**；
///   OnlyMissing 直接跳过。
pub async fn apply_single_preset_agent(
    ctx: RequestContext,
    agent_def: &AgentDef,
    skip_existing: bool,
) -> Result<PresetAgentAction> {
    use crate::service::domain::hr;

    let existing = hr::domain()
        .agent_manage()
        .get_agent(ctx.clone(), &agent_def.id, Default::default())
        .await?;

    if existing.is_some() && skip_existing {
        return Ok(PresetAgentAction::Skipped);
    }

    // get_agent 不含软删行：区分「完全缺失」与「同 ID 已被误删」，并取本地已有模型绑定
    let any_status = if existing.is_some() {
        Vec::new()
    } else {
        hr::domain()
            .agent_manage()
            .query(
                ctx.clone(),
                crate::service::dao::agent::AgentQuery {
                    ids: Some(vec![agent_def.id.clone()]),
                    ..Default::default()
                },
            )
            .await?
            .items
    };
    let was_deleted = any_status
        .iter()
        .any(|a| a.po.status == common::enums::AgentStatus::Deleted);
    // 模型绑定以本地为准：在用取现值，误删取软删行的现值，完全缺失则不绑
    let local_provider_id = existing
        .as_ref()
        .map(|a| a.po.model_provider_id.clone())
        .or_else(|| {
            any_status.iter().find_map(|a| {
                (a.po.status == common::enums::AgentStatus::Deleted)
                    .then(|| a.po.model_provider_id.clone())
            })
        })
        .unwrap_or_default();

    // 本地现值（在用行或同 ID 软删行）：小脑 / 耳朵 / 嘴巴绑定与创建信息不在同步范围内
    let local_po = existing.as_ref().map(|a| a.po.clone()).or_else(|| {
        any_status
            .iter()
            .find(|a| a.po.status == common::enums::AgentStatus::Deleted)
            .map(|a| a.po.clone())
    });

    let mut agent_po = crate::models::agent::AgentPo::new(
        agent_def.name.clone(),
        agent_def.roles.clone(),
        agent_def.description.clone(),
        agent_def.capabilities.clone(),
        agent_def.soul.clone(),
        local_provider_id,
        "seed_sync".to_string(),
    );
    agent_po.id = agent_def.id.clone();
    agent_po.kind = common::enums::AgentKind::from_i32(agent_def.kind);
    agent_po.runtime_config = agent_def.runtime_config.clone();
    // update SQL 是全列覆盖：不显式继承就等于把这三项绑定清空、把创建信息重置
    if let Some(local) = &local_po {
        agent_po.cerebellum_provider_id = local.cerebellum_provider_id.clone();
        agent_po.ear_provider_id = local.ear_provider_id.clone();
        agent_po.mouth_provider_id = local.mouth_provider_id.clone();
        // Agent 类型（Local/Cli/Remote）也是用户现场配置，同步不把它改回 seed 值
        agent_po.kind = local.kind;
        agent_po.created_by = local.created_by.clone();
        agent_po.created_at = local.created_at;
        // runtime_config 不能整体覆盖：保留本地思考强度 / 语音 / 已装包等配置，
        // 只补齐 seed 新增的 installed_tags / installed_skill_packs
        agent_po.runtime_config =
            merge_agent_runtime_config(&agent_def.runtime_config, &local.runtime_config);
    }
    let agent = crate::models::agent::Agent::from_po(agent_po);

    if let Some(existing) = existing {
        // 在用 Agent：只覆写基础身份字段；status 与 model_provider_id 沿用现值
        //（上面 local_provider_id 已取本地值，整行覆写安全）
        let mut po = agent.po.clone();
        po.status = existing.po.status;
        hr::domain()
            .agent_manage()
            .update_agent(ctx, &crate::models::agent::Agent::from_po(po))
            .await?;
        Ok(PresetAgentAction::Updated)
    } else if was_deleted {
        // 误删恢复：覆写回 seed 定义（含状态，模型绑定保留软删行现值）；
        // 边不重走 → 进修补装能力包
        let mut po = agent.po.clone();
        po.status = common::enums::AgentStatus::from_i32(agent_def.status);
        hr::domain()
            .agent_manage()
            .update_agent(ctx.clone(), &crate::models::agent::Agent::from_po(po))
            .await?;
        hr::domain()
            .agent_manage()
            .train_agent(ctx, &agent_def.id)
            .await?;
        Ok(PresetAgentAction::Restored)
    } else {
        // 完全缺失：新建即止（不绑模型，停留 Incubating），
        // 模型配置与后续状态机推进由用户自行完成——同步不做越界决策
        hr::domain()
            .agent_manage()
            .create_agent(ctx, &agent)
            .await?;
        Ok(PresetAgentAction::Created)
    }
}

/// 单个预置技能的导入动作
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetSkillAction {
    /// 新建（技能库中不存在）
    Created,
    /// 覆盖更新（已存在且未被跳过）
    Updated,
    /// 跳过（已存在且 skip_existing=true）
    Skipped,
}

/// 导入单个预置技能到共享库
///
/// `apply_preset_skills` 的单技能核心（后台任务逐技能执行以便上报进度），
/// 参数语义与 `apply_preset_skills` 一致。
///
/// `packages`：快照压缩包里的技能包（key = 压缩包内相对路径，即 `SkillDef.package`）。
/// 主文件只登记 `package` 名，正文与附件整体从包里还原；取不到包一律报错。
pub async fn apply_single_preset_skill(
    ctx: RequestContext,
    skill_def: &SkillDef,
    author_id_override: Option<&str>,
    skip_existing: bool,
    packages: &HashMap<String, Vec<u8>>,
) -> Result<PresetSkillAction> {
    use crate::service::domain::hr;

    let existing = hr::domain()
        .skill_manage()
        .get_skill(ctx.clone(), &skill_def.id)
        .await?;

    if existing.is_some() && skip_existing {
        return Ok(PresetSkillAction::Skipped);
    }

    // author_id 解析（优先级：已存在技能继承 > override > 模板值）
    //
    // 已存在时**必须继承现有作者**：default.json 的 author_id 是 `TEMPLATE_ADMIN`
    // 占位值（用户表并不存在），直接写入会让技能归属到一个不存在的用户，
    // 列表页创建者显示异常，原作者也会丧失作者权限。
    let author_id = match (&existing, author_id_override) {
        (Some(skill), _) => skill.po.author_id.clone(),
        (None, Some(owner)) => owner.to_string(),
        (None, None) => skill_def.author_id.clone(),
    };

    let mut skill_po = crate::models::skill::SkillPo::new(
        skill_def.id.clone(),
        skill_def.name.clone(),
        skill_def.description.clone(),
        skill_def.tags.clone(),
        skill_def.category.clone(),
        skill_def.parent_skill_id.clone(),
        author_id,
        common::enums::skill::SkillAuthorType::from(skill_def.author_type),
        skill_def.content_path.clone(),
    );
    // 已存在技能保留本地生命周期状态：用户停用/归档的预置技能同步后不能被重新启用
    //（也避免 update_skill 拒绝「非 Published → Published」的状态跃迁）
    skill_po.status = match &existing {
        Some(skill) => skill.po.status,
        None => common::enums::SkillStatus::from(skill_def.status),
    };
    let skill = crate::models::skill::Skill::from_po(skill_po);

    // 技能内容只有一条通路：整包还原（zip magic 触发解包，子目录与可执行位一并保真）
    let bytes = packages.get(&skill_def.package).ok_or_else(|| {
        Error::bad_request(format!(
            "快照缺少技能包 {}（技能 {}）：压缩包可能已损坏，请重新导出",
            skill_def.package, skill_def.id
        ))
    })?;
    let imports = vec![crate::service::domain::hr::SkillFileImport {
        target_path: None,
        source_abs_path: None,
        content_bytes: Some(bytes.clone()),
        suggested_name: None,
        executable: None,
    }];

    if existing.is_some() {
        let params = crate::service::domain::hr::UpdateSkillParams {
            skill: &skill,
            imports,
            file_deletes: vec![],
            remote_source: None,
        };
        hr::domain()
            .skill_manage()
            .update_skill(ctx, params)
            .await?;
        Ok(PresetSkillAction::Updated)
    } else {
        // create 时一起写入 imports，避免「先 create 再 update」两步走：
        // 初始化场景 ctx 往往是 Guest（HTTP /initialize handler 的请求上下文，
        // 没有 user_role，user_id 可能为空），create 后 update_skill 会被
        // ensure_skill_access 拦截（当前 ctx 不是技能作者也不是管理员）。
        // 合并为单次 create_skill：create 内部只校验组织成员身份（足够），
        // 文件写入作为 create 原子流程的一部分，不需要额外权限检查。
        let params = crate::service::domain::hr::CreateSkillParams {
            skill: &skill,
            imports,
            remote_source: None,
        };
        hr::domain()
            .skill_manage()
            .create_skill(ctx, params)
            .await?;
        Ok(PresetSkillAction::Created)
    }
}

/// 导入预置技能到共享库
///
/// 从 SeedSnapshot 的 skills 列表中读取技能元信息，按 `package` 取技能包整包还原到
/// DB + 文件系统。
///
/// # 参数
/// - ctx：请求上下文
/// - skills：技能定义列表
/// - author_id_override：仅对**新建**技能生效（initialize_system 传 Some(owner_id) 对齐组织
///   owner；apply_snapshot_to_db 传 None 保留模板原始值）。已存在的技能一律继承现有
///   author_id，避免被 default.json 的 `TEMPLATE_ADMIN` 占位值覆盖。
/// - skip_existing：true 时跳过已存在的技能（对应 ImportStrategy::SkipExisting）
/// - packages：快照压缩包里的技能包（key = `SkillDef.package`）
///
/// # 返回
/// 各类操作计数
pub async fn apply_preset_skills(
    ctx: RequestContext,
    skills: &[SkillDef],
    author_id_override: Option<&str>,
    skip_existing: bool,
    packages: &HashMap<String, Vec<u8>>,
) -> Result<SkillApplyResult> {
    let mut result = SkillApplyResult::default();

    for skill_def in skills {
        match apply_single_preset_skill(
            ctx.clone(),
            skill_def,
            author_id_override,
            skip_existing,
            packages,
        )
        .await?
        {
            PresetSkillAction::Created => result.created += 1,
            PresetSkillAction::Updated => result.updated += 1,
            PresetSkillAction::Skipped => result.skipped += 1,
        }
    }
    Ok(result)
}

/// 把一个技能整体打包成技能包（zip），供快照压缩包携带。
///
/// 内容全部按**字节**保真（图片 / 二进制可执行件不再走 UTF-8 解码），
/// 并把可执行位写进 unix mode——导入侧解包即可直接执行脚本。
/// 技能无文件时产出空包：主文件 `package` 恒有值，导入侧取不到包一律报错。
async fn pack_skill_package(
    ctx: RequestContext,
    skill_id: &str,
) -> Result<crate::service::domain::system::seed::bundle::BundlePackage> {
    use crate::pkg::skill_package;
    use crate::service::domain::{hr, system::seed::bundle};

    let files = hr::domain()
        .skill_manage()
        .list_skill_files(ctx.clone(), skill_id)
        .await?
        .unwrap_or_default();

    let mut entries = Vec::with_capacity(files.len());
    for file in files {
        // 系统内部导出通路：按字节读，附件不被「只直出主文件」的接口契约挡住
        let bytes = hr::domain()
            .skill_manage()
            .read_skill_file_bytes(ctx.clone(), skill_id, &file.filename)
            .await?
            .ok_or_else(|| {
                Error::internal(format!(
                    "技能附件读取失败，快照无法自包含: {}",
                    file.filename
                ))
            })?;
        entries.push(skill_package::SkillFileEntry {
            path: file.filename,
            bytes,
            executable: file.executable,
        });
    }

    Ok(bundle::BundlePackage {
        name: bundle::skill_package_name(skill_id),
        bytes: skill_package::pack_skill_zip(&entries)?,
    })
}

/// 按快照导出全部子包：技能包 + Agent 档案包
///
/// - 技能包由 `pack_skill_package` 从 DB 文件系统整体打包；
/// - Agent 档案包由快照内的灵魂正文生成（`assemble` 已从 DB 回填）。
///
/// 包名与主文件登记的 `skill_def.package` / `agent_def.soul_path` 同源，
/// 只要一处改名，导入侧就会立刻报「缺少子包」。
pub async fn export_packages(
    ctx: RequestContext,
    snapshot: &SeedSnapshot,
) -> Result<Vec<crate::service::domain::system::seed::bundle::BundlePackage>> {
    use crate::service::domain::system::seed::bundle::BundlePackage;

    let mut packages: Vec<BundlePackage> =
        Vec::with_capacity(snapshot.skills.len() + snapshot.agents.len());
    for skill_def in &snapshot.skills {
        let pkg = pack_skill_package(ctx.clone(), &skill_def.id).await?;
        debug_assert_eq!(pkg.name, skill_def.package);
        packages.push(pkg);
    }
    for agent_def in &snapshot.agents {
        let pkg = crate::service::domain::system::seed::bundle::build_agent_package(
            &agent_def.id,
            &agent_def.name,
            &agent_def.soul,
        )?;
        debug_assert_eq!(
            pkg.name,
            crate::service::domain::system::seed::bundle::agent_package_name(&agent_def.id)
        );
        packages.push(pkg);
    }
    Ok(packages)
}

/// 从当前 DB 组装 SeedSnapshot（编排各 domain）
///
/// 调用 organization / user / finance / hr domain 拉取实体，
/// 转换为 SeedSnapshot 结构。敏感字段全部填 PENDING_INPUT。
pub async fn assemble_snapshot_from_db(
    ctx: RequestContext,
    org_id: &str,
    description: Option<String>,
) -> Result<SeedSnapshot> {
    assemble_snapshot_from_db_with_progress(ctx, org_id, description, &|_, _| {}).await
}

/// 带进度回调的 `assemble_snapshot_from_db`
///
/// `progress(step, message)` 在每个导出阶段被调用（1-based step）。
pub async fn assemble_snapshot_from_db_with_progress(
    ctx: RequestContext,
    org_id: &str,
    description: Option<String>,
    progress: &(dyn Fn(usize, &str) + Send + Sync),
) -> Result<SeedSnapshot> {
    use crate::service::domain::{finance, hr, organization};

    // 1. 组织
    progress(1, "正在导出组织");
    let org = organization::domain()
        .organization_manage()
        .get_by_id(ctx.clone(), org_id)
        .await?
        .ok_or_else(|| Error::not_found(format!("组织不存在: {}", org_id)))?;

    // 组织级配置随组织一并导出（与初始化写入的是同一份 JSON），
    // 保证「导出 → 当模板再初始化」时组织默认要求不丢。
    let org_config = organization::domain()
        .organization_manage()
        .get_org_config(ctx.clone(), org_id)
        .await?;

    let organization_def = OrganizationDef {
        id: org.id.clone(),
        name: org.name.clone(),
        description: org.description.clone(),
        base_url: org.base_url.clone(),
        status: org.status.to_i32(),
        scope: org.scope.to_i32(),
        config: Some(org_config),
    };

    // 2. 用户
    progress(2, "正在导出用户");
    let users = organization::domain()
        .user_manage()
        .find_by_organization_id(ctx.clone(), org_id)
        .await?;
    let user_defs: Vec<UserDef> = users
        .into_iter()
        .map(|u| UserDef {
            id: u.id.clone(),
            organization_id: u.organization_id.clone(),
            username: u.username.clone(),
            display_name: u.display_name.clone(),
            email: u.email.clone(),
            password_ref: PENDING_INPUT.to_string(),
            role: u.role.to_i32(),
            status: u.status.to_i32(),
        })
        .collect();

    // 3. ModelProvider
    progress(3, "正在导出模型 Provider");
    let providers = finance::domain()
        .model_provider_manage()
        .list_model_providers(ctx.clone())
        .await?;
    let provider_defs: Vec<ModelProviderDef> = providers
        .into_iter()
        .map(|p| ModelProviderDef {
            id: p.po.id.clone(),
            name: p.po.name.clone(),
            provider_type: p.po.provider_type.to_i32(),
            model_name: p.po.model_name.clone(),
            capability: p.po.capability.to_i32(),
            api_key_ref: PENDING_INPUT.to_string(),
            base_url: p.po.base_url.clone(),
            description: p.po.description.clone(),
            config: p.po.config.clone(),
            status: p.po.status.to_i32(),
        })
        .collect();

    // 4. Agent
    progress(4, "正在导出 Agent");
    let agents = hr::domain().agent_manage().list_agents(ctx.clone()).await?;
    let agent_defs: Vec<AgentDef> = agents
        .into_iter()
        .map(|a| AgentDef {
            id: a.po.id.clone(),
            name: a.po.name.clone(),
            roles: a.po.get_roles(),
            description: a.po.description.clone(),
            capabilities: a.po.get_capabilities(),
            // 灵魂正文只进 `agents/<id>.zip`（序列化时跳过），这里回填供打包使用
            soul: a.po.soul.clone(),
            soul_path: bundle::agent_soul_path(&a.po.id),
            model_provider_id: a.po.model_provider_id.clone(),
            // 小脑 / 耳朵 / 嘴巴是用户个性化配置，跨机器迁移必须带走
            cerebellum_provider_id: a.po.cerebellum_provider_id.clone(),
            ear_provider_id: a.po.ear_provider_id.clone(),
            mouth_provider_id: a.po.mouth_provider_id.clone(),
            runtime_config: a.po.runtime_config.clone(),
            status: a.po.status.to_i32(),
            kind: a.po.kind.to_i32(),
        })
        .collect();

    // 5. Skill（含文件内容导出）
    progress(5, "正在导出 Skill");
    let skills = hr::domain()
        .skill_manage()
        .query_skills(ctx.clone(), Default::default())
        .await?;
    let mut skill_defs: Vec<SkillDef> = Vec::with_capacity(skills.items.len());
    for s in skills.items {
        // 主文件只记元信息 + 技能包引用：技能内容（含二进制附件）整体走压缩包。
        // package 恒有值（空技能带空包），导入侧不再有「没登记包」的分支。
        skill_defs.push(SkillDef {
            id: s.po.id.clone(),
            name: s.po.name.clone(),
            description: s.po.description.clone(),
            tags: s.po.parse_tags(),
            category: s.po.category.clone(),
            parent_skill_id: s.po.parent_skill_id.clone(),
            author_id: s.po.author_id.clone(),
            author_type: s.po.author_type.to_i32(),
            status: s.po.status.to_i32(),
            content_path: s.po.content_path.clone(),
            package: bundle::skill_package_name(&s.po.id),
        });
    }

    // 6. 本体词表（全局共享资产，不依赖组织；仅导出 Active 行）
    progress(6, "正在导出本体词表");
    let ontology = hr::domain()
        .ontology_domain()
        .export_lexicon(ctx.clone())
        .await?;

    // 7. 策略配置中心（全局资产：定义 / 片段 / 策略集）
    progress(7, "正在导出策略配置");
    let policy = assemble_policy_assets(ctx.clone()).await?;

    // 8. MCP Server（全局资产；凭据在用户凭证库，不进快照）
    progress(8, "正在导出 MCP Server");
    let mcp_servers = assemble_mcp_servers(ctx.clone()).await?;

    // 9. 自建工具 + Agent 工具借用关系（内置工具由代码同步，不进快照）
    progress(9, "正在导出自建工具");
    let (tools, agent_tools) = assemble_tools(ctx.clone(), &agent_defs).await?;

    // 10. 消息渠道（密钥字段脱敏为占位符）
    progress(10, "正在导出消息渠道");
    let message_channels = assemble_message_channels(ctx.clone(), org_id).await?;

    Ok(SeedSnapshot {
        version: SeedSnapshot::CURRENT_VERSION.to_string(),
        generated_at: common::constants::utils::current_timestamp_ms(),
        description,
        source_organization_id: org_id.to_string(),
        organization: organization_def,
        users: user_defs,
        model_providers: provider_defs,
        agents: agent_defs,
        skills: skill_defs,
        ontology,
        policy,
        mcp_servers,
        tools,
        agent_tools,
        message_channels,
    })
}

/// 组装策略配置中心资产
///
/// `list_snapshot` 只返回启用记录（停用资产不导出：导入侧按 name 幂等 upsert，
/// 导出停用态没有意义，反而会把目标环境刚启用的同名胜物停掉）。
async fn assemble_policy_assets(ctx: RequestContext) -> Result<PolicyAssetsDef> {
    let snapshot = crate::service::domain::system::domain()
        .policy_config()
        .list_snapshot(ctx)
        .await?;
    Ok(PolicyAssetsDef {
        definitions: snapshot
            .definitions
            .into_iter()
            .map(|d| PolicyDefinitionDef {
                name: d.name,
                kind: d.kind,
                params_json: d.params_json,
                domain_tags: d.domain_tags,
                description: d.description,
                status: d.status,
            })
            .collect(),
        fragments: snapshot
            .fragments
            .into_iter()
            .map(|f| PolicyFragmentDef {
                name: f.name,
                kind: f.kind,
                body: f.body,
                domain_tags: f.domain_tags,
                description: f.description,
                status: f.status,
            })
            .collect(),
        sets: snapshot
            .sets
            .into_iter()
            .map(|s| PolicySetDef {
                name: s.name,
                kind: s.kind,
                body: s.body,
                output_kind: s.output_kind,
                domain_tags: s.domain_tags,
                description: s.description,
                status: s.status,
            })
            .collect(),
    })
}

/// 组装 MCP Server 连接配置（未软删全部导出）
///
/// 必须走 `list_mcp_servers_for_export`（原始配置）：管理面那份 URL 被替换成
/// `[REDACTED]`，用来导出会让目标环境连不通。
async fn assemble_mcp_servers(ctx: RequestContext) -> Result<Vec<McpServerDef>> {
    let servers = crate::service::domain::finance::domain()
        .mcp_server_manage()
        .list_mcp_servers_for_export(ctx)
        .await?;
    Ok(servers
        .into_iter()
        .map(|s| McpServerDef {
            id: s.po.id,
            name: s.po.name,
            transport: s.po.transport.into(),
            config: s.po.config,
            status: s.po.status.into(),
        })
        .collect())
}

/// 组装自建工具与 Agent 工具借用关系
///
/// - 工具：排除 `Builtin`（由 `sync_builtin_tools` 按代码定义同步，导出会与代码定义打架）
/// - 绑定：**不排除内置工具**——绑定关系是用户配置，不迁移会让 Agent 丢掉已装工具
async fn assemble_tools(
    ctx: RequestContext,
    agents: &[AgentDef],
) -> Result<(Vec<ToolDef>, Vec<AgentToolBindingDef>)> {
    use crate::service::domain::finance;

    let tools = finance::domain()
        .tool_provider_manage()
        .query_tools(ctx.clone(), Default::default())
        .await?;
    let tool_defs: Vec<ToolDef> = tools
        .items
        .into_iter()
        .filter(|t| t.po.protocol != common::enums::ToolProtocol::Builtin)
        .map(|t| {
            let tags = t.po.get_tags();
            ToolDef {
                id: t.po.id,
                name: t.po.name,
                description: t.po.description,
                protocol: t.po.protocol.to_i32(),
                control_mode: t.po.control_mode.to_i32(),
                config: t.po.config,
                parameters_schema: t.po.parameters_schema,
                tags,
                status: t.po.status.to_i32(),
            }
        })
        .collect();

    let mut bindings = Vec::new();
    for agent in agents {
        let tool_ids = finance::domain()
            .tool_provider_manage()
            .get_agent_bound_tool_ids(ctx.clone(), &agent.id)
            .await?;
        for tool_id in tool_ids {
            bindings.push(AgentToolBindingDef {
                agent_id: agent.id.clone(),
                tool_id,
            });
        }
    }
    Ok((tool_defs, bindings))
}

/// 组装消息渠道（密钥脱敏）
///
/// 脱敏口径：`access_token` / `secret` / `config.slack_bot_token` 有值即写
/// [`PENDING_INPUT`]，导入侧按「补填 → 沿用本地现值 → 置空」解析。
/// lark / wechat / email 渠道的凭据本体在用户凭证库，不随快照导出（渠道只留引用 ID）。
async fn assemble_message_channels(
    ctx: RequestContext,
    org_id: &str,
) -> Result<Vec<MessageChannelDef>> {
    let page = crate::service::domain::finance::domain()
        .message_channel_manage()
        .query_channels(
            ctx,
            crate::service::dao::message_channel::MessageChannelQuery {
                org_id: Some(org_id.to_string()),
                ..Default::default()
            },
        )
        .await?;

    Ok(page
        .items
        .into_iter()
        .map(|c| {
            let mut config = c.po.config_json.0;
            if config
                .slack_bot_token
                .as_deref()
                .is_some_and(|v| !v.trim().is_empty())
            {
                config.slack_bot_token = Some(PENDING_INPUT.to_string());
            }
            MessageChannelDef {
                id: c.po.id,
                user_id: c.po.user_id,
                agent_id: c.po.agent_id,
                channel_type: c.po.channel_type.to_i32(),
                channel_name: c.po.channel_name,
                webhook_url: c.po.webhook_url,
                access_token_ref: secret_ref(&c.po.access_token),
                secret_ref: secret_ref(&c.po.secret),
                config,
                status: i32::from(c.po.status),
                scope_project: c.po.scope_project,
            }
        })
        .collect())
}

/// 密钥字段导出口径：有值即脱敏为占位符，无值留空串
fn secret_ref(value: &Option<String>) -> String {
    match value {
        Some(v) if !v.trim().is_empty() => PENDING_INPUT.to_string(),
        _ => String::new(),
    }
}

/// 将快照应用到 DB（编排各 domain upsert）
///
/// 根据 strategy 决定行为：
/// - PreserveIds: 按 ID upsert
/// - RegenerateIds: 生成新 ID（跨组织迁移）
/// - DryRun: 由调用方处理（不调用本函数）
/// - SkipExisting: 仅创建不存在的
///
/// sensitive_values 由前端提供；INHERIT_CURRENT 时调用各 domain 拉当前 DB 值
pub async fn apply_snapshot_to_db(
    ctx: RequestContext,
    snapshot: &SeedSnapshot,
    strategy: common::api::seed::ImportStrategy,
    sensitive_values: &HashMap<String, String>,
    packages: &HashMap<String, Vec<u8>>,
) -> Result<common::api::seed::LoadSeedResponse> {
    apply_snapshot_to_db_with_progress(
        ctx,
        snapshot,
        strategy,
        sensitive_values,
        packages,
        // 文件导入 = 还原本实例：按快照覆盖已有实体与组织资料
        SeedApplyMode::Restore,
        &|_, _| {},
    )
    .await
}

/// 快照应用模式：区分「还原快照」与「应用默认模板」
///
/// 两者都走同一套 upsert 编排，但对已存在实体的覆盖范围不同：
/// - `Restore`（文件导入 / 回滚）：还原语义，按快照覆盖已有实体的运行态与个性化字段；
/// - `ApplyTemplate`（应用默认模板）：补充模板实体语义，只对齐身份/内容字段，
///   不覆盖已存在 Agent 的模型绑定、生命周期状态、运行时配置，也不覆盖组织资料。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedApplyMode {
    Restore,
    ApplyTemplate,
}

/// 带进度回调的 `apply_snapshot_to_db`
///
/// `progress(step, message)` 在各导入阶段被调用（1-based step）。
/// DryRun 模式只触发 step 1；写入模式下 step 1-10 分别对应组织与用户/Provider/
/// Skill/词表注入/策略配置/MCP/自建工具/Agent（含进修补副本）/Agent 工具绑定/消息渠道。
/// Skill、MCP、自建工具必须先于 Agent 入库：Agent 写入后立即调用 `train_agent`，
/// 按包标签从共享库复制技能副本并做职业/组织绑定自愈。
///
/// `mode` 见 [`SeedApplyMode`]：文件导入传 `Restore`；「应用默认模板」传 `ApplyTemplate`。
pub async fn apply_snapshot_to_db_with_progress(
    ctx: RequestContext,
    snapshot: &SeedSnapshot,
    strategy: common::api::seed::ImportStrategy,
    sensitive_values: &HashMap<String, String>,
    packages: &HashMap<String, Vec<u8>>,
    mode: SeedApplyMode,
    progress: &(dyn Fn(usize, &str) + Send + Sync),
) -> Result<common::api::seed::LoadSeedResponse> {
    use crate::service::domain::{finance, hr, organization};
    use common::api::seed::ImportStrategy;

    let apply_org_profile = matches!(mode, SeedApplyMode::Restore);
    let apply_template = matches!(mode, SeedApplyMode::ApplyTemplate);

    // 目标组织 = 当前实例组织；ctx 没有组织上下文（系统初始化 / 测试）时退回快照组织 ID。
    // 导入是「还原到本实例」语义：组织 ID 不跟快照走（新机器初始化生成的是新 ID），
    // 否则用户/渠道会挂在一个目标实例不存在的老组织上，变成孤儿数据。
    let target_org_id = ctx
        .organization_id()
        .cloned()
        .unwrap_or_else(|| snapshot.organization.id.clone());

    // 1. DryRun 直接返回 diff（不调用本函数的写入路径）
    if matches!(strategy, ImportStrategy::DryRun) {
        progress(1, "正在计算 diff");
        // 尝试拉取当前 DB 快照；若组织不存在（典型场景：默认模板应用到新组织），使用空快照
        let current = match assemble_snapshot_from_db(ctx.clone(), &target_org_id, None).await {
            Ok(s) => s,
            Err(_) => SeedSnapshot {
                version: SeedSnapshot::CURRENT_VERSION.to_string(),
                generated_at: 0,
                description: None,
                source_organization_id: snapshot.source_organization_id.clone(),
                organization: snapshot.organization.clone(),
                users: vec![],
                model_providers: vec![],
                agents: vec![],
                skills: vec![],
                // 词表是全局资产不随组织存在性变化：fallback 仍拉当前 DB 词表，
                // 避免把已存在的词表误判为 New；导出异常时降级为空词表
                ontology: hr::domain()
                    .ontology_domain()
                    .export_lexicon(ctx.clone())
                    .await
                    .unwrap_or_default(),
                // 策略 / MCP / 工具 / 渠道同样是全局或跨组织资产：fallback 也拉真实值，
                // 否则「模板应用到新组织」会把已存在的全局资产全报成 New
                policy: assemble_policy_assets(ctx.clone())
                    .await
                    .unwrap_or_default(),
                mcp_servers: assemble_mcp_servers(ctx.clone()).await.unwrap_or_default(),
                tools: assemble_tools(ctx.clone(), &[])
                    .await
                    .map(|v| v.0)
                    .unwrap_or_default(),
                agent_tools: vec![],
                message_channels: assemble_message_channels(ctx.clone(), &snapshot.organization.id)
                    .await
                    .unwrap_or_default(),
            },
        };
        let diff = crate::service::domain::system::seed::diff::diff_snapshots(&current, snapshot);
        // DiffEntry<T> 的 T 因实体类型而异，无法直接 chain；分别统计后求和
        // （词表条目无独立 ID，整体作为单一实体参与计数）
        let created = count_new(&diff.users)
            + count_new(&diff.model_providers)
            + count_new(&diff.agents)
            + count_new(&diff.skills)
            + count_new(&diff.policy_definitions)
            + count_new(&diff.policy_fragments)
            + count_new(&diff.policy_sets)
            + count_new(&diff.mcp_servers)
            + count_new(&diff.tools)
            + count_new(&diff.agent_tools)
            + count_new(&diff.message_channels)
            + usize::from(matches!(diff.ontology, Some(DiffEntry::New { .. })));
        let updated = count_updated(&diff.users)
            + count_updated(&diff.model_providers)
            + count_updated(&diff.agents)
            + count_updated(&diff.skills)
            + count_updated(&diff.policy_definitions)
            + count_updated(&diff.policy_fragments)
            + count_updated(&diff.policy_sets)
            + count_updated(&diff.mcp_servers)
            + count_updated(&diff.tools)
            + count_updated(&diff.agent_tools)
            + count_updated(&diff.message_channels)
            + usize::from(matches!(diff.ontology, Some(DiffEntry::Updated { .. })));
        return Ok(common::api::seed::LoadSeedResponse {
            created,
            updated,
            skipped: 0,
            diff: Some(serde_json::to_value(&diff)?),
        });
    }

    // 2. 预扫描已存在的实体：敏感字段允许对已存在实体留空（写入时沿用当前凭据），
    //    因此这里先把命中的 ID 收集出来，交给校验函数判定"是否必须补值"。
    let mut existing_user_ids = std::collections::HashSet::new();
    for user_def in &snapshot.users {
        if organization::domain()
            .user_manage()
            .get_user_by_id(ctx.clone(), &user_def.id)
            .await?
            .is_some()
        {
            existing_user_ids.insert(user_def.id.clone());
        }
    }
    let mut existing_provider_ids = std::collections::HashSet::new();
    for provider_def in &snapshot.model_providers {
        if finance::domain()
            .model_provider_manage()
            .get_model_provider_with_options(ctx.clone(), &provider_def.id, Default::default())
            .await?
            .is_some()
        {
            existing_provider_ids.insert(provider_def.id.clone());
        }
    }

    // 3. 校验敏感字段齐备（新建实体必填；已存在的可留空）
    crate::service::domain::system::seed::diff::validate_sensitive_fields(
        snapshot,
        sensitive_values,
        &existing_user_ids,
        &existing_provider_ids,
    )
    .map_err(Error::bad_request)?;

    // 4. 校验对话类模型带上下文长度：缺失会让 Provider 落库成 threshold=0（永不压缩），
    //    等效模型信息不完整，与敏感字段同级 fail-fast。
    crate::service::domain::system::seed::diff::validate_provider_context_length(snapshot)
        .map_err(Error::bad_request)?;

    let mut created = 0usize;
    let mut updated = 0usize;
    let mut skipped = 0usize;

    // 1. 写入组织资料（仅文件导入）+ 用户
    progress(1, "正在写入组织与用户");
    if apply_org_profile {
        apply_organization(ctx.clone(), snapshot, &target_org_id).await?;
    }
    for user_def in &snapshot.users {
        let existing = organization::domain()
            .user_manage()
            .get_user_by_id(ctx.clone(), &user_def.id)
            .await?;

        if existing.is_some() && matches!(strategy, ImportStrategy::SkipExisting) {
            skipped += 1;
            continue;
        }

        // 解析密码（INHERIT_CURRENT 时透传 existing 的哈希；其余来源为明文，统一归一化为 bcrypt）
        let current_hash = existing.as_ref().map(|u| u.password_hash.as_str());
        let password_ref_resolved = crate::service::domain::system::seed::diff::resolve_password(
            &user_def.password_ref,
            &user_def.id,
            sensitive_values,
            current_hash,
        )
        .map_err(Error::bad_request)?;
        let password_hash = crate::pkg::password::ensure_hashed(&password_ref_resolved)?;

        let user_po = crate::models::user::UserPo {
            id: user_def.id.clone(),
            // 归属当前实例组织，不沿用快照里的源组织 ID（见 target_org_id 说明）
            organization_id: target_org_id.clone(),
            username: user_def.username.clone(),
            display_name: user_def.display_name.clone(),
            email: user_def.email.clone(),
            password_hash,
            role: common::enums::UserRole::from_i32(user_def.role),
            status: common::enums::UserStatus::from_i32(user_def.status),
            created_by: "seed_import".to_string(),
            modified_by: "seed_import".to_string(),
            created_at: common::constants::utils::current_timestamp_ms(),
            updated_at: common::constants::utils::current_timestamp_ms(),
            // 用户自述偏好不在 seed 定义中：已有用户保留现场设置，新用户默认空
            preferences: existing
                .as_ref()
                .map(|u| u.preferences.clone())
                .unwrap_or_default(),
        };

        if existing.is_some() {
            organization::domain()
                .user_manage()
                .update_user(ctx.clone(), &user_po)
                .await?;
            updated += 1;
        } else {
            organization::domain()
                .user_manage()
                .create_user(ctx.clone(), user_po)
                .await?;
            created += 1;
        }
    }

    // 6. 写入 ModelProvider
    progress(2, "正在写入模型 Provider");
    for provider_def in &snapshot.model_providers {
        let existing = finance::domain()
            .model_provider_manage()
            .get_model_provider_with_options(ctx.clone(), &provider_def.id, Default::default())
            .await?;

        if existing.is_some() && matches!(strategy, ImportStrategy::SkipExisting) {
            skipped += 1;
            continue;
        }

        let current_api_key = existing.as_ref().map(|p| p.po.api_key.clone());
        let api_key = crate::service::domain::system::seed::diff::resolve_api_key(
            &provider_def.api_key_ref,
            &provider_def.id,
            sensitive_values,
            current_api_key.as_deref(),
        )
        .map_err(Error::bad_request)?;

        let mut provider = crate::models::model_provider::ModelProvider::new(
            provider_def.name.clone(),
            common::enums::ProviderType::from_i32(provider_def.provider_type),
            common::enums::ModelCapability::from_i32(provider_def.capability),
            provider_def.model_name.clone(),
            api_key,
            provider_def.base_url.clone(),
            provider_def.description.clone(),
            "seed_import".to_string(),
        );
        // 覆盖 ID 以保持引用一致
        provider.po.id = provider_def.id.clone();
        // 恢复导出时的 provider 配置（含上下文长度）：漏掉这步会让 seed 导入的对话
        // 模型丢失压缩触发阈值 → Agent 永不压缩上下文
        if !provider_def.config.is_empty()
            && let Ok(cfg) = serde_json::from_str::<
                crate::models::model_provider::ModelProviderConfig,
            >(&provider_def.config)
        {
            provider.po.set_config(&cfg);
        }

        if existing.is_some() {
            finance::domain()
                .model_provider_manage()
                .update_model_provider(ctx.clone(), &provider)
                .await?;
            updated += 1;
        } else {
            finance::domain()
                .model_provider_manage()
                .create_model_provider(ctx.clone(), &provider)
                .await?;
            created += 1;
        }
    }

    // 3. 写入 Skill（先于 Agent：Agent 进修要按技能包 tag 从共享库复制副本）
    progress(3, "正在写入 Skill");
    let skill_result = apply_preset_skills(
        ctx.clone(),
        &snapshot.skills,
        None,
        matches!(strategy, ImportStrategy::SkipExisting),
        packages,
    )
    .await?;
    created += skill_result.created;
    updated += skill_result.updated;
    skipped += skill_result.skipped;

    // 4. 注入本体词表（仅补缺，跳过计 skipped；词表为空（老快照）时三段循环零执行）
    progress(4, "正在注入本体词表");
    let lexicon_report = hr::domain()
        .ontology_domain()
        .apply_default_lexicon(ctx.clone(), &snapshot.ontology)
        .await?;
    created += lexicon_report.inserted_classes.len()
        + lexicon_report.inserted_relation_types.len()
        + lexicon_report.inserted_synonyms;
    skipped += lexicon_report.skipped;

    let skip_existing = matches!(strategy, ImportStrategy::SkipExisting);

    // 5. 写入策略配置（定义 → 片段 → 策略集：片段可被策略集引用，顺序不能反）
    progress(5, "正在写入策略配置");
    let policy_counts = apply_policy_assets(ctx.clone(), &snapshot.policy, skip_existing).await?;
    created += policy_counts.0;
    updated += policy_counts.1;
    skipped += policy_counts.2;

    // 6. 写入 MCP Server（工具壳引用 server_id，必须先于工具）
    progress(6, "正在写入 MCP Server");
    let mcp_counts = apply_mcp_servers(ctx.clone(), &snapshot.mcp_servers, skip_existing).await?;
    created += mcp_counts.0;
    updated += mcp_counts.1;
    skipped += mcp_counts.2;

    // 7. 写入自建工具（先于 Agent：Agent 进修要按工具包 tag 找已启用工具）
    progress(7, "正在写入自建工具");
    let tool_counts = apply_tools(ctx.clone(), &snapshot.tools, skip_existing).await?;
    created += tool_counts.0;
    updated += tool_counts.1;
    skipped += tool_counts.2;

    // 8. 写入 Agent
    //    前置依赖（Skill / MCP / 自建工具）已在步骤 3-7 入库，写完后立即进修：
    //    train_agent 按 runtime_config 的包标签复制技能副本，并按 roles / 组织要求
    //    做绑定自愈。新建 Agent 是先 Incubating 建再 update 到目标状态，绕过了
    //    状态机边的入职流程，这一步是补齐技能副本的唯一时机。
    progress(8, "正在写入 Agent");
    for agent_def in &snapshot.agents {
        let existing = hr::domain()
            .agent_manage()
            .get_agent(ctx.clone(), &agent_def.id, Default::default())
            .await?;

        if existing.is_some() && matches!(strategy, ImportStrategy::SkipExisting) {
            skipped += 1;
            continue;
        }

        let target_status = common::enums::AgentStatus::from_i32(agent_def.status);

        let mut agent_po = crate::models::agent::AgentPo::new(
            agent_def.name.clone(),
            agent_def.roles.clone(),
            agent_def.description.clone(),
            agent_def.capabilities.clone(),
            agent_def.soul.clone(),
            agent_def.model_provider_id.clone(),
            "seed_import".to_string(),
        );
        agent_po.id = agent_def.id.clone();
        agent_po.status = common::enums::AgentStatus::from_i32(agent_def.status);
        agent_po.kind = common::enums::AgentKind::from_i32(agent_def.kind);
        agent_po.runtime_config = agent_def.runtime_config.clone();
        // 小脑 / 耳朵 / 嘴巴：快照声明优先；快照未声明（老数据 / 模板）时沿用本地现值，
        // 避免一次导入把用户本地的音频/决策模型绑定清空（update SQL 是全列覆盖）
        let local = existing.as_ref().map(|a| &a.po);
        agent_po.cerebellum_provider_id = agent_def
            .cerebellum_provider_id
            .clone()
            .or_else(|| local.and_then(|p| p.cerebellum_provider_id.clone()));
        agent_po.ear_provider_id = agent_def
            .ear_provider_id
            .clone()
            .or_else(|| local.and_then(|p| p.ear_provider_id.clone()));
        agent_po.mouth_provider_id = agent_def
            .mouth_provider_id
            .clone()
            .or_else(|| local.and_then(|p| p.mouth_provider_id.clone()));
        // 创建信息不随导入重置（否则每次导入都会把"谁建的、什么时候建的"改写）
        if let Some(p) = local {
            agent_po.created_by = p.created_by.clone();
            agent_po.created_at = p.created_at;
            // 应用默认模板不是还原：已存在 Agent 的模型绑定 / 生命周期状态 / 运行时配置
            // 是用户现场配置，不能被模板值（TEMPLATE_CHAT_PROVIDER / status=3 / 默认思考参数）
            // 覆盖；身份字段（name/roles/description/capabilities/soul）仍按模板对齐
            if apply_template {
                agent_po.status = p.status;
                agent_po.model_provider_id = p.model_provider_id.clone();
                agent_po.kind = p.kind;
                agent_po.runtime_config =
                    merge_agent_runtime_config(&agent_def.runtime_config, &p.runtime_config);
            }
        }
        let agent = crate::models::agent::Agent::from_po(agent_po);

        if existing.is_some() {
            hr::domain()
                .agent_manage()
                .update_agent(ctx.clone(), &agent)
                .await?;
            updated += 1;
        } else {
            // seed 导入是"数据恢复"语义，需要绕过 hr domain 的"新建必须 Incubating"校验。
            // 实现方式：先以 Incubating 创建（满足 hr domain 不变量），再 update 覆写为目标状态。
            // 直接覆写状态不会触发状态机边上的入职流程，角色相关包由下面的 train_agent 补齐。
            let mut interim = agent.clone();
            interim.po.status = common::enums::AgentStatus::Incubating;
            hr::domain()
                .agent_manage()
                .create_agent(ctx.clone(), &interim)
                .await?;

            if target_status != common::enums::AgentStatus::Incubating {
                hr::domain()
                    .agent_manage()
                    .update_agent(ctx.clone(), &agent)
                    .await?;
            }
            created += 1;
        }

        // 写入后进修：技能 / 工具 / 技能副本均已在前置步骤入库
        hr::domain()
            .agent_manage()
            .train_agent(ctx.clone(), &agent_def.id)
            .await?;
    }

    // 9. 写入 Agent 工具借用关系（依赖 Agent 与工具均已入库）
    progress(9, "正在写入 Agent 工具绑定");
    let binding_counts =
        apply_agent_tools(ctx.clone(), &snapshot.agent_tools, &snapshot.agents).await?;
    created += binding_counts.0;
    updated += binding_counts.1;
    skipped += binding_counts.2;

    // 10. 写入消息渠道（密钥按占位符解析：补填 → 沿用本地现值 → 置空）
    progress(10, "正在写入消息渠道");
    let channel_counts = apply_message_channels(
        ctx.clone(),
        &target_org_id,
        &snapshot.message_channels,
        sensitive_values,
        skip_existing,
    )
    .await?;
    created += channel_counts.0;
    updated += channel_counts.1;
    skipped += channel_counts.2;

    Ok(common::api::seed::LoadSeedResponse {
        created,
        updated,
        skipped,
        diff: None,
    })
}

/// 把快照的组织资料应用到当前实例组织（目标组织不存在则跳过）
///
/// 只覆盖「名称 / 描述 / 组织级配置」：`base_url` 是机器相关配置、`status` / `scope`
/// 是实例运行状态，跨机器照搬会破坏本地环境；组织 ID 永远是本地的（见调用点）。
async fn apply_organization(
    ctx: RequestContext,
    snapshot: &SeedSnapshot,
    org_id: &str,
) -> Result<()> {
    let org_domain = crate::service::domain::organization::domain();
    let manage = org_domain.organization_manage();
    let Some(mut org) = manage.get_by_id(ctx.clone(), org_id).await? else {
        // 目标组织不存在（初始化上下文 / 测试环境）：没有可覆盖的本地组织
        return Ok(());
    };
    org.name = snapshot.organization.name.clone();
    org.description = snapshot.organization.description.clone();
    manage.update(ctx.clone(), &org).await?;
    if let Some(config) = &snapshot.organization.config {
        manage.update_org_config(ctx, org_id, config).await?;
    }
    Ok(())
}

/// 写入策略配置中心资产，返回 (created, updated, skipped)
///
/// 三层都按 name 幂等 upsert（name 是 `Ref(name)` 的引用键）；
/// `required_facts` 是装载期派生字段，导入时置空由装载器重算。
async fn apply_policy_assets(
    ctx: RequestContext,
    policy: &PolicyAssetsDef,
    skip_existing: bool,
) -> Result<(usize, usize, usize)> {
    use crate::models::policy::{PolicyDefinitionPo, PolicySetPo, RuleFragmentPo};
    use crate::service::domain::system;

    let system_domain = system::domain();
    let manager = system_domain.policy_config();
    let mut created = 0usize;
    let mut updated = 0usize;
    let mut skipped = 0usize;

    for def in &policy.definitions {
        let existed = manager
            .get_definition(ctx.clone(), &def.name)
            .await?
            .is_some();
        if existed && skip_existing {
            skipped += 1;
            continue;
        }
        manager
            .save_definition(
                ctx.clone(),
                &PolicyDefinitionPo {
                    name: def.name.clone(),
                    kind: def.kind.clone(),
                    params_json: def.params_json.clone(),
                    domain_tags: def.domain_tags.clone(),
                    description: def.description.clone(),
                    status: def.status,
                    ..Default::default()
                },
            )
            .await?;
        if existed {
            updated += 1;
        } else {
            created += 1;
        }
    }

    for def in &policy.fragments {
        let existed = manager
            .get_fragment(ctx.clone(), &def.name)
            .await?
            .is_some();
        if existed && skip_existing {
            skipped += 1;
            continue;
        }
        manager
            .save_fragment(
                ctx.clone(),
                &RuleFragmentPo {
                    name: def.name.clone(),
                    kind: def.kind.clone(),
                    body: def.body.clone(),
                    domain_tags: def.domain_tags.clone(),
                    description: def.description.clone(),
                    status: def.status,
                    ..Default::default()
                },
            )
            .await?;
        if existed {
            updated += 1;
        } else {
            created += 1;
        }
    }

    // 片段保存只失效缓存、不重建脚本注册表；策略集编译时要解析片段模块，
    // 因此在写策略集前显式重载一次（否则新片段引用的策略集会被判编译失败）
    crate::service::domain::system::policy_config::reload_script_registry(&ctx).await;

    for def in &policy.sets {
        let existed = manager.get_set(ctx.clone(), &def.name).await?.is_some();
        if existed && skip_existing {
            skipped += 1;
            continue;
        }
        manager
            .save_set(
                ctx.clone(),
                &PolicySetPo {
                    name: def.name.clone(),
                    kind: def.kind.clone(),
                    body: def.body.clone(),
                    output_kind: def.output_kind.clone(),
                    domain_tags: def.domain_tags.clone(),
                    description: def.description.clone(),
                    status: def.status,
                    ..Default::default()
                },
            )
            .await?;
        if existed {
            updated += 1;
        } else {
            created += 1;
        }
    }

    Ok((created, updated, skipped))
}

/// 写入 MCP Server 连接配置，返回 (created, updated, skipped)
async fn apply_mcp_servers(
    ctx: RequestContext,
    servers: &[McpServerDef],
    skip_existing: bool,
) -> Result<(usize, usize, usize)> {
    use crate::models::mcp_server::{McpServer, McpServerConfig, McpServerStatus, McpTransport};

    let finance_domain = crate::service::domain::finance::domain();
    let manage = finance_domain.mcp_server_manage();
    let mut created = 0usize;
    let mut updated = 0usize;
    let mut skipped = 0usize;

    for def in servers {
        let existing = manage.get_mcp_server(ctx.clone(), &def.id).await?;
        if existing.is_some() && skip_existing {
            skipped += 1;
            continue;
        }
        let config: McpServerConfig = serde_json::from_str(&def.config).map_err(|e| {
            Error::bad_request(format!(
                "MCP Server {} 的 config 不是合法 JSON: {}",
                def.id, e
            ))
        })?;
        let mut server = McpServer::new(
            def.id.clone(),
            def.name.clone(),
            McpTransport::from(def.transport),
            config,
            Some("seed_import".to_string()),
        );
        server.po.status = McpServerStatus::from(def.status);
        if existing.is_some() {
            manage.update_mcp_server(ctx.clone(), &server).await?;
            updated += 1;
        } else {
            manage.create_mcp_server(ctx.clone(), &server).await?;
            created += 1;
        }
    }

    Ok((created, updated, skipped))
}

/// 写入自建工具，返回 (created, updated, skipped)
///
/// 借用关系是「用户配置」而非派生数据，内置工具同样要迁移（工具本体由代码同步，
/// 目标环境启动即存在）。引用了不存在的 Agent / 工具时告警跳过，不阻断整份导入。
async fn apply_tools(
    ctx: RequestContext,
    tools: &[ToolDef],
    skip_existing: bool,
) -> Result<(usize, usize, usize)> {
    use crate::models::tool::{Tool, ToolPo};
    use common::enums::{ControlMode, ToolProtocol, ToolStatus};

    let finance_domain = crate::service::domain::finance::domain();
    let manage = finance_domain.tool_provider_manage();
    let mut created = 0usize;
    let mut updated = 0usize;
    let mut skipped = 0usize;

    for def in tools {
        let existing = manage.get_tool(ctx.clone(), &def.id).await?;
        if existing.is_some() && skip_existing {
            skipped += 1;
            continue;
        }
        let mut po = ToolPo::new(
            def.id.clone(),
            def.name.clone(),
            def.description.clone(),
            ToolProtocol::from(def.protocol),
            def.config.clone(),
            def.parameters_schema.clone(),
            def.tags.clone(),
            Some("seed_import".to_string()),
        );
        po.control_mode = ControlMode::from_i32(def.control_mode);
        po.status = ToolStatus::from(def.status);
        let tool = Tool::from_po_for_management(po);
        if existing.is_some() {
            manage.update_tool(ctx.clone(), &tool).await?;
            updated += 1;
        } else {
            manage.create_tool(ctx.clone(), &tool).await?;
            created += 1;
        }
    }

    Ok((created, updated, skipped))
}

/// 写入 Agent 工具借用关系，返回 (created, updated, skipped)
///
/// 只在「快照内 Agent」与「快照内工具 / 目标环境已有内置工具」之间建立；
/// 必须在 Agent 与工具均已入库后调用。
async fn apply_agent_tools(
    ctx: RequestContext,
    bindings: &[AgentToolBindingDef],
    agents: &[AgentDef],
) -> Result<(usize, usize, usize)> {
    let finance_domain = crate::service::domain::finance::domain();
    let manage = finance_domain.tool_provider_manage();
    let mut created = 0usize;
    let updated = 0usize;
    let mut skipped = 0usize;

    // 借用关系：只在「快照内 Agent」与「快照内工具 / 目标环境已有内置工具」之间建立
    let known_agents: std::collections::HashSet<&str> =
        agents.iter().map(|a| a.id.as_str()).collect();
    let mut known_tools: std::collections::HashSet<String> = std::collections::HashSet::new();
    for binding in bindings {
        if !known_agents.contains(binding.agent_id.as_str()) {
            skipped += 1;
            continue;
        }
        if !known_tools.contains(&binding.tool_id) {
            if manage
                .get_tool(ctx.clone(), &binding.tool_id)
                .await?
                .is_none()
            {
                sys_warn!(
                    "快照里的工具借用关系引用了不存在的工具，已跳过: agent={} tool={}",
                    binding.agent_id,
                    binding.tool_id
                );
                skipped += 1;
                continue;
            }
            known_tools.insert(binding.tool_id.clone());
        }
        let bound = manage
            .get_agent_bound_tool_ids(ctx.clone(), &binding.agent_id)
            .await?;
        if bound.contains(&binding.tool_id) {
            skipped += 1;
            continue;
        }
        manage
            .bind_tool_to_agent(ctx.clone(), &binding.agent_id, &binding.tool_id)
            .await?;
        created += 1;
    }

    Ok((created, updated, skipped))
}

/// 写入消息渠道，返回 (created, updated, skipped)
///
/// 密钥脱敏字段按 `resolve_channel_secret` 解析（补填 → 沿用本地现值 → 置空）；
/// 渠道归属组织取当前请求上下文，避免把源组织 ID 带进目标环境。
async fn apply_message_channels(
    ctx: RequestContext,
    fallback_org_id: &str,
    channels: &[MessageChannelDef],
    sensitive_values: &HashMap<String, String>,
    skip_existing: bool,
) -> Result<(usize, usize, usize)> {
    use crate::models::message_channel::MessageChannelPo;
    use common::enums::{ChannelStatus, ChannelType};

    // 渠道归属组织：已存在渠道保持原组织（更新不搬家）→ 归属用户的组织
    //（用户导入按快照里的 organization_id 落库，渠道必须跟用户同组织）→ 当前请求组织
    // → 快照源组织（如系统初始化 / 测试上下文无组织）
    let ctx_org_id = ctx
        .organization_id()
        .cloned()
        .unwrap_or_else(|| fallback_org_id.to_string());
    let finance_domain = crate::service::domain::finance::domain();
    let manage = finance_domain.message_channel_manage();
    let mut created = 0usize;
    let mut updated = 0usize;
    let mut skipped = 0usize;

    for def in channels {
        let existing = manage.get_message_channel(ctx.clone(), &def.id).await?;
        if existing.is_some() && skip_existing {
            skipped += 1;
            continue;
        }

        if existing.is_none() && def.user_id.is_empty() {
            // 渠道必须挂在用户下；源环境用户未随快照导出时只能跳过
            sys_warn!("消息渠道 {} 缺少归属用户，已跳过", def.id);
            skipped += 1;
            continue;
        }

        let org_id = match existing.as_ref().map(|c| c.po.org_id.clone()) {
            Some(org_id) => org_id,
            None => match crate::service::domain::organization::domain()
                .user_manage()
                .get_user_by_id(ctx.clone(), &def.user_id)
                .await?
            {
                Some(user) => user.organization_id,
                None => ctx_org_id.clone(),
            },
        };

        let current_access_token = existing.as_ref().and_then(|c| c.po.access_token.as_deref());
        let current_secret = existing.as_ref().and_then(|c| c.po.secret.as_deref());
        let current_slack_token = existing
            .as_ref()
            .and_then(|c| c.po.config_json.0.slack_bot_token.as_deref());

        let access_token = crate::service::domain::system::seed::diff::resolve_channel_secret(
            &def.access_token_ref,
            &def.id,
            "access_token",
            sensitive_values,
            current_access_token,
        );
        let secret = crate::service::domain::system::seed::diff::resolve_channel_secret(
            &def.secret_ref,
            &def.id,
            "secret",
            sensitive_values,
            current_secret,
        );
        let mut config = def.config.clone();
        if config.slack_bot_token.as_deref() == Some(PENDING_INPUT) {
            config.slack_bot_token =
                crate::service::domain::system::seed::diff::resolve_channel_secret(
                    PENDING_INPUT,
                    &def.id,
                    "slack_bot_token",
                    sensitive_values,
                    current_slack_token,
                );
        }

        let mut po = MessageChannelPo::new(
            def.id.clone(),
            org_id.clone(),
            def.user_id.clone(),
            def.agent_id.clone(),
            ChannelType::from_i32(def.channel_type),
            def.channel_name.clone(),
            def.webhook_url.clone(),
            access_token,
            secret,
            config,
            "seed_import".to_string(),
        );
        po.status = ChannelStatus::from(def.status);
        po.scope_project = def.scope_project.clone();
        // 推送运行态不在快照里：已存在渠道沿用本地最后推送时间与错误信息，
        // 否则一次导入会把推送历史 / 失败现场清空（update SQL 覆盖这两列）
        if let Some(p) = &existing {
            po.last_pushed_at = p.po.last_pushed_at;
            po.last_error = p.po.last_error.clone();
        }
        let channel = crate::models::message_channel::MessageChannel::from_po(po);

        if existing.is_some() {
            manage.update_message_channel(ctx.clone(), &channel).await?;
            updated += 1;
        } else {
            manage.create_message_channel(ctx.clone(), &channel).await?;
            created += 1;
        }
    }

    Ok((created, updated, skipped))
}

#[cfg(test)]
mod seed_handler_test;
