//! 内置策略资产 seed：启动时同步进 `policy_sets`。
//!
//! ⚠️ 语义（用户 2026-11-30 拍板，2026-12-08 脚本化后沿用）：
//! - DB 是策略资产的源头（改脚本即改行为），seed 在记录缺失时插入；
//! - 未手改的系统脚本（`created_by='system'` 且 `updated_by IS NULL`）随版本升级源码；
//! - 用户 / Agent 改过（`updated_by` 非空）或已停用（`status=0`）的记录一律保留，绝不覆盖。
//!
//! 分层：本模块只产出 PO 快照（数据），补缺失在 DAO、升级在 DAL 的 `seed_builtin`，
//! 编排在 domain 的 `init_base_data()`。脚本资产落在 `policy_sets`（`kind='script'`），
//! `body` 直接存脚本源码；运行时按名读取，不在代码里保留运行时副本。

use crate::models::policy::{PolicySetPo, RuleFragmentPo};
use crate::pkg::policy::builtin_fragments as fragments;
use crate::pkg::policy::builtin_scripts as scripts;
use crate::service::dao::policy::PolicyConfigSnapshot;

const SEED_OWNER: &str = "system";
const RUNTIME_DOMAIN: &str = r#"["runtime"]"#;
const SHARED_DOMAIN: &str = r#"["shared"]"#;

fn seed_ts() -> i64 {
    common::constants::utils::current_timestamp_ms()
}

/// 一条脚本资产的 PO 快照。
fn script_set(name: &str, source: &str, output_kind: &str, description: &str) -> PolicySetPo {
    PolicySetPo {
        id: format!("seed-set-{name}"),
        name: name.to_string(),
        kind: "script".to_string(),
        body: source.to_string(),
        output_kind: output_kind.to_string(),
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

/// 一条内置脚本片段的 PO 快照（`rule_fragments.kind='script'`）。
fn shared_fragment(name: &str, source: &str, description: &str) -> RuleFragmentPo {
    RuleFragmentPo {
        id: format!("seed-fragment-{name}"),
        name: name.to_string(),
        kind: "script".to_string(),
        body: source.to_string(),
        required_facts: "[]".to_string(),
        domain_tags: SHARED_DOMAIN.to_string(),
        description: description.to_string(),
        version: 1,
        status: 1,
        created_at: seed_ts(),
        updated_at: seed_ts(),
        created_by: Some(SEED_OWNER.to_string()),
        updated_by: None,
    }
}

/// 内置策略资产快照：全部策略引擎的初始脚本 + 脚本基础库片段。
///
/// ⚠️ 名字必须是新 ID：老版本 seed 已用 `think_exit` / 各静态规则集的名字
/// 写入过行，`seed_if_absent` 按 name 判重，同名会被老行挡住、脚本永远插不进去。
/// 旧行原样保留，不迁移、不覆盖。
pub fn builtin_policies() -> PolicyConfigSnapshot {
    PolicyConfigSnapshot {
        definitions: Vec::new(),
        fragments: fragments::BUILTIN_FRAGMENTS
            .iter()
            .map(|fragment| shared_fragment(fragment.name, fragment.body, fragment.description))
            .collect(),
        sets: vec![
            script_set(
                scripts::THINK_EXIT_SCRIPT_NAME,
                scripts::THINK_EXIT_SCRIPT,
                "ids",
                "think_loop 退出裁决脚本（声明顺序即优先级）",
            ),
            script_set(
                scripts::SHELL_POLICY_SCRIPT_NAME,
                scripts::SHELL_POLICY_SCRIPT,
                "verdict",
                "shell 拦截裁决脚本（Deny/Confirm/Audit 优先级）",
            ),
            script_set(
                scripts::WAKE_GATE_SCRIPT_NAME,
                scripts::WAKE_GATE_SCRIPT,
                "verdict",
                "唤醒前置门闩脚本（跳过唤醒的判据与优先级）",
            ),
            script_set(
                scripts::MESSAGE_ROUTE_SCRIPT_NAME,
                scripts::MESSAGE_ROUTE_SCRIPT,
                "verdict",
                "Final 自动回发路由脚本（哨兵以外的来源/类型规则）",
            ),
            script_set(
                scripts::COMPACTION_SCRIPT_NAME,
                scripts::COMPACTION_SCRIPT,
                "ids",
                "记忆分流脚本（是否走 LLM 压缩）",
            ),
            script_set(
                scripts::COLLABORATION_PRESSURE_SCRIPT_NAME,
                scripts::COLLABORATION_PRESSURE_SCRIPT,
                "verdict",
                "协作压力档位脚本（动作 + 配套提示词）",
            ),
        ],
    }
}
