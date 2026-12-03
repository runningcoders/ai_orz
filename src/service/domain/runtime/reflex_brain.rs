//! 反射链路 bridge 适配（domain 实现薄壳）
//!
//! `pkg::reflex` 只持有 trait object，不能反向依赖 domain；本文件把两个契约接到
//! domain 实现上：
//! - `ReflexBrainHook` → 直连 `reflex_guidance::run_reflex_guidance_impl`（一次
//!   Reflex 场景的唤醒），**不经过 `RuntimeAwakening` trait 门面**——上层
//!   `ReflexHost` 已完成 Brain/Ruleset 分发与流式锚点单飞调度，这里只跑一次思考；
//!   思考期间新到的指导由 `run_think` 每轮从锚点 drain 注入，不在此重复读信号；
//! - `ReflexArtifactStore` → 读锚点快照 + 产物变更时失效规则集缓存。
//!
//! ⚠️ 构造时注入具体 `Arc<RuntimeDomainImpl>`（注入优于全局拉取）；不新增
//! `domain_impl()` 之类的具体类型全局单例出口。

use async_trait::async_trait;
use std::sync::Arc;

use crate::models::reflex_artifact::{
    COMPILED_FILES, ReflexArtifact, artifact_path, compiled_path, compute_build,
};
use crate::models::reflex_ruleset_source::ReflexRulesetSource;
use crate::pkg::RequestContext;
use crate::pkg::reflex::bridge::{ReflexArtifactStore, ReflexBrainHook};
use crate::pkg::reflex::stream::{GuidanceItem, SharedGuidanceStream};
use crate::service::domain::runtime::RuntimeDomainImpl;

#[derive(Debug)]
pub struct ReflexBridgeImpl {
    domain: Arc<RuntimeDomainImpl>,
}

impl ReflexBridgeImpl {
    pub(crate) fn new(domain: Arc<RuntimeDomainImpl>) -> Self {
        Self { domain }
    }
}

#[async_trait]
impl ReflexArtifactStore for ReflexBridgeImpl {
    async fn load(&self, agent_id: &str) -> Result<ReflexArtifact, String> {
        let base = crate::config::get().base_data_path();

        // 防御约定：任何一步解析/读取失败都返回 `Err(原因)` —— 宿主据此**保留上一版
        // 快照**，绝不拿半份或坏内容覆盖运行中的产物，并把原因发回 Agent 修正。
        let index_path = artifact_path(&base, agent_id);
        let text = match tokio::fs::read_to_string(&index_path).await {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("产物索引缺失: {}", index_path.display()));
            }
            Err(e) => {
                return Err(format!("产物索引读取失败: {} ({e})", index_path.display()));
            }
        };
        let mut artifact = match serde_json::from_str::<ReflexArtifact>(&text) {
            Ok(artifact) => artifact,
            Err(e) => {
                return Err(format!(
                    "产物索引 JSON 解析失败: {} ({e})",
                    index_path.display()
                ));
            }
        };

        // 索引 + 三份编译产物整体读入。缺文件按空串处理（首次配置 / 旧产物走
        // 「按 skills 查三表」兼容路径）；文件存在但读失败则拒绝替换。
        let mut bodies: Vec<String> = Vec::with_capacity(COMPILED_FILES.len());
        for filename in COMPILED_FILES {
            let path = compiled_path(&base, agent_id, filename);
            match tokio::fs::read_to_string(&path).await {
                Ok(body) => bodies.push(body),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => bodies.push(String::new()),
                Err(e) => {
                    return Err(format!("编译产物读取失败: {} ({e})", path.display()));
                }
            }
        }
        artifact.manual = bodies[0].clone();
        artifact.game_manual = bodies[1].clone();
        let ruleset_text = &bodies[2];
        if !ruleset_text.trim().is_empty() {
            let source = match ReflexRulesetSource::parse(ruleset_text) {
                Ok(source) => source,
                Err(e) => {
                    return Err(format!("规则集解析失败: {e}"));
                }
            };
            artifact.ruleset = Some(source);
            if super::reflex_ruleset::load_artifact_ruleset(&artifact).is_none() {
                return Err("规则树无法装载（节点引用/动作不合法）".to_string());
            }
        }
        artifact.build = compute_build(&artifact.manual, &artifact.game_manual, ruleset_text);
        Ok(artifact)
    }

    async fn on_changed(&self, ctx: &RequestContext, agent_id: &str, artifact: &ReflexArtifact) {
        // 规则集蓝图缓存按 version 缓存，产物变更 = 指导可能改了规则集语义 ⇒ 失效。
        // 具体规则集由技能写入链路负责；这里只做失效 + 留痕 + 协议惰性加载，
        // 不跨域调用 hr domain，守住「域之间只通过参数交互」。
        crate::service::dal::policy::invalidate_all_rule_set_caches();
        // 产物已经明确了「玩哪款游戏 / 用哪些技能」，此时才需要输入协议：
        // 顺手把对应技能的 `game.protocol.json` 编译进注册表，不扫全量技能。
        self.reload_game_protocol(ctx, agent_id, artifact).await;
        crate::sys_info!(
            ctx,
            "reflex_artifact_reloaded",
            agent_id = %agent_id,
            game_id = %artifact.game_id,
            skills = ?artifact.skills,
            "反射产物变更：已失效规则集缓存"
        );
    }
}

impl ReflexBridgeImpl {
    /// 惰性加载产物涉及的输入协议（`game.protocol.json`）。
    ///
    /// 为什么不在技能保存时集中注册：反射从不加载「全部技能」，只有产物明确了
    /// `game_id` / `skills` 之后才需要这份协议。启动时省掉一次全表扫描，也避免
    /// 已装但未被选中的技能占用注册表。技能保存仍做形态校验（见 skill domain），
    /// 注册由这里按需补齐；协议缺失 / 非法只降级不阻断产物加载。
    async fn reload_game_protocol(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        artifact: &ReflexArtifact,
    ) {
        use crate::models::skill::{GAME_PROTOCOL_FILE, REFLEX_SKILL_CATEGORY};
        use crate::pkg::adapter::game::{CompiledGameProtocol, GameProtocol, registry};
        use common::api::PaginationParams;

        // 产物声明的技能优先；未声明时按 game_id 找同名反射技能。
        let names: Vec<String> = if artifact.skills.is_empty() {
            vec![artifact.game_id.trim().to_string()]
        } else {
            artifact.skills.clone()
        };
        let names: Vec<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|name| !name.is_empty())
            .collect();
        if names.is_empty() {
            return;
        }
        let page = match crate::service::dal::skill::dal()
            .query(
                ctx.clone(),
                crate::service::dao::skill::SkillQuery {
                    category: Some(REFLEX_SKILL_CATEGORY.to_string()),
                    visible_to_agent_id: Some(agent_id.to_string()),
                    pagination: PaginationParams {
                        limit: Some(100),
                        offset: Some(0),
                    },
                    ..Default::default()
                },
            )
            .await
        {
            Ok(page) => page,
            Err(e) => {
                crate::sys_warn!(
                    ctx,
                    "reflex_protocol_query_failed",
                    agent_id = %agent_id,
                    err = %e,
                    "加载反射协议时查询技能失败，跳过协议注册"
                );
                return;
            }
        };
        for name in names {
            let Some(skill) = page.items.iter().find(|skill| skill.name() == name) else {
                continue;
            };
            let Some(text) = skill
                .file_content(GAME_PROTOCOL_FILE)
                .map(str::trim)
                .filter(|text| !text.is_empty())
            else {
                continue;
            };
            match GameProtocol::from_json(text).and_then(CompiledGameProtocol::compile) {
                Ok(protocol) if protocol.game_id().eq_ignore_ascii_case(name) => {
                    if let Err(e) = registry().upsert(protocol) {
                        crate::sys_warn!(
                            ctx,
                            "reflex_protocol_register_failed",
                            game_id = %name,
                            err = %e,
                            "反射协议注册失败"
                        );
                    }
                }
                Ok(protocol) => crate::sys_warn!(
                    ctx,
                    "reflex_protocol_game_mismatch",
                    skill = %name,
                    protocol_game_id = %protocol.game_id(),
                    "反射技能协议 game_id 与技能名不一致，跳过注册"
                ),
                Err(e) => crate::sys_warn!(
                    ctx,
                    "reflex_protocol_invalid",
                    skill = %name,
                    err = %e,
                    "反射技能协议解析/编译失败，跳过注册"
                ),
            }
        }
    }
}

#[async_trait]
impl ReflexBrainHook for ReflexBridgeImpl {
    async fn handle_guidance(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        item: &GuidanceItem,
        stream: &SharedGuidanceStream,
    ) {
        // 正文唯一源头是 messages 表：signal 只带 message_id，worker 按 id 读出
        // 首条并把游标立在它上面；内部指令（退出复盘）不落库，直给 inline 正文。
        let (guidance, inbox, scene, trigger_id) = if let Some(inline) = &item.inline {
            (
                inline.clone(),
                None,
                crate::models::prompt_builder::ReflexPromptScene::Review,
                None,
            )
        } else {
            let Some(msg) = crate::service::dal::message::dal()
                .find_by_id(ctx.clone(), &item.message_id)
                .await
                .ok()
                .flatten()
            else {
                crate::sys_warn!(
                    ctx,
                    "reflex_guidance_missing_message",
                    message_id = %item.message_id,
                    "触发消息已不可读，跳过本轮旁路思考"
                );
                return;
            };
            // 出队二级校验：直投信号与补投改道可能对同一条消息产生多个触发项。
            // 状态是权威的消费记录——只有真正进入过循环的消息才会被置为终态，
            // 已被消费 / 已撤回的直接丢弃，避免同一正文被注入两轮。
            if msg.po.status.is_terminal() {
                return;
            }
            let inbox = super::reflex_inbox::ReflexInbox::new(
                &msg.po,
                &item.project_id,
                &item.task_id,
                stream,
            );
            inbox.seed_cursor(&msg.po);
            (
                msg.content().to_string(),
                Some(inbox),
                crate::models::prompt_builder::ReflexPromptScene::Guidance,
                Some(msg.po.id.clone()),
            )
        };
        if guidance.trim().is_empty() {
            return;
        }
        // 进入循环 = 真正开始消费，此时才翻终态（投递时不翻，保证循环兜底能拉到）。
        if let Some(id) = trigger_id {
            if let Err(e) = crate::service::dal::message::dal()
                .update_status(ctx.clone(), &id, common::enums::MessageStatus::Processed)
                .await
            {
                crate::sys_warn!(
                    ctx,
                    "reflex_message_mark_processed_failed",
                    message_id = %id,
                    err = %e,
                    "消息状态回写失败"
                );
            }
        }
        // 轨迹 run_id：每次指导 / 复盘各一条独立 run（按 message_id 或时间戳区分），
        // 不能共用常量，否则轨迹面板会把历次旁路思考并成一条。
        let run_id = match &item.inline {
            Some(_) => format!(
                "reflex-review-{}",
                common::constants::utils::current_timestamp_ms()
            ),
            None => format!("reflex-guidance-{}", item.message_id),
        };
        // 上层已分发完毕，这里只落一次实现调用，不再经 RuntimeAwakening 门面。
        // inbox 透传给思考循环：每轮 LLM 前按游标查库，把思考期间新到的消息追加进对话。
        if let Err(e) = self
            .domain
            .run_reflex_guidance_impl(
                ctx.clone(),
                agent_id,
                super::reflex_guidance::ReflexGuidanceInput {
                    guidance: &guidance,
                    project_id: &item.project_id,
                    task_id: &item.task_id,
                    inbox: inbox.as_ref(),
                    scene,
                    run_id: &run_id,
                },
            )
            .await
        {
            crate::sys_warn!(
                ctx,
                "reflex_brain_failed",
                agent_id = %agent_id,
                err = %e,
                "旁路大脑反思失败（工具调用可能已部分落盘，Final 报告未产出）"
            );
        }
    }
}
