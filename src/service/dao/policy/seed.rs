//! 内置策略配置 seed：启动时同步进三张表，**只补缺失、不覆盖**。
//!
//! ⚠️ 语义与内置工具同步相反（用户 2026-11-30 拍板）：
//! - 工具：代码定义是源头，每次启动强制刷新代码所有权字段；
//! - 策略：DB 是源头（改规则即改行为），seed 只在记录缺失时插入，
//!   已存在的记录（含用户手改过的）一律保留，绝不回写覆盖。
//!
//! 分层：本模块只产出 PO 快照（数据），同步逻辑在 DAO，编排在 domain 的
//! `init_all_base_data()`。规则树 JSON 里的 `Ref` 只在配置态存在，由 pkg 的
//! loader 在装载期展开。

use crate::models::policy::{PolicyDefinitionPo, PolicySetPo, RuleFragmentPo};
use crate::service::dao::policy::PolicyConfigSnapshot;

const SEED_OWNER: &str = "system";
const RUNTIME_DOMAIN: &str = r#"["runtime"]"#;

fn seed_ts() -> i64 {
    common::constants::utils::current_timestamp_ms()
}

fn definition(name: &str, kind: &str, params_json: &str, description: &str) -> PolicyDefinitionPo {
    PolicyDefinitionPo {
        id: format!("seed-def-{name}"),
        name: name.to_string(),
        kind: kind.to_string(),
        params_json: params_json.to_string(),
        required_facts: "[]".to_string(),
        domain_tags: RUNTIME_DOMAIN.to_string(),
        description: description.to_string(),
        version: 1,
        status: 1,
        created_at: seed_ts(),
        updated_at: seed_ts(),
        created_by: Some(SEED_OWNER.to_string()),
        updated_by: None,
    }
}

fn fragment(name: &str, tree_json: &str, description: &str) -> RuleFragmentPo {
    RuleFragmentPo {
        id: format!("seed-frag-{name}"),
        name: name.to_string(),
        tree_json: tree_json.to_string(),
        required_facts: "[]".to_string(),
        domain_tags: RUNTIME_DOMAIN.to_string(),
        description: description.to_string(),
        version: 1,
        status: 1,
        created_at: seed_ts(),
        updated_at: seed_ts(),
        created_by: Some(SEED_OWNER.to_string()),
        updated_by: None,
    }
}

// ⚠️ loader 的配置格式：叶子节点是单键 `{"Check":...}` / `{"Act":...}` / `{"Ref":...}`，
// **不包 `Action`**。`{"Action":{...}}` 是 `Behavior` 的 serde 格式（供 `RuleSet::from_json`
// 直接反序列化），只有不走 loader 的旧代码常量 `THINK_EXIT_RULES` 才用那种写法。
//
// 阈值守卫子树：`cfg.* Gte 1` 启用守卫 + `GteField` 命中 + Act。
// 内联完整 CheckSpec（含 GteField），因为 DAL 的算子解释器只覆盖简单比较。
const GUARD_CONTEXT_OVERFLOW: &str = r#"{"Sequence":[
    {"Check":{"fact":"cfg.context_overflow","op":{"Gte":1}}},
    {"Check":{"fact":"context_tokens","op":{"GteField":"cfg.context_overflow"}}},
    {"Act":"ContextOverflow"}
]}"#;

const GUARD_TIMEOUT: &str = r#"{"Sequence":[
    {"Check":{"fact":"cfg.timeout_secs","op":{"Gte":1}}},
    {"Check":{"fact":"elapsed_secs","op":{"GteField":"cfg.timeout_secs"}}},
    {"Act":"Timeout"}
]}"#;

const GUARD_TOKEN_BUDGET: &str = r#"{"Sequence":[
    {"Check":{"fact":"cfg.token_budget","op":{"Gte":1}}},
    {"Check":{"fact":"total_tokens","op":{"GteField":"cfg.token_budget"}}},
    {"Act":"TokenBudget"}
]}"#;

const GUARD_LLM_ERROR: &str = r#"{"Sequence":[
    {"Check":{"fact":"cfg.llm_error_budget","op":{"Gte":1}}},
    {"Check":{"fact":"llm_consecutive_errors","op":{"GteField":"cfg.llm_error_budget"}}},
    {"Act":"LlmErrorBudget"}
]}"#;

/// think_loop 退出裁决根树：OR = Select，声明顺序即优先级。
/// 简单判定用 `Ref` 指向 definitions；阈值守卫用 `Ref` 指向 fragments；
/// MaxRounds（无 0 禁用）与 NoProgress（动态工具名）内联。
const THINK_EXIT_SET: &str = r#"{"Select":[
    {"Sequence":[
        {"Ref":"builtin.user_cancel"},
        {"Act":"UserCancel"}
    ]},
    {"Sequence":[
        {"Ref":"builtin.final_answer"},
        {"Act":"FinalAnswer"}
    ]},
    {"Ref":"builtin.guard_context_overflow"},
    {"Sequence":[
        {"Check":{"fact":"round_number","op":{"GteField":"max_rounds"}}},
        {"Act":"MaxRounds"}
    ]},
    {"Ref":"builtin.guard_timeout"},
    {"Sequence":[
        {"Policy":"no_progress"},
        {"Act":"NoProgress"}
    ]},
    {"Ref":"builtin.guard_token_budget"},
    {"Ref":"builtin.guard_llm_error"}
]}"#;

/// 内置策略配置快照：2 个原子算子 + 4 个阈值守卫片段 + 1 个根树。
/// 展开后与代码常量 `THINK_EXIT_RULES` 等价（由影子测试保证）。
pub fn builtin_policies() -> PolicyConfigSnapshot {
    PolicyConfigSnapshot {
        definitions: vec![
            definition(
                "builtin.user_cancel",
                "bool",
                r#"{"metric":"user_cancel"}"#,
                "用户取消标志（AtomicBool 经 FactProvider 注入）",
            ),
            definition(
                "builtin.final_answer",
                "eq",
                r#"{"metric":"output_kind","value":"final"}"#,
                "模型输出 Final 即正常完成",
            ),
        ],
        fragments: vec![
            fragment(
                "builtin.guard_context_overflow",
                GUARD_CONTEXT_OVERFLOW,
                "上下文溢出守卫（0 = 未启用）",
            ),
            fragment(
                "builtin.guard_timeout",
                GUARD_TIMEOUT,
                "超时守卫（0 = 不限制）",
            ),
            fragment(
                "builtin.guard_token_budget",
                GUARD_TOKEN_BUDGET,
                "token 预算守卫（0 = 不启用）",
            ),
            fragment(
                "builtin.guard_llm_error",
                GUARD_LLM_ERROR,
                "LLM 连续错误预算守卫（0 = 不启用）",
            ),
        ],
        sets: vec![PolicySetPo {
            id: "seed-set-think_exit".to_string(),
            name: "think_exit".to_string(),
            tree_json: THINK_EXIT_SET.to_string(),
            output_kind: "action".to_string(),
            required_facts: "[]".to_string(),
            domain_tags: RUNTIME_DOMAIN.to_string(),
            description: "think_loop 退出裁决（8 个 OR 策略，声明顺序即优先级）".to_string(),
            version: 1,
            status: 1,
            created_at: seed_ts(),
            updated_at: seed_ts(),
            created_by: Some(SEED_OWNER.to_string()),
            updated_by: None,
        }],
    }
}
