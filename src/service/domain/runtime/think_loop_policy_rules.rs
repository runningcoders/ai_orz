//! think_loop 退出裁决的「动态脚本版」实现。
//!
//! 退出判断不再写死成策略组合，也不用规则集表达；脚本正文是策略配置中心里的
//! `policy_sets` 行（`name='builtin.think_exit.script'`、`kind='script'`），运行时按名读取并编译，
//! 再经 [`ScriptPolicy`] 接回 `Policy` 接口。
//!
//! ⚠️ DB 是唯一权威：脚本缺失 / kind 不对 / 编译失败都直接报错，绝不回退代码常量
//! 或规则集。
//!
//! 脚本输入 = 本轮 `Metrics` + 配置阈值 `cfg.*` + 外部 provider（`user_cancel`）
//! + 复杂子判断（`no_progress` 由现有策略算出 bool 后注入）。
//!
//! 脚本输出 = 命中的退出 id；空串 = 不退出。
//!
//! 分层：脚本是业务判断，放 domain；通用沙箱 / 输入输出适配在 pkg。

use crate::pkg::RequestContext;
use crate::pkg::policy::Policy;
use crate::pkg::policy::rule_set::{FactProvider, Facts, Judgement};
use crate::pkg::policy::script::ScriptPolicy;
use crate::pkg::policy::script_registry;
use crate::pkg::reflex::script::ScriptProgram;
use common::error::{Result, bail_err};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// 退出裁决脚本在策略配置中心的名字。
///
/// ⚠️ 与旧规则集 `think_exit` 刻意不同：`policy_sets.name` 全局唯一且 seed 只补缺失，
/// 同名会被存量规则集行挡住，脚本资产永远插不进来。
pub(crate) const THINK_EXIT_SCRIPT_NAME: &str =
    crate::pkg::policy::builtin_scripts::THINK_EXIT_SCRIPT_NAME;

/// 从策略配置中心读取并编译退出裁决脚本。
///
/// 失败即报错（缺记录 / kind 不是 script / 编译失败），由调用方向上传播；
/// 不做任何「回退到常量或规则集」的隐式兜底。
pub(crate) async fn load_exit_script(ctx: &RequestContext) -> Result<Arc<ScriptProgram>> {
    let dao = crate::service::dao::policy::sqlite::dao();
    let Some(po) = dao.get_set(ctx.clone(), THINK_EXIT_SCRIPT_NAME).await? else {
        bail_err!(
            Internal,
            "策略脚本 {} 不存在（策略配置中心未 seed 或已被停用）",
            THINK_EXIT_SCRIPT_NAME
        );
    };
    if po.kind != "script" {
        bail_err!(
            Internal,
            "策略集 {} 的 kind 是 {}，期望 script",
            THINK_EXIT_SCRIPT_NAME,
            po.kind
        );
    }
    let program = ScriptProgram::compile_with_shared(&po.body, &script_registry::shared_modules())
        .map_err(|e| {
            common::error::Error::internal(format!(
                "策略脚本 {} 编译失败：{e}",
                THINK_EXIT_SCRIPT_NAME
            ))
        })?;
    Ok(Arc::new(program))
}

/// 取消标志 provider：把 `AtomicBool` 投影成 `user_cancel` 事实，
/// 其余 Metrics 键值原样透传。演示「非 Metrics 事实源」的可插拔注入。
pub struct CancelFactProvider {
    cancel_flag: Arc<AtomicBool>,
}

impl CancelFactProvider {
    pub fn new(cancel_flag: Arc<AtomicBool>) -> Self {
        Self { cancel_flag }
    }
}

impl FactProvider for CancelFactProvider {
    fn collect(&self, metrics: &crate::pkg::policy::Metrics) -> Facts {
        let mut facts = metrics.to_facts();
        facts.insert(
            "user_cancel".to_string(),
            serde_json::json!(self.cancel_flag.load(Ordering::Relaxed)),
        );
        facts
    }
}

/// 用已编译的脚本构造 think_loop 退出裁决。
///
/// - `program`：策略配置中心读出的脚本（由 [`load_exit_script`] 负责异步装载）；
/// - `init_facts`：配置阈值（`cfg.*`），由调用方从 agent 配置解析后注入；
/// - `judgement`：让 `no_progress` 复用现有 NoProgressPolicy（动态工具名无法静态枚举）。
pub(crate) fn build_script_exit_policy(
    program: Arc<ScriptProgram>,
    init_facts: Facts,
    cancel_flag: Arc<AtomicBool>,
    judgement: Arc<dyn Judgement>,
) -> Box<dyn Policy> {
    Box::new(
        ScriptPolicy::new(
            "think_exit_script",
            "思考退出裁决（脚本）",
            "脚本版 think_loop 退出裁决",
            program,
            init_facts,
        )
        .with_fact_provider(Arc::new(CancelFactProvider::new(cancel_flag)))
        .with_judgement("no_progress", judgement)
        .with_required_metrics(vec![
            "user_cancel".into(),
            "output_kind".into(),
            "context_tokens".into(),
            "round_number".into(),
            "max_rounds".into(),
            "elapsed_secs".into(),
            "total_tokens".into(),
            "llm_consecutive_errors".into(),
            "no_progress".into(),
            "cfg.context_overflow".into(),
            "cfg.timeout_secs".into(),
            "cfg.token_budget".into(),
            "cfg.llm_error_budget".into(),
        ]),
    )
}

#[cfg(test)]
#[path = "think_loop_policy_rules_tests.rs"]
mod tests;
