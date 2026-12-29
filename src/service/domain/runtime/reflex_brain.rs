//! 反射链路 bridge 适配（domain 实现薄壳）
//!
//! `pkg::reflex` 只持有 trait object，不能反向依赖 domain；本文件把两个契约接到
//! domain 实现上：
//! - `ReflexBrainHook` → 直连 `reflex_guidance::run_reflex_guidance_impl`（一次
//!   Reflex 场景的唤醒），**不经过 `RuntimeAwakening` trait 门面**——上层
//!   `ReflexHost` 已完成 Brain/脚本快判分发与流式锚点单飞调度，这里只跑一次思考；
//!   思考期间新到的指导由 `run_think` 每轮从锚点 drain 注入，不在此重复读信号；
//! - `ReflexArtifactStore` → 从**任务产物**加载权威快照（工作区仅是编译前暂存），
//!   产物变更时刷新脚本注册表与协议注册表。
//!
//! ⚠️ 构造时注入具体 `Arc<RuntimeDomainImpl>`（注入优于全局拉取）；不新增
//! `domain_impl()` 之类的具体类型全局单例出口。

use async_trait::async_trait;
use std::path::Path;
use std::sync::Arc;

use common::api::PaginationParams;
use common::enums::{ArtifactSourceType, MessageRole, MessageType};

use crate::models::artifact::Artifact;
use crate::models::reflex_artifact::{
    COMPILED_FILES, REFLEX_ARTIFACT_NAME, REFLEX_GAME_MANUAL_NAME, REFLEX_MANUAL_NAME,
    REFLEX_PROTOCOL_FILE, REFLEX_PROTOCOL_NAME, REFLEX_SCRIPT_NAME, ReflexArtifact,
    ReflexArtifactScope, artifact_path, compiled_path, compute_build,
};
use crate::pkg::RequestContext;
use crate::pkg::adapter::game::GameProtocol;
use crate::pkg::policy::script_registry;
use crate::pkg::reflex::bridge::{ReflexArtifactStore, ReflexBrainHook};
use crate::pkg::reflex::script::ScriptProgram;
use crate::pkg::reflex::stream::{GuidanceItem, SharedGuidanceStream};
use crate::service::dal::agent::AgentFetchOptions;
use crate::service::dal::artifact::ArtifactQuery;
use crate::service::domain::message::{SendToAgentCommand, SendToUserCommand};
use crate::service::domain::runtime::RuntimeDomainImpl;
use crate::service::domain::runtime::reflex_guidance::ReflexReplyTarget;

#[derive(Debug)]
pub struct ReflexBridgeImpl {
    domain: Arc<RuntimeDomainImpl>,
}

impl ReflexBridgeImpl {
    pub(crate) fn new(domain: Arc<RuntimeDomainImpl>) -> Self {
        Self { domain }
    }

    /// 把 Reflex Final 回写给触发者或任务归属用户。
    ///
    /// 与常规 Consumer 的 Final 处理同语义：**Final 正文即答复**，框架不改写一个字；
    /// `NO_REPLY` 哨兵、系统来源、自触发、知会类消息都不回发。
    ///
    /// 收件人（按优先级）：
    /// - 有来源消息（`target = Some`）→ 按来源角色发给 `from_id`（用户 / Agent）；
    /// - 无来源消息（内部指令：退出复盘 / 调参升级）→ 先找任务 `root_user_id`；
    ///   无 task 绑定时回退会话绑定的 `ctx.user_id()`（进入反射时从请求上下文取的
    ///   `root_user_id`）。默认对话本来就没有 task，不能因此把复盘总结整个吞掉。
    ///   `NO_REPLY` 仍由模型显式控制是否吞掉。
    async fn reply_final(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        project_id: &str,
        task_id: &str,
        target: Option<&ReflexReplyTarget>,
        final_content: Option<String>,
    ) {
        let Some(content) = final_content else {
            return;
        };
        let content = content.trim();
        if content.is_empty() || common::constants::reply::is_no_reply_sentinel(content) {
            return;
        }

        // 收件人：来源消息优先；无来源（内部指令）时回任务 owner，
        // 无 task 绑定时回退发起请求的上下文用户（会话 binding.user_id）。
        let recipient = match target {
            Some(target) if !target.needs_reply(content, agent_id) => return,
            Some(target) => FinalRecipient::from_target(target),
            None => {
                let owner = task_owner_user_id(ctx, task_id).await;
                let Some(recipient) =
                    internal_final_recipient(owner, ctx.user_id().map(String::as_str))
                else {
                    crate::sys_warn!(
                        ctx,
                        "reflex_final_owner_missing",
                        agent_id = %agent_id,
                        task_id = %task_id,
                        "内部指令触发的 Reflex Final 既找不到任务 owner，上下文也无 user_id，跳过回写"
                    );
                    return;
                };
                recipient
            }
        };

        // 先绑定 Arc 再取 delivery：直接链式调用会让临时 Arc 在 await 前被 drop。
        let message_domain = crate::service::domain::message::domain();
        let recipient_id = recipient.id().to_string();
        let result = match recipient {
            FinalRecipient::User { id, reply_to_id } => message_domain
                .delivery()
                .send_to_user(
                    ctx.clone(),
                    SendToUserCommand {
                        from_agent_id: agent_id,
                        to_user_id: &id,
                        content,
                        project_id: Some(project_id),
                        task_id: Some(task_id),
                        reply_to_id: reply_to_id.as_deref(),
                    },
                )
                .await
                .map(|_| ()),
            FinalRecipient::Agent { id, reply_to_id } => message_domain
                .delivery()
                .send_to_agent(
                    ctx.clone(),
                    SendToAgentCommand {
                        from_id: agent_id,
                        from_role: MessageRole::Agent,
                        to_agent_id: &id,
                        content,
                        project_id: Some(project_id),
                        task_id: Some(task_id),
                        reply_to_id: Some(&reply_to_id),
                        external: Default::default(),
                        attachment_ids: None,
                        message_type: MessageType::Text,
                    },
                )
                .await
                .map(|_| ()),
            FinalRecipient::None => Ok(()),
        };
        match result {
            Ok(()) => crate::sys_info!(
                ctx,
                "reflex_final_replied",
                agent_id = %agent_id,
                to_id = %recipient_id,
                "Reflex Final 已自动回写触发者 / 任务 owner"
            ),
            Err(e) => crate::sys_warn!(
                ctx,
                "reflex_final_reply_failed",
                agent_id = %agent_id,
                to_id = %recipient_id,
                err = %e,
                "Reflex Final 回写失败（思考已完成，工具副作用不受影响）"
            ),
        }
    }
}

/// Reflex Final 的回写对象。来源消息优先；无来源时回任务 owner。
#[derive(Debug, Clone, PartialEq, Eq)]
enum FinalRecipient {
    User {
        id: String,
        reply_to_id: Option<String>,
    },
    Agent {
        id: String,
        reply_to_id: String,
    },
    None,
}

impl FinalRecipient {
    fn from_target(target: &ReflexReplyTarget) -> Self {
        match target.from_role {
            MessageRole::User => Self::User {
                id: target.from_id.clone(),
                reply_to_id: Some(target.reply_to_id.clone()),
            },
            MessageRole::Agent => Self::Agent {
                id: target.from_id.clone(),
                reply_to_id: target.reply_to_id.clone(),
            },
            MessageRole::System => Self::None,
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::User { id, .. } | Self::Agent { id, .. } => id,
            Self::None => "",
        }
    }
}

/// 内部指令（无来源消息）的 Final 收件人：任务 owner 优先，缺省回退发起用户。
///
/// 退出复盘是 `GuidanceItem::inline`，天然没有来源消息；默认对话进入的反射也没有
/// task，此时 `ctx.user_id()`（进入时由会话 binding.user_id 注入，口径同请求
/// `root_user_id`）是唯一可靠的发起者身份。两者皆空才真的无处回写。
fn internal_final_recipient(
    owner: Option<String>,
    ctx_user_id: Option<&str>,
) -> Option<FinalRecipient> {
    let id = owner.filter(|id| !id.trim().is_empty()).or_else(|| {
        ctx_user_id
            .filter(|id| !id.trim().is_empty())
            .map(str::to_string)
    })?;
    Some(FinalRecipient::User {
        id,
        reply_to_id: None,
    })
}

/// 内部指令触发的 Final：回任务 `root_user_id`（创建该 task 的归属用户）。
async fn task_owner_user_id(ctx: &RequestContext, task_id: &str) -> Option<String> {
    if task_id.trim().is_empty() {
        return None;
    }
    crate::service::dal::task::dal()
        .find_by_id(ctx.clone(), task_id)
        .await
        .ok()
        .flatten()
        .map(|task| task.po.root_user_id)
        .filter(|id| !id.trim().is_empty())
}

#[async_trait]
impl ReflexArtifactStore for ReflexBridgeImpl {
    async fn load(&self, ctx: &RequestContext, agent_id: &str) -> Result<ReflexArtifact, String> {
        load_workspace(&ctx.uid(), agent_id).await
    }

    async fn load_scoped(
        &self,
        ctx: &RequestContext,
        agent_id: &str,
        scope: &ReflexArtifactScope,
    ) -> Result<ReflexArtifact, String> {
        load_from_task(ctx, agent_id, scope).await
    }

    async fn on_changed(&self, ctx: &RequestContext, agent_id: &str, artifact: &ReflexArtifact) {
        // 产物已经明确了「玩哪款游戏 / 用哪些技能」，此时才需要输入协议。
        // 优先用编译快照（`protocol.json`，权威）；旧产物没有快照时再按技能现查，
        // 保证升级前后的行为连续。不扫全量技能。
        let protocols = match artifact.protocol.clone() {
            Some(protocol) => vec![protocol],
            None => load_game_protocols(ctx, agent_id, artifact).await,
        };
        for protocol in protocols {
            // 尚未判断出游戏时空快照是合法的；没有 game_id 就无从注册。
            if protocol.game_id.trim().is_empty() {
                continue;
            }
            let game_id = protocol.game_id.clone();
            match crate::pkg::adapter::game::CompiledGameProtocol::compile(protocol) {
                Ok(compiled) => {
                    if let Err(e) = crate::pkg::adapter::game::registry().upsert(compiled) {
                        crate::sys_warn!(
                            ctx,
                            "reflex_protocol_register_failed",
                            game_id = %game_id,
                            err = %e,
                            "反射协议注册失败"
                        );
                    }
                }
                Err(e) => crate::sys_warn!(
                    ctx,
                    "reflex_protocol_invalid",
                    game_id = %game_id,
                    err = %e,
                    "反射技能协议解析/编译失败，跳过注册"
                ),
            }
        }
        crate::sys_info!(
            ctx,
            "reflex_artifact_reloaded",
            agent_id = %agent_id,
            game_id = %artifact.game_id,
            skills = ?artifact.skills,
            "反射产物变更：已重载协议快照"
        );
    }
}

// ==================== 加载：任务产物为权威源 ====================

/// 按任务上下文加载反射产物。
///
/// 任务产物是**权威源**：按 `name` 名称约定找到索引 / 四份正文 / 协议快照，
/// 再从产物自己的落盘路径读取。任务下尚无索引（本次会话还没发布过）时回退工作区
/// 暂存——那是编译前状态，用于新任务首次进入时延续上一版策略。
pub(crate) async fn load_from_task(
    ctx: &RequestContext,
    agent_id: &str,
    scope: &ReflexArtifactScope,
) -> Result<ReflexArtifact, String> {
    let page = crate::service::dal::artifact::dal()
        .query(
            ctx.clone(),
            ArtifactQuery {
                project_id: Some(scope.project_id.clone()),
                task_id: Some(scope.task_id.clone()),
                file_type: None,
                source_type: Some(ArtifactSourceType::GeneratedContent),
                pagination: PaginationParams {
                    limit: Some(200),
                    offset: Some(0),
                },
            },
        )
        .await
        .map_err(|e| format!("查询任务产物失败: {e}"))?;
    // 名称约定是唯一解析口径：任务产物的 `name` 由框架 / 注册方固定，
    // 文件名只影响落盘位置（读取时直接用产物自己的路径）。
    let find = |name: &str| page.items.iter().find(|a| a.po.name == name);

    let Some(index_artifact) = find(REFLEX_ARTIFACT_NAME) else {
        // 新任务尚未发布过产物：回退工作区暂存。一旦索引注册进任务，
        // 后续一律以任务产物为准，避免工作区残留覆盖权威内容。
        return load_workspace(&ctx.uid(), agent_id).await;
    };

    let base = crate::config::get().base_data_path();
    let index_text = read_task_text(index_artifact, &base, "产物索引").await?;
    let artifact = serde_json::from_str::<ReflexArtifact>(&index_text)
        .map_err(|e| format!("产物索引 JSON 解析失败: {e}"))?;

    const NAMES: [&str; 3] = [
        REFLEX_MANUAL_NAME,
        REFLEX_GAME_MANUAL_NAME,
        REFLEX_SCRIPT_NAME,
    ];
    let mut bodies = Vec::with_capacity(COMPILED_FILES.len());
    for name in NAMES {
        bodies.push(match find(name) {
            Some(a) => read_task_text(a, &base, name).await?,
            None => String::new(),
        });
    }
    let protocol_text = match find(REFLEX_PROTOCOL_NAME) {
        Some(a) => read_task_text(a, &base, REFLEX_PROTOCOL_NAME).await?,
        None => String::new(),
    };

    finalize_artifact(
        artifact,
        bodies[0].clone(),
        bodies[1].clone(),
        &bodies[2],
        &protocol_text,
    )
}

/// 从工作区暂存目录加载（`work/reflex/`）。
///
/// 仅用于：① 新任务尚未发布产物的首次加载兜底；② 未绑定任务上下文的模式入口。
/// 任何一步解析/读取失败都返回 `Err(原因)`——宿主据此**保留上一版快照**，绝不拿
/// 半份或坏内容覆盖运行中的产物，并把原因发回 Agent 修正。
pub(crate) async fn load_workspace(
    user_id: &str,
    agent_id: &str,
) -> Result<ReflexArtifact, String> {
    let base = crate::config::get().base_data_path();
    // ⚠️ FS 工具把产物写在用户维度私有工作区 `users/{uid}/agents/{aid}/work/reflex/`；
    // 这里必须同口径，否则索引永远读到系统维度的旧路径（生产已实测分裂）。
    let index_path = artifact_path(&base, user_id, agent_id);
    let text = match tokio::fs::read_to_string(&index_path).await {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("产物索引缺失: {}", index_path.display()));
        }
        Err(e) => {
            return Err(format!("产物索引读取失败: {} ({e})", index_path.display()));
        }
    };
    let artifact = match serde_json::from_str::<ReflexArtifact>(&text) {
        Ok(artifact) => artifact,
        Err(e) => {
            return Err(format!(
                "产物索引 JSON 解析失败: {} ({e})",
                index_path.display()
            ));
        }
    };

    // 索引 + 四份编译产物整体读入。缺文件按空串处理（首次配置）；文件存在但读失败
    // 则拒绝替换。
    let mut bodies: Vec<String> = Vec::with_capacity(COMPILED_FILES.len());
    for filename in COMPILED_FILES {
        let path = compiled_path(&base, user_id, agent_id, filename);
        match tokio::fs::read_to_string(&path).await {
            Ok(body) => bodies.push(body),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => bodies.push(String::new()),
            Err(e) => {
                return Err(format!("编译产物读取失败: {} ({e})", path.display()));
            }
        }
    }
    // 协议快照是框架编译产物，缺失/非法只降级为空操作集，不阻断产物加载。
    let protocol_text = tokio::fs::read_to_string(compiled_path(
        &base,
        user_id,
        agent_id,
        REFLEX_PROTOCOL_FILE,
    ))
    .await
    .unwrap_or_default();

    finalize_artifact(
        artifact,
        bodies[0].clone(),
        bodies[1].clone(),
        &bodies[2],
        &protocol_text,
    )
}

/// 装配运行态产物：正文 + 决策脚本 + build 号 + 协议动作集。
fn finalize_artifact(
    mut artifact: ReflexArtifact,
    manual: String,
    game_manual: String,
    script_text: &str,
    protocol_text: &str,
) -> Result<ReflexArtifact, String> {
    artifact.manual = manual;
    artifact.game_manual = game_manual;
    // 脚本是唯一决策入口：缺失或编译失败都拒绝替换产物，把原因发回 Agent 修。
    if script_text.trim().is_empty() {
        return Err("决策脚本 script.rhai 缺失或为空，拒绝加载产物".to_string());
    }
    // 带片段模块编译：反射脚本可 `ns::fn()` 复用策略配置中心里的脚本片段。
    let program =
        ScriptProgram::compile_with_shared(script_text, &script_registry::shared_modules())
            .map_err(|e| format!("决策脚本无法编译: {e}"))?;
    artifact.script = Some(script_text.to_string());
    artifact.script_program = Some(Arc::new(program));
    artifact.build = compute_build(&artifact.manual, &artifact.game_manual, script_text);
    if !protocol_text.trim().is_empty()
        && let Ok(protocol) = GameProtocol::from_json(protocol_text)
    {
        artifact.protocol_version = protocol.version;
        let mut actions: Vec<String> = protocol.bindings.keys().cloned().collect();
        actions.sort();
        artifact.protocol_actions = actions;
        artifact.protocol = Some(protocol);
    }
    Ok(artifact)
}

/// 读取任务产物正文（按产物落盘路径，而不是重新拼名字）。
async fn read_task_text(artifact: &Artifact, base: &Path, label: &str) -> Result<String, String> {
    let path = artifact
        .resolve_file_abs_path(base)
        .map_err(|e| format!("{label}定位失败: {e}"))?;
    tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("{label}读取失败: {} ({e})", path.display()))
}

/// 读取产物声明的技能输入协议（`game.protocol.json`）。
///
/// 为什么不在技能保存时集中注册：反射从不加载「全部技能」，只有产物明确了
/// `game_id` / `skills` 之后才需要这份协议。启动时省掉一次全表扫描，也避免
/// 已装但未被选中的技能占用注册表。技能保存仍做形态校验（见 skill domain），
/// 注册由这里按需补齐；协议缺失 / 非法只降级不阻断产物加载。
///
/// 返回通过形态校验、且 `game_id` 与技能名一致的原始协议；调用方负责编译注册
/// （`on_changed`）或序列化为快照（编译发布）。
/// 读取技能附件文本。
///
/// ⚠️ DAO 扫盘只预读主文件 `skill.md` 的 `content`，其余附件 `content` 恒为 None
/// （契约见 `service/domain/hr/skill_attachment_test.rs`）。所以附件必须按扫盘给出的
/// `abs_path` 读盘，绝不能用 `Skill::file_content()`——那会静默拿到 None。
async fn read_skill_attachment_text(
    files: &[crate::models::skill::SkillFile],
    filename: &str,
) -> Result<String, String> {
    let Some(file) = files.iter().find(|f| f.filename == filename) else {
        return Err(format!("技能缺少附件 {filename}"));
    };
    tokio::fs::read_to_string(&file.abs_path)
        .await
        .map_err(|e| format!("读取附件 {} 失败: {e}", file.abs_path.display()))
}

pub(crate) async fn load_game_protocols(
    ctx: &RequestContext,
    agent_id: &str,
    artifact: &ReflexArtifact,
) -> Vec<GameProtocol> {
    use crate::models::skill::{GAME_PROTOCOL_FILE, REFLEX_SKILL_CATEGORY};
    use crate::pkg::adapter::game::CompiledGameProtocol;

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
        return Vec::new();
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
            return Vec::new();
        }
    };

    let mut protocols = Vec::new();
    for name in names {
        let Some(skill) = page.items.iter().find(|skill| skill.name() == name) else {
            continue;
        };
        // ⚠️ 协议是技能附件，content 恒为 None——必须走 abs_path 读盘（见
        // read_skill_attachment_text）。用 file_content() 会静默拿到 None，
        // 发布出 bindings={} 的空协议，游戏永远命中兜底 Wait（2026-12-06 实证）。
        let text = match read_skill_attachment_text(&skill.files, GAME_PROTOCOL_FILE).await {
            Ok(text) => text,
            Err(e) => {
                crate::sys_warn!(
                    ctx,
                    "reflex_protocol_file_unreadable",
                    skill = %name,
                    err = %e,
                    "反射技能协议附件不可读，跳过协议注册"
                );
                continue;
            }
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let protocol = match GameProtocol::from_json(text) {
            Ok(protocol) => protocol,
            Err(e) => {
                crate::sys_warn!(
                    ctx,
                    "reflex_protocol_invalid",
                    skill = %name,
                    err = %e,
                    "反射技能协议解析失败，跳过注册"
                );
                continue;
            }
        };
        match CompiledGameProtocol::compile(protocol.clone()) {
            Ok(compiled) if compiled.game_id().eq_ignore_ascii_case(name) => {
                protocols.push(protocol);
            }
            Ok(compiled) => crate::sys_warn!(
                ctx,
                "reflex_protocol_game_mismatch",
                skill = %name,
                protocol_game_id = %compiled.game_id(),
                "反射技能协议 game_id 与技能名不一致，跳过注册"
            ),
            Err(e) => crate::sys_warn!(
                ctx,
                "reflex_protocol_invalid",
                skill = %name,
                err = %e,
                "反射技能协议编译失败，跳过注册"
            ),
        }
    }
    protocols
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
        // 第六项是 Final 回写所需的来源身份：有来源消息回发送者；内部指令没有
        // 来源消息，Final 回任务 owner，无 task 时回退上下文发起用户（见 reply_final）。
        let (guidance, inbox, scene, trigger_id, images, reply_target) = if let Some(inline) =
            &item.inline
        {
            // 内部指令不落库，但同样要带收件箱：思考期间新到的内部消息（大脑介入 /
            // 退出复盘）走 GuidanceStream 内存队列，由 ReflexInbox::drain 与 messages
            // 增量一并注入当前轮，避免 worker 逐条再起一次完整思考。
            let inbox = super::reflex_inbox::ReflexInbox::for_internal(
                agent_id,
                &item.project_id,
                &item.task_id,
                stream,
            );
            (
                inline.clone(),
                Some(inbox),
                // 内部指令默认是退出复盘；调参升级等「过程中」内部指令显式带 Guidance。
                item.scene
                    .unwrap_or(crate::models::prompt_builder::ReflexPromptScene::Review),
                None,
                item.images.clone(),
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
            // 触发消息自带的图片（用户发截图等）：复用正常唤醒同一套附件解析，
            // 与内部消息携带的画面合并，共享单次 4 张上限。
            let mut images = item.images.clone();
            if msg.from_role() == common::enums::MessageRole::User {
                let (attached, _) =
                    super::awakening::resolve_injected_images(ctx, &msg.attachment_ref_ids()).await;
                for image in attached {
                    if images.len() >= super::awakening::MAX_IMAGES_PER_MESSAGE {
                        break;
                    }
                    if !images
                        .iter()
                        .any(|existing| existing.data_base64 == image.data_base64)
                    {
                        images.push(image);
                    }
                }
            }
            let reply_target = ReflexReplyTarget {
                from_id: msg.po.from_id.clone(),
                from_role: msg.from_role(),
                message_type: msg.po.message_type,
                reply_to_id: msg.po.id.clone(),
            };
            (
                msg.content().to_string(),
                Some(inbox),
                item.scene
                    .unwrap_or(crate::models::prompt_builder::ReflexPromptScene::Guidance),
                Some(msg.po.id.clone()),
                images,
                Some(reply_target),
            )
        };
        if guidance.trim().is_empty() {
            return;
        }
        // ⚠️ Agent 装配必须走 HR domain：DAL 的 get_agent 不处理
        // `with_tools/with_skills`，会让 Reflex 大脑拿到 0 工具，模型只能把工具调用
        // 写成纯文本（生产实测 tool_count=0）。装配结果由调用方作为参数传入，
        // 遵守「域之间只通过参数交互」。
        let agent = match crate::service::domain::hr::domain()
            .agent_manage()
            .get_agent(
                ctx.clone(),
                agent_id,
                AgentFetchOptions {
                    with_tools: Some(true),
                    with_skills: Some(true),
                    ..Default::default()
                },
            )
            .await
        {
            Ok(Some(agent)) => agent,
            Ok(None) => {
                crate::sys_warn!(
                    ctx,
                    "reflex_brain_agent_missing",
                    agent_id = %agent_id,
                    "Reflex Agent 不存在，跳过本轮"
                );
                return;
            }
            Err(e) => {
                crate::sys_warn!(
                    ctx,
                    "reflex_brain_agent_load_failed",
                    agent_id = %agent_id,
                    err = %e,
                    "HR domain 装配 Reflex Agent 失败，跳过本轮"
                );
                return;
            }
        };
        // 进入循环 = 真正开始消费，此时才翻终态（投递时不翻，保证循环兜底能拉到）。
        if let Some(id) = &trigger_id
            && let Err(e) = crate::service::dal::message::dal()
                .update_status(ctx.clone(), id, common::enums::MessageStatus::Processed)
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
        // 轨迹 run_id：与快通道当前策略周期对齐——同一套规则下所有反射判定、
        // 小脑判定与本轮大脑思考写进同一条轨迹，查询侧按 (agent, run_id, scene) 合并。
        // 无会话（外部指导先于 reflex 进入）时回退旧口径，按消息/时间戳独立成 run。
        let strategy_run_id = crate::service::domain::runtime::soma_business::ReflexHost::global()
            .current_trace_run_id(agent_id);
        let run_id = strategy_run_id
            .clone()
            .unwrap_or_else(|| match &item.inline {
                Some(_) => format!(
                    "reflex-review-{}",
                    common::constants::utils::current_timestamp_ms()
                ),
                None => format!("reflex-guidance-{}", item.message_id),
            });
        // 上层已分发完毕，这里只落一次实现调用，不再经 RuntimeAwakening 门面。
        // inbox 透传给思考循环：每轮 LLM 前按游标查库，把思考期间新到的消息追加进对话。
        match self
            .domain
            .run_reflex_guidance_impl(
                ctx.clone(),
                agent_id,
                super::reflex_guidance::ReflexGuidanceInput {
                    guidance: &guidance,
                    agent,
                    project_id: &item.project_id,
                    task_id: &item.task_id,
                    inbox: inbox.as_ref(),
                    scene,
                    run_id: &run_id,
                    images: &images,
                    busy_message_id: trigger_id.as_deref(),
                },
            )
            .await
        {
            Ok(final_content) => {
                // 本轮策略周期以这次大脑思考收尾：切到下一轮，后续快判写新 run_id。
                // 只在有会话时切（对齐策略 run_id 的那条路径）；无会话的旧口径
                // 每次本就独立成 run，不需要轮次计数器。
                if strategy_run_id.is_some() {
                    let next = crate::service::domain::runtime::soma_business::ReflexHost::global()
                        .advance_strategy_round(agent_id);
                    crate::sys_info!(
                        ctx,
                        "reflex_strategy_round_advanced",
                        agent_id = %agent_id,
                        from_run_id = %run_id,
                        round = ?next,
                        "大脑思考完成：策略轨迹切到下一轮"
                    );
                }
                // Final 正文即答复：与常规 Consumer 同语义（NO_REPLY 不回发），
                // 发不出去只告警，不影响本轮思考已完成的工具副作用。
                self.reply_final(
                    ctx,
                    agent_id,
                    &item.project_id,
                    &item.task_id,
                    reply_target.as_ref(),
                    final_content,
                )
                .await;
            }
            Err(e) => {
                // 回滚这条判重键：这次思考没完成，策略也没改，下一帧同场景必须还能
                // 再唤醒一次；没有 report_key 的内部指令没进判重表，不要误清其他场景。
                if let Some(key) = item.report_key.as_deref() {
                    crate::service::domain::runtime::soma_business::ReflexHost::global()
                        .mark_brain_report_failed(agent_id, key);
                }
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
}

#[cfg(test)]
#[path = "reflex_brain_tests.rs"]
mod tests;
