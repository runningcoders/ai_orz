//! 策略脚本片段 DTO（前后端共用契约）。
//!
//! 片段是**可复用函数库**：存在 `rule_fragments.kind='script'`，编译成静态模块后由
//! 其他脚本以 `命名空间::函数` 调用（如 `frame_lib::parse(input.signal.payload)`）。
//!
//! 约束（双端共享语义，后端强校验）：
//! - 命名空间必须是合法 rhai 标识符（字母 / 下划线开头，只含字母数字下划线）；
//! - `builtin.` 前缀为系统保留，工具侧只读，不可写；
//! - 片段自包含，不引用其他片段命名空间（避免隐式顺序依赖）。

use ai_orz_macros::Params;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::api::PaginationParams;

/// 系统保留命名空间前缀：内置策略脚本与内置片段都归 seed 所有。
///
/// 策略资产（`policy_sets`）用 `builtin.xxx.script`；脚本片段（`rule_fragments`）则用
/// [`POLICY_BUILTIN_FRAGMENT_PREFIX`]——片段名同时是 rhai 命名空间，而 `ns::fn` 的
/// 命名空间**不能带点**（点会被解析成属性访问，`builtin.x::f()` 直接语法错误）。
pub const POLICY_BUILTIN_PREFIX: &str = "builtin.";

/// 内置脚本片段的命名空间前缀（片段名即命名空间，只能用下划线）。
pub const POLICY_BUILTIN_FRAGMENT_PREFIX: &str = "builtin_";

/// 是否系统内置资产（两种载体各自的前缀）。
pub fn is_builtin_asset(name: &str) -> bool {
    name.starts_with(POLICY_BUILTIN_PREFIX) || name.starts_with(POLICY_BUILTIN_FRAGMENT_PREFIX)
}

/// 保存（新建或覆盖）脚本片段。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, Params)]
pub struct SavePolicyFragmentRequest {
    /// 命名空间名（脚本里写 `<name>::fn()`）
    pub name: String,
    /// rhai 源码：纯函数库，至少定义一个 `fn`
    pub body: String,
    /// 人类可读说明（Agent 靠它判断能不能复用）
    pub description: Option<String>,
    /// 域标签，便于按场景过滤
    pub domain_tags: Option<Vec<String>>,
}

/// 保存结果
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SavePolicyFragmentResponse {
    /// 命名空间名
    pub name: String,
    /// 落库后的版本号（覆盖写入自增）
    pub version: i64,
}

/// 单个片段的路径参数
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, Params)]
pub struct PolicyFragmentPath {
    /// 命名空间名
    #[param(source = "path")]
    pub name: String,
}

/// 片段详情（含源码，供读取 / 复制 / 修）
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PolicyFragmentDetail {
    /// 命名空间名（脚本里写 `<name>::fn()`）
    pub name: String,
    /// rhai 源码正文
    pub body: String,
    /// 人类可读说明
    pub description: String,
    /// 域标签
    pub domain_tags: Vec<String>,
    /// 1=启用，0=停用
    pub status: i32,
    /// 版本号
    pub version: i64,
    /// 最后更新时间（毫秒时间戳）
    pub updated_at: i64,
    /// 系统资产：只读
    pub builtin: bool,
}

/// 片段列表请求
///
/// 只列**启用**片段（停用即不可见，与策略资产既有语义一致）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, Params)]
pub struct ListPolicyFragmentsRequest {
    /// 按名字 / 说明模糊过滤
    pub keyword: Option<String>,
    /// 分页参数（limit / offset）
    #[serde(flatten)]
    pub pagination: PaginationParams,
}

/// 列表项：不带正文，避免一次拉全量源码
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PolicyFragmentSummary {
    /// 命名空间名
    pub name: String,
    /// 人类可读说明
    pub description: String,
    /// 域标签
    pub domain_tags: Vec<String>,
    /// 1=启用，0=停用
    pub status: i32,
    /// 版本号
    pub version: i64,
    /// 最后更新时间（毫秒时间戳）
    pub updated_at: i64,
    /// 系统资产：只读
    pub builtin: bool,
}

/// 片段列表响应
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ListPolicyFragmentsResponse {
    /// 当前页片段
    pub items: Vec<PolicyFragmentSummary>,
    /// 过滤后的总条数（分页前）
    pub total: usize,
}

/// 停用片段结果：`changed=false` 表示本来就不存在或已停用
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DisablePolicyFragmentResponse {
    /// 是否确实发生了状态变更
    pub changed: bool,
}

/// 片段命名空间校验：必须是合法 rhai 标识符且非系统保留前缀。
///
/// 前后端共用这一份规则，避免前端放过、后端拒绝的口径漂移。
pub fn validate_fragment_namespace(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("脚本片段命名空间不能为空".to_string());
    }
    if name.starts_with(POLICY_BUILTIN_PREFIX) {
        return Err(format!(
            "`{POLICY_BUILTIN_PREFIX}` 是系统保留前缀，脚本片段不能占用：{name}"
        ));
    }
    if name.starts_with(POLICY_BUILTIN_FRAGMENT_PREFIX) {
        return Err(format!(
            "`{POLICY_BUILTIN_FRAGMENT_PREFIX}` 是系统内置片段命名空间，不能覆盖：{name}"
        ));
    }
    let mut chars = name.chars();
    let head_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let tail_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !head_ok || !tail_ok {
        return Err(format!(
            "命名空间必须是合法标识符（字母或下划线开头，只含字母/数字/下划线）：{name}"
        ));
    }
    if RHAI_RESERVED.contains(&name) {
        return Err(format!("命名空间不能是 rhai 保留字：{name}"));
    }
    Ok(())
}

/// rhai 保留字：用作命名空间会让 `ns::fn()` 解析歧义。
const RHAI_RESERVED: &[&str] = &[
    "as", "break", "catch", "const", "continue", "do", "else", "eval", "export", "false", "fn",
    "for", "global", "if", "import", "in", "let", "loop", "null", "private", "return", "shared",
    "static", "switch", "this", "throw", "true", "try", "until", "while",
];

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
