//! Seed 配置迁移核心数据结构
//!
//! 快照只保留业务实体定义（配置层），不包含运行时数据（消息、任务、stats、日志、向量索引）
//! 敏感字段（password_hash / api_key）永远不导出，使用 PENDING_INPUT 占位符

use common::api::OrganizationConfig;
use common::ontology::PresetOntologyLexicon;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// 敏感字段占位符常量
pub const PENDING_INPUT: &str = "PENDING_INPUT";
/// 继承当前 DB 值（用于回滚场景，由 handler 传入当前值给纯函数解析）
pub const INHERIT_CURRENT: &str = "INHERIT_CURRENT";
/// 随机生成（导入时由 handler 生成并显示一次）
pub const RANDOM_GENERATE: &str = "RANDOM_GENERATE";

/// Seed 快照根结构
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SeedSnapshot {
    /// 快照格式版本
    pub version: String,
    /// 生成时间戳（毫秒）
    pub generated_at: i64,
    /// 快照描述（可选）
    pub description: Option<String>,
    /// 源组织 ID（用于追踪）
    pub source_organization_id: String,
    /// 组织定义
    pub organization: OrganizationDef,
    /// 用户列表
    pub users: Vec<UserDef>,
    /// 模型 Provider 列表
    pub model_providers: Vec<ModelProviderDef>,
    /// Agent 列表
    pub agents: Vec<AgentDef>,
    /// Skill 列表
    pub skills: Vec<SkillDef>,
    /// 预置本体词表（classes / relation_types / synonym_mappings）
    ///
    /// 词表是全局共享资产（无组织维度），随快照分发/迁移。
    #[serde(default)]
    pub ontology: PresetOntologyLexicon,
    /// 策略配置中心资产（策略定义 / 规则片段 / 策略集）
    #[serde(default)]
    pub policy: PolicyAssetsDef,
    /// MCP Server 连接配置（凭据走用户凭证库，不随快照导出）
    #[serde(default)]
    pub mcp_servers: Vec<McpServerDef>,
    /// 自建工具（HTTP / MCP / Shell；内置工具由代码同步，不进快照）
    #[serde(default)]
    pub tools: Vec<ToolDef>,
    /// Agent 工具借用关系（内置工具同样适用：绑定关系是用户配置，必须迁移）
    #[serde(default)]
    pub agent_tools: Vec<AgentToolBindingDef>,
    /// 消息渠道（密钥字段脱敏为占位符，导入时补填或沿用本地凭据）
    #[serde(default)]
    pub message_channels: Vec<MessageChannelDef>,
}

impl SeedSnapshot {
    /// 当前快照格式版本
    ///
    /// 2.0.0 起**不再兼容旧格式**：Agent 灵魂正文改为 `agents/<ID>.zip` 包承载，
    /// 与技能包同构；策略 / MCP / 自建工具 / 消息渠道成为一等段位。
    /// 导入侧按本常量严格校验，旧快照直接拒收（避免半截格式被静默接受）。
    pub const CURRENT_VERSION: &'static str = "2.0.0";
}

/// 组织定义
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OrganizationDef {
    pub id: String,
    pub name: String,
    pub description: String,
    pub base_url: String,
    pub status: i32,
    pub scope: i32,
    /// 组织级可扩展配置（与 `common::api::OrganizationConfig` 同构）
    ///
    /// 是「组织默认配置」的唯一来源（SSOT）：初始化建组织时按此写入
    /// `organizations.config`（见 `initialize_system`），组织管理员随后可在
    /// 「组织信息」页调整。其中最典型的是 `agent_onboard`（组织要求每个 Agent
    /// 入职时必须安装的工具包 / 技能包）。
    ///
    /// `None` = 老快照没有这段配置 → 保持组织既有配置不动。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<OrganizationConfig>,
}

/// 用户定义（不含 password_hash）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UserDef {
    pub id: String,
    pub organization_id: String,
    pub username: String,
    pub display_name: String,
    pub email: String,
    /// 密码占位符（PENDING_INPUT / INHERIT_CURRENT / RANDOM_GENERATE）
    pub password_ref: String,
    pub role: i32,
    pub status: i32,
}

/// 模型 Provider 定义（api_key 使用占位符）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModelProviderDef {
    pub id: String,
    pub name: String,
    pub provider_type: i32,
    pub model_name: String,
    pub capability: i32,
    /// API Key 占位符（PENDING_INPUT / INHERIT_CURRENT）
    pub api_key_ref: String,
    pub base_url: Option<String>,
    pub description: Option<String>,
    pub config: String,
    pub status: i32,
}

/// Agent 定义
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentDef {
    pub id: String,
    pub name: String,
    /// 角色标签数组
    pub roles: Vec<String>,
    pub description: String,
    pub capabilities: Vec<String>,
    /// 灵魂正文（长文本，**不进主文件**）
    ///
    /// 主文件只声明 `soul_path`，正文整体打包进 `agents/<ID>.zip` 的 `profile.md`，
    /// 与技能「只登记 package、正文进技能包」同构：跨机器迁移时正文随包走，
    /// 主文件保持短小可读。
    ///
    /// 该字段是**运行期派生值**（文件里永不出现）：
    /// - 内置默认快照：`default.rs` 按 `soul_path` 从编译期内嵌档案回填；
    /// - 导入快照：`bundle::read_bundle` 拆包后从 Agent 档案包回填。
    ///
    /// 因此序列化 / 反序列化一律跳过（`#[serde(skip)]`）：文件里既不会写正文，
    /// 手写一个 `soul` 字段也不会被采信——正文唯一来源就是 Agent 档案包。
    /// diff 同样不按正文比对（与技能正文同口径）。
    #[serde(skip)]
    pub soul: String,
    /// 灵魂正文的目录路径（`agents/<Agent ID>`）
    ///
    /// 与 `content_path` 同构：只声明位置，正文由压缩包内 `agents/<ID>.zip` 承载。
    /// 为空表示快照不合规（2.0.0 起必填）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub soul_path: String,
    /// 关联的 ModelProvider ID（引用 model_providers 中的某项）
    pub model_provider_id: String,
    /// 小脑（决策）模型 Provider ID；None = 跟随全局默认
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cerebellum_provider_id: Option<String>,
    /// 耳朵（ASR）模型 Provider ID；None = 跟随全局默认
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ear_provider_id: Option<String>,
    /// 嘴巴（TTS）模型 Provider ID；None = 跟随全局默认
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mouth_provider_id: Option<String>,
    /// 运行时配置（JSON）
    pub runtime_config: String,
    pub status: i32,
    pub kind: i32,
}

/// 合并 Agent 运行时配置（同步预置 Agent 用，纯函数）
///
/// `runtime_config` 里混着两类东西：
/// - 用户个性化配置：思考深度 / 思考强度 / 语音 / 外部执行配置等；
/// - 运行态包标签：`installed_tags` / `installed_skill_packs`（入职或手动装的包）。
///
/// 同步预置 Agent 的「覆盖」只针对身份字段，**不能整体替换 runtime_config**：
/// 那会把用户的思考配置清回默认、把后装的工具包 / 技能包从 Prompt 里抹掉。
/// 因此以本地 JSON 为底（保留全部键，包括 seed 未声明的个性化字段），只把 seed
/// 声明的两个包标签数组**并集**进来，让用户拿到 seed 新增的包而不丢已有配置。
///
/// 本地值缺失 / 非法（新行、脏数据）时退回 seed 值。
pub fn merge_agent_runtime_config(seed_json: &str, local_json: &str) -> String {
    let Ok(seed) = serde_json::from_str::<serde_json::Value>(seed_json) else {
        return local_json.to_string();
    };
    let Ok(mut local) = serde_json::from_str::<serde_json::Value>(local_json) else {
        return seed_json.to_string();
    };
    let Some(local_obj) = local.as_object_mut() else {
        return seed_json.to_string();
    };

    for key in ["installed_tags", "installed_skill_packs"] {
        let Some(seed_arr) = seed.get(key).and_then(|v| v.as_array()) else {
            continue;
        };
        match local_obj.get_mut(key).and_then(|v| v.as_array_mut()) {
            Some(local_arr) => {
                for item in seed_arr {
                    if !local_arr.contains(item) {
                        local_arr.push(item.clone());
                    }
                }
            }
            None => {
                local_obj.insert(key.to_string(), serde_json::Value::Array(seed_arr.clone()));
            }
        }
    }

    local.to_string()
}

/// Skill 定义（元数据 + 技能包引用）
///
/// **内容不在主文件里**：技能正文与附件整体打包进快照压缩包的 `skills/<id>.zip`，
/// 主文件只留元信息 + `package` 引用。原因：附件可以是图片 / 二进制可执行件，
/// 塞进 JSON（哪怕 base64）既让主文件膨胀到不可读，也无法保住可执行位。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SkillDef {
    pub id: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub category: String,
    pub parent_skill_id: String,
    pub author_id: String,
    pub author_type: i32,
    pub status: i32,
    /// 相对 base_data_path 的技能目录路径（导入时复制目录）
    pub content_path: String,

    /// 技能包在快照压缩包内的相对路径（`skills/<id>.zip`）
    ///
    /// 导入侧按它从压缩包取包，整体 zip 解包还原（子目录、二进制字节、可执行位一并保真）。
    /// 恒有值：技能无文件时也是一个空包，导入侧取不到包一律报错（不许退化成空技能）。
    pub package: String,
}

/// 策略配置中心资产（三层：定义 / 片段 / 策略集）
///
/// 三层都按 `name` 幂等（name 是 `Ref(name)` 的引用键），导入侧天然可重放。
/// `id` / `version` / 审计列由目标库生成，不进快照（跨机器无意义）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct PolicyAssetsDef {
    #[serde(default)]
    pub definitions: Vec<PolicyDefinitionDef>,
    #[serde(default)]
    pub fragments: Vec<PolicyFragmentDef>,
    #[serde(default)]
    pub sets: Vec<PolicySetDef>,
}

/// 策略定义：原子判定单元（算子 + 参数）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PolicyDefinitionDef {
    pub name: String,
    pub kind: String,
    /// 算子参数 JSON（字符串形态，与 `policy_definitions.params_json` 同构）
    pub params_json: String,
    /// 域标签 JSON 数组
    pub domain_tags: String,
    pub description: String,
    pub status: i32,
}

/// 规则片段：可复用子树（`kind=ruleset` 子树 JSON / `kind=script` 脚本源码）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PolicyFragmentDef {
    pub name: String,
    pub kind: String,
    pub body: String,
    pub domain_tags: String,
    pub description: String,
    pub status: i32,
}

/// 策略集：根树（调用方按 name 取用执行）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PolicySetDef {
    pub name: String,
    pub kind: String,
    pub body: String,
    /// 输出契约提示：bool / actions / ids
    pub output_kind: String,
    pub domain_tags: String,
    pub description: String,
    pub status: i32,
}

/// MCP Server 连接定义
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpServerDef {
    pub id: String,
    pub name: String,
    /// transport：0=stdio / 1=streamable_http（`McpTransport`）
    pub transport: i32,
    /// 连接配置 JSON（与 `McpServerConfig` 同构）
    ///
    /// 只含连接参数与凭据**需求声明**；实际凭据落在用户凭证库（`user_credentials`），
    /// 不随快照导出 —— 导入后在凭证页重绑即可。
    pub config: String,
    pub status: i32,
}

/// 自建工具定义（内置工具由代码同步，不进快照）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ToolDef {
    pub id: String,
    pub name: String,
    pub description: String,
    /// 协议：1=HTTP / 2=MCP / 3=Shell（`ToolProtocol`）
    pub protocol: i32,
    /// 控制模式：0=auto / 1=manual（`ControlMode`）
    pub control_mode: i32,
    /// 协议配置（JSON 对象；凭据需求只存声明）
    pub config: serde_json::Value,
    /// 参数 JSON Schema
    pub parameters_schema: Option<serde_json::Value>,
    pub tags: Vec<String>,
    pub status: i32,
}

/// Agent ↔ Tool 借用关系
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentToolBindingDef {
    pub agent_id: String,
    pub tool_id: String,
}

/// 消息渠道定义
///
/// 密钥类字段（`access_token` / `secret` / 配置里的 `slack_bot_token`）导出为
/// [`PENDING_INPUT`] 占位符：跨机器迁移时由操作者补填，或沿用目标环境已有渠道的现值。
/// lark / wechat / email 渠道的凭据本身在用户凭证库，不随快照导出（渠道只保留引用）。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MessageChannelDef {
    pub id: String,
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub channel_type: i32,
    pub channel_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    /// 访问 Token（`PENDING_INPUT` = 已脱敏，需补填 / 沿用本地值；空串 = 无）
    #[serde(default)]
    pub access_token_ref: String,
    /// 签名密钥/Secret（语义同 `access_token_ref`）
    #[serde(default)]
    pub secret_ref: String,
    /// 扩展配置（与 `ChannelConfig` 同构）
    #[serde(default)]
    pub config: crate::models::message_channel::ChannelConfig,
    pub status: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_project: Option<String>,
}

// ==================== Diff 结构 ====================

/// Diff 报告
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SeedDiff {
    pub meta: DiffMeta,
    pub summary: DiffSummary,
    pub organization: Option<DiffEntry<OrganizationDef>>,
    pub users: Vec<DiffEntry<UserDef>>,
    pub model_providers: Vec<DiffEntry<ModelProviderDef>>,
    pub agents: Vec<DiffEntry<AgentDef>>,
    pub skills: Vec<DiffEntry<SkillDef>>,
    /// 本体词表 diff（词表无独立 ID，整体作为单一实体比对；None = 两侧词表均为空）
    pub ontology: Option<DiffEntry<PresetOntologyLexicon>>,
    #[serde(default)]
    pub policy_definitions: Vec<DiffEntry<PolicyDefinitionDef>>,
    #[serde(default)]
    pub policy_fragments: Vec<DiffEntry<PolicyFragmentDef>>,
    #[serde(default)]
    pub policy_sets: Vec<DiffEntry<PolicySetDef>>,
    #[serde(default)]
    pub mcp_servers: Vec<DiffEntry<McpServerDef>>,
    #[serde(default)]
    pub tools: Vec<DiffEntry<ToolDef>>,
    #[serde(default)]
    pub agent_tools: Vec<DiffEntry<AgentToolBindingDef>>,
    #[serde(default)]
    pub message_channels: Vec<DiffEntry<MessageChannelDef>>,
}

/// Diff 元信息
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DiffMeta {
    pub kind: DiffKind,
    pub base_source: String,
    pub target_source: String,
    pub compared_at: i64,
}

/// Diff 类型
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
pub enum DiffKind {
    /// 文件 vs 当前 DB
    FileVsDb,
    /// DB vs 文件（反向）
    DbVsFile,
    /// 文件 vs 文件
    FileVsFile,
}

/// Diff 摘要统计
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct DiffSummary {
    pub new_count: usize,
    pub updated_count: usize,
    pub same_count: usize,
    pub removed_count: usize,
}

/// 单个实体的 diff
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind")]
pub enum DiffEntry<T> {
    Same {
        id: String,
        current: T,
    },
    Updated {
        id: String,
        current: T,
        snapshot: T,
        changes: Vec<FieldChange>,
    },
    New {
        id: String,
        snapshot: T,
    },
    Removed {
        id: String,
        current: T,
    },
}

/// 字段级变更
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FieldChange {
    /// 字段路径（如 "name"、"config.max_context_length"）
    pub field: String,
    pub old_value: serde_json::Value,
    pub new_value: serde_json::Value,
}
