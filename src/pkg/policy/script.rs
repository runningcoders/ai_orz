//! 策略引擎的脚本实现：判断逻辑不再写死成代码常量或规则表，而是 Rhai 脚本。
//!
//! 契约（固定、由调用方给）：
//!
//! ```text
//! fn evaluate(facts) -> string | array<string>
//! ```
//!
//! - 输入：`Metrics::to_facts()`（本轮全部计数器）+ `init_facts`（配置阈值）+ 外部
//!   provider 注入的事实（如 `user_cancel`）；`no_progress` 这类需要复用复杂策略的
//!   判断由 `judgement` 先算好再注入。
//! - 输出：命中的策略 id；空字符串 / 空数组 = 未命中。
//!
//! 脚本跑在 `pkg::reflex::script` 的同一套沙箱里：无 IO / 网络 / 时间 / 随机，
//! 有限操作数与容器大小；错误按「未命中」处理，绝不 panic。

use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::pkg::policy::rule_set::{FactProvider, Facts, Judgement};
use crate::pkg::policy::{Metrics, Policy};
use crate::pkg::reflex::script::{ScriptMemory, ScriptProgram};

/// 一条由脚本实现的策略。
pub struct ScriptPolicy {
    id: String,
    name: String,
    condition_desc: String,
    program: Arc<ScriptProgram>,
    /// 配置阈值等静态事实（`cfg.*`）。
    init_facts: Facts,
    /// 非 Metrics 的事实源（如用户取消标志）。
    fact_providers: Vec<Arc<dyn FactProvider>>,
    /// 复杂子策略（如 `no_progress`）：先算出 bool，再注入脚本。
    judgement: Option<(String, Arc<dyn Judgement>)>,
    required_metrics: Vec<String>,
}

impl ScriptPolicy {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        condition_desc: impl Into<String>,
        program: Arc<ScriptProgram>,
        init_facts: Facts,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            condition_desc: condition_desc.into(),
            program,
            init_facts,
            fact_providers: Vec::new(),
            judgement: None,
            required_metrics: Vec::new(),
        }
    }

    pub fn with_fact_provider(mut self, provider: Arc<dyn FactProvider>) -> Self {
        self.fact_providers.push(provider);
        self
    }

    /// 注入一个「先由现有 Policy 判定、再作为 bool 事实交给脚本」的子判断。
    pub fn with_judgement(
        mut self,
        fact_key: impl Into<String>,
        judgement: Arc<dyn Judgement>,
    ) -> Self {
        self.judgement = Some((fact_key.into(), judgement));
        self
    }

    pub fn with_required_metrics(mut self, metrics: Vec<String>) -> Self {
        self.required_metrics = metrics;
        self
    }

    fn collect_facts(&self, metrics: &Metrics) -> Facts {
        let mut facts = metrics.to_facts();
        for provider in &self.fact_providers {
            facts.extend(provider.collect(metrics));
        }
        for (key, value) in &self.init_facts {
            facts.entry(key.clone()).or_insert_with(|| value.clone());
        }
        if let Some((key, judgement)) = &self.judgement {
            let hit = judgement.judge(key.as_str(), &facts);
            facts.insert(key.clone(), Value::Bool(hit));
        }
        facts
    }
}

impl Policy for ScriptPolicy {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn condition_desc(&self) -> &str {
        &self.condition_desc
    }

    fn source(&self) -> &'static str {
        "script"
    }

    fn required_metrics(&self) -> Vec<String> {
        self.required_metrics.clone()
    }

    fn evaluate(&self, metrics: &Metrics) -> Vec<String> {
        let input = serde_json::to_value(self.collect_facts(metrics)).unwrap_or(Value::Null);
        // 策略脚本是纯判断，不跨轮保存记忆；每次给一份新的会话记忆。
        let memory = Arc::new(Mutex::new(ScriptMemory::new("policy")));
        match self.program.call_json("evaluate", input, memory) {
            Ok(Value::String(id)) => {
                let id = id.trim();
                if id.is_empty() {
                    Vec::new()
                } else {
                    vec![id.to_string()]
                }
            }
            Ok(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(ToString::to_string)
                .collect(),
            // 脚本错误按「未命中」处理：不 panic、不误判退出。
            _ => Vec::new(),
        }
    }
}
