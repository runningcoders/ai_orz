//! tests 单元测试（拆分自 awakening.rs）
//!
//! 文件瘦身：原 2227 行 → 1500 行，测试体 727 行。
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod tests` 层级，
//! 测试里 `use super::*` 仍能看到父模块的私有 use 与私有 helper。
//!
//! 拆分命令见 `tools/split_inline_tests.py`。

// ==================== awaken 集成测试 ====================

use super::ThinkingOptions;
use crate::models::agent::{Agent, AgentPo};
use crate::models::brain::Brain;
use crate::models::file::FileMeta;
use crate::models::message::Message;
use crate::models::model_provider::ModelProvider;
use crate::models::skill::SkillPo;
use crate::pkg::RequestContext;
use crate::pkg::tool_tracing::logger::ToolCallLogger;
use crate::service::dal::brain::BrainDal;
use crate::service::domain::runtime::tool_execution_test::credential_stubs::{
    StubLarkCredentialDal, StubUserDal,
};
use async_trait::async_trait;
use common::enums::skill::SkillAuthorType;
use common::enums::{AgentStatus, MessageRole, MessageType, ModelCapability, ProviderType};
use sqlx::SqlitePool;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;
use uuid::Uuid;

use super::truncate_reason;

/// Awaken 场景**绑定即权限**：Agent 绑定的工具全量注入，不按 tag 裁剪。
///
/// 护栏意义：曾按 tag 裁掉管理面工具，导致招聘官在思考循环里拿不到管理工具，
/// 连创建/上下架 Agent 都做不到；前台看到技能管理指令却调不到工具。
/// 这里锁死「招聘官与业务 Agent 都拿到自己绑定的全部工具」。
#[test]
fn build_scene_tool_descriptors_keeps_all_bound_tools_on_awaken() {
    use super::build_scene_tool_descriptors;
    use crate::models::tool::{Tool, ToolPo};
    use common::enums::{ThinkingScene, ToolProtocol};

    let tool = |name: &str, tags: &[&str]| {
        Tool::from_po_for_management(ToolPo::new(
            name.to_string(),
            name.to_string(),
            String::new(),
            ToolProtocol::Builtin,
            serde_json::Value::Null,
            None,
            tags.iter().map(|t| t.to_string()).collect(),
            None,
        ))
    };
    let build_agent = |role: &str| {
        Agent::from_po_with_tools(
            AgentPo::new(
                role.to_string(),
                vec![role.to_string()],
                String::new(),
                Vec::new(),
                String::new(),
                String::new(),
                "test".to_string(),
            ),
            vec![
                tool("create_agent", &["agent_management", "hr_specialist"]),
                tool("create_skill", &["skill_management"]),
                tool("search_memory", &["memory"]),
            ],
        )
    };
    let names = |agent: &Agent| -> Vec<String> {
        build_scene_tool_descriptors(agent, ThinkingScene::Awaken)
            .into_iter()
            .map(|d| d.name)
            .collect()
    };

    // 招聘官：管理工具必须都在
    let hr_tools = names(&build_agent("hr_specialist"));
    assert!(hr_tools.contains(&"create_agent".to_string()));
    assert!(hr_tools.contains(&"create_skill".to_string()));
    assert!(hr_tools.contains(&"search_memory".to_string()));

    // 业务 Agent：绑了什么就给什么，不再按 tag 裁剪
    let business_tools = names(&build_agent("reception"));
    assert!(business_tools.contains(&"create_agent".to_string()));
    assert!(business_tools.contains(&"create_skill".to_string()));
    assert!(business_tools.contains(&"search_memory".to_string()));

    // 内部循环场景仍按白名单收敛（安全护栏不回归）
    let compact_agent = build_agent("reception");
    let compact_tools: Vec<String> =
        build_scene_tool_descriptors(&compact_agent, ThinkingScene::Compact)
            .into_iter()
            .map(|d| d.name)
            .collect();
    assert_eq!(compact_tools, vec!["search_memory".to_string()]);
}

/// Reflex 场景只把白名单内工具拼进传给大脑的 ToolDescriptor 集合：
/// 白名单外工具即便绑定在 Agent 上也不下发，省掉 Prompt / schema 体积。
/// 特别是 skill_management 单独出现的读 / 删 / 卸载工具不能混进来；
/// create_skill / update_skill 因带 self_evolution 才是写回技能的最小集。
/// ontology 读认知面（图谱 + 本体只读）要下发供大脑提升认知，纯 ontology_management
/// 写治理面（create/update/retire class 等）即便绑定也必须挡住。
#[test]
fn build_scene_tool_descriptors_drops_non_whitelisted_tools_on_reflex() {
    use super::build_scene_tool_descriptors;
    use crate::models::tool::{Tool, ToolPo};
    use common::enums::{ThinkingScene, ToolProtocol};

    let tool = |name: &str, tags: &[&str]| {
        Tool::from_po_for_management(ToolPo::new(
            name.to_string(),
            name.to_string(),
            String::new(),
            ToolProtocol::Builtin,
            serde_json::Value::Null,
            None,
            tags.iter().map(|t| t.to_string()).collect(),
            None,
        ))
    };
    let agent = Agent::from_po_with_tools(
        AgentPo::new(
            "reflex".to_string(),
            vec!["reflex".to_string()],
            String::new(),
            Vec::new(),
            String::new(),
            String::new(),
            "test".to_string(),
        ),
        vec![
            tool("fs_write", &["fs"]),
            tool("create_skill", &["skill_management", "self_evolution"]),
            tool("get_skill", &["skill_management", "neural"]),
            tool("delete_skill", &["skill_management"]),
            tool("send_message", &["messaging"]),
            tool("search_memory", &["neural"]),
            tool("get_knowledge_graph", &["memory", "ontology"]),
            tool(
                "list_ontology_classes",
                &["ontology_management", "ontology"],
            ),
            tool("create_ontology_class", &["ontology_management"]),
        ],
    );
    let names: Vec<String> = build_scene_tool_descriptors(&agent, ThinkingScene::Reflex)
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(
        names,
        vec![
            "fs_write".to_string(),
            "create_skill".to_string(),
            "get_skill".to_string(),
            "search_memory".to_string(),
            "get_knowledge_graph".to_string(),
            "list_ontology_classes".to_string(),
        ]
    );
}

#[test]
fn truncate_reason_respects_limit_and_trims() {
    // 长文本：超过上限应被截断并追加 "..."
    let long = "x".repeat(500);
    let out = truncate_reason(&long, 200);
    assert!(out.ends_with("..."), "应追加省略号: {out}");
    assert_eq!(out.chars().count(), 203, "200 字符 + 3 点");

    // 短文本：不超过上限原样返回（含两端空白被 trim）
    let short = "  hello world  ";
    assert_eq!(truncate_reason(short, 200), "hello world");

    // 边界：恰好等于上限不截断
    let exact = "a".repeat(200);
    assert_eq!(truncate_reason(&exact, 200), exact);

    // Unicode：按字符而非字节截断，避免截断到多字节中间
    let uni = "中".repeat(300);
    let out_uni = truncate_reason(&uni, 200);
    assert_eq!(out_uni.chars().count(), 203);
    assert!(out_uni.ends_with("..."));
}

/// 捕获 Prompt 的 BrainDal Stub
///
/// 在 think() 调用时捕获传入的 prompt，返回固定响应
struct CapturingBrainDal {
    captured_prompt: Arc<Mutex<Option<String>>>,
}

impl CapturingBrainDal {
    fn new(captured_prompt: Arc<Mutex<Option<String>>>) -> Self {
        Self { captured_prompt }
    }
}

#[async_trait]
impl BrainDal for CapturingBrainDal {
    async fn wake_brain(
        &self,
        _ctx: RequestContext,
        _agent: &AgentPo,
        _memories: Vec<crate::models::memory::Memory>,
    ) -> common::error::Result<Brain> {
        unimplemented!("not needed by awaken skill tests")
    }

    async fn test_connection(
        &self,
        _ctx: RequestContext,
        _provider: &ModelProvider,
        _prompt: &str,
    ) -> common::error::Result<String> {
        unimplemented!("not needed by awaken skill tests")
    }

    async fn think(
        &self,
        _ctx: RequestContext,
        _brain: &Brain,
        messages: &[crate::models::cortex_types::ChatMessage],
        _tools: &[crate::models::cortex_types::ToolDescriptor],
        _options: &crate::models::cortex_types::ModelCallOptions,
    ) -> common::error::Result<crate::models::cortex_types::ThinkResult> {
        // 把所有初始消息的 content 按顺序拼接（等价旧版扁平 build() 输出），
        // 保证原有断言（soul 是否注入 / skills 是否出现 / user_profile 是否携带）
        // 在 System/User 角色拆分后仍能通过。
        use crate::models::cortex_types::ChatMessage;
        let prompt: String = messages
            .iter()
            .filter_map(|m| match m {
                ChatMessage::System { content } => Some(content.as_str()),
                ChatMessage::User { content } => Some(content.as_str()),
                ChatMessage::Assistant { content, .. } => content.as_deref(),
                ChatMessage::Tool { content, .. } => Some(content.as_str()),
                // 批4 P1 新变体穷举波及臂（测试 mock，编译器强制；行为=取 text part）
                ChatMessage::UserMultimodal { text, .. } => Some(text.as_str()),
                // Responses 新变体穷举波及臂：推理项不进 prompt 文本（密文更不可进）
                ChatMessage::Reasoning { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        *self.captured_prompt.lock().unwrap() = Some(prompt);
        Ok(crate::models::cortex_types::ThinkResult::Final {
            content: "mock response".to_string(),
            usage: crate::models::cortex_types::TokenUsage::default(),
            reasoning_items: Vec::new(),
        })
    }

    async fn decide(
        &self,
        _ctx: RequestContext,
        _brain: &crate::models::brain::Brain,
        _requests: Vec<crate::pkg::policy::DecisionRequest>,
    ) -> crate::service::dal::brain::DecisionOutcome {
        unimplemented!("not needed by awaken skill tests")
    }

    async fn embed_entity(
        &self,
        _ctx: RequestContext,
        _entity: &dyn crate::models::vector::Vectorizable,
    ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
        Ok(None)
    }

    async fn embed_text_for_search(
        &self,
        _ctx: RequestContext,
        _text: &str,
    ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
        Ok(None)
    }
}

/// 在 `think()` 中直接返回 429（ModelRateLimited）的 BrainDal Stub
///
/// 用于验证异常退出兜底链路：429 应向上冒泡为 `Err`，
/// 且 `awaken` 必须在返回前落库一条 `loop_abort` 短期记忆、并在错误上挂 `abort_notice`。
struct FailingBrainDal;

#[async_trait]
impl BrainDal for FailingBrainDal {
    async fn wake_brain(
        &self,
        _ctx: RequestContext,
        _agent: &AgentPo,
        _memories: Vec<crate::models::memory::Memory>,
    ) -> common::error::Result<Brain> {
        unimplemented!("not needed by awaken abort test")
    }

    async fn test_connection(
        &self,
        _ctx: RequestContext,
        _provider: &ModelProvider,
        _prompt: &str,
    ) -> common::error::Result<String> {
        unimplemented!("not needed by awaken abort test")
    }

    async fn think(
        &self,
        _ctx: RequestContext,
        _brain: &Brain,
        _messages: &[crate::models::cortex_types::ChatMessage],
        _tools: &[crate::models::cortex_types::ToolDescriptor],
        _options: &crate::models::cortex_types::ModelCallOptions,
    ) -> common::error::Result<crate::models::cortex_types::ThinkResult> {
        Err(common::error::Error::new(
            common::error::ErrorCode::ModelRateLimited,
            "chat completions rate limited (429): quota exceeded for this minute",
        ))
    }

    async fn decide(
        &self,
        _ctx: RequestContext,
        _brain: &crate::models::brain::Brain,
        _requests: Vec<crate::pkg::policy::DecisionRequest>,
    ) -> crate::service::dal::brain::DecisionOutcome {
        unimplemented!("not needed by awaken abort test")
    }

    async fn embed_entity(
        &self,
        _ctx: RequestContext,
        _entity: &dyn crate::models::vector::Vectorizable,
    ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
        Ok(None)
    }

    async fn embed_text_for_search(
        &self,
        _ctx: RequestContext,
        _text: &str,
    ) -> common::error::Result<Option<crate::models::vector::VectorIndexParams>> {
        Ok(None)
    }
}

/// 初始化测试环境：全局 Storage 单例 + 全链 service 装配
///
/// ⚠️ 两处都缺不得，单跑本模块时没有其它用例帮忙初始化：
/// ① 全局 Storage：`RequestContext::new*` 的部分路径会回退到全局单例，缺了会
///    panic「Storage 尚未初始化」；
/// ② `init_service_for_test()`：config → dao::init_all → dal::init_all →
///    domain::init 的幂等统一入口。原先手工列 DAO/DAL 漏了 `message` DAL，
///    唤醒链一调 `dal::message::dal()` 就 `unwrap()` 到 None。全量跑时靠别的
///    用例先初始化侥幸通过，属测试隔离缺陷（与业务无关）。
async fn init_awaken_test_env(pool: SqlitePool) -> RequestContext {
    crate::pkg::storage::test_support::init_for_test().await;
    crate::pkg::request_context_test_support::init_service_for_test();
    let ctx = crate::pkg::request_context_test_support::new_test_ctx("test-user", pool);
    // think_loop 的退出裁决脚本按名从策略配置中心读取：测试库必须先 seed，
    // 否则会在进入模型调用前就报「builtin.think_exit.script 不存在」。
    crate::service::dal::policy::PolicyDal::new(crate::service::dao::policy::sqlite::new())
        .seed_builtin(ctx.clone())
        .await
        .expect("seed builtin.think_exit.script 脚本");
    ctx
}

/// 创建带 Brain 的测试 Agent
fn make_test_agent(agent_id: &str) -> Agent {
    let mut po = AgentPo::new(
        "Test Agent".to_string(),
        vec!["assistant".to_string()],
        "Test description".to_string(),
        vec!["chat".to_string()],
        "Test soul".to_string(),
        "provider-001".to_string(),
        "test-user".to_string(),
    );
    po.id = agent_id.to_string();
    po.status = AgentStatus::Onboarded;

    let mut agent = Agent::from_po(po);
    let model_provider_po = crate::models::model_provider::ModelProviderPo {
        id: "mock-provider".to_string(),
        name: "Mock Provider".to_string(),
        provider_type: ProviderType::OpenAI,
        model_name: "gpt-4".to_string(),
        capability: ModelCapability::Agent,
        api_key: "fake-key".to_string(),
        base_url: None,
        description: None,
        config: "{}".to_string(),
        status: common::enums::ModelProviderStatus::Normal,
        created_by: "test-user".to_string(),
        modified_by: "test-user".to_string(),
        created_at: 0,
        updated_at: 0,
    };
    let runtime_config = crate::models::agent::AgentRuntimeConfig::default();
    agent.brain = Some(Brain::new_local(
        agent_id.to_string(),
        "Test Agent".to_string(),
        runtime_config,
        model_provider_po,
        vec![],
    ));
    agent
}

/// 创建测试文本消息
fn make_test_message(content: &str) -> Message {
    Message::new_with_context(
        Uuid::now_v7().to_string(),
        None,
        None,
        "test-user".to_string(),
        "test-agent".to_string(),
        MessageRole::User,
        MessageRole::Agent,
        MessageType::Text,
        content.to_string(),
        None,
        FileMeta::default(),
        None,
        None,
        None,
        "test-user".to_string(),
    )
}

/// 在数据库中为 Agent 创建技能副本
///
/// 技能副本一旦建到 Agent 目录（author_id = agent_id）就会出现在「已安装技能」区块，
/// 与 tags 无关 —— 可见性判据是「是否安装」而非 tag 匹配
async fn create_skill_for_agent(
    ctx: RequestContext,
    agent_id: &str,
    name: &str,
    description: &str,
) {
    let skill_po = SkillPo::new(
        format!("skill-{}--{}", name.to_lowercase(), Uuid::new_v4()),
        name.to_string(),
        description.to_string(),
        vec!["assistant".to_string()],
        "test".to_string(),
        String::new(),
        agent_id.to_string(),
        SkillAuthorType::Agent,
        format!("skills/{}", name.to_lowercase()),
    );
    crate::service::dal::skill::dal()
        .create(ctx, &skill_po)
        .await
        .expect("创建测试技能失败");
}

/// 模拟 hr_domain.get_agent(with_skills=true) 的技能加载
///
/// 生产路径由 hr_domain 加载 Skill 业务实体写入 agent.skills，测试中直接查 DB 填充
async fn load_skills_to_agent(ctx: RequestContext, agent: &mut Agent) {
    use common::enums::SkillStatus;
    let skills = crate::service::dal::skill::dal()
        .query(
            ctx,
            crate::service::dao::skill::SkillQuery {
                author_id: Some(agent.po.id.clone()),
                exclude_status: Some(SkillStatus::Expired),
                ..Default::default()
            },
        )
        .await
        .expect("加载技能失败");
    agent.set_skills(skills.items);
}

#[sqlx::test]
async fn test_awaken_with_skills(pool: SqlitePool) {
    let ctx = init_awaken_test_env(pool).await;

    let agent_id = format!("agent-with-skills-{}", Uuid::now_v7());
    let mut agent = make_test_agent(&agent_id);

    // 为 Agent 创建 2 个技能副本
    create_skill_for_agent(
        ctx.clone(),
        &agent_id,
        "CodeReview",
        "审查代码质量并给出改进建议",
    )
    .await;
    create_skill_for_agent(ctx.clone(), &agent_id, "DocWriting", "编写清晰的技术文档").await;

    // 模拟 hr_domain.get_agent(with_skills=true) 加载技能到 agent.skills
    load_skills_to_agent(ctx.clone(), &mut agent).await;

    let message = make_test_message("请帮我审查这段代码");

    let captured_prompt = Arc::new(Mutex::new(None));
    let temp_dir = tempdir().expect("tempdir should be created");
    let runtime = crate::service::domain::runtime::new_with_all(
        Arc::new(CapturingBrainDal::new(captured_prompt.clone())),
        crate::service::dal::tool::dal(),
        crate::service::dal::mcp_tool::dal(),
        crate::service::dal::agent::dal(),
        Arc::new(ToolCallLogger::new(temp_dir.path().to_path_buf())),
        Arc::new(StubUserDal::none()),
        Arc::new(StubLarkCredentialDal::none()),
    );

    let result = runtime
        .awakening()
        .awaken(ctx.clone(), &agent, &message, &ThinkingOptions::new())
        .await
        .expect("awaken 应该成功");

    let prompt = captured_prompt
        .lock()
        .unwrap()
        .clone()
        .expect("应该捕获到 prompt");

    // 验证 Prompt 包含"【已安装技能】"部分（副本已建到 Agent 目录 ⇒ 装了就进）
    assert!(
        prompt.contains("【已安装技能】"),
        "Prompt 应该包含【已安装技能】部分，实际: {}",
        prompt
    );
    // 验证两个技能都出现在 Prompt 中
    assert!(
        prompt.contains("CodeReview"),
        "Prompt 应该包含技能 CodeReview"
    );
    assert!(
        prompt.contains("审查代码质量并给出改进建议"),
        "Prompt 应该包含 CodeReview 的描述"
    );
    assert!(
        prompt.contains("DocWriting"),
        "Prompt 应该包含技能 DocWriting"
    );
    assert!(
        prompt.contains("编写清晰的技术文档"),
        "Prompt 应该包含 DocWriting 的描述"
    );

    // 验证返回结果
    assert_eq!(result.agent_id, agent_id);
    assert!(!result.raw_input.is_empty());
    assert_eq!(result.raw_output, "mock response");
}

#[sqlx::test]
async fn test_awaken_without_skills(pool: SqlitePool) {
    let ctx = init_awaken_test_env(pool).await;

    let agent_id = format!("agent-no-skills-{}", Uuid::now_v7());
    let agent = make_test_agent(&agent_id);

    // 不为 Agent 创建任何技能
    let message = make_test_message("你好");

    let captured_prompt = Arc::new(Mutex::new(None));
    let temp_dir = tempdir().expect("tempdir should be created");
    let runtime = crate::service::domain::runtime::new_with_all(
        Arc::new(CapturingBrainDal::new(captured_prompt.clone())),
        crate::service::dal::tool::dal(),
        crate::service::dal::mcp_tool::dal(),
        crate::service::dal::agent::dal(),
        Arc::new(ToolCallLogger::new(temp_dir.path().to_path_buf())),
        Arc::new(StubUserDal::none()),
        Arc::new(StubLarkCredentialDal::none()),
    );

    let result = runtime
        .awakening()
        .awaken(ctx.clone(), &agent, &message, &ThinkingOptions::new())
        .await
        .expect("awaken 应该成功");

    let prompt = captured_prompt
        .lock()
        .unwrap()
        .clone()
        .expect("应该捕获到 prompt");

    // 验证 Prompt 不包含技能相关区块（Agent 无技能）
    assert!(
        !prompt.contains("【已安装技能】") && !prompt.contains("【神经技能】"),
        "Prompt 不应该包含技能区块（Agent 无技能），实际: {}",
        prompt
    );

    // 验证返回结果仍然正常
    assert_eq!(result.agent_id, agent_id);
    assert!(!result.raw_input.is_empty());
    assert_eq!(result.raw_output, "mock response");
}

#[sqlx::test]
async fn test_awaken_rate_limited_persists_abort_memory(pool: SqlitePool) {
    let ctx = init_awaken_test_env(pool).await;

    let agent_id = format!("agent-abort-{}", Uuid::now_v7());
    let agent = make_test_agent(&agent_id);
    let message = make_test_message("帮我把上周的方案整理成一页纸摘要");

    // 让 Brain 在第一次 think() 即返回 429，模拟限流导致思考循环异常退出
    let temp_dir = tempdir().expect("tempdir should be created");
    let runtime = crate::service::domain::runtime::new_with_all(
        Arc::new(FailingBrainDal),
        crate::service::dal::tool::dal(),
        crate::service::dal::mcp_tool::dal(),
        crate::service::dal::agent::dal(),
        Arc::new(ToolCallLogger::new(temp_dir.path().to_path_buf())),
        Arc::new(StubUserDal::none()),
        Arc::new(StubLarkCredentialDal::none()),
    );

    let err = runtime
        .awakening()
        .awaken(ctx.clone(), &agent, &message, &ThinkingOptions::new())
        .await
        .expect_err("429 应当作为 Err 向上传播");

    // 1. 错误语义不变：code 仍是 ModelRateLimited
    assert_eq!(err.code_enum(), common::error::ErrorCode::ModelRateLimited);

    // 2. 错误上挂了给用户的一句话进度概览（abort_notice）
    let notice = err
        .field
        .as_ref()
        .and_then(|f| {
            f.extra
                .get(crate::service::domain::runtime::abort_summary::ABORT_NOTICE_FIELD)
        })
        .expect("错误应携带 abort_notice 字段");
    let notice = notice.as_str().expect("abort_notice 应为字符串");
    assert!(!notice.is_empty(), "abort_notice 不应为空");

    // 3. 短期记忆里应落库一条 loop_abort 存档
    let mems = crate::service::dal::memory::dal()
        .query(
            ctx.clone(),
            crate::service::dao::memory::MemoryQuery {
                agent_id: Some(agent_id.clone()),
                tags: Some(vec!["loop_abort".to_string()]),
                ..Default::default()
            },
        )
        .await
        .expect("查询短期记忆失败");
    assert!(!mems.is_empty(), "异常退出后应落库 loop_abort 短期记忆");

    // 存档内容应当包含用户原始消息与真实错误码，证明「信息不丢」
    let summary = mems[0].to_prompt_summary().expect("短期记忆应有 summary");
    assert!(
        summary.contains("帮我把上周的方案整理成一页纸摘要"),
        "存档应保留用户原始消息，实际: {summary}"
    );
    assert!(
        summary.contains("model_rate_limited"),
        "存档应记录真实错误码，实际: {summary}"
    );
}

#[sqlx::test]
async fn test_awaken_with_user_profile(pool: SqlitePool) {
    let ctx = init_awaken_test_env(pool).await;

    let agent_id = format!("agent-user-profile-{}", Uuid::now_v7());
    let agent = make_test_agent(&agent_id);
    let message = make_test_message("你好");

    // 构造带自述偏好的用户画像
    let mut user_po = crate::models::user::UserPo::new(
        "test-user".to_string(),
        "org-1".to_string(),
        "tester".to_string(),
        "测试用户".to_string(),
        "tester@example.com".to_string(),
        "hash".to_string(),
        common::enums::UserRole::Member,
        "system".to_string(),
    );
    user_po.preferences = "- 回复请用中文".to_string();

    let captured_prompt = Arc::new(Mutex::new(None));
    let temp_dir = tempdir().expect("tempdir should be created");
    let runtime = crate::service::domain::runtime::new_with_all(
        Arc::new(CapturingBrainDal::new(captured_prompt.clone())),
        crate::service::dal::tool::dal(),
        crate::service::dal::mcp_tool::dal(),
        crate::service::dal::agent::dal(),
        Arc::new(ToolCallLogger::new(temp_dir.path().to_path_buf())),
        Arc::new(StubUserDal::none()),
        Arc::new(StubLarkCredentialDal::none()),
    );

    runtime
        .awakening()
        .awaken(
            ctx.clone(),
            &agent,
            &message,
            &ThinkingOptions::new().with_user_profile(user_po),
        )
        .await
        .expect("awaken 应该成功");

    let prompt = captured_prompt
        .lock()
        .unwrap()
        .clone()
        .expect("应该捕获到 prompt");

    // 【用户画像】区块含基础信息 + 自述偏好
    assert!(
        prompt.contains("【用户画像】"),
        "Prompt 应该包含【用户画像】区块，实际: {}",
        prompt
    );
    assert!(
        prompt.contains("【用户偏好】- 回复请用中文"),
        "【用户画像】应包含用户自述偏好，实际: {}",
        prompt
    );
}

#[test]
fn thinking_scene_tool_whitelist() {
    use common::enums::ThinkingScene;

    let scene = ThinkingScene::IntentAnalyze;

    // 允许：工具名 tag 包含 vector_search / query_memory / search / analyze
    let allowed_tags: Vec<String> = vec![
        "vector_search".into(),
        "query_memory".into(),
        "search_memory".into(),
        "analyze_text".into(),
    ];
    for tag in allowed_tags {
        assert!(
            scene.is_tool_allowed(&[tag]),
            "tag should be allowed in IntentAnalyze scene"
        );
    }

    // 禁止：工具名 tag 包含 shell_exec / lark_push
    let forbidden_tags: Vec<String> = vec![
        "shell_exec".into(),
        "lark_push".into(),
        "send_message".into(),
    ];
    for tag in forbidden_tags {
        assert!(
            !scene.is_tool_allowed(&[tag]),
            "tag should be forbidden in IntentAnalyze scene"
        );
    }
}

#[test]
fn intent_analysis_json_roundtrip() {
    use super::IntentAnalysis;
    use serde_json;

    let ia = IntentAnalysis {
        intent_type: "TaskRequest".into(),
        confidence: 0.85,
        key_terms: vec!["项目X".into(), "方案A".into(), "进度".into()],
        resolutions: vec!["\"上次那个方案\" → project=123, task=456".into()],
        retrieved_context: vec!["2026-08-10 方案 A/B 比较结论，推荐方案 A（相似度 0.88）".into()],
        related_skills: vec![
            "skill_id=sk_review | 名称：方案评审流程 | 本轮用途：比较方案 A/B 时逐项核对".into(),
        ],
        need_clarification: vec![],
        direct_answer: String::new(),
        thinking_intensity_offset: 0,
        summary: "用户想知道项目 X 方案 A 的当前推进进度".into(),
    };

    let json_str = serde_json::to_string(&ia).expect("serialize IntentAnalysis");
    let ia2: IntentAnalysis = serde_json::from_str(&json_str).expect("deserialize IntentAnalysis");

    assert_eq!(ia.intent_type, ia2.intent_type);
    assert!((ia.confidence - ia2.confidence).abs() < 0.0001);
    assert_eq!(ia.key_terms, ia2.key_terms);
    assert_eq!(ia.resolutions, ia2.resolutions);
    assert_eq!(ia.retrieved_context, ia2.retrieved_context);
    assert_eq!(ia.related_skills, ia2.related_skills);
    assert_eq!(ia.need_clarification, ia2.need_clarification);
    assert_eq!(ia.summary, ia2.summary);
}

#[test]
fn parse_intent_analysis_json_level4_fallback() {
    use super::{IntentAnalysis, parse_intent_analysis_json};

    // 模拟 LLM 输出：大量中文思考 + JSON 代码块包裹（Level 2 代码块降级）
    let input = r#"我先分析一下用户的意图...好的，现在整理成结构化结果：
用户明显是在追问之前的内容，我归类为 FollowUp 型。
以下是 JSON 输出：
```json
{
"intent_type": "FollowUp",
"confidence": 0.82,
"key_terms": ["项目X", "方案A", "进度", "上次那个方案"],
"resolutions": ["\"上次那个方案\" → project=proj_123, task=task_456"],
"retrieved_context": ["通过 search_memory 查到 2026-08-10 记忆：推荐方案 A"],
"related_skills": ["skill_id=sk_review | 名称：方案评审流程 | 本轮用途：评审方案 A", 42],
"need_clarification": [],
"summary": "用户想知道项目 X 中方案 A 的推进情况"
}
```
好的，以上就是我的分析结论。"#;

    let ia: IntentAnalysis = parse_intent_analysis_json(input)
        .expect("level4 fallback should parse successfully via code block extraction");

    assert_eq!(ia.intent_type, "FollowUp");
    assert!((ia.confidence - 0.82).abs() < 0.0001);
    assert_eq!(ia.key_terms.len(), 4);
    assert_eq!(ia.key_terms[0], "项目X");
    assert_eq!(ia.resolutions.len(), 1);
    assert_eq!(ia.related_skills.len(), 2);
    assert!(ia.related_skills[0].contains("skill_id=sk_review"));
    assert_eq!(ia.related_skills[1], "42");
    assert!(ia.need_clarification.is_empty());
    assert_eq!(ia.summary, "用户想知道项目 X 中方案 A 的推进情况");
}

#[test]
fn parse_intent_analysis_json_balanced_braces() {
    use super::{IntentAnalysis, extract_first_json_object, parse_intent_analysis_json};

    // 0. 测试 extract_first_json_object 基础能力：多个 JSON 时提取第一个
    let multi = r#"prefix {"a":1} middle {"b":2} suffix"#;
    assert_eq!(extract_first_json_object(multi), Some(r#"{"a":1}"#));

    // 1. 测试字符串内部的大括号不会干扰括号计数
    let with_inner_braces = r#"文本开头 {"key":"val{ue}"} 文本结尾"#;
    assert_eq!(
        extract_first_json_object(with_inner_braces),
        Some(r#"{"key":"val{ue}"}"#)
    );

    // 2. 平衡括号降级测试：有效 JSON 埋在中文散文里，无代码块
    let input = r#"经过 Step1 到 Step5 的仔细思考，我得出以下理解结论。
首先对用户意图进行归类，认为属于 Question 类型（问答型），置信度较高。
指代消解部分：没有明显的歧义短语，上下文清晰。
关键词抽取完毕。语义检索已完成，有如下结果摘要。
最终 JSON 结果如下：{"intent_type":"Question","confidence":0.9,"key_terms":["排期","项目X"],"resolutions":[],"retrieved_context":["查到项目X的排期计划：周五截止"],"need_clarification":["排期是指哪个版本的？（A：V1.2；B：V1.3）"],"summary":"用户询问项目X的排期，需要澄清版本信息"}如果还需要补充信息请及时告诉我。"#;

    let ia: IntentAnalysis = parse_intent_analysis_json(input)
        .expect("balanced braces fallback should parse successfully");

    assert_eq!(ia.intent_type, "Question");
    assert!((ia.confidence - 0.9).abs() < 0.0001);
    assert_eq!(ia.key_terms, vec!["排期", "项目X"]);
    assert_eq!(ia.need_clarification.len(), 1);
    assert!(ia.need_clarification[0].contains("排期是指哪个版本"));
    assert_eq!(ia.summary, "用户询问项目X的排期，需要澄清版本信息");
}

mod vision_resource_tests {
    // 本 mod 嵌在测试文件内，super 是「测试文件顶层」而非 awakening 模块，
    // 因此要显式从 awakening 导入这两个私有 helper
    use super::super::image_part_admission;
    use crate::models::message::classify_resource_ref_ids;

    // ============================================================
    // 资源引用收集 / 图像准入（vision 携带机制的第二组用例）
    // ============================================================

    #[test]
    fn collect_refs_buckets_attachment_and_artifact() {
        let content = "看 [图](attachment:att_1) 和 [报告](artifact:art_2)，再 [图2](attachment:att_1) 与 [提及](user:u9)";
        let (atts, arts) = classify_resource_ref_ids(content);
        assert_eq!(atts, vec!["att_1".to_string()]);
        assert_eq!(arts, vec!["art_2".to_string()]);
    }

    #[test]
    fn collect_refs_empty_for_plain_text() {
        let (atts, arts) = classify_resource_ref_ids("纯文本无引用");
        assert!(atts.is_empty());
        assert!(arts.is_empty());
    }

    #[test]
    fn image_admission_accepts_within_limits() {
        // 命中白名单时返回归一后的规范 MIME，发送侧不得再使用别名 / 大写
        assert_eq!(image_part_admission("image/png", 1024, 0), Ok("image/png"));
        assert_eq!(
            image_part_admission("image/jpeg", common::mime::MAX_VISION_IMAGE_BYTES, 3),
            Ok("image/jpeg")
        );
        assert_eq!(image_part_admission("image/jpg", 1024, 0), Ok("image/jpeg"));
    }

    #[test]
    fn image_admission_degrades_beyond_limits() {
        // 非视觉白名单 / 超单图上限 / 超单条上限 —— 均降级占位不中断
        assert!(image_part_admission("application/pdf", 100, 0).is_err());
        assert!(image_part_admission("image/svg+xml", 100, 0).is_err());
        assert!(image_part_admission("image/bmp", 100, 0).is_err());
        assert!(
            image_part_admission("image/png", common::mime::MAX_VISION_IMAGE_BYTES + 1, 0).is_err()
        );
        assert!(image_part_admission("image/png", 100, 4).is_err());
    }
}

mod attachment_resource_tests {
    use super::super::{attachment_resource_line, attachment_resource_line_with_body};
    use crate::models::attachment::AttachmentPo;
    use common::enums::FileType;

    fn make_po(description: &str) -> AttachmentPo {
        make_po_typed(description, FileType::Image, "")
    }

    fn make_po_typed(description: &str, file_type: FileType, source: &str) -> AttachmentPo {
        let mut po = AttachmentPo::new(
            "att_1".to_string(),
            "截图.png".to_string(),
            "stored_1.png".to_string(),
            "u1/stored_1.png".to_string(),
            "image/png".to_string(),
            file_type,
            125_952,
            "user_upload".to_string(),
            "u1".to_string(),
            "u1".to_string(),
        );
        po.description = description.to_string();
        po.description_source = source.to_string();
        po
    }

    /// 未记录摘要：行里只有「名称 + id + mime + 大小」，不带「摘要：」字样。
    ///
    /// 这个分支是模型判断「要不要调 `save_attachment_description`」的依据：
    /// 若把空串也渲染成「摘要：」，模型会误以为已识别过而跳过写入。
    #[test]
    fn attachment_line_without_description_has_no_summary_marker() {
        let line = attachment_resource_line(&make_po(""), "att_1");
        assert_eq!(
            line,
            "附件「截图.png」 (id: att_1) · image/png · 125952 字节"
        );
        assert!(!line.contains("摘要："));
    }

    /// 已记录摘要：行尾追加截断预览，模型可直接复用、无需额外查询。
    #[test]
    fn attachment_line_with_description_appends_summary() {
        let line = attachment_resource_line(&make_po("一张登录页面截图"), "att_1");
        assert_eq!(
            line,
            "附件「截图.png」 (id: att_1) · image/png · 125952 字节 · 摘要：一张登录页面截图"
        );
    }

    /// 超长摘要按 64 字符截断并加省略号（与产物行同一口径）。
    #[test]
    fn attachment_line_truncates_long_description() {
        let long = "很".repeat(80);
        let line = attachment_resource_line(&make_po(&long), "att_1");
        assert!(line.ends_with(&format!("摘要：{}…", "很".repeat(64))));
        assert!(!line.contains(&"很".repeat(65)));
    }

    /// 空白字符只有 trim 后才判定为空，避免把「空格摘要」当作已识别。
    #[test]
    fn attachment_line_treats_whitespace_description_as_empty() {
        let line = attachment_resource_line(&make_po("   \n "), "att_1");
        assert!(!line.contains("摘要："));
    }

    /// 音频 + asr 转写：注入完整转写全文（不截断），并明确标注避免重复听写。
    #[test]
    fn attachment_line_injects_full_asr_transcript_without_truncation() {
        let full =
            "你好，这是一段完整的语音转写，超过六十四字也不应被截断，因为它是事实源。".repeat(8);
        let line = attachment_resource_line(&make_po_typed(&full, FileType::Audio, "asr"), "att_1");
        assert!(line.contains("语音转写全文"));
        assert!(line.contains(&full));
        assert!(!line.contains("摘要："));
    }

    /// 音频但非 asr 来源（如 tts 朗读文本）仍走普通 64 字截断，不冒充转写。
    #[test]
    fn attachment_line_keeps_truncation_for_non_asr_audio() {
        let long = "很".repeat(80);
        let line = attachment_resource_line(&make_po_typed(&long, FileType::Audio, "tts"), "att_1");
        assert!(line.contains("摘要："));
        assert!(line.ends_with(&format!("摘要：{}…", "很".repeat(64))));
    }

    /// 平台转写：正文已含全文 → 资源行只给「见正文」轻提示，不重复注入全文。
    #[test]
    fn attachment_line_skips_full_transcript_already_in_body() {
        let transcript = "你好，这是平台转写的全文，已经出现在消息正文里了。";
        let po = make_po_typed(transcript, FileType::Audio, "asr");
        let body = format!("[语音转写] {transcript}");
        let line = attachment_resource_line_with_body(&po, "att_1", &body);
        assert!(line.contains("转写见消息正文"));
        assert!(!line.contains("语音转写全文"));
        assert!(!line.contains(transcript));
    }

    /// 听写转写：正文没有全文 → 资源行仍注入全文（去重不能误伤这条路径）。
    #[test]
    fn attachment_line_injects_full_transcript_when_body_lacks_it() {
        let transcript = "你好，这是耳朵听写出来的全文，正文里并没有。";
        let po = make_po_typed(transcript, FileType::Audio, "asr");
        let line = attachment_resource_line_with_body(&po, "att_1", "[语音] 音频引用");
        assert!(line.contains(transcript));
        assert!(!line.contains("转写见消息正文"));
    }

    /// description 划区后：只注入转写段，人工说明不外泄到 prompt。
    #[test]
    fn attachment_line_injects_only_transcript_section_not_human_text() {
        let transcript = "你好，这是耳朵听到的转写全文。";
        let po = make_po_typed(
            &format!("人工说明不要外泄\n\n[语音转写] {transcript}"),
            FileType::Audio,
            "asr",
        );
        let line = attachment_resource_line(&po, "att_1");
        assert!(line.contains(&format!("语音转写全文：{transcript}")));
        assert!(!line.contains("人工说明不要外泄"));
    }
}

// ==================== 消息链窗口选择 ====================

mod message_thread_selection {
    use super::super::select_thread_items_with_keep;
    use crate::models::message::MessagePo;
    use common::enums::MessageStatus;

    /// 老链路固定保留 6 条；新链路按配置传入，这里用 6 复刻同一口径。
    fn select_thread_items(
        head: Option<MessagePo>,
        recent_desc: Vec<MessagePo>,
        anchor: &MessagePo,
    ) -> Vec<String> {
        select_thread_items_with_keep(head, recent_desc, anchor, 6)
    }

    fn po(id: &str, created_at: i64) -> MessagePo {
        MessagePo {
            id: id.to_string(),
            created_at,
            ..Default::default()
        }
    }

    fn ids(items: &[String]) -> Vec<String> {
        items
            .iter()
            .map(|item| {
                // to_prompt 里的消息 ID 是 `id` 原文，取第一段 `【消息ID】...`
                item.lines()
                    .find(|line| line.contains("消息 ID") || line.contains("消息ID"))
                    .unwrap_or(item)
                    .to_string()
            })
            .collect()
    }

    /// 长链必须保留**最近** 6 条，而不是最早 6 条（旧 ASC+LIMIT 的缺陷）。
    #[test]
    fn long_chain_keeps_most_recent_six_in_ascending_order() {
        let head = po("root", 0);
        // DESC：m9(99) → m0(90)
        let recent_desc: Vec<_> = (0..10)
            .rev()
            .map(|i| po(&format!("m{i}"), 90 + i))
            .collect();
        let anchor = po("anchor", 100);
        let items = select_thread_items(Some(head), recent_desc, &anchor);

        assert_eq!(items.len(), 7, "链头 + 最近 6 条");
        assert!(items[0].contains("root"), "链头最先");
        for (idx, expect) in ["m4", "m5", "m6", "m7", "m8", "m9"].iter().enumerate() {
            assert!(
                items[idx + 1].contains(expect),
                "第 {} 条应为 {expect}，实际 {}",
                idx + 1,
                items[idx + 1]
            );
        }
    }

    /// 锚点之后的消息（含同毫秒 id 更大者）必须剔除，只允许更早的同毫秒消息。
    #[test]
    fn messages_after_anchor_are_excluded_same_ms_by_id() {
        let head = po("root", 0);
        let after_same_ms = po("zzz", 100);
        let before_same_ms = po("aaa", 100);
        let recent_desc = vec![after_same_ms, before_same_ms, po("m0", 90)];
        let anchor = po("anchor", 100);

        let items = select_thread_items(Some(head), recent_desc, &anchor);
        assert_eq!(items.len(), 3, "链头 + aaa + m0");
        assert!(!items.iter().any(|i| i.contains("zzz")), "锚点之后必须剔除");
        assert!(
            items.iter().any(|i| i.contains("aaa")),
            "同毫秒更早的应保留"
        );
    }

    /// 当前消息自身与已撤回消息不进入上下文。
    #[test]
    fn anchor_and_recalled_messages_are_excluded() {
        let head = po("root", 0);
        let mut recalled = po("m1", 91);
        recalled.status = MessageStatus::Recalled;
        let recent_desc = vec![po("anchor", 100), recalled, po("m2", 92)];
        let anchor = po("anchor", 100);

        let items = select_thread_items(Some(head), recent_desc, &anchor);
        assert_eq!(items.len(), 2, "链头 + m2");
        assert!(!items.iter().any(|i| i.contains("m1")));
        assert!(!items.iter().any(|i| i.contains("anchor")));
    }

    /// 链头已落入尾部窗口时去重，不允许同一 id 出现两次。
    #[test]
    fn head_is_deduplicated_when_present_in_tail() {
        let head = po("root", 10);
        let recent_desc = vec![po("m2", 92), po("m1", 91), po("root", 10)];
        let anchor = po("anchor", 100);
        let items = select_thread_items(Some(head), recent_desc, &anchor);
        assert_eq!(items.len(), 3);
        assert_eq!(ids(&items).iter().filter(|i| i.contains("root")).count(), 1);
    }
}

// ==================== 前序消息统一取数（正常唤醒） ====================

mod prior_message_selection {
    use super::super::{
        build_prior_message_query, select_conversation_items, select_thread_items_with_keep,
    };
    use crate::models::message::{Message, MessagePo};
    use common::enums::MessageStatus;

    fn po(id: &str, created_at: i64) -> MessagePo {
        MessagePo {
            id: id.to_string(),
            created_at,
            ..Default::default()
        }
    }

    /// 会话分支必须保留最近 N 条且时间正序，oldest 指向窗口最早一条。
    #[test]
    fn conversation_window_keeps_recent_n_in_ascending_order() {
        let anchor = po("anchor", 100);
        let desc: Vec<_> = (0..10)
            .rev()
            .map(|i| po(&format!("m{i}"), 90 + i))
            .collect();
        let (items, oldest) = select_conversation_items(desc, &anchor, 4);
        assert_eq!(items.len(), 4);
        assert!(items[0].contains("m6"), "窗口最早一条");
        assert!(items[3].contains("m9"), "窗口最近一条");
        assert_eq!(oldest, Some(96));
    }

    /// 锚点自身、晚于锚点的消息与已撤回消息都不进窗口。
    #[test]
    fn conversation_window_excludes_anchor_future_and_recalled() {
        let anchor = po("anchor", 100);
        let mut recalled = po("recalled", 98);
        recalled.status = MessageStatus::Recalled;
        let desc = vec![
            po("future", 101),
            po("same_late", 100),
            recalled,
            po("m0", 90),
        ];
        let (items, _) = select_conversation_items(desc, &anchor, 6);
        assert_eq!(items.len(), 1);
        assert!(items[0].contains("m0"));
    }

    /// 同毫秒按 id 裁定先后，重复 id 只留一条。
    #[test]
    fn conversation_window_dedups_and_sorts_same_ms_by_id() {
        let anchor = po("anchor", 100);
        let desc = vec![po("zz", 100), po("aa", 100), po("m0", 99), po("m0", 99)];
        let (items, _) = select_conversation_items(desc, &anchor, 6);
        assert_eq!(items.len(), 2);
        assert!(items[0].contains("m0"));
        assert!(items[1].contains("aa"), "aa < anchor，zz > anchor");
    }

    #[test]
    fn query_chat_id_scope_is_narrowest() {
        let mut p = po("anchor", 100);
        p.chat_id = Some("oc_1".to_string());
        p.project_id = Some("proj".to_string());
        // 群聊里各成员 root_user_id 不同，叠加身份过滤会切掉他人发言
        p.root_user_id = "user_1".to_string();
        p.from_id = "user_1".to_string();
        p.to_id = "agent_a".to_string();
        let q = build_prior_message_query(&Message::from_po(p), "agent_a", 3, 7);
        assert_eq!(q.chat_id.as_deref(), Some("oc_1"));
        assert_eq!(q.project_id, None, "chat_id 命中后不再叠加 project 条件");
        assert_eq!(q.root_user_id, None, "chat_id 会话边界内不加归属用户过滤");
        assert_eq!(q.participants, None, "chat_id 会话边界内不加双向参与者过滤");
        assert_eq!(q.offset, Some(3));
        assert_eq!(q.limit, Some(7));
    }

    #[test]
    fn query_project_scope_uses_task_or_task_is_null() {
        let mut p = po("anchor", 100);
        p.organization_id = Some("org".to_string());
        p.project_id = Some("proj".to_string());
        p.root_user_id = "user_1".to_string();
        p.from_id = "user_1".to_string();
        p.to_id = "agent_a".to_string();
        let q = build_prior_message_query(&Message::from_po(p), "agent_a", 0, 7);
        assert_eq!(q.project_id.as_deref(), Some("proj"));
        assert!(q.task_id_is_null);
        assert_eq!(q.organization_id.as_deref(), Some("org"));
        assert_eq!(q.root_user_id.as_deref(), Some("user_1"));
        assert_eq!(
            q.participants,
            Some(vec!["agent_a".to_string(), "user_1".to_string()])
        );

        let mut p2 = po("anchor2", 100);
        p2.project_id = Some("proj".to_string());
        p2.task_id = Some("task".to_string());
        p2.root_user_id = "user_2".to_string();
        p2.from_id = "agent_a".to_string();
        p2.to_id = "agent_b".to_string();
        let q2 = build_prior_message_query(&Message::from_po(p2), "agent_a", 0, 7);
        assert_eq!(q2.task_id.as_deref(), Some("task"));
        assert!(!q2.task_id_is_null);
        // 发送方是当前 Agent 时对端取 to_id
        assert_eq!(q2.root_user_id.as_deref(), Some("user_2"));
        assert_eq!(
            q2.participants,
            Some(vec!["agent_a".to_string(), "agent_b".to_string()])
        );
    }

    #[test]
    fn query_default_scope_uses_default_project_root_user_and_participants() {
        let mut p = po("anchor", 100);
        p.root_user_id = "user_1".to_string();
        p.from_id = "user_1".to_string();
        p.to_id = "agent_a".to_string();
        let q = build_prior_message_query(&Message::from_po(p), "agent_a", 0, 7);
        assert_eq!(q.project_id.as_deref(), Some("__default__"));
        assert_eq!(q.root_user_id.as_deref(), Some("user_1"));
        assert_eq!(
            q.participants,
            Some(vec!["agent_a".to_string(), "user_1".to_string()])
        );

        // 发送方就是当前 Agent 时对端取 to_id
        let mut p2 = po("anchor2", 100);
        p2.from_id = "agent_a".to_string();
        p2.to_id = "user_1".to_string();
        let q2 = build_prior_message_query(&Message::from_po(p2), "agent_a", 0, 7);
        assert_eq!(
            q2.participants,
            Some(vec!["agent_a".to_string(), "user_1".to_string()])
        );
    }

    /// 被取消的前序消息在渲染时带〔用户已取消〕行首标记；未取消的不带。
    /// 两个选择出口（会话 / 链）共用同一标记出口。
    #[test]
    fn cancelled_prior_items_carry_marker_and_plain_ones_do_not() {
        let anchor = po("anchor", 100);
        let mut cancelled = po("cancelled", 95);
        cancelled.status = MessageStatus::Cancelled;
        let plain = po("m0", 90);

        // 入参是 DESC 顺序（最新在前）：cancelled(95) → plain(90)，输出为时间正序
        let desc = vec![cancelled.clone(), plain.clone()];
        let (conv_items, _) = select_conversation_items(desc, &anchor, 6);
        assert_eq!(conv_items.len(), 2);
        assert!(
            !conv_items[0].starts_with(crate::models::prompt_builder::CANCELLED_PRIOR_MARKER),
            "普通条目不得带标记：{}",
            conv_items[0]
        );
        assert!(
            conv_items[1].starts_with(crate::models::prompt_builder::CANCELLED_PRIOR_MARKER),
            "被取消条目必须以标记开头：{}",
            conv_items[1]
        );

        // 链出口：链头若是取消消息同样打标（链头原本不会被 Recalled 过滤掉的同款约束）
        let mut head = po("root", 0);
        head.status = MessageStatus::Cancelled;
        let items = select_thread_items_with_keep(Some(head), vec![cancelled], &anchor, 2);
        assert!(
            items[0].starts_with(crate::models::prompt_builder::CANCELLED_PRIOR_MARKER),
            "链头被取消也要带标记：{}",
            items[0]
        );
    }

    /// 链分支按显式 limit 保留链头 + N-1 条，不写死反射的 6 条。
    #[test]
    fn chain_branch_respects_explicit_limit() {
        let head = po("root", 0);
        let desc: Vec<_> = (0..10)
            .rev()
            .map(|i| po(&format!("m{i}"), 90 + i))
            .collect();
        let anchor = po("anchor", 100);
        let items = select_thread_items_with_keep(Some(head), desc, &anchor, 2);
        assert_eq!(items.len(), 3, "链头 + 2 条");
        assert!(items[0].contains("root"));
        assert!(items[1].contains("m8"));
    }
}
