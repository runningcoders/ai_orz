//! 反射旁路的**编译产物**（结构化 JSON 索引 + 三份产物文件）
//!
//! Reflex 模式下，用户指导消息不走常规唤醒，而是进入旁路大脑（复用思考图、
//! Reflex 场景提示词 + FS / 产物 / 项目任务 / 神经工具集）。旁路大脑把「玩哪款游戏 /
//! 加载哪些技能」写成**索引 JSON** 落到固定锚点，再把三份**编译产物**写到同目录：
//!
//! | 文件 | 角色 |
//! |---|---|
//! | `artifact.json` | 索引：game_id / skills + 变更说明 |
//! | `manual.md` | 战术手册：理念 / 打法思路，**给旁路大脑读** |
//! | `game_manual.md` | 游戏说明书：该游戏支持的**全部操作**，对齐规则集动作定义 |
//! | `ruleset.json` | 规则集：`ReflexRulesetSource` 信封，纯计算规则，**只给引擎执行** |
//!
//! ⚠️ **编译产物不进 Prompt**：Prompt 只注入 build 号 + 三份相对路径，Agent 需要时用
//! `fs_read` 自查；改产物即 `fs_write` 覆盖对应文件（贴补丁），不需要 diff 引擎。
//! 规则集尤其不进上下文——它只是计算规则，小脑用的是它的**结算结果**（命中分支 /
//! 优先级 / 置信度），那些已经写进 trace 与决策 DTO。
//!
//! ⚠️ **生效语义（工作区暂存 → 编译发布 → 任务产物权威）**：Agent 在
//! `users/{uid}/agents/{agent}/work/reflex/` 自由编辑（暂存），注册索引 `artifact.json` 即触发编译发布：
//! 框架把三份正文与从技能协议编译出的 `protocol.json` 按名称约定 upsert 到**任务产物**，
//! 之后宿主只从任务产物加载（`ReflexHost::refresh_artifact_scoped`）。任一产物变更即换
//! 整份快照 + 失效规则集缓存；坏规则树保留上一版，不打断快通道。宿主不轮询文件 mtime。
//!
//! ⚠️ **两阶段思考**：过程中给编译产物贴补丁（即时生效）；退出时整体复盘，把经验
//! 写回技能（`update_skill_file_content`）与知识图谱（neural 工具）。主干仍是权威源，
//! 产物是可丢弃、可覆盖的运行态快照。
//!
//! ⚠️ 一个 Reflex Agent 同一时刻只服务一款游戏：锚点按 agent_id 唯一，后一次反思
//! 覆盖前一次产物；切游戏先退出 reflex 再重新进入，不做多任务并行选路。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use common::constants::utils::current_timestamp_ms;
use serde::{Deserialize, Serialize};

use super::reflex_ruleset_source::ReflexRulesetSource;

/// 产物索引文件名（相对 agent workspace 的固定锚点）
pub const REFLEX_ARTIFACT_FILE: &str = "artifact.json";
/// 战术手册文件名（理念 / 打法，旁路大脑读）
pub const REFLEX_MANUAL_FILE: &str = "manual.md";
/// 游戏说明书文件名（操作全集，对齐规则集动作定义）
pub const REFLEX_GAME_MANUAL_FILE: &str = "game_manual.md";
/// 编译规则集文件名（`ReflexRulesetSource` 信封，只给引擎）
pub const REFLEX_COMPILED_RULESET_FILE: &str = "ruleset.json";
/// 输入协议快照文件名（框架从技能 `game.protocol.json` 编译生成，只读）
pub const REFLEX_PROTOCOL_FILE: &str = "protocol.json";

/// 任务产物名称约定：索引
pub const REFLEX_ARTIFACT_NAME: &str = "reflex-artifact";
/// 任务产物名称约定：战术手册
pub const REFLEX_MANUAL_NAME: &str = "reflex-manual";
/// 任务产物名称约定：游戏说明书
pub const REFLEX_GAME_MANUAL_NAME: &str = "reflex-game-manual";
/// 任务产物名称约定：编译规则集
pub const REFLEX_RULESET_NAME: &str = "reflex-ruleset";
/// 任务产物名称约定：输入协议快照
pub const REFLEX_PROTOCOL_NAME: &str = "reflex-protocol";

/// 产物所在子目录（相对 agent workspace）
pub const REFLEX_ARTIFACT_DIR: &str = "reflex";

/// 反射产物的任务上下文：任务产物是权威加载源，工作区只是编译前的暂存。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflexArtifactScope {
    pub project_id: String,
    pub task_id: String,
}
/// 反射产物在标准产物事件里的分类标识（`artifact.*` 事件按它路由）
pub const REFLEX_ARTIFACT_KIND: &str = "reflex";
/// 三份编译产物的稳定顺序（算 build 号、枚举路径都按这个顺序）。
pub const COMPILED_FILES: [&str; 3] = [
    REFLEX_MANUAL_FILE,
    REFLEX_GAME_MANUAL_FILE,
    REFLEX_COMPILED_RULESET_FILE,
];

/// 产物锚点绝对路径：`{base}/users/{uid}/agents/{agent_id}/work/reflex/artifact.json`
///
/// ⚠️ 必须与 `fs_write` / `register_artifact_from_path` 的**用户维度私有根**同口径：
/// 旧实现落系统维度 `{base}/agents/{aid}/work/...`，与 Agent 实际写入路径分裂，
/// 加载侧永远读不到索引（生产已实测）。
pub fn artifact_path(base: &Path, user_id: &str, agent_id: &str) -> PathBuf {
    compiled_path(base, user_id, agent_id, REFLEX_ARTIFACT_FILE)
}

/// 任一份编译产物的绝对路径（用户维度私有工作区）。
pub fn compiled_path(base: &Path, user_id: &str, agent_id: &str, filename: &str) -> PathBuf {
    crate::pkg::paths::user_agent_workspace(base, user_id, agent_id)
        .join(REFLEX_ARTIFACT_DIR)
        .join(filename)
}

/// 产物锚点的 `fs_read` / `fs_write` 路径（相对 agent workspace）。
pub const REFLEX_ARTIFACT_FS_PATH: &str = "reflex/artifact.json";

/// 产物锚点的 `register_artifact_from_path.source_path`（相对用户维度 agent 根
/// `users/{uid}/agents/{agent_id}`，保留 `work/` 前缀，与 fs_write 的落点对齐）。
pub const REFLEX_ARTIFACT_SOURCE_PATH: &str = "work/reflex/artifact.json";

/// 三份编译产物的 `fs_read` / `fs_write` 路径（相对 agent workspace）。
pub fn compiled_fs_path(filename: &str) -> String {
    format!("{REFLEX_ARTIFACT_DIR}/{filename}")
}

/// 三份编译产物注册任务产物时的 source_path（相对用户维度 agent 根，带 `work/` 前缀）。
pub fn compiled_source_path(filename: &str) -> String {
    format!("work/{REFLEX_ARTIFACT_DIR}/{filename}")
}

/// 编译产物索引（磁盘 JSON 形状）。
///
/// `build` 与三份正文字段都标了 `#[serde(skip)]`：它们只在宿主内存快照里存在，
/// 既不落盘也不进 Agent 输出——Agent 只维护索引，正文由它用 FS 工具直接改文件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReflexArtifact {
    /// 产物 schema 版本，便于后续演进
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 当前正在玩的游戏 id（对应 GameProtocol.game_id / 反射技能 name）
    #[serde(default)]
    pub game_id: String,
    /// 展示用游戏名（可空）
    #[serde(default)]
    pub game_name: String,
    /// 要加载的反射技能 name 列表（这些技能声明规则集与输入协议）
    #[serde(default)]
    pub skills: Vec<String>,
    /// 反思 / 复盘结论（退出复盘写回技能 / 图谱的历史说明）
    #[serde(default)]
    pub reflection: String,
    /// 战术手册草案（复盘前**不生效**，不进快判执行路径）
    #[serde(default)]
    pub manual_draft: String,
    /// 规则集调整建议（复盘前**不写入**策略配置中心三表）
    #[serde(default)]
    pub ruleset_suggestions: Vec<RulesetSuggestion>,
    /// 主动拉取状态的配置（对局中定时调工具读状态；旁路大脑可随时改间隔，热更新）。
    /// 低频场景（私信 / 游戏内消息）不填，靠消息直投快通道即可。
    #[serde(default)]
    pub poll: Option<ReflexPollSpec>,
    /// 历史决策窗口时长（毫秒）：规则集 `hist_*` facts 覆盖的「前 N 秒」。
    /// 大脑按场景需要改它（更多上下文→调大），`fs_write` artifact.json 即热更新；
    /// 缺省 30 秒（常量在 `pkg::reflex`），运行时钳到 [1s, 5min]。
    /// ⚠️ 与 poll 间隔解耦：按时间而非帧数淘汰，调参后时间跨度不漂移。
    #[serde(default)]
    pub history_window_ms: Option<i64>,
    /// 索引写入时间（毫秒）
    #[serde(default = "current_timestamp_ms")]
    pub updated_at: i64,

    // ---- 以下只在宿主内存快照里存在：serde skip，不落盘、不进 Prompt ----
    /// 编译产物 build 号：三份正文的内容摘要，任一变更即变。
    /// 由宿主算，Agent 不维护；Prompt 里只显示这个号与路径。
    #[serde(skip)]
    pub build: String,
    /// `manual.md` 全文（战术理念，小脑裁决时按需取）
    #[serde(skip)]
    pub manual: String,
    /// `game_manual.md` 全文（操作全集，Agent 写规则时按需读）
    #[serde(skip)]
    pub game_manual: String,
    /// `ruleset.json` 解析出的可执行规则树信封
    #[serde(skip)]
    pub ruleset: Option<ReflexRulesetSource>,
    /// `protocol.json` 里的协议版本（框架生成快照）
    #[serde(skip)]
    pub protocol_version: u32,
    /// `protocol.json` 里平台侧基础操作键（bindings 的 key）
    #[serde(skip)]
    pub protocol_actions: Vec<String>,
    /// `protocol.json` 解析出的完整协议（编译快照，注册执行链路用）
    #[serde(skip)]
    pub protocol: Option<crate::pkg::adapter::game::GameProtocol>,
}

/// 规则集调整建议的操作（复盘时才执行，产物层只暂存）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RulesetChange {
    Add,
    #[default]
    Update,
    Remove,
}

/// 建议作用的配置面：对应策略配置中心三表。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RulesetTarget {
    Definition,
    #[default]
    Fragment,
    Set,
}

/// 一条可评审 / 可 diff 的规则集调整建议。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RulesetSuggestion {
    #[serde(default)]
    pub op: RulesetChange,
    #[serde(default)]
    pub target: RulesetTarget,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

impl RulesetSuggestion {
    /// 是否有足够信息进入复盘：删除只需目标名，增改还要非空对象载荷。
    pub fn is_actionable(&self) -> bool {
        if self.name.trim().is_empty() {
            return false;
        }
        match self.op {
            RulesetChange::Remove => true,
            _ => self.payload.as_object().is_some_and(|m| !m.is_empty()),
        }
    }
}

/// 主动拉取状态的配置（产物字段，旁路大脑用 fs_write 改 artifact.json 即热更新）。
///
/// ⚠️ 这是「读状态」工具的调度声明，不是动作本身：poll task 定时调 `tool_name`
/// 指向的平台工具，把响应按 `payload_pointer` 抠出载荷包成 `SensorSignal`，
/// 交回规则集快判。开局前后都是同一套机制，只是间隔由大脑按游戏节奏调整
/// （象棋 5s、即时对战 100ms 都可行）。真实 HTTP 协议在工具层，这里只认工具名。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReflexPollSpec {
    /// 拉取状态的平台工具名（`ToolDal::get_by_name` 解析，随工具配置变更生效）
    pub tool_name: String,
    /// 工具入参（如 `{"game_id":"chess"}`；空对象也合法）
    #[serde(default = "default_poll_args")]
    pub args: serde_json::Value,
    /// 拉取间隔毫秒（下限 500ms，防 Agent 写出 10ms 打爆工具）
    pub interval_ms: u64,
    /// 产出信号的形状：`source` / `kind` 交给规则集做事实键，payload 由响应抠取
    pub signal: ReflexPollSignalSpec,
    /// 是否启用。false = 会话内不启动 poll task（低频场景 / 暂停监听）
    #[serde(default)]
    pub enabled: bool,
}

impl ReflexPollSpec {
    /// 有效间隔：钳到 [100ms, 60s]。
    ///
    /// 下限从 500ms 放开是为了实时帧游戏：游戏给出 `recommended_poll_ms`
    /// （如 150ms/帧）时必须能一帧一读；上限防止配置失误让会话静默假死。
    pub fn effective_interval_ms(&self) -> u64 {
        self.interval_ms.clamp(100, 60_000)
    }

    /// 配置可用：启用 + 工具名非空 + 间隔 > 0。
    pub fn is_actionable(&self) -> bool {
        self.enabled && !self.tool_name.trim().is_empty() && self.interval_ms > 0
    }
}

/// poll 工具入参缺省值：空对象而不是 `null`，工具层按「无入参」统一处理。
fn default_poll_args() -> serde_json::Value {
    serde_json::json!({})
}

/// poll 产出 `SensorSignal` 的形状约定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReflexPollSignalSpec {
    /// 信号来源（规则集事实键 `source`，如 `game`）
    pub source: String,
    /// 信号类型（规则集事实键 `kind`，如 `state`）
    pub kind: String,
    /// 响应载荷的 JSON pointer（如 `/body/state`）；缺省取整个工具结果
    #[serde(default)]
    pub payload_pointer: Option<String>,
}

fn default_schema_version() -> u32 {
    3
}

impl Default for ReflexArtifact {
    fn default() -> Self {
        Self {
            schema_version: default_schema_version(),
            game_id: String::new(),
            game_name: String::new(),
            skills: Vec::new(),
            reflection: String::new(),
            manual_draft: String::new(),
            ruleset_suggestions: Vec::new(),
            poll: None,
            history_window_ms: None,
            updated_at: current_timestamp_ms(),
            build: String::new(),
            manual: String::new(),
            game_manual: String::new(),
            ruleset: None,
            protocol_version: 0,
            protocol_actions: Vec::new(),
            protocol: None,
        }
    }
}

impl ReflexArtifact {
    /// 索引是否包含可加载内容（game_id 或至少一个技能）
    pub fn has_loadable_content(&self) -> bool {
        !self.game_id.trim().is_empty() || !self.skills.is_empty()
    }

    /// 三份正文是否已加载（宿主内存快照已就绪）；缺规则集视为未编译完成。
    pub fn has_compiled_snapshot(&self) -> bool {
        self.ruleset.is_some()
    }

    /// 给 Prompt 的极简索引行：build 号 + game/skills + 产物路径 + 平台侧操作。
    /// ⚠️ 绝不拼三份正文——编译产物按需 `fs_read`，不进上下文。
    pub fn render_index(&self) -> String {
        let mut out = format!(
            "build: {}\ngame_id: {}\nskills: {:?}\n",
            if self.build.is_empty() {
                "(未编译)"
            } else {
                &self.build
            },
            self.game_id,
            self.skills,
        );
        out.push_str("编译产物（相对工作目录，按需 fs_read；改完 fs_write 覆盖即贴补丁）：\n");
        for (label, filename) in [
            ("战术手册", REFLEX_MANUAL_FILE),
            ("游戏说明书", REFLEX_GAME_MANUAL_FILE),
            ("规则集", REFLEX_COMPILED_RULESET_FILE),
            ("输入协议快照", REFLEX_PROTOCOL_FILE),
        ] {
            out.push_str(&format!("- {label}: `{}`\n", compiled_fs_path(filename)));
        }
        if self.protocol_actions.is_empty() {
            out.push_str(
                "平台侧基础操作: (协议快照无 bindings 或未编译，检查技能 game.protocol.json)\n",
            );
        } else {
            out.push_str(&format!(
                "平台侧基础操作（规则集 Act 的合法动作键）: {}\n",
                self.protocol_actions.join(", ")
            ));
        }
        out
    }
}

/// 由三份正文算 build 号：内容摘要，同一份内容跨重启稳定。
pub fn compute_build(manual: &str, game_manual: &str, ruleset_text: &str) -> String {
    let mut hasher = DefaultHasher::new();
    manual.hash(&mut hasher);
    game_manual.hash(&mut hasher);
    ruleset_text.hash(&mut hasher);
    format!("b{:016x}", hasher.finish())
}

#[cfg(test)]
#[path = "reflex_artifact_tests.rs"]
mod tests;
