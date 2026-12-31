//! 应用配置模块
//!
//! 默认配置在编译时嵌入二进制，首次运行自动解压生成配置文件，
//! 用户可通过修改外部配置文件自定义程序行为。

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// 固定的基础数据根目录
/// 所有数据文件（SQLite数据库、日志、配置文件、记忆文件等）都存储在此目录下
pub const BASE_DATA_PATH: &str = ".ai_orz";

/// 环境变量名，用于覆盖默认的基础数据路径
pub const BASE_DATA_PATH_ENV: &str = "AI_ORZ_BASE_PATH";

/// 环境变量名，用于覆盖监听地址（与配置字段 server.listen_addr 完全对齐）
pub const LISTEN_ADDR_ENV: &str = "AI_ORZ_LISTEN_ADDR";

/// 环境变量名，用于覆盖 server.public_base_url（容器/反代部署下对外可达地址）
pub const PUBLIC_BASE_URL_ENV: &str = "AI_ORZ_PUBLIC_BASE_URL";

/// 环境变量名，用于覆盖 server.trust_proxy（是否信任 X-Forwarded-* 转发头）
pub const TRUST_PROXY_ENV: &str = "AI_ORZ_TRUST_PROXY";

/// 环境变量名，用于覆盖 server.cookie_secure（登录 Cookie 的 Secure 标记）
pub const COOKIE_SECURE_ENV: &str = "AI_ORZ_COOKIE_SECURE";

/// 环境变量名，用于覆盖敏感数据加密密钥（映射 security.secret_key）
pub const SECRET_KEY_ENV: &str = "SECRET_KEY";

/// 默认配置文件名（相对于 BASE_DATA_PATH）
pub const CONFIG_FILE_NAME: &str = "ai_orz.toml";

/// 应用整体配置
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AppConfig {
    /// 服务器配置
    #[serde(default)]
    pub server: ServerConfig,

    /// 数据库配置
    #[serde(default)]
    pub database: DatabaseConfig,

    /// 统计数据库配置
    #[serde(default)]
    pub stats: StatsConfig,

    /// 前端配置
    #[serde(default)]
    pub frontend: FrontendConfig,

    /// 日志配置
    #[serde(default)]
    pub logging: LoggingConfig,

    /// JWT 配置
    #[serde(default)]
    pub jwt: JwtConfig,

    /// 消费者配置
    #[serde(default)]
    pub consumer: ConsumerConfig,

    /// 安全配置（敏感数据加密密钥）
    #[serde(default)]
    pub security: SecurityConfig,

    /// A2A Server 配置
    #[serde(default)]
    pub a2a_server: A2aServerConfig,

    /// Agent 运行时默认配置（系统级，可被 Agent 实体的 runtime_config 覆盖）
    #[serde(default)]
    pub agent: AgentConfig,

    /// 工具运行日志配置（shell_exec 等工具的运行时输出清理策略）
    #[serde(default)]
    pub tool_log: ToolLogConfig,

    /// 项目跟进巡检配置（系统定时 project_followup 触发器的停滞判据与节流）
    #[serde(default)]
    pub project_followup: ProjectFollowupConfig,

    /// 语音通话配置（下行「口」器官的句读阈值）
    #[serde(default)]
    pub voice: VoiceConfig,
}

/// Agent 运行时配置（系统级默认值）
///
/// 单个 Agent 可通过 `agents.runtime_config` JSON 覆盖任意字段。
/// 约定：Agent 级配置值为 0 时，回退到此处系统默认值。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AgentConfig {
    /// 单次唤醒的思考**总**轮次上限（跨压缩 / 跨周期累计）
    ///
    /// 实际取值看 `common/config/ai_orz.toml` 的 `[agent].max_thinking_rounds`；
    /// 代码里的 `Default` 只是「配置文件缺项时的兜底」，不要在注释里复述数字。
    ///
    /// 语义：一次唤醒内所有思考周期**共享**这一份预算（前面多用，后面少用），
    /// 不是每个周期各发一份。场景级固定开销（压缩 / 意图 / 收尾总结）不从这里扣。
    #[serde(default = "default_agent_max_thinking_rounds")]
    pub max_thinking_rounds: usize,

    /// 意图识别阶段的思考轮次上限（场景级，独立于唤醒总预算）
    ///
    /// 实际取值看 `common/config/ai_orz.toml` 的 `[agent].intent_analyze_max_rounds`；
    /// 配置文件缺项时用 `Default` 兜底。意图识别通常 1 轮就出结构化结果，
    /// 给几轮只是容错，不该配成「几乎无限」。
    #[serde(default = "default_agent_intent_analyze_max_rounds")]
    pub intent_analyze_max_rounds: usize,

    /// 收尾总结阶段的思考轮次上限（场景级）
    ///
    /// 轮次预算耗尽后，`CompactNode(with_user_reply = true)` 会跑这一段，
    /// 产物剥掉摘要标记后**作为给用户的最终回复**。这是一个独立的、很小的预算：
    /// 它不消费唤醒总轮次，但同样挡在用户等待的关键路径上。
    #[serde(default = "default_agent_summary_max_rounds")]
    pub summary_max_rounds: usize,

    /// 思考超时（秒），0 = 不限制
    #[serde(default)]
    pub think_timeout_secs: u64,

    /// 单次唤醒 Token 预算（input+output 累计），0 = 不启用
    #[serde(default)]
    pub token_budget: u64,

    /// 记忆分流阈值（首尾文本估算 token 数，仅兜底维度）
    ///
    /// 与链路复杂度（思考轮次 / 工具调用数 / 工具结果体量）组成 OR 策略组：
    /// 任一达标才交给 LLM 压缩成摘要，都不达标则原文写入短期记忆。
    /// 实际取值看 `common/config/ai_orz.toml` 的 `[agent].compaction_threshold_tokens`；
    /// 配置文件缺项时用 `Default` 兜底。
    #[serde(default = "default_agent_compaction_threshold_tokens")]
    pub compaction_threshold_tokens: usize,

    /// 正常唤醒默认注入的前序消息条数（有消息链时含链头）
    ///
    /// 只给最近窗口：更早的消息由 Agent 用 `list_messages` 按时间线继续前翻、
    /// 或 `search_messages` 按语义检索，不再整块预注入。
    #[serde(default = "default_agent_prior_messages_limit")]
    pub prior_messages_limit: usize,

    /// 正常唤醒按当前消息语义召回的短期记忆条数
    ///
    /// 记忆是摘要而不是消息原文；召回只作辅助判断，更多内容由 Agent 用
    /// `search_memory` / `query_memory` 自行检索。
    #[serde(default = "default_agent_memory_recall_top_k")]
    pub memory_recall_top_k: usize,

    /// 协作压力：信息疲劳度软阈值（>= 该值开始随回复注入施压提示词）
    ///
    /// 实际取值看 `common/config/ai_orz.toml` 的 `[agent].collab_soft_fatigue`；
    /// 口径与默认值定义在 `pkg/collaboration_pressure::PressureConfig`。
    #[serde(default = "default_agent_collab_soft_fatigue")]
    pub collab_soft_fatigue: u64,

    /// 协作压力：信息疲劳度硬阈值（>= 该值升级 / 暂停自动回发）
    #[serde(default = "default_agent_collab_hard_fatigue")]
    pub collab_hard_fatigue: u64,

    /// 协作压力：连续无新信息窗口的硬上限（回血会重置该窗口）
    #[serde(default = "default_agent_collab_hard_window_depth")]
    pub collab_hard_window_depth: usize,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_thinking_rounds: 365,
            // 场景级小预算：意图识别 / 收尾总结都只需 1 轮出结果，3 轮是容错上限。
            // 老默认 365 让这两个「几乎不会重试」的场景拿到了实质无限额，
            // 一旦模型反复调工具就会把成本挂在这里，且没有任何配置能看出来。
            intent_analyze_max_rounds: 3,
            summary_max_rounds: 3,
            think_timeout_secs: 0,
            token_budget: 0,
            compaction_threshold_tokens: DEFAULT_COMPACTION_THRESHOLD_TOKENS,
            prior_messages_limit: DEFAULT_PRIOR_MESSAGES_LIMIT,
            memory_recall_top_k: DEFAULT_MEMORY_RECALL_TOP_K,
            collab_soft_fatigue: 36,
            collab_hard_fatigue: 100,
            collab_hard_window_depth: 8,
        }
    }
}

fn default_agent_max_thinking_rounds() -> usize {
    365
}

fn default_agent_intent_analyze_max_rounds() -> usize {
    3
}

fn default_agent_summary_max_rounds() -> usize {
    3
}

/// 前序消息默认条数：与反射模式同口径
pub const DEFAULT_PRIOR_MESSAGES_LIMIT: usize = 6;

/// 记忆召回默认条数：与反射模式同口径
pub const DEFAULT_MEMORY_RECALL_TOP_K: usize = 3;

fn default_agent_prior_messages_limit() -> usize {
    DEFAULT_PRIOR_MESSAGES_LIMIT
}

fn default_agent_memory_recall_top_k() -> usize {
    DEFAULT_MEMORY_RECALL_TOP_K
}

fn default_agent_collab_soft_fatigue() -> u64 {
    36
}

fn default_agent_collab_hard_fatigue() -> u64 {
    100
}

fn default_agent_collab_hard_window_depth() -> usize {
    8
}

/// 记忆分流阈值默认值（首尾文本估算 token 数）
///
/// 后端 `AgentRuntimeConfig` 与前后端 DTO `AgentRuntimeConfigInfo` 共用，
/// 避免默认值在两端漂移。它只是 OR 策略组里的一条**兜底维度**：链路复杂度
/// （见 `runtime::compaction::COMPACTION_CHAIN_*`）不依赖该配置，因此调大它
/// 不会让有工具链的轮次退化成「全部原文记账」。
/// 值取 1024 而非早先的 256：中文约 256 字就触发一次额外 LLM，频率过高。
pub const DEFAULT_COMPACTION_THRESHOLD_TOKENS: usize = 1024;

fn default_agent_compaction_threshold_tokens() -> usize {
    DEFAULT_COMPACTION_THRESHOLD_TOKENS
}

/// JWT 配置
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct JwtConfig {
    /// JWT签名密钥（生产环境务必修改！也可以通过环境变量 JWT_SECRET 设置）
    pub secret: Option<String>,
    /// JWT默认过期时间（小时），默认 7 天（168小时），也可以通过环境变量 JWT_EXPIRY_HOURS 设置
    pub default_expiry_hours: Option<u32>,
}

/// 服务器配置
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerConfig {
    /// 监听地址
    #[serde(default = "default_listen_addr")]
    pub listen_addr: String,

    /// 系统时区（IANA 时区名，用于 cron 表达式解析等时间相关功能）
    #[serde(default = "default_timezone")]
    pub timezone: String,

    /// 对外可达的联邦通信 Base URL（组织组网建联时告知对端本节点地址）
    ///
    /// 多机部署/反代场景必须显式配置（如 `https://orz.example.com`）；
    /// 缺省时由 `listen_addr` 推导保守回退（见 [`ServerConfig::federation_base_url`]）。
    #[serde(default)]
    pub public_base_url: Option<String>,

    /// 是否部署在反向代理（网关）之后
    ///
    /// 只有开启后才信任 `X-Forwarded-For` / `X-Forwarded-Proto`：
    /// - 客户端 IP 取 `X-Forwarded-For` 最右一项（网关追加的直连对端）
    /// - Cookie Secure 跟随 `X-Forwarded-Proto`
    ///
    /// 关闭（默认）时**完全忽略**这两个头：直连暴露场景下客户端可任意伪造该头，
    /// 忽略即安全。放在 Caddy / Nginx 后面时必须开启，否则日志里的客户端 IP 全是网关 IP。
    #[serde(default)]
    pub trust_proxy: bool,

    /// 登录 Cookie 是否加 Secure 标记（仅 HTTPS 传输）
    ///
    /// - `Some(true)` 强制加 / `Some(false)` 强制不加
    /// - `None`（默认）自动：开启 `trust_proxy` 且 `X-Forwarded-Proto: https` 时加
    ///
    /// 环境变量 `AI_ORZ_COOKIE_SECURE=true|false` 可在内存层覆盖（容器部署常用）。
    #[serde(default)]
    pub cookie_secure: Option<bool>,
}

/// 数据库配置
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DatabaseConfig {
    /// SQLite 数据库文件名（相对于 base_data_path）
    #[serde(default = "default_db_file_name")]
    pub db_file_name: String,

    /// 向量数据库文件名（相对于 base_data_path）
    #[serde(default = "default_vector_db_file_name")]
    pub vector_db_file_name: String,

    /// 向量存储后端类型
    #[serde(default)]
    pub vector_store_type: VectorStoreType,

    /// HNSW 索引持久化目录（相对于 base_data_path，仅使用 Hnsw 后端时生效）
    #[serde(default = "default_hnsw_index_dir")]
    pub hnsw_index_dir: String,
}

/// 向量存储后端类型
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VectorStoreType {
    /// LanceDB 嵌入式向量数据库（默认，高性能，生产级）
    #[default]
    LanceDb,

    /// 纯 Rust 内存向量存储（零系统依赖，用于测试）
    InMemory,

    /// HNSW 高性能近似最近邻索引
    Hnsw,

    /// SQLite VSS 向量扩展（需要系统依赖）
    SqliteVss,
}

/// 统计数据库配置
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StatsConfig {
    /// Stats DuckDB 文件路径（相对于 base_data_path）
    #[serde(default = "default_stats_db_file_name")]
    pub db_file_name: String,

    /// 批量写入缓冲大小
    #[serde(default = "default_stats_batch_size")]
    pub batch_size: usize,

    /// 周期性落盘间隔（秒）
    ///
    /// 统计事件先写内存缓冲，默认只在「缓冲攒满 `batch_size`」或「进程优雅退出」
    /// 时 flush。低频实例（开发/小团队）可能长期攒不满 `batch_size`，导致
    /// DuckDB 长期停留在旧快照 —— 看板/趋势图查不到近期数据（表现为
    /// 「刚发消息但统计无记录」）。运行时按此间隔额外主动 flush 一次。
    ///
    /// 设为 0 可关闭周期落盘（退化为仅靠 batch_size 与退出时落盘）。
    #[serde(default = "default_stats_flush_interval_secs")]
    pub flush_interval_secs: u64,
}

impl Default for StatsConfig {
    fn default() -> Self {
        Self {
            db_file_name: default_stats_db_file_name(),
            batch_size: default_stats_batch_size(),
            flush_interval_secs: default_stats_flush_interval_secs(),
        }
    }
}

fn default_stats_db_file_name() -> String {
    "stats.duckdb".to_string()
}

fn default_stats_batch_size() -> usize {
    100
}

/// 默认 30s：远小于用户可感知的「看板不准」窗口，又不会让 flush 过于频繁
fn default_stats_flush_interval_secs() -> u64 {
    30
}

/// 前端配置
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FrontendConfig {
    /// 静态文件目录
    #[serde(default = "default_dist_dir")]
    pub dist_dir: String,
}

/// 日志配置
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LoggingConfig {
    /// 是否启用文件日志
    #[serde(default = "default_enable_file_log")]
    pub enable_file_log: bool,
    /// 日志子目录（相对于 base_data_path）
    #[serde(default = "default_log_subdir")]
    pub log_subdir: String,
    /// 日志输出格式（"text" 或 "json"）
    #[serde(default = "default_log_format")]
    pub format: String,
    /// 日志保留天数（0 表示不清理）
    #[serde(default = "default_log_retention_days")]
    pub retention_days: u32,
}

fn default_log_format() -> String {
    "json".to_string() // 默认使用 JSON 格式，便于日志分析
}

fn default_log_retention_days() -> u32 {
    30 // 默认保留 30 天
}

/// 工具运行日志配置（shell_exec 等工具的 ① 运行时输出，见 docs/design/tool_output_boundary_design.md）
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ToolLogConfig {
    /// 工具日志保留天数（0 = 不清理），默认 30
    #[serde(default = "default_tool_log_retention_days")]
    pub retention_days: u32,
}

impl Default for ToolLogConfig {
    fn default() -> Self {
        Self {
            retention_days: default_tool_log_retention_days(),
        }
    }
}

fn default_tool_log_retention_days() -> u32 {
    30 // 默认保留 30 天
}

/// 项目跟进巡检配置（系统定时 `project_followup` 触发器）
///
/// 两道业务判据：
/// - `stall_threshold_seconds`：项目「数据层面停滞」判据——项目与其任务最近一次
///   活动距今超过该阈值才认为停滞（避免对活跃项目无意义打扰）。
/// - `min_followup_interval_seconds`：同一项目的跟进节流——距上次跟进不足该间隔
///   则跳过（把「每个 tick 都可能触发」收敛为有节奏的巡检）。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProjectFollowupConfig {
    /// 停滞阈值（秒）：项目最近活动距今 ≥ 该值视为停滞，默认 7200（2 小时）
    #[serde(default = "default_project_followup_stall_threshold_seconds")]
    pub stall_threshold_seconds: i64,

    /// 最小跟进间隔（秒）：距上次跟进不足该值则跳过，默认 21600（6 小时）
    #[serde(default = "default_project_followup_min_interval_seconds")]
    pub min_followup_interval_seconds: i64,
}

impl Default for ProjectFollowupConfig {
    fn default() -> Self {
        Self {
            stall_threshold_seconds: default_project_followup_stall_threshold_seconds(),
            min_followup_interval_seconds: default_project_followup_min_interval_seconds(),
        }
    }
}

fn default_project_followup_stall_threshold_seconds() -> i64 {
    7200 // 2 小时无活动即视为停滞
}

fn default_project_followup_min_interval_seconds() -> i64 {
    21600 // 同一项目最短 6 小时跟进一次
}

/// 语音通话配置（下行「口」器官：`ThinkDelta` 文本流 → 句读 → TTS 流）
///
/// 两条阈值都是**预算**不是魔法数（方案 §3.5「阈值必须可配」）：
/// - `sentence_terminators`：句末标点集合（命中即切句，标点保留）；
/// - `speech_max_chars`：一句的长度阈值 —— 无标点时超长兜底强切的字符数。
///
/// 语义口径（与 `common::api::voice` 的「语音判据是句读 + 静默，不是字数」一致）：
/// 句读是主判据；长度阈值只防「模型吐一段没有标点的长文」把首句无限拖住。
///
/// 读点：`src/config.rs::try_get()` 取 `AppConfig.voice`（未初始化时回落 [`Default`]）。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct VoiceConfig {
    /// 句末标点集合（每个字符都算一句的结束；默认中英文句号 / 叹号 / 问号 / 分号 / 换行）
    #[serde(default = "default_voice_sentence_terminators")]
    pub sentence_terminators: String,

    /// 一句的长度阈值（字符数）：无句末标点时按此强切，默认 120
    #[serde(default = "default_voice_speech_max_chars")]
    pub speech_max_chars: usize,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            sentence_terminators: default_voice_sentence_terminators(),
            speech_max_chars: default_voice_speech_max_chars(),
        }
    }
}

fn default_voice_sentence_terminators() -> String {
    "。！？；.!?;\n".to_string()
}

fn default_voice_speech_max_chars() -> usize {
    120
}

/// Shell 子进程环境配置 —— **内置默认值，不挂 AppConfig**
///
/// 工具行为类配置一律放在 ToolPo.config（与 `additional_allowed_paths` 一致）：
/// `shell_exec` 用 [`ShellExecConfig`] 的 `path_additions` /
/// `home_mode` 覆盖这里的内置默认；声明式 shell 工具与 MCP stdio 没有工具级
/// 配置项，直接用这里的默认值。因此本结构**不出现在 ai_orz.toml 中**。
///
/// 背景：子进程继承的是**服务进程**的环境，而服务进程常由 IDE / launchd / systemd
/// 拉起，PATH 往往只有 `/usr/bin:/bin:/usr/sbin:/sbin`，且 shell 是非交互的
/// （不读 rc 文件），于是 `node` / `npm` / `cargo` / `uv` 这类装在 Homebrew、nvm、
/// cargo 目录下的命令一律 `command not found`。这里声明需要补进 PATH 的目录。
///
/// 补全语义：仅追加「存在且尚未出现在 PATH 中」的目录到**尾部**，
/// 不覆盖既有解析顺序（显式配置优先于系统默认）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ShellConfig {
    /// 追加到子进程 PATH 尾部的目录。支持 `~` 前缀与单段 `*` 通配
    /// （如 `~/.nvm/versions/node/*/bin`，多版本取修改时间最新的一个）
    pub path_additions: Vec<String>,

    /// 子进程 HOME 策略（见 [`HomeMode`]）
    pub home_mode: HomeMode,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            path_additions: default_shell_path_additions(),
            home_mode: HomeMode::default(),
        }
    }
}

/// Shell 子进程 HOME 策略
///
/// 冲突点：nvm / pyenv / cargo / conda / ssh 把二进制与配置都装在真实 `$HOME` 下，
/// 而 git / gh 需要的是**本平台用户**的配置与身份。二者无法用一个 HOME 同时满足，
/// 故显式二选一：
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HomeMode {
    /// 用户隔离 HOME（默认）：`{base}/users/{user_id}`
    ///
    /// git / gh 复用该用户的配置与凭据，commit author 由 `git_workspace` 写入
    /// repo-local config，身份确定。代价：nvm / pyenv / cargo 读不到真实 HOME 下
    /// 的配置与缓存（命令本体靠 PATH 补全仍能找到）。
    #[default]
    Isolated,

    /// 继承服务进程 HOME：nvm / pyenv / cargo / ssh 全部可用
    ///
    /// 代价：git 会读到**服务进程 OS 用户**的 `.gitconfig`，commit author 可能不是
    /// 期望身份（除非仓库已被 `git_workspace` 写过 repo-local config）。适合单机
    /// 自用、受信环境；多用户部署请保持 `isolated`。
    Inherit,
}

/// `shell_exec` 工具配置（存于 `ToolPo.config`）。
///
/// 下沉到 common 作为前后端共享的 SSOT：后端 `shell_exec` / `shell_policy` 消费，
/// 前端 `tool_detail` 表单字段与其一一对齐（见 `frontend/src/pages/finance/tool_detail.rs`
/// 的 `BuiltinConfigFormState`）。新增字段需同步两侧。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ShellExecConfig {
    /// Default timeout in milliseconds.
    pub default_timeout_ms: Option<u64>,
    /// Default maximum output size in bytes.
    pub default_max_output_size_bytes: Option<u64>,
    /// Additional allowed paths for execution (beyond base data path).
    pub additional_allowed_paths: Option<Vec<String>>,
    /// 追加到子进程 PATH 尾部的目录（None = 内置默认，见 [`ShellConfig`]）
    ///
    /// 支持 `~` 前缀与单段 `*` 通配（如 `~/.nvm/versions/node/*/bin`）；
    /// 仅追加「存在且尚未出现在 PATH 中」的目录，不覆盖既有解析顺序。
    pub path_additions: Option<Vec<String>>,
    /// 子进程 HOME 策略（None = 内置默认 `isolated`）
    pub home_mode: Option<HomeMode>,
    /// 隔离 HOME 下把工具链根目录指回真实 HOME 的工具链名单（None = 不注入）
    ///
    /// 仅 `home_mode = isolated` 时生效：git/gh 走隔离身份的同时，名单内工具链
    /// 经官方环境变量（`CARGO_HOME` / `NVM_DIR` 等，见
    /// `crate::models::tool::SHELL_TOOLCHAIN_HOME_VARS`）读取真实 HOME 配置。
    /// 路径不存在或未知名忽略；`params.env` 显式传的同名变量优先。
    pub toolchain_envs: Option<Vec<String>>,
    /// 显式注入/覆盖的环境变量名（取值来自服务进程环境）
    ///
    /// **这不是安全边界**：子进程默认继承服务进程**全部**环境变量——兼容优先，
    /// 因为 `TMPDIR` / `LANG` / `DYLD_*` / `XDG_*` 等被剔除会直接搞挂大量 CLI，
    /// 而命令本身已由 `shell_policy` 拦截 + Manual 批准兜底，环境变量白名单的
    /// 边际收益不值这个兼容性代价。这里声明的只是「额外显式带上」的变量
    /// （敏感子串仍会剔除），默认 `PATH`（也是 PATH 补全的锚点）。
    pub allowed_env: Option<Vec<String>>,
}

impl Default for ShellExecConfig {
    fn default() -> Self {
        Self {
            default_timeout_ms: None,
            default_max_output_size_bytes: None,
            additional_allowed_paths: None,
            path_additions: None,
            home_mode: None,
            toolchain_envs: None,
            allowed_env: Some(vec!["PATH".to_string()]),
        }
    }
}

impl ShellExecConfig {
    /// Get default timeout in milliseconds.
    pub fn default_timeout_ms(&self) -> u64 {
        self.default_timeout_ms.unwrap_or(300_000)
    }

    /// Get default max output size in bytes.
    pub fn default_max_output_size_bytes(&self) -> u64 {
        self.default_max_output_size_bytes
            .unwrap_or(10 * 1024 * 1024)
    }

    /// Get additional allowed paths.
    pub fn additional_allowed_paths(&self) -> &[String] {
        self.additional_allowed_paths.as_deref().unwrap_or(&[])
    }

    /// Get allowed environment variable names.
    pub fn allowed_env(&self) -> &[String] {
        self.allowed_env.as_deref().unwrap_or(&[])
    }

    /// Get PATH 补全目录（未配置时回退内置默认）
    pub fn path_additions(&self) -> Vec<String> {
        self.path_additions
            .clone()
            .unwrap_or_else(|| ShellConfig::default().path_additions)
    }

    /// Get HOME 策略（未配置时回退内置默认 `isolated`）
    pub fn home_mode(&self) -> HomeMode {
        self.home_mode.unwrap_or_default()
    }

    /// Get 工具链根目录指回名单（未配置时为空 = 不注入）
    pub fn toolchain_envs(&self) -> &[String] {
        self.toolchain_envs.as_deref().unwrap_or(&[])
    }
}

/// 默认补全目录（Windows 无此问题，返回空）
fn default_shell_path_additions() -> Vec<String> {
    if cfg!(windows) {
        return Vec::new();
    }
    vec![
        "/opt/homebrew/bin".to_string(),
        "/usr/local/bin".to_string(),
        "~/.cargo/bin".to_string(),
        "~/.local/bin".to_string(),
        "~/.nvm/versions/node/*/bin".to_string(),
    ]
}

fn default_db_file_name() -> String {
    "ai_orz.db".to_string()
}

fn default_vector_db_file_name() -> String {
    "ai_orz_vector.db".to_string()
}

fn default_hnsw_index_dir() -> String {
    "hnsw_index".to_string()
}

fn default_dist_dir() -> String {
    "dist".to_string()
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            db_file_name: default_db_file_name(),
            vector_db_file_name: default_vector_db_file_name(),
            vector_store_type: VectorStoreType::default(),
            hnsw_index_dir: default_hnsw_index_dir(),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen_addr: default_listen_addr(),
            timezone: default_timezone(),
            public_base_url: None,
            trust_proxy: false,
            cookie_secure: None,
        }
    }
}

impl ServerConfig {
    /// 联邦通信基址：显式 `public_base_url` 优先（去尾部 `/` 归一化），
    /// 否则由 `listen_addr` 推导保守回退——`0.0.0.0`/`[::]`（任意网卡监听）
    /// 映射为 `127.0.0.1`（仅本机可达），其余 host 原样保留。
    pub fn federation_base_url(&self) -> String {
        if let Some(url) = &self.public_base_url {
            let trimmed = url.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        let addr = self.listen_addr.trim();
        match addr.rsplit_once(':') {
            Some((host, port)) if !port.is_empty() && !host.is_empty() => {
                let host = host.trim_start_matches('[').trim_end_matches(']');
                if host == "0.0.0.0" || host == "::" || host.is_empty() {
                    format!("http://127.0.0.1:{}", port)
                } else {
                    format!("http://{}:{}", host, port)
                }
            }
            _ => format!("http://{}", addr),
        }
    }

    /// Cookie 是否加 Secure 标记：显式 `cookie_secure` 优先，未配置时跟随 `X-Forwarded-Proto`
    ///
    /// `forwarded_proto` 由调用方从 `X-Forwarded-Proto` 头取出；仅在 `trust_proxy`
    /// 开启时才参考它（否则该头可被客户端伪造）。
    pub fn cookie_secure(&self, forwarded_proto: Option<&str>) -> bool {
        if let Some(explicit) = self.cookie_secure {
            return explicit;
        }
        self.trust_proxy && forwarded_proto.is_some_and(|p| p.eq_ignore_ascii_case("https"))
    }
}

impl Default for FrontendConfig {
    fn default() -> Self {
        Self {
            dist_dir: default_dist_dir(),
        }
    }
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            enable_file_log: default_enable_file_log(),
            log_subdir: default_log_subdir(),
            format: default_log_format(),
            retention_days: default_log_retention_days(),
        }
    }
}

fn default_listen_addr() -> String {
    "0.0.0.0:3000".to_string()
}

fn default_timezone() -> String {
    "Asia/Shanghai".to_string()
}

fn default_enable_file_log() -> bool {
    true
}

fn default_log_subdir() -> String {
    "logs".to_string()
}

impl AppConfig {
    /// 获取基础数据路径
    pub fn base_data_path(&self) -> PathBuf {
        if let Ok(path) = std::env::var(BASE_DATA_PATH_ENV) {
            Path::new(&path).to_path_buf()
        } else {
            Path::new(BASE_DATA_PATH).to_path_buf()
        }
    }

    /// 获取完整的配置文件路径
    pub fn config_path(&self) -> PathBuf {
        self.base_data_path().join(CONFIG_FILE_NAME)
    }

    /// 获取完整的日志目录路径
    pub fn log_dir(&self) -> PathBuf {
        self.base_data_path().join(&self.logging.log_subdir)
    }
}

// ==================== 消费者配置 ====================

/// 消费者全局配置
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ConsumerConfig {
    /// 全局默认并发数
    #[serde(default = "default_consumer_concurrency")]
    pub concurrency: usize,

    /// 全局默认空队列睡眠时间（ms）
    #[serde(default = "default_consumer_empty_sleep")]
    pub empty_queue_sleep_ms: u64,

    /// 全局默认错误重试睡眠时间（ms）
    #[serde(default = "default_consumer_error_sleep")]
    pub error_retry_sleep_ms: u64,

    /// Topic 专属配置（覆盖全局）
    #[serde(default)]
    pub topics: HashMap<String, TopicConsumerConfig>,
}

impl Default for ConsumerConfig {
    fn default() -> Self {
        Self {
            concurrency: default_consumer_concurrency(),
            empty_queue_sleep_ms: default_consumer_empty_sleep(),
            error_retry_sleep_ms: default_consumer_error_sleep(),
            topics: HashMap::default(),
        }
    }
}

/// Topic 专属消费者配置
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct TopicConsumerConfig {
    /// 并发数（None 表示继承全局配置）
    pub concurrency: Option<usize>,
    /// 空队列睡眠时间（ms，None 表示继承全局配置）
    pub empty_queue_sleep_ms: Option<u64>,
    /// 错误重试睡眠时间（ms，None 表示继承全局配置）
    pub error_retry_sleep_ms: Option<u64>,
}

impl ConsumerConfig {
    /// 获取指定 topic 合并后的配置（topic 优先，全局兜底）
    pub fn for_topic(&self, topic: &str) -> TopicConsumerConfig {
        let topic_config = self.topics.get(topic).cloned().unwrap_or_default();
        TopicConsumerConfig {
            concurrency: topic_config.concurrency.or(Some(self.concurrency)),
            empty_queue_sleep_ms: topic_config
                .empty_queue_sleep_ms
                .or(Some(self.empty_queue_sleep_ms)),
            error_retry_sleep_ms: topic_config
                .error_retry_sleep_ms
                .or(Some(self.error_retry_sleep_ms)),
        }
    }
}

fn default_consumer_concurrency() -> usize {
    1
}

fn default_consumer_empty_sleep() -> u64 {
    100
}

fn default_consumer_error_sleep() -> u64 {
    1000
}

// ==================== 安全配置 ====================

/// 安全配置（数据库敏感字段加密密钥）
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct SecurityConfig {
    /// 主加密密钥（用于渠道凭证等敏感字段落库加密，启动时校验非空）
    #[serde(default)]
    pub secret_key: String,
}

/// A2A Server 配置
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct A2aServerConfig {
    /// 是否启用 A2A Server
    #[serde(default)]
    pub enabled: bool,
    /// 协议版本
    #[serde(default = "default_a2a_protocol_version")]
    pub protocol_version: String,
    /// JSON-RPC 端点路径
    #[serde(default = "default_a2a_endpoint")]
    pub endpoint: String,
    /// Agent Card 路径
    #[serde(default = "default_a2a_card_path")]
    pub card_path: String,
}

impl Default for A2aServerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            protocol_version: default_a2a_protocol_version(),
            endpoint: default_a2a_endpoint(),
            card_path: default_a2a_card_path(),
        }
    }
}

fn default_a2a_protocol_version() -> String {
    "1.0".to_string()
}

fn default_a2a_endpoint() -> String {
    "/a2a".to_string()
}

fn default_a2a_card_path() -> String {
    "/.well-known/agent-card.json".to_string()
}

// ==================== 工具配置结构体（存于 `ToolPo.config`，前后端共享 SSOT） ====================
//
// 这些结构体原本定义在各内置工具的 `src/pkg/tool_registry/*` 中；前端是独立 WASM crate，
// 只能依赖 `common`，无法引用 `src/` 的类型，导致前后端各写一套。统一下沉到此处后，
// 后端通过各工具文件顶部的 `pub use common::config::X;` 薄转发层保持既有引用点兼容。

/// 文件系统工具（`read_file` / `write_file`）配置（存于 `ToolPo.config`）。
///
/// 两个工具的 config 形状一致（仅 `additional_allowed_paths`），合并为单一结构体下沉
/// common 作为前后端共享 SSOT。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct FsToolConfig {
    /// Additional allowed paths outside the default `base_data_path`.
    /// All paths are anchored to the project root / base data path.
    pub additional_allowed_paths: Option<Vec<String>>,
}

/// CLI 工具（`gh_cli` / `lark_cli`）默认超时（毫秒）
pub const CLI_TOOL_DEFAULT_TIMEOUT_MS: u64 = 60_000;
/// CLI 工具（`gh_cli` / `lark_cli`）默认输出截断上限（字节）
pub const CLI_TOOL_DEFAULT_MAX_OUTPUT_BYTES: u64 = 1024 * 1024;

/// 内置 CLI 工具（`gh_cli` / `lark_cli`）配置（存于 `ToolPo.config`）。
///
/// 两个工具的 config 形状一致（二进制名 + 默认超时 + 默认输出上限），合并为单一结构体
/// 下沉 common 作为前后端共享 SSOT；二进制名的缺省兜底由调用方传入工具默认常量
/// （`GH_CLI_BIN` / `LARK_CLI_BIN`）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct CliToolConfig {
    /// CLI 二进制名或绝对路径（None → 由调用方以工具默认常量兜底）
    pub command: Option<String>,
    /// 默认超时（毫秒）
    pub default_timeout_ms: Option<u64>,
    /// 默认输出截断上限（字节）
    pub default_max_output_size_bytes: Option<u64>,
}

impl CliToolConfig {
    /// CLI 命令（缺省用调用方给定的默认二进制名兜底）
    pub fn command(&self, default_bin: &str) -> String {
        self.command
            .clone()
            .unwrap_or_else(|| default_bin.to_string())
    }

    /// 默认超时（毫秒）
    pub fn default_timeout_ms(&self) -> u64 {
        self.default_timeout_ms
            .unwrap_or(CLI_TOOL_DEFAULT_TIMEOUT_MS)
    }

    /// 默认输出截断上限（字节）
    pub fn default_max_output_size_bytes(&self) -> u64 {
        self.default_max_output_size_bytes
            .unwrap_or(CLI_TOOL_DEFAULT_MAX_OUTPUT_BYTES)
    }
}

/// HTTP 工具壳的一个子命令（action）。
///
/// 一个工具 = 一个壳（`HttpToolConfig`），壳内一组子命令；LLM 只看见一个 function，
/// 调用时传 `{action, arguments}`，由壳分派到对应子命令并按其 schema 校验参数。
/// 方法白名单、模板敏感名等校验与单 endpoint 形态同源。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HttpAction {
    /// 子命令名（LLM 调用时传 `action`；壳内唯一，`^[a-zA-Z0-9_-]{1,64}$`）
    pub action: String,
    /// 子命令用途说明（进壳的参数 schema 摘要，模型据此选择 action）
    #[serde(default)]
    pub description: String,
    /// HTTP method, e.g. GET/POST.
    pub method: String,
    /// Fixed URL template. The model must not supply raw URL at call time.
    pub url: String,

    /// Header template object.
    #[serde(default)]
    pub headers: Option<serde_json::Value>,
    /// Query template object.
    #[serde(default)]
    pub query: Option<serde_json::Value>,
    /// Body template object.
    #[serde(default)]
    pub body: Option<serde_json::Value>,

    /// 该子命令自己的参数 JSON Schema（调用时校验 `arguments`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters_schema: Option<serde_json::Value>,
    /// Optional JSON pointer used to extract a subset from JSON response.
    #[serde(default)]
    pub response_json_pointer: Option<String>,
}

/// HTTP 自建工具配置（存于 `ToolPo.config`）。
///
/// 形态：**一个工具壳 + 壳内一组子命令**。共享项（超时/响应上限/状态码/SSRF 边界/
/// 凭据声明）留在壳层，且不可被子命令覆盖——安全边界不能由下游接口配置绕过。
/// 由 `src/pkg/tool_registry/http.rs` 消费；前端 `frontend/src/components/create_tool_http.rs`
/// 对齐同一字段集。下沉 common 作为前后端共享 SSOT。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HttpToolConfig {
    /// 壳内子命令列表（至少一个；顺序即 schema 中 enum 的顺序）
    pub actions: Vec<HttpAction>,
    /// 壳级补充提示（用户填写；合入工具描述，不参与子命令分派）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hints: Option<String>,

    /// Per-tool timeout override.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Maximum response bytes accepted by the runtime.
    #[serde(default)]
    pub response_max_bytes: Option<usize>,

    /// Accepted HTTP status codes. Defaults will be decided by runtime.
    #[serde(default)]
    pub allowed_status_codes: Option<Vec<u16>>,

    /// Domain allow-list for SSRF protection.
    #[serde(default)]
    pub allowed_domains: Option<Vec<String>>,
    /// Domain deny-list for SSRF protection.
    #[serde(default)]
    pub blocked_domains: Option<Vec<String>>,
    /// Explicit risk-acknowledgement switch for localhost/private-network targets.
    /// Defaults to false when omitted.
    #[serde(default)]
    pub allow_local_network: Option<bool>,

    /// Credential requirements (type-level; sensitive header/query injection
    /// is only allowed through these bindings, D15).
    ///
    /// 仅工具维度：注入值对所有子命令一致生效；action 级注入属后续扩展。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_requirements: Vec<crate::models::CredentialRequirement>,

    /// 动态请求头注入（工具壳级）：header 名 → 值模板。
    ///
    /// 值模板支持 `{{match.<key>}}`（从 `RequestContext::match_vars`，即 Reflex 产物
    /// `artifact.match` 取值）与 `{{args.<key>}}`（从本次工具调用入参取值，大脑直接
    /// 调用时用它传临时 token 等动态值）。工具内不同子命令不一定都需要完整头集合，
    /// 因此变量缺失 / 为空时**忽略该注入头**继续请求（让下游真实报错暴露出来）；
    /// 仅非标量参数等形态错误才本地失败。
    /// 敏感头（token / cookie / authorization …）只能经本字段或 `credential_requirements`
    /// 注入，禁止写进 `headers` 静态模板。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub header_injections: BTreeMap<String, String>,
}

impl HttpToolConfig {
    /// 子命令元信息视图（供 common 的壳 schema 组装/摘要渲染复用）
    pub fn action_specs(&self) -> Vec<crate::models::ShellActionSpec<'_>> {
        self.actions
            .iter()
            .map(|action| crate::models::ShellActionSpec {
                name: action.action.as_str(),
                description: action.description.as_str(),
                parameters_schema: action.parameters_schema.as_ref(),
            })
            .collect()
    }

    /// 派生的 LLM 可见参数 schema（`{action, arguments}` 两字段，禁止按子命令摊成 oneOf）
    pub fn derived_parameters_schema(&self) -> serde_json::Value {
        crate::models::compose_shell_schema(&self.action_specs())
    }
}

/// 对局变量模板占位符前缀：`{{match.<key>}}`（配置期校验与运行时渲染共用单点）。
pub const MATCH_PLACEHOLDER_PREFIX: &str = "match.";

/// 工具调用参数模板占位符前缀：`{{args.<key>}}`（大脑 / 脚本调用工具时的动态入参，
/// 如大脑调用前刚拿到的临时 token / 房间号；与对局变量共用注入模板语法）。
pub const ARGS_PLACEHOLDER_PREFIX: &str = "args.";

/// 解析注入模板占位符，返回完整占位符名列表（`match.<key>` / `args.<key>`）。
pub fn parse_injection_template_keys(template: &str) -> Result<Vec<String>, String> {
    let mut keys = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("}}") else {
            return Err("占位符未闭合（缺少 }}）".to_string());
        };
        let placeholder = &after_start[..end];
        injection_placeholder_key(placeholder)?;
        keys.push(placeholder.to_string());
        rest = &after_start[end + 2..];
    }
    if rest.contains("}}") {
        return Err("存在多余的 }}".to_string());
    }
    Ok(keys)
}

/// 渲染注入模板（HTTP `header_injections` / Shell `env_injections`）：
/// - `{{match.<key>}}` 从对局变量表取值（Reflex 产物 `artifact.match`）
/// - `{{args.<key>}}` 从本次工具调用入参取值（仅标量；大脑直接调用时传动态值）
///
/// 缺失变量 / 非标量参数直接报错（不注入空串，避免把错值发给下游）。
pub fn render_injection_template(
    template: &str,
    match_vars: &BTreeMap<String, String>,
    args: &serde_json::Value,
) -> Result<String, String> {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("}}") else {
            return Err("占位符未闭合（缺少 }}）".to_string());
        };
        let placeholder = &after_start[..end];
        injection_placeholder_key(placeholder)?;
        let value = if let Some(key) = placeholder.strip_prefix(MATCH_PLACEHOLDER_PREFIX) {
            match_vars
                .get(key)
                .ok_or_else(|| format!("缺少对局变量 match.{key}"))?
                .clone()
        } else if let Some(key) = placeholder.strip_prefix(ARGS_PLACEHOLDER_PREFIX) {
            let raw = args
                .as_object()
                .and_then(|object| object.get(key))
                .ok_or_else(|| format!("缺少调用参数 args.{key}"))?;
            match raw {
                serde_json::Value::String(text) => text.clone(),
                serde_json::Value::Number(number) => number.to_string(),
                serde_json::Value::Bool(flag) => flag.to_string(),
                _ => return Err(format!("调用参数 args.{key} 必须是字符串/数字/布尔值")),
            }
        } else {
            unreachable!("injection_placeholder_key 已校验命名空间");
        };
        rendered.push_str(&value);
        rest = &after_start[end + 2..];
    }
    if rest.contains("}}") {
        return Err("存在多余的 }}".to_string());
    }
    rendered.push_str(rest);
    Ok(rendered)
}

/// 宽松渲染动态注入模板（HTTP `header_injections` 用）：工具内不同子命令不一定都需要
/// 完整的注入头集合，因此缺失/为空时忽略该头而不是本地失败，让下游真实报错暴露出来。
///
/// - 模板引用的任一占位符缺失、为 `null` 或值为空串 → 返回 `Ok(None)`（调用方跳过注入）
/// - 渲染结果本身为空串 → 返回 `Ok(None)`
/// - 模板语法错误 / 入参非标量 → 仍返回 `Err`
pub fn render_optional_injection_template(
    template: &str,
    match_vars: &BTreeMap<String, String>,
    args: &serde_json::Value,
) -> Result<Option<String>, String> {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("}}") else {
            return Err("占位符未闭合（缺少 }}）".to_string());
        };
        let placeholder = &after_start[..end];
        injection_placeholder_key(placeholder)?;
        let value = if let Some(key) = placeholder.strip_prefix(MATCH_PLACEHOLDER_PREFIX) {
            match_vars
                .get(key)
                .filter(|value| !value.is_empty())
                .cloned()
        } else if let Some(key) = placeholder.strip_prefix(ARGS_PLACEHOLDER_PREFIX) {
            match args.as_object().and_then(|object| object.get(key)) {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(text)) => (!text.is_empty()).then(|| text.clone()),
                Some(serde_json::Value::Number(number)) => Some(number.to_string()),
                Some(serde_json::Value::Bool(flag)) => Some(flag.to_string()),
                Some(_) => return Err(format!("调用参数 args.{key} 必须是字符串/数字/布尔值")),
            }
        } else {
            unreachable!("injection_placeholder_key 已校验命名空间");
        };
        let Some(value) = value else {
            return Ok(None);
        };
        rendered.push_str(&value);
        rest = &after_start[end + 2..];
    }
    if rest.contains("}}") {
        return Err("存在多余的 }}".to_string());
    }
    rendered.push_str(rest);
    if rendered.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(rendered))
    }
}

/// 校验单个占位符形态（仅接受 `match.<key>` / `args.<key>`，拒绝空白/裸 key/未闭合形态）。
fn injection_placeholder_key(placeholder: &str) -> Result<(), String> {
    if placeholder.trim() != placeholder {
        return Err("占位符不允许含空白".to_string());
    }
    let key = placeholder
        .strip_prefix(MATCH_PLACEHOLDER_PREFIX)
        .or_else(|| placeholder.strip_prefix(ARGS_PLACEHOLDER_PREFIX))
        .ok_or_else(|| {
            format!(
                "不支持的占位符 {{{{{placeholder}}}}}（仅支持 {{{{match.<key>}}}} / {{{{args.<key>}}}}）"
            )
        })?;
    if key.is_empty()
        || key
            .chars()
            .any(|c| c.is_whitespace() || c == '{' || c == '}')
    {
        return Err(format!("非法占位符 {{{{{placeholder}}}}}"));
    }
    Ok(())
}

/// 校验注入模板表（HTTP `header_injections` / Shell `env_injections`，前后端共用单点）。
///
/// - 目标名非空且无首尾空白（header / env 名格式由各自配置校验再判）
/// - 值模板必须至少含一个 `{{match.<key>}}` 或 `{{args.<key>}}`，且不允许其它命名空间或未闭合占位符
/// - 敏感目标名（authorization / cookie / token …）的值必须全部由占位符拼成
///   （允许 `Bearer {{match.token}}` / `sid={{args.sid}}` 等 scheme / 键名包装），
///   不得混入字面量密钥
pub fn validate_injection_templates(
    field: &str,
    injections: &BTreeMap<String, String>,
) -> Result<(), String> {
    for (name, template) in injections {
        if name.trim().is_empty() {
            return Err(format!("{field} 的注入目标名不能为空"));
        }
        if name.trim() != name {
            return Err(format!("{field} 的注入目标名不能含首尾空白: {name:?}"));
        }
        let keys = parse_injection_template_keys(template)
            .map_err(|msg| format!("{field}.{name}: {msg}"))?;
        if keys.is_empty() {
            return Err(format!(
                "{field}.{name}: 值必须至少包含一个 {{{{match.<key>}}}} 或 {{{{args.<key>}}}} 占位符"
            ));
        }
        crate::models::validate_sensitive_injection_template_key(
            name,
            &serde_json::Value::String(template.clone()),
        )
        .map_err(|msg| format!("{field}: {msg}"))?;
    }
    Ok(())
}

/// 校验 HTTP 子命令的静态 `headers` 模板（前后端共用单点）：
///
/// - 仅允许静态字面量，**不再支持 `{{args.x}}` 等占位符**（动态值改走 `header_injections`）
/// - 敏感头名禁止写死字面量（只能经 `header_injections` 或 `credential_requirements` 注入）
/// - 值必须是标量
///
/// ⚠️ header 名与字面量值的 HTTP 合法性由运行时用 `HeaderName` / `HeaderValue` 再校验。
pub fn validate_static_header_templates(template: &serde_json::Value) -> Result<(), String> {
    let serde_json::Value::Object(object) = template else {
        if template.is_null() {
            return Ok(());
        }
        return Err("http headers template must be an object".to_string());
    };
    for (key, value) in object {
        if key.contains("{{") || key.contains('}') {
            return Err(format!("http headers: 键名不允许占位符: {key}"));
        }
        if crate::models::is_sensitive_credential_name(key) {
            return Err(format!(
                "{key} 是敏感注入名，headers 中禁止写死字面量；\
                 请改用 header_injections（对局变量 {{{{match.<key>}}}}）或 credential_requirements 注入"
            ));
        }
        match value {
            serde_json::Value::String(text) => {
                if text.contains("{{") || text.contains("}}") {
                    return Err(format!(
                        "http headers.{key}: 不支持模板占位符；动态值请改用 header_injections"
                    ));
                }
            }
            serde_json::Value::Number(_) | serde_json::Value::Bool(_) | serde_json::Value::Null => {
            }
            _ => return Err(format!("http headers.{key}: 模板值必须是标量")),
        }
    }
    Ok(())
}

/// 校验 HTTP 工具各请求头来源不得重名（头名大小写不敏感，前后端共用单点）：
/// - `header_injections` 内部不得出现仅大小写不同的重复键
/// - `header_injections` 与 `credential_requirements` 的 Header 绑定不得重名
/// - 每个 action 的静态 `headers` 内部不得重名，也不得与全局注入来源重名
///
/// 不同 action 之间允许使用相同静态头（如都带 Content-Type）。
pub fn validate_http_header_collisions(config: &HttpToolConfig) -> Result<(), String> {
    use std::collections::HashMap;

    let mut global: HashMap<String, &'static str> = HashMap::new();
    for name in config.header_injections.keys() {
        let key = name.to_ascii_lowercase();
        if global.insert(key, "header_injections").is_some() {
            return Err(format!(
                "http header_injections 存在重复请求头（大小写不敏感）: {name}"
            ));
        }
    }
    for requirement in &config.credential_requirements {
        if let crate::models::CredentialBinding::Header { name } = &requirement.binding {
            let key = name.trim().to_ascii_lowercase();
            if let Some(previous) = global.get(&key) {
                return Err(format!(
                    "HTTP 请求头 {name} 同时由 credential_requirements 与 {previous} 声明，不能重名"
                ));
            }
            global.insert(key, "credential_requirements");
        }
    }
    for action in &config.actions {
        let Some(serde_json::Value::Object(headers)) = action.headers.as_ref() else {
            continue;
        };
        let mut static_names: HashMap<String, &str> = HashMap::new();
        for name in headers.keys() {
            let key = name.to_ascii_lowercase();
            if static_names.insert(key.clone(), name.as_str()).is_some() {
                return Err(format!(
                    "HTTP action {} 的 headers 存在重复请求头（大小写不敏感）: {name}",
                    action.action
                ));
            }
            if let Some(source) = global.get(&key) {
                return Err(format!(
                    "HTTP action {} 的静态 headers 与 {source} 重复声明请求头: {name}",
                    action.action
                ));
            }
        }
    }
    Ok(())
}

/// 校验 Shell 工具对局变量环境注入（前后端共用单点）：
/// 模板语法/敏感名 + 环境变量名合法性 + 不得占用 `AI_ORZ_*` 平台保留前缀 +
/// 不得与 `credential_requirements` 的 Env 绑定重名。
pub fn validate_shell_env_injections(config: &ShellToolConfig) -> Result<(), String> {
    validate_injection_templates("env_injections", &config.env_injections)?;
    for name in config.env_injections.keys() {
        if name.is_empty()
            || name
                .chars()
                .any(|c| c.is_whitespace() || c == '=' || c == '\0')
        {
            return Err(format!("invalid env variable name: {name}"));
        }
        if name.starts_with("AI_ORZ_") {
            return Err(format!(
                "env injection name '{name}' conflicts with reserved AI_ORZ_* platform env"
            ));
        }
    }
    for requirement in &config.credential_requirements {
        if let crate::models::CredentialBinding::Env { name } = &requirement.binding
            && config.env_injections.contains_key(name)
        {
            return Err(format!(
                "env variable '{name}' is declared by both env_injections and credential_requirements"
            ));
        }
    }
    Ok(())
}

/// 声明式 Shell 工具配置（存于 `ToolPo.config`）。
///
/// 由 `src/pkg/tool_registry/shell_tool.rs` 消费；前端 `frontend/src/components/create_tool_shell.rs`
/// 对齐同一字段集。下沉 common 作为前后端共享 SSOT。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShellToolConfig {
    /// 可执行文件（固定 program，模型不可指定；纯名称走 PATH 解析）
    pub program: String,
    /// argv 模板：支持 `{{args.x}}` 占位符，渲染后逐项传递（不经 shell 解释）
    #[serde(default)]
    pub args_template: Vec<String>,
    /// 工作目录（绝对路径；None = 继承父进程）
    pub working_dir: Option<String>,
    /// 执行超时毫秒（默认 60s，硬上限 10 分钟）
    pub timeout_ms: Option<u64>,
    /// 凭据需求声明（类型级；仅 Env binding，运行时按调用者身份解析后注入子进程 env）
    ///
    /// 由管理面 `CreateToolRequest` / `UpdateToolRequest` 的顶层同名字段归并写入，
    /// 声明本身非敏感（不含 credential_id / 凭据原文，D1）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_requirements: Vec<crate::models::CredentialRequirement>,

    /// 动态环境变量注入（工具级）：环境变量名 → 值模板。
    ///
    /// 值模板支持 `{{match.<key>}}`（从 `RequestContext::match_vars`，即 Reflex 产物
    /// `artifact.match` 取值）与 `{{args.<key>}}`（从本次工具调用入参取值）；渲染后注入
    /// 子进程 env。缺变量 / 非标量参数直接调用失败（不注入空串）。`AI_ORZ_*` 平台身份变量
    /// 仍由 `shell_env::resolve` 末位覆盖，不可被本字段改写。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env_injections: BTreeMap<String, String>,
}

/// MCP 壳的一个子命令：远端 server `tools/list` 返回的一个 tool 的快照。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct McpAction {
    /// 远端 tool 名（同时是 LLM 传入的 `action` 值）
    pub name: String,
    /// 远端描述（缺失时由同步侧补默认文案）
    #[serde(default)]
    pub description: String,
    /// 远端 inputSchema（调用时据此校验 `arguments`）
    #[serde(default = "empty_object_schema")]
    pub parameters_schema: serde_json::Value,
}

fn empty_object_schema() -> serde_json::Value {
    serde_json::json!({"type": "object", "properties": {}})
}

/// MCP 工具绑定配置（存于 `ToolPo.config`）。
///
/// 形态：**一个 MCP server = 一个工具壳**，壳内 `actions` 是该 server 的 tool 快照
/// （由 sync 独占写）。Server 连接/凭据/命令属于 `McpServerPo.config`，不得复制进
/// 工具 config。`hints` 归用户所有，sync 永不覆写。
///
/// `actions` 缺省为空仅用于容纳壳上线前的存量单 tool 记录（不再写入新值）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct McpToolConfig {
    /// ID of the MCP server/provider record.
    pub server_id: String,
    /// 壳内子命令（远端 tool 快照；sync 独占写）
    #[serde(default)]
    pub actions: Vec<McpAction>,
    /// 远端工具名 → 本地子命令名（仅在命名冲突时由管理员在同步弹窗指定）
    ///
    /// 归 sync 写、由同步预校验读取：存量值作为下一次同步的基线，因此一次指定后
    /// 后续同步自愈，不会每次都要重新弹窗。键是远端 `tools/list` 里的原名，
    /// 值是落进 `actions[].name` 的本地名；两者相同/等价时不入库。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub aliases: BTreeMap<String, String>,
    /// 壳级补充提示（用户所有权，sync 不覆盖）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hints: Option<String>,
}

impl McpToolConfig {
    /// 子命令元信息视图（供 common 的壳 schema 组装/摘要渲染复用）
    pub fn action_specs(&self) -> Vec<crate::models::ShellActionSpec<'_>> {
        self.actions
            .iter()
            .map(|action| crate::models::ShellActionSpec {
                name: action.name.as_str(),
                description: action.description.as_str(),
                parameters_schema: Some(&action.parameters_schema),
            })
            .collect()
    }

    /// 派生的 LLM 可见参数 schema（`{action, arguments}` 两字段）
    pub fn derived_parameters_schema(&self) -> serde_json::Value {
        crate::models::compose_shell_schema(&self.action_specs())
    }
}

/// `browser` 内置工具配置（存于 `ToolPo.config`）。
///
/// `browser` 是 CLI 型内置工具，config 为 CLI 通用字段集，键名与
/// [`crate::models::ToolPo::cli_command`] 等泛型访问器读取的键一致
/// （`command` / `timeout_ms` / `max_output_bytes` / `install_hint`）。
/// 下沉 common 作为前后端共享 SSOT。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct BrowserConfig {
    /// agent-browser 二进制名或绝对路径（None → 内置缺省命令兜底）
    pub command: Option<String>,
    /// 单次超时（毫秒，None → 内置缺省兜底）
    pub timeout_ms: Option<u64>,
    /// 输出截断上限（字节，None → 内置缺省兜底）
    pub max_output_bytes: Option<u64>,
    /// 未安装时的安装引导文案（None → 内置缺省兜底）
    pub install_hint: Option<String>,
    /// 显式注入 agent-browser 子进程的启动环境变量（key → value，管理员在配置页填写）
    ///
    /// 键须为 `AGENT_BROWSER_` 前缀——这是唯一硬约束：本字段经 `exec` 叠加注入子进程，
    /// 放开非前缀键等于允许覆盖 `PATH` / `LD_PRELOAD` 等系统变量劫持进程。前缀内的
    /// 具体变量（headed / CDP / 云浏览器 / 密钥等）一律开放，仅在配置页标注风险说明，
    /// 由管理员自行取舍——与 agent-browser CLI 天然具备的能力对齐。
    /// `None` = 不额外注入（仅继承服务进程环境，兼容存量 config）。
    ///
    /// 注意区分：`command` 是 CLI 本体（agent-browser）路径；本字段中的
    /// `AGENT_BROWSER_EXECUTABLE_PATH` 是浏览器内核（Chrome / Edge）路径。
    pub env: Option<HashMap<String, String>>,
    /// 是否允许 Agent 用 `open` 访问 localhost / 字面内网地址（默认允许）
    ///
    /// 默认（None）放行，开箱即可用 Agent 测试本机 dev server / 内网页面——前期效率优先，
    /// 不为 CLI 本就支持的能力设置默认障碍。仅在配置页显式填 `false` 才收紧为仅公网。
    /// Agent 调用参数无法覆盖。云元数据端点（169.254.169.254 等）不受此开关影响，
    /// 任何情况下都拒绝。仅做字面检查，完整边界另见 A-设计红线 17。
    pub allow_local_network: Option<bool>,
    /// 禁止执行的 agent-browser 子命令黑名单（None / 空 = 不屏蔽，CLI 全部开放）
    ///
    /// 与「默认全开放」定位一致：CLI 天然具备的能力一律可用，管理员只把**明确有风险**的
    /// 命令列进来屏蔽（如 eval），不必枚举其余全部命令；CLI 升级新增命令默认可用。
    /// 这是管理员级可选配置，Agent 调用参数无法覆盖。
    pub disabled_commands: Option<Vec<String>>,
    /// 是否允许 browser `open` 使用 `file://` 打开本地 HTML（默认放行，可选收紧）
    ///
    /// 与 `fs_read`/`fs_write` 的默认作用域对齐：数据根（`base_data_path`）内的本地文件
    /// 默认可被 Agent 打开渲染。真正的边界是**目录限定**——`file://` 路径必须经
    /// canonicalize 后落在数据根或 `allowed_file_dirs` 内，数据根外（/etc/passwd、
    /// 其他用户目录、私钥等）一律拒，这才是防本地数据外带的关键机制，不靠总开关。
    /// 仅当部署环境需要完全禁用 `file://` 时，管理员才显式填 `false`（Agent 不可覆盖）。
    pub allow_file_url: Option<bool>,
    /// `file://` 允许访问的目录白名单（绝对路径或相对 `base_data_path` 的路径）
    ///
    /// 仅在 `allow_file_url=true` 时生效。为空时只允许 `base_data_path` 内的文件；
    /// 配置后叠加允许所列目录。路径经 canonicalize 后按 `starts_with` 校验，符号链接
    /// 逃逸与 `../` 穿越均被拒。与 fs_read/shell 的 `additional_allowed_paths` 语义一致。
    pub allowed_file_dirs: Option<Vec<String>>,
}

/// `desktop` 内置工具配置（存于 `ToolPo.config`）。
///
/// 包装 agent-desktop CLI 的配置管理层：只管运行条件（命令路径 / 超时 / 输出上限 /
/// 安装引导）与可选策略（子命令黑名单），不替用户决定「CLI 哪些功能不许用」。
/// 与 [`BrowserConfig`] 同族但**各自独立**（工具之间不共享 config 字段）：desktop
/// 无 URL 入口、无 file:// 场景，故不含 env / allow_local_network / allow_file_url 等字段。
/// 下沉 common 作为前后端共享 SSOT；键名与 `ToolPo::cli_command` 等通用访问器一致。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct DesktopConfig {
    /// agent-desktop 二进制名或绝对路径（None → 内置缺省命令兜底）
    pub command: Option<String>,
    /// 单次超时（毫秒，None → 内置缺省兜底）
    pub timeout_ms: Option<u64>,
    /// 输出截断上限（字节，None → 内置缺省兜底）
    pub max_output_bytes: Option<u64>,
    /// 未安装时的安装引导文案（None → 内置缺省兜底）
    pub install_hint: Option<String>,
    /// 禁止执行的子命令黑名单（None / 空 = 不屏蔽，CLI 全部开放）
    ///
    /// 与 browser 一致：默认全开放，管理员只拉黑明确有风险的命令。Agent 参数无法覆盖。
    pub disabled_commands: Option<Vec<String>>,
}

/// 网络搜索工具（`tavily_search` / `doubao_search`）配置（存于 `ToolPo.config`）。
///
/// 两者的 config 形状一致（仅请求超时），合并为单一结构体下沉 common 作为前后端共享
/// SSOT：后端 `src/pkg/tool_registry/{tavily_search,doubao_search}.rs` 消费，前端
/// `frontend/src/pages/finance/tool_detail.rs` 的搜索工具表单对齐同一键名。
///
/// 超时缺省值各工具不同（`tavily_search` 15s / `doubao_search` 20s），故字段为
/// `Option`，缺省由各工具自身常量兜底（与 [`BrowserConfig`] 同构）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct SearchToolConfig {
    /// 单次请求超时（毫秒，None → 各工具内置缺省兜底）
    pub timeout_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_federation_base_url_explicit_wins() {
        let cfg = ServerConfig {
            public_base_url: Some("https://orz.example.com/".to_string()),
            ..Default::default()
        };
        assert_eq!(cfg.federation_base_url(), "https://orz.example.com");
    }

    #[test]
    fn test_federation_base_url_derive_wildcard_listen() {
        let cfg = ServerConfig {
            public_base_url: None,
            listen_addr: "0.0.0.0:3000".to_string(),
            timezone: default_timezone(),
            ..Default::default()
        };
        assert_eq!(cfg.federation_base_url(), "http://127.0.0.1:3000");
    }

    #[test]
    fn test_federation_base_url_derive_ipv6_wildcard() {
        let cfg = ServerConfig {
            public_base_url: None,
            listen_addr: "[::]:8080".to_string(),
            timezone: default_timezone(),
            ..Default::default()
        };
        assert_eq!(cfg.federation_base_url(), "http://127.0.0.1:8080");
    }

    #[test]
    fn test_federation_base_url_derive_explicit_host() {
        let cfg = ServerConfig {
            public_base_url: None,
            listen_addr: "192.168.1.10:3000".to_string(),
            timezone: default_timezone(),
            ..Default::default()
        };
        assert_eq!(cfg.federation_base_url(), "http://192.168.1.10:3000");
    }

    #[test]
    fn test_cookie_secure_explicit_wins() {
        let on = ServerConfig {
            cookie_secure: Some(true),
            ..Default::default()
        };
        let off = ServerConfig {
            cookie_secure: Some(false),
            trust_proxy: true,
            ..Default::default()
        };
        assert!(on.cookie_secure(None), "显式 true 与代理状态无关");
        assert!(!off.cookie_secure(Some("https")), "显式 false 覆盖自动判定");
    }

    #[test]
    fn test_cookie_secure_auto_only_when_trust_proxy() {
        let behind_proxy = ServerConfig {
            trust_proxy: true,
            ..Default::default()
        };
        assert!(behind_proxy.cookie_secure(Some("https")));
        assert!(!behind_proxy.cookie_secure(Some("http")));
        assert!(!behind_proxy.cookie_secure(None));

        // 直连暴露场景：X-Forwarded-Proto 可被客户端伪造，一律不采信
        let direct = ServerConfig {
            trust_proxy: false,
            ..Default::default()
        };
        assert!(!direct.cookie_secure(Some("https")));
    }
}
