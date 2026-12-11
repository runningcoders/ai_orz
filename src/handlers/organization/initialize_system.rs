//! 初始化系统接口
//!
//! 当系统还没有初始化时，调用这个接口创建第一个组织、超级管理员和默认 ModelProvider
//! Handler 层负责跨 domain 编排：organization domain 创建 org+user，finance domain 创建 provider
//!
//! 初始化是异步任务：提交后返回 task_id，前端轮询进度接口获取执行状态。
//! 任务对象自包含进度状态，通过通用后台任务模块（pkg::background_task）注册运行。

use crate::pkg::RequestContext;
use crate::pkg::background_task::{BackgroundTask, registry};
use crate::service::domain::system;
use crate::service::domain::{finance, hr, organization};
use ai_orz_macros::generate_http_handler;
use async_trait::async_trait;
use common::api::{
    CheckInitializedRequest, CheckInitializedResponse, GetInitProgressRequest,
    InitProgressResponse, InitStatus, InitializeSystemRequest, InitializeSystemResponse,
    TaskIdResponse, TaskProgressSnapshot, TaskStatus, TaskType,
};
use common::enums::ModelCapability;
use common::error::{Error, Result};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// 系统初始化后台任务（自包含进度状态）
///
/// 持有 ctx/params + 进度状态字段，`run` 方法内部更新进度，
/// 外部通过 `progress()` 读取快照。注册到通用后台任务注册中心后由 registry spawn 执行。
pub struct InitializeSystemTask {
    task_id: String,
    ctx: RequestContext,
    params: InitializeSystemRequest,
    // 进度状态字段（任务体内部更新，外部通过 progress() 读取）
    status: Mutex<TaskStatus>,
    current_step: AtomicUsize,
    total_steps: usize,
    step_message: Mutex<String>,
    started_at: i64,
    finished_at: Mutex<Option<i64>>,
    error: Mutex<Option<String>>,
    result: Mutex<Option<serde_json::Value>>,
}

/// 按初始化配置构建 Provider，并把上下文长度一并落库
///
/// **唯一构造入口**：对话 / 决策 / 向量三个模型都走这里，避免某个分支漏存
/// `max_context_length` / `recommended_context_length` 导致上下文压缩与场景预算失效。
/// 向量模型（Embedding）同样落盘这两个值——它标注的是**输入上限**；
/// 配置里没有（初始化表单可留空）则保持 `None`，由服务端上限兜底，不强制必填。
fn build_init_provider(
    config: common::api::ModelProviderInitConfig,
    capability: common::enums::ModelCapability,
    owner_id: &str,
) -> crate::models::model_provider::ModelProvider {
    use crate::models::model_provider::{ModelProvider, ModelProviderConfig};

    let max_context_length = config.max_context_length.filter(|&v| v > 0);
    let recommended_context_length = config.recommended_context_length.filter(|&v| v > 0);
    let mut provider = ModelProvider::new(
        config.name,
        common::enums::ProviderType::from_i32(config.provider_type),
        capability,
        config.model_name,
        config.api_key,
        config.base_url,
        config.description,
        owner_id.to_string(),
    );
    if max_context_length.is_some() || recommended_context_length.is_some() {
        provider.po.set_config(&ModelProviderConfig {
            max_context_length,
            recommended_context_length,
            ..Default::default()
        });
    }
    provider
}

impl InitializeSystemTask {
    /// 创建新的初始化任务对象（状态为 Pending，等待 registry spawn 后执行）
    pub fn new(ctx: RequestContext, params: InitializeSystemRequest) -> Self {
        // 基础 5 步（组织 + 内置工具 + 预置技能 + 本体词表注入 + 预设前台 Agent）
        // + 对话模型(0/1) + 决策模型(0/1) + 向量模型(0/1)
        let total_steps = 5
            + usize::from(params.chat_model.is_some())
            + usize::from(params.decision_model.is_some())
            + usize::from(params.embedding_model.is_some());
        Self {
            task_id: common::id::TimeId::generate().to_string(),
            ctx,
            params,
            status: Mutex::new(TaskStatus::Pending),
            current_step: AtomicUsize::new(0),
            total_steps,
            step_message: Mutex::new("等待开始".to_string()),
            started_at: chrono::Utc::now().timestamp_millis(),
            finished_at: Mutex::new(None),
            error: Mutex::new(None),
            result: Mutex::new(None),
        }
    }

    /// 更新当前步骤进度（任务体内部调用）
    fn set_step(&self, step: usize, message: &str) {
        self.current_step.store(step, Ordering::SeqCst);
        *self.step_message.lock().unwrap() = message.to_string();
    }

    /// 标记完成并写入结果
    fn set_completed(&self, result: serde_json::Value) {
        *self.status.lock().unwrap() = TaskStatus::Completed;
        *self.finished_at.lock().unwrap() = Some(chrono::Utc::now().timestamp_millis());
        *self.step_message.lock().unwrap() = "初始化完成".to_string();
        *self.result.lock().unwrap() = Some(result);
    }

    /// 标记失败
    fn set_failed(&self, error: String) {
        *self.status.lock().unwrap() = TaskStatus::Failed;
        *self.finished_at.lock().unwrap() = Some(chrono::Utc::now().timestamp_millis());
        *self.step_message.lock().unwrap() = "初始化失败".to_string();
        *self.error.lock().unwrap() = Some(error);
    }
}

#[async_trait]
impl BackgroundTask for InitializeSystemTask {
    fn task_id(&self) -> &str {
        &self.task_id
    }

    fn task_type(&self) -> TaskType {
        TaskType::InitializeSystem
    }

    fn progress(&self) -> TaskProgressSnapshot {
        TaskProgressSnapshot {
            task_id: self.task_id.clone(),
            task_type: self.task_type().as_str().to_string(),
            status: *self.status.lock().unwrap(),
            current_step: self.current_step.load(Ordering::SeqCst),
            total_steps: self.total_steps,
            step_message: self.step_message.lock().unwrap().clone(),
            started_at: self.started_at,
            finished_at: *self.finished_at.lock().unwrap(),
            error: self.error.lock().unwrap().clone(),
            result: self.result.lock().unwrap().clone(),
        }
    }

    async fn run(&self) -> Result<serde_json::Value> {
        *self.status.lock().unwrap() = TaskStatus::Running;
        self.set_step(1, "正在创建组织和超级管理员");

        match self.run_steps().await {
            Ok(resp) => {
                let v = serde_json::to_value(&resp)
                    .map_err(|e| Error::internal(format!("序列化结果失败: {}", e)))?;
                self.set_completed(v.clone());
                Ok(v)
            }
            Err(e) => {
                self.set_failed(e.to_string());
                Err(e)
            }
        }
    }
}

impl InitializeSystemTask {
    /// 执行初始化步骤（从原 run_initialize_steps 迁移逻辑）
    ///
    /// 每步通过 `set_step` 更新进度，保持原有业务逻辑不变：
    /// 创建组织+Owner → chat provider（可选）→ embedding provider（可选）→ 同步内置工具 → 导入预置技能 → 注入本体词表
    async fn run_steps(&self) -> Result<InitializeSystemResponse> {
        let ctx = self.ctx.clone();
        let params = self.params.clone();

        // 防御性校验：任务执行时再次确认系统未初始化 + 用户名唯一
        // （防止 handler 校验通过后到任务实际执行之间的竞态条件）
        let domain = organization::domain();
        let initialized = domain
            .organization_manage()
            .check_initialized(ctx.clone())
            .await?;
        if initialized {
            return Err(Error::bad_request("系统已初始化，无法重复初始化"));
        }
        let user_exists = domain
            .user_manage()
            .exists_by_username(ctx.clone(), &params.admin_username)
            .await?;
        if user_exists {
            return Err(Error::bad_request(format!(
                "用户名 '{}' 已存在",
                params.admin_username
            )));
        }

        // Step 1: 创建组织 + Owner
        self.set_step(1, "正在创建组织和超级管理员");
        let (org_id, user_id) = organization::domain()
            .organization_manage()
            .create_org_and_owner(ctx.clone(), params.clone())
            .await?;

        // 组织级配置：**来源是种子文件**（`default.json` 的 `organization.config`），
        // 代码不再硬编码任何包名 —— 组织默认要求属于「组织决策」，其 SSOT 就是 seed。
        //
        // 开箱默认：organization.config.agent_onboard 要求每个 Agent 都装
        // project_management 的工具包与技能包。它是「同名双重身份」包，两个字段都要配：
        // 工具包负责授权（项目/任务/产物工具靠 installed_tags 放行），
        // 技能包负责把技能副本放进 Agent 池子（进 Prompt 的前置门）。
        // 附件能力不在此列：它走 BASE_AGENT_PACKS 出生自带，与组织/岗位无关。
        // 组织管理员可在「组织信息」页随时调整；需改默认值则改 seed 文件。
        let seed_org_config =
            crate::service::domain::system::seed::default::embedded_default_snapshot()
                .organization
                .config
                .unwrap_or_default();
        sys_info!(
            "initialize_system: 应用种子组织配置（要求工具包={:?}, 技能包={:?}）",
            seed_org_config.agent_onboard.required_tool_packs,
            seed_org_config.agent_onboard.required_skill_packs
        );
        organization::domain()
            .organization_manage()
            .update_org_config(ctx.clone(), &org_id, &seed_org_config)
            .await?;

        let mut step = 2;

        // Step（可选）: 创建 chat provider — 未配置时跳过，后续在模型管理中补配
        let chat_provider_id = if let Some(chat_config) = params.chat_model.clone() {
            self.set_step(step, "正在配置对话模型");
            let chat_provider =
                build_init_provider(chat_config, common::enums::ModelCapability::Agent, &user_id);
            let provider_id = chat_provider.po.id.clone();
            finance::domain()
                .model_provider_manage()
                .create_model_provider(ctx.clone(), &chat_provider)
                .await?;
            step += 1;
            Some(provider_id)
        } else {
            None
        };

        // Step（可选）: 创建 decision provider（小脑快判断）— 未配置时相关能力降级
        let decision_provider_id = if let Some(decision_config) = params.decision_model.clone() {
            self.set_step(step, "正在配置决策模型");
            let decision_provider = build_init_provider(
                decision_config,
                common::enums::ModelCapability::Decision,
                &user_id,
            );
            let provider_id = decision_provider.po.id.clone();
            finance::domain()
                .model_provider_manage()
                .create_model_provider(ctx.clone(), &decision_provider)
                .await?;
            step += 1;
            Some(provider_id)
        } else {
            None
        };

        // Step（可选）: 创建 embedding provider — 未配置时跳过向量索引
        let embedding_provider_id = if let Some(embedding_config) = params.embedding_model {
            self.set_step(step, "正在配置向量模型");
            let embedding_provider = build_init_provider(
                embedding_config,
                common::enums::ModelCapability::Embedding,
                &user_id,
            );
            let provider_id = embedding_provider.po.id.clone();
            finance::domain()
                .model_provider_manage()
                .create_model_provider(ctx.clone(), &embedding_provider)
                .await?;
            step += 1;
            Some(provider_id)
        } else {
            None
        };

        // Step: 同步内置工具到 DB
        self.set_step(step, "正在同步内置工具");
        let tool_count = finance::domain()
            .tool_provider_manage()
            .sync_builtin_tools(ctx.clone())
            .await?;
        sys_info!("initialize_system: 同步 {} 个内置工具到 DB", tool_count);

        // 同步后就绪自愈（与开机路径同一语义：失败仅 warn，不阻断初始化向导）
        match finance::domain()
            .tool_provider_manage()
            .reconcile_builtin_tool_readiness(ctx.clone())
            .await
        {
            Ok(healed) => {
                sys_info!(
                    "initialize_system: 内置工具就绪自愈完成（修复 {} 个）",
                    healed
                )
            }
            Err(e) => {
                sys_warn!(
                    "initialize_system: 内置工具就绪自愈失败（不阻断向导）: {}",
                    e
                )
            }
        }

        // Step: 导入预置技能
        self.set_step(step + 1, "正在导入预置技能");
        let snapshot = crate::service::domain::system::seed::default::embedded_default_snapshot();
        let packages =
            crate::service::domain::system::seed::default::embedded_default_skill_packages();
        let skill_result = crate::handlers::system::seed::apply_preset_skills(
            ctx.clone(),
            &snapshot.skills,
            Some(&user_id),
            false,
            packages,
        )
        .await?;
        sys_info!(
            "initialize_system: 导入预置技能（created={}, updated={}, skipped={}, author={}）",
            skill_result.created,
            skill_result.updated,
            skill_result.skipped,
            user_id
        );

        // Step: 注入本体词表（仅补缺幂等；词表是全局共享资产，不依赖组织）
        self.set_step(step + 2, "正在注入本体词表");
        let lexicon_report = hr::domain()
            .ontology_domain()
            .apply_default_lexicon(ctx.clone(), &snapshot.ontology)
            .await?;
        sys_info!(
            "initialize_system: 注入本体词表（classes={}, relation_types={}, synonyms={}, skipped={}）",
            lexicon_report.inserted_classes.len(),
            lexicon_report.inserted_relation_types.len(),
            lexicon_report.inserted_synonyms,
            lexicon_report.skipped
        );

        // Step: 无条件创建预设前台 Agent（降低使用门槛）
        // - roles: ["reception"]：Web 前台通道精确命中；飞书/A2A 等场景经渐进匹配（子串/语义）自动回退
        // - 初始化配置了 chat provider → 直接绑定；未配置 → 留空，wake 时自动回退默认对话模型
        // - project_management（公司指定包）由入职流程 apply_onboard_bindings 统一绑定，
        //   此处不再重复安装；未配置模型时 Agent 停留 Interviewing，也就不绑岗位包
        self.set_step(step + 3, "正在创建预设前台接待 Agent");
        let reception_agent_id =
            create_preset_reception_agent(ctx.clone(), &user_id, chat_provider_id.clone()).await?;
        sys_info!(
            "initialize_system: 创建预设前台 Agent {:?} (provider={:?})",
            reception_agent_id,
            chat_provider_id
        );

        Ok(InitializeSystemResponse {
            organization_id: org_id,
            user_id,
            chat_provider_id,
            decision_provider_id,
            embedding_provider_id,
            reception_agent_id,
        })
    }
}

/// 无条件创建预设前台接待 Agent。
///
/// - 数据源：种子配置 default.json 的 TEMPLATE_RECEPTION_AGENT（name/roles/capabilities/soul）
/// - 创建即 Incubating；若初始化配置了 chat provider 则走完整生命周期
///   （职业选择 → 待入职 → 已入职，立即可用）
/// - 未配置 chat provider：停留在 Incubating（缺 model，状态表达"未就绪"），
///   用户后续在模型管理中补配对话模型并入职后即可使用——不隐式兜底
///
/// 返回新创建的 Agent ID（或已存在前台 Agent 的 ID）。
async fn create_preset_reception_agent(
    ctx: RequestContext,
    owner_id: &str,
    chat_provider_id: Option<String>,
) -> Result<Option<String>> {
    use crate::models::agent::{Agent, AgentPo};
    use common::enums::AgentStatus;

    // 幂等：若已存在 reception 角色且 Onboarded 的前台 Agent，直接复用
    let existing = hr::domain()
        .agent_manage()
        .query(
            ctx.clone(),
            crate::service::dao::agent::AgentQuery {
                roles: Some(vec![
                    common::constants::agent_roles::ROLE_RECEPTION.to_string(),
                ]),
                status: Some(AgentStatus::Onboarded),
                pagination: common::api::PaginationParams {
                    limit: Some(1),
                    offset: None,
                },
                ..Default::default()
            },
        )
        .await?;
    if let Some(existing_agent) = existing.items.into_iter().next() {
        sys_info!(
            "initialize_system: 已存在前台 Agent {}, 复用",
            existing_agent.po.id
        );
        return Ok(Some(existing_agent.po.id));
    }

    // 从种子配置读取前台 Agent 模板（单一数据源）
    let snapshot = crate::service::domain::system::seed::default::embedded_default_snapshot();
    let agent_def = snapshot
        .agents
        .iter()
        .find(|a| a.id == "TEMPLATE_RECEPTION_AGENT")
        .ok_or_else(|| Error::internal("种子配置缺少 TEMPLATE_RECEPTION_AGENT"))?;

    // ⚠️ id 必须与 seed 预置对齐：若这里用新生成的 id 建人，后续「同步预置 Agent」
    // 按 seed 的 TEMPLATE_RECEPTION_AGENT 查不到行 ⇒ 再造一条，库里就出现两张「前台接待」。
    // 故初始化直接占用 seed 的 id；该 id 行已存在（init 失败重试）则复用本体。
    let preset_id = agent_def.id.clone();
    let reused = hr::domain()
        .agent_manage()
        .query(
            ctx.clone(),
            crate::service::dao::agent::AgentQuery {
                ids: Some(vec![preset_id.clone()]),
                ..Default::default()
            },
        )
        .await?
        .items
        .into_iter()
        .next();

    let agent_id = match reused {
        Some(mut row) => {
            sys_info!(
                "initialize_system: 预置前台 Agent {} 已存在（status={:?}），复用",
                row.po.id,
                row.po.status
            );
            if let Some(pid) = chat_provider_id.clone()
                && row.po.model_provider_id != pid
            {
                row.po.model_provider_id = pid;
                hr::domain()
                    .agent_manage()
                    .update_agent(ctx.clone(), &row)
                    .await?;
            }
            row.po.id
        }
        None => {
            // 用模板字段创建，model_provider_id 用初始化配置的 chat provider（无则留空）
            let mut po = AgentPo::new(
                agent_def.name.clone(),
                agent_def.roles.clone(),
                agent_def.description.clone(),
                agent_def.capabilities.clone(),
                agent_def.soul.clone(),
                chat_provider_id.clone().unwrap_or_default(),
                owner_id.to_string(),
            );
            po.id = preset_id;
            // 基础员工出生即带 seed 的完整运行时配置（工具包/技能包），不靠后续补装
            po.runtime_config = agent_def.runtime_config.clone();
            // 创建即 Incubating（create_agent 强制状态），缺 model 由此状态表达
            let agent = Agent::from_po(po);
            hr::domain()
                .agent_manage()
                .create_agent(ctx.clone(), &agent)
                .await?;
            agent.po.id.clone()
        }
    };

    // 若初始化已配置对话模型：直接入职（Interviewing → PendingOnboard → Onboarded），立即可用
    // 新建行从 Incubating 起走，复用行可能停在中间态 ⇒ 按当前状态沿边推进到 Onboarded
    if chat_provider_id.is_some() {
        let mut agent = hr::domain()
            .agent_manage()
            .get_agent(
                ctx.clone(),
                &agent_id,
                crate::service::dal::agent::AgentFetchOptions::default(),
            )
            .await?
            .ok_or_else(|| Error::not_found(format!("前台 Agent {} 不存在", agent_id)))?;
        let mut hops = 0;
        while agent.po.status != AgentStatus::Onboarded && hops < 4 {
            hops += 1;
            let next = match agent.po.status {
                // 初创 → 面试中：按 roles/capabilities 完成职业选择
                AgentStatus::Incubating => AgentStatus::Interviewing,
                AgentStatus::Interviewing => AgentStatus::PendingOnboard,
                AgentStatus::PendingOnboard => AgentStatus::Onboarded,
                other => {
                    sys_info!(
                        "initialize_system: 前台 Agent {} 状态 {:?} 不在入职链路上，跳过推进",
                        agent_id,
                        other
                    );
                    break;
                }
            };
            hr::domain()
                .agent_manage()
                .transition_status(ctx.clone(), &mut agent, next, None)
                .await?;
        }
        sys_info!(
            "initialize_system: 前台 Agent {} 已绑定对话模型并入职",
            agent_id
        );
    }

    // 组织要求的包（现由 OrganizationConfig.agent_onboard 驱动）不在此处单独安装：入职流程
    // （PendingOnboard → Onboarded）会从组织级配置 OrganizationConfig.agent_onboard
    // 读取并安装，避免同一件事两处写、语义分叉。
    // 若初始化未配置对话模型（Agent 停留在 Incubating），则不绑任何岗位包 ——
    // 未入职即未就位，符合状态机语义。

    Ok(Some(agent_id))
}

/// 检查系统是否已经初始化
#[generate_http_handler]
pub async fn check_initialized(
    ctx: RequestContext,
    _params: CheckInitializedRequest,
) -> Result<CheckInitializedResponse> {
    let domain = organization::domain();
    let initialized = domain.organization_manage().check_initialized(ctx).await?;
    // 协议规范：即使只返回一个字段也使用标准 Response 结构体，禁止裸 bool
    Ok(CheckInitializedResponse { initialized })
}

/// 初始化系统（异步提交，返回 task_id）
///
/// 创建自包含任务对象，注册到通用后台任务注册中心，由 registry spawn 执行。
/// 前置校验：系统未初始化 + 用户名唯一
#[generate_http_handler]
pub async fn initialize_system(
    ctx: RequestContext,
    params: InitializeSystemRequest,
) -> Result<TaskIdResponse> {
    // 前置校验 1：系统尚未初始化
    let domain = organization::domain();
    let initialized = domain
        .organization_manage()
        .check_initialized(ctx.clone())
        .await?;
    if initialized {
        return Err(Error::bad_request("系统已初始化，无法重复初始化"));
    }

    // 前置校验 2：用户名唯一（避免异步任务中 UNIQUE 约束冲突导致任务失败）
    let exists = domain
        .user_manage()
        .exists_by_username(ctx.clone(), &params.admin_username)
        .await?;
    if exists {
        return Err(Error::bad_request(format!(
            "用户名 '{}' 已存在",
            params.admin_username
        )));
    }

    // 边界校验：配置了模型则字段必须完整（前端分步校验只覆盖正常路径）
    if let Some(chat) = params.chat_model.as_ref() {
        validate_context_model(chat, "chat_model")?;
        ensure_capability(chat, ModelCapability::Agent, "chat_model")?;
    }
    if let Some(decision) = params.decision_model.as_ref() {
        validate_context_model(decision, "decision_model")?;
        ensure_capability(decision, ModelCapability::Decision, "decision_model")?;
    }
    if let Some(emb) = params.embedding_model.as_ref()
        && (emb.name.trim().is_empty() || emb.model_name.trim().is_empty())
    {
        return Err(Error::bad_request(
            "embedding_model provided but name / model_name is empty",
        ));
    }
    if let Some(emb) = params.embedding_model.as_ref() {
        ensure_capability(emb, ModelCapability::Embedding, "embedding_model")?;
    }
    // 出站必然走 HTTP（本地引擎尚未接入，无免填例外）；域名随付费渠道/代理不同
    if let Some(emb) = params.embedding_model.as_ref()
        && crate::service::dao::model_provider::catalog::requires_base_url(
            common::enums::ProviderType::from_i32(emb.provider_type),
        )
        && emb.base_url.as_deref().is_none_or(|v| v.trim().is_empty())
    {
        return Err(Error::bad_request(
            "embedding_model provided but base_url is empty (domains differ by billing channel / proxy)",
        ));
    }

    let task = Arc::new(InitializeSystemTask::new(ctx, params));
    let task_id = registry().register(task).await;
    Ok(TaskIdResponse { task_id })
}

/// 对话 / 决策模型的合法配置校验
///
/// 「有最大与推荐上下文才是合法配置」：两者都必须为正整数，且推荐值不得大于最大值；
/// 不满足时直接拒绝初始化，避免落库一个永远无法按模型容量裁剪的残缺 Provider。
fn validate_context_model(
    config: &common::api::ModelProviderInitConfig,
    label: &str,
) -> Result<()> {
    if config.name.trim().is_empty()
        || config.model_name.trim().is_empty()
        || config.api_key.trim().is_empty()
    {
        return Err(Error::bad_request(format!(
            "{label}: name / model_name / api_key must not be empty"
        )));
    }
    if config
        .base_url
        .as_deref()
        .is_none_or(|v| v.trim().is_empty())
    {
        return Err(Error::bad_request(format!(
            "{label}: base_url must not be empty (domains differ by billing channel / proxy)"
        )));
    }
    let max = config
        .max_context_length
        .filter(|&v| v > 0)
        .ok_or_else(|| {
            Error::bad_request(format!(
                "{label}: max_context_length must be a positive integer"
            ))
        })?;
    let recommended = config
        .recommended_context_length
        .filter(|&v| v > 0)
        .ok_or_else(|| {
            Error::bad_request(format!(
                "{label}: recommended_context_length must be a positive integer"
            ))
        })?;
    if recommended > max {
        return Err(Error::bad_request(format!(
            "{label}: recommended_context_length ({recommended}) must not exceed max_context_length ({max})"
        )));
    }
    Ok(())
}

/// 「厂商 × 能力」组合必须真实可用：与 `create_model_provider` 的矩阵校验同源
///
/// 初始化走的是**自己的编排**（不经过创建 handler），因此必须在这里独立回答
/// 「这个组合有没有实现」，否则 API 调用方可以用一个 FastEmbed / OpenAI 决策模型
/// 把系统初始化成「能配但跑不了」的状态。
fn ensure_capability(
    config: &common::api::ModelProviderInitConfig,
    capability: ModelCapability,
    label: &str,
) -> Result<()> {
    let provider_type = common::enums::ProviderType::from_i32(config.provider_type);
    if crate::service::dao::model_provider::catalog::supports_capability(provider_type, capability)
    {
        return Ok(());
    }
    Err(Error::bad_request(format!(
        "{label}: provider type {provider_type} has no {capability} implementation; \
         pick another provider or capability"
    )))
}

/// 查询初始化进度
///
/// 从通用后台任务注册中心获取基础进度快照，装饰为 `InitProgressResponse` 返回：
/// - 将 `TaskStatus` 映射为 `InitStatus`
/// - 解析 `result` JSON 字段为 `InitializeSystemResponse`
#[generate_http_handler]
pub async fn get_initialize_progress(
    _ctx: RequestContext,
    params: GetInitProgressRequest,
) -> Result<InitProgressResponse> {
    let snapshot = system::domain()
        .background_task_registry()
        .get_progress(&params.task_id)
        .await
        .ok_or_else(|| Error::not_found(format!("初始化任务不存在: {}", params.task_id)))?;

    Ok(InitProgressResponse {
        task_id: snapshot.task_id,
        status: match snapshot.status {
            TaskStatus::Pending => InitStatus::Pending,
            TaskStatus::Running => InitStatus::Running,
            TaskStatus::Completed => InitStatus::Completed,
            TaskStatus::Failed => InitStatus::Failed,
        },
        current_step: snapshot.current_step,
        total_steps: snapshot.total_steps,
        step_message: snapshot.step_message,
        started_at: snapshot.started_at,
        finished_at: snapshot.finished_at,
        error: snapshot.error,
        result: snapshot.result.and_then(|v| serde_json::from_value(v).ok()),
    })
}

#[cfg(test)]
mod init_model_config_tests {
    use super::*;

    fn config(max: Option<i32>, recommended: Option<i32>) -> common::api::ModelProviderInitConfig {
        common::api::ModelProviderInitConfig {
            name: "Test".to_string(),
            provider_type: 0,
            model_name: "test-model".to_string(),
            api_key: "sk-test".to_string(),
            base_url: Some("https://gateway.example.com/v1".to_string()),
            description: None,
            max_context_length: max,
            recommended_context_length: recommended,
        }
    }

    #[test]
    fn accepts_valid_context_config() {
        assert!(validate_context_model(&config(Some(128_000), Some(64_000)), "chat").is_ok());
    }

    #[test]
    fn rejects_missing_max_context() {
        assert!(validate_context_model(&config(None, Some(64_000)), "chat").is_err());
        assert!(validate_context_model(&config(Some(0), Some(64_000)), "chat").is_err());
    }

    #[test]
    fn rejects_missing_recommended_context() {
        assert!(validate_context_model(&config(Some(128_000), None), "chat").is_err());
        assert!(validate_context_model(&config(Some(128_000), Some(0)), "chat").is_err());
    }

    #[test]
    fn rejects_recommended_larger_than_max() {
        assert!(validate_context_model(&config(Some(64_000), Some(128_000)), "chat").is_err());
    }

    #[test]
    fn rejects_empty_provider_identity() {
        let mut cfg = config(Some(128_000), Some(64_000));
        cfg.api_key = String::new();
        assert!(validate_context_model(&cfg, "chat").is_err());
    }

    #[test]
    fn rejects_empty_base_url() {
        let mut cfg = config(Some(128_000), Some(64_000));
        cfg.base_url = None;
        assert!(validate_context_model(&cfg, "chat").is_err());
        cfg.base_url = Some("   ".to_string());
        assert!(validate_context_model(&cfg, "chat").is_err());
    }

    #[test]
    fn build_init_provider_persists_context_config() {
        let provider = build_init_provider(
            config(Some(128_000), Some(64_000)),
            common::enums::ModelCapability::Decision,
            "u1",
        );
        assert_eq!(
            provider.po.capability,
            common::enums::ModelCapability::Decision
        );
        assert_eq!(provider.po.config().max_context_length, Some(128_000));
        assert_eq!(
            provider.po.config().recommended_context_length,
            Some(64_000)
        );

        // Embedding 的上下文长度非必填：初始化配置留空则不写（服务端上限兜底）；
        // 一旦填了同样落盘——它是向量模型的输入上限，不是噪声
        let embedding = build_init_provider(
            config(None, None),
            common::enums::ModelCapability::Embedding,
            "u1",
        );
        assert_eq!(embedding.po.config().max_context_length, None);
        assert_eq!(embedding.po.config().recommended_context_length, None);

        let embedding_with_ctx = build_init_provider(
            config(Some(8_191), Some(4_000)),
            common::enums::ModelCapability::Embedding,
            "u1",
        );
        assert_eq!(
            embedding_with_ctx.po.config().max_context_length,
            Some(8_191),
            "Embedding 填了输入上限必须落盘"
        );
    }
}
