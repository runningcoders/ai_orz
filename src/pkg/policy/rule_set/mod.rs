//! 反射手册规则集：通用行为树执行引擎（`bonsai-bt`）接入层。
//!
//! - [`RuleOutput`]：输出契约（无方法 marker，任意 serde 类型可用，`bool` 直接可用）
//! - [`HitId`]：命中 id（仅兼容桥需要，从输出契约拆出）
//! - [`RuleSet<A>`]：静态蓝图，按手册缓存、跨 run 共享
//! - [`RuleExecution<A>`]：一次 run 的游标 + 黑板，不写全局总线
//! - [`Judgement`] / [`PolicyJudgement`]：条件节点复用现有策略集的判定入口
//! - [`RuleSetPolicy<A>`]：兼容桥，拍平命中 id 接进 `policy_set!`
//!
//! ⚠️ 边界：`Policy::evaluate` 是瞬时判定（每次新建 BT），跨帧 `Running`
//! 状态请用 [`RuleExecution`] 直接驱动，不要经过 Policy 适配。

pub mod adapter;
pub mod game;
pub mod loader;

pub use adapter::{FactProvider, LegacyPolicyAdapter, MetricsFactProvider};

use super::{Metrics, Policy};
use bonsai_bt::{ActionArgs, BT, Behavior, Event, Status, UpdateArgs};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Debug;
use std::sync::Arc;

/// 规则集输出契约：任意可序列化值对象都能当输出，`bool` 是最简形态。
///
/// 这是无方法的 marker trait——不绑 `id()`，所以外部类型（含 `bool` / enum）
/// 天然可用。`id()` 归到 [`HitId`]，只有兼容桥才需要。
pub trait RuleOutput:
    Clone + Debug + PartialEq + Send + Sync + Serialize + DeserializeOwned + 'static
{
}

impl<T> RuleOutput for T where
    T: Clone + Debug + PartialEq + Send + Sync + Serialize + DeserializeOwned + 'static
{
}

/// 命中 id：仅兼容桥 `RuleSetPolicy` 需要，把结构化决策拍平成命中名。
pub trait HitId {
    fn id(&self) -> &'static str;
}

/// 黑板：一次决策所需的结构化语义状态（通用事实桶）
pub type Facts = HashMap<String, serde_json::Value>;

/// 游戏场景沿用旧名，避免破坏既有调用
pub type GameFacts = Facts;

/// 默认事实桶在 `Metrics` 中的 key
pub const KEY_FACTS: &str = "game.facts";
pub const KEY_GAME_FACTS: &str = KEY_FACTS;

/// 比较算子：条件节点支持的判定类型。
///
/// JSON 形态：`{"fact":"rounds","op":{"Gte":365}}`。
/// `Bool` 用于读 bool 事实；`Eq/Gte/Lt/In` 用于带值比较。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Comparison {
    Bool,
    Eq(serde_json::Value),
    Gte(serde_json::Value),
    Lt(serde_json::Value),
    In(Vec<serde_json::Value>),
    /// 与另一个事实比较（阈值来自调用方注入的 init/runtime facts，而非写死在规则里）
    GteField(String),
    LtField(String),
}

/// 结构化条件：对哪个事实、用什么算子、比什么值。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Condition {
    pub fact: String,
    pub op: Comparison,
}

/// 条件写法：字符串是 `Bool` 的简写（兼容旧规则），对象走完整比较。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CheckSpec {
    Key(String),
    Condition(Condition),
}

/// 行为树动作节点：条件判定与动作输出分列，输出类型由 `A` 决定。
///
/// - `Check(spec)`：读黑板事实并比较（轻量条件）
/// - `Policy(id)`：交给 [`Judgement`] 查现有策略集（复杂条件复用）
/// - `Act(a)`：只产出单个决策，不执行动作
/// - `Acts(Vec<A>)`：一次命中产出**一组动作**，按声明顺序整体下发
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum RuleNode<A> {
    Check(CheckSpec),
    Policy(String),
    Act(A),
    Acts(Vec<A>),
}

/// 条件判定器：让规则集的 `Policy(id)` 节点复用现有策略集
pub trait Judgement: Send + Sync {
    /// 按策略 id 判定当前事实是否命中
    fn judge(&self, policy_id: &str, facts: &Facts) -> bool;
}

/// 空判定器：`Policy(id)` 节点恒为 false（无策略集可用时的保守降级）
pub struct NoopJudgement;

impl Judgement for NoopJudgement {
    fn judge(&self, _policy_id: &str, _facts: &Facts) -> bool {
        false
    }
}

/// 把现有 `Policy` 集合接成判定源
pub struct PolicyJudgement {
    policies: Vec<Arc<dyn Policy>>,
}

impl PolicyJudgement {
    pub fn new(policies: Vec<Arc<dyn Policy>>) -> Self {
        Self { policies }
    }
}

impl Judgement for PolicyJudgement {
    fn judge(&self, policy_id: &str, facts: &Facts) -> bool {
        let mut metrics = Metrics::new();
        for (key, value) in facts {
            metrics = metrics.with(key, value.clone());
        }
        self.policies
            .iter()
            .any(|policy| policy.id() == policy_id && policy.is_triggered(&metrics))
    }
}

/// 一条按声明顺序排好优先级的命中记录（全命中裁决的产物）。
///
/// `priority` 保留顶层 `Select` 中的**原始声明位置**，未命中的分支不会被
/// 压缩掉序号——优先级差距是这个序号的差，交给上层判断要不要升级小脑。
#[derive(Clone, Debug, PartialEq)]
pub struct RankedHit<A> {
    /// 顶层 `Select` 中的声明位置（0 = 最高优先级）
    pub priority: usize,
    /// 该分支的主动作（兼容单动作口径，等于 `actions.first()`）
    pub action: A,
    /// 该分支产出的完整动作组（单动作节点也归一为 1 元素）
    pub actions: Vec<A>,
}

/// 静态规则集蓝图（一份手册，跨多次 run 共享）
#[derive(Clone, Debug)]
pub struct RuleSet<A: RuleOutput> {
    behavior: Arc<Behavior<RuleNode<A>>>,
    /// 配置中心版本号（代码常量版为 0），仅用于统计归因，不参与裁决
    version: i64,
}

impl<A: RuleOutput> RuleSet<A> {
    /// 从 JSON 规则集装载（技能附件 / DB 配置里的规则文件内容）
    pub fn from_json(json: &str) -> serde_json::Result<Self> {
        Ok(Self::new(serde_json::from_str(json)?))
    }

    /// 从代码构造蓝图（便于测试与预置手册）
    pub fn new(behavior: Behavior<RuleNode<A>>) -> Self {
        Self {
            behavior: Arc::new(behavior),
            version: 0,
        }
    }

    pub fn behavior(&self) -> &Behavior<RuleNode<A>> {
        &self.behavior
    }

    /// 注入配置中心版本号（DAL 装载时调用；代码常量版保持默认 0）
    pub fn with_version(mut self, version: i64) -> Self {
        self.version = version;
        self
    }

    pub fn version(&self) -> i64 {
        self.version
    }

    /// 开一次执行：蓝图共享，初始事实 + 游标 + 判定源注入，不依赖全局状态。
    ///
    /// `init` 写一次进黑板；后续 `tick` 补的运行时事实覆盖同名 key，
    /// 未提供的 init key 保留。
    pub fn new_execution(&self, init: Facts, judgement: Arc<dyn Judgement>) -> RuleExecution<A> {
        RuleExecution::new(Arc::clone(&self.behavior), init, judgement)
    }

    /// 一次性判断层入口（无初始事实）：只输出结构化决策 `A`，动作层自行派发。
    pub fn decide(&self, facts: Facts, dt: f64, judgement: Arc<dyn Judgement>) -> Option<A> {
        self.new_execution(Facts::new(), judgement).tick(facts, dt)
    }

    /// 动作组入口：返回本帧命中产出的**全部**动作（按声明顺序），兼容单动作节点。
    pub fn decide_group(&self, facts: Facts, dt: f64, judgement: Arc<dyn Judgement>) -> Vec<A> {
        self.new_execution(Facts::new(), judgement)
            .tick_group(facts, dt)
    }

    /// 一次性判断层入口（带初始事实）。
    pub fn decide_with_init(
        &self,
        init: Facts,
        facts: Facts,
        dt: f64,
        judgement: Arc<dyn Judgement>,
    ) -> Option<A> {
        self.new_execution(init, judgement).tick(facts, dt)
    }

    /// 一次性判断层入口 + 本帧读取留痕。
    ///
    /// 与 [`Self::decide_with_init`] 等价，但额外返回本次 tick 实际读到的
    /// fact key / policy id，供事件与统计归因。不改动原 API——临时执行器
    /// 在返回前把 `reads()` 拷出来，避免一次性 decide 丢留痕。
    pub fn decide_with_reads(
        &self,
        init: Facts,
        facts: Facts,
        dt: f64,
        judgement: Arc<dyn Judgement>,
    ) -> (Option<A>, Vec<String>) {
        let mut execution = self.new_execution(init, judgement);
        let decision = execution.tick(facts, dt);
        (decision, execution.reads().to_vec())
    }

    /// 全命中裁决：展开顶层 `Select` 的**每个分支独立跑一次**，收集所有产出，
    /// 按声明顺序列出（priority 即分支下标，未命中的分支不占位压缩）。
    ///
    /// 与 [`Self::decide`] 的短路语义互补：`decide` 用于需要唯一动作的执行路径，
    /// 本方法用于「先收集全部可行候选，再结合优先级差距决定要不要升级判断」的
    /// 场景。非 `Select` 根（单个 `Sequence` / `Action`）等价于只有一个分支。
    ///
    /// ⚠️ 只展开顶层一层：嵌套 `Select` 仍由该分支内部的短路语义裁决，避免把
    /// 一棵复杂手册炸成指数级组合；上层拿到的是「每个顶层分支的一个结论」。
    pub fn decide_all(
        &self,
        init: Facts,
        facts: Facts,
        dt: f64,
        judgement: Arc<dyn Judgement>,
    ) -> Vec<RankedHit<A>> {
        let branches: Vec<Behavior<RuleNode<A>>> = match self.behavior.as_ref() {
            Behavior::Select(children) | Behavior::MemorylessSelector(children) => children.clone(),
            other => vec![other.clone()],
        };
        let mut hits = Vec::new();
        for (priority, branch) in branches.into_iter().enumerate() {
            let mut execution =
                RuleExecution::new(Arc::new(branch), init.clone(), Arc::clone(&judgement));
            let actions = execution.tick_group(facts.clone(), dt);
            if let Some(action) = actions.first().cloned() {
                hits.push(RankedHit {
                    priority,
                    action,
                    actions,
                });
            }
        }
        hits
    }
}

/// 一次 run 的执行游标（`BT` 即状态载体，无需外部登记表）
pub struct RuleExecution<A: RuleOutput> {
    bt: BT<RuleNode<A>, Facts>,
    judgement: Arc<dyn Judgement>,
    init_facts: Facts,
    /// 本帧实际读取的 key / policy id（诊断 + 统计归因）
    reads: Vec<String>,
}

impl<A: RuleOutput> RuleExecution<A> {
    fn new(
        behavior: Arc<Behavior<RuleNode<A>>>,
        init: Facts,
        judgement: Arc<dyn Judgement>,
    ) -> Self {
        Self {
            bt: BT::new((*behavior).clone(), init.clone()),
            judgement,
            init_facts: init,
            reads: Vec::new(),
        }
    }

    /// 推进一帧：只取本帧主动作（兼容旧调用方）。
    pub fn tick(&mut self, facts: Facts, dt: f64) -> Option<A> {
        self.tick_group(facts, dt).into_iter().next()
    }

    /// 推进一帧并收集**全部**产出：`Act` 追加 1 个，`Acts` 按声明顺序追加一组。
    pub fn tick_group(&mut self, facts: Facts, dt: f64) -> Vec<A> {
        let mut merged = self.init_facts.clone();
        merged.extend(facts);
        *self.bt.blackboard_mut() = merged;

        // bonsai 到 Success/Failure 后会停住；反射手册每帧重新决策，故自动复位
        if self.bt.is_finished() {
            self.bt.reset_bt();
        }

        // 拆字段借用，避免闭包里同时借用 self.bt 与其余字段
        let Self {
            bt,
            judgement,
            reads,
            ..
        } = self;
        let judgement = Arc::clone(judgement);
        reads.clear();
        let mut emitted = Vec::new();
        let event: Event = UpdateArgs { dt }.into();
        let _ = bt.tick(&event, &mut |args: ActionArgs<'_, Event, RuleNode<A>>,
                                      bb| {
            match args.action {
                RuleNode::Check(spec) => status_of(check_spec(spec, bb, reads)),
                RuleNode::Policy(id) => {
                    reads.push(id.clone());
                    status_of(judgement.judge(id, bb))
                }
                RuleNode::Act(action) => {
                    emitted.push(action.clone());
                    (Status::Success, args.dt)
                }
                RuleNode::Acts(actions) => {
                    emitted.extend(actions.iter().cloned());
                    (Status::Success, args.dt)
                }
            }
        });
        emitted
    }

    /// 本帧读取留痕：实际读到的 fact key / policy id（含未命中的）
    pub fn reads(&self) -> &[String] {
        &self.reads
    }
}

/// 求值一个条件节点，并记下读取的 key
fn check_spec(spec: &CheckSpec, facts: &Facts, reads: &mut Vec<String>) -> bool {
    match spec {
        CheckSpec::Key(key) => {
            reads.push(key.clone());
            facts.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
        }
        CheckSpec::Condition(cond) => {
            reads.push(cond.fact.clone());
            if let Comparison::GteField(other) | Comparison::LtField(other) = &cond.op {
                reads.push(other.clone());
            }
            let Some(value) = facts.get(&cond.fact) else {
                return false;
            };
            match &cond.op {
                Comparison::Bool => value.as_bool().unwrap_or(false),
                Comparison::Eq(expected) => value == expected,
                Comparison::Gte(expected) => match (value.as_f64(), expected.as_f64()) {
                    (Some(a), Some(b)) => a >= b,
                    _ => false,
                },
                Comparison::Lt(expected) => match (value.as_f64(), expected.as_f64()) {
                    (Some(a), Some(b)) => a < b,
                    _ => false,
                },
                Comparison::GteField(other) => match (value.as_f64(), facts.get(other)) {
                    (Some(a), Some(b)) => a >= b.as_f64().unwrap_or(f64::NAN),
                    _ => false,
                },
                Comparison::LtField(other) => match (value.as_f64(), facts.get(other)) {
                    (Some(a), Some(b)) => a < b.as_f64().unwrap_or(f64::NAN),
                    _ => false,
                },
                Comparison::In(values) => values.contains(value),
            }
        }
    }
}

fn status_of(ok: bool) -> (Status, f64) {
    if ok {
        (Status::Success, 0.0)
    } else {
        (Status::Failure, 0.0)
    }
}

/// 兼容桥：把结构化决策拍平成 `Policy` 命中 id，接进现有 `policy_set!`。
///
/// ⚠️ 这是兼容形态，不是判断层主入口——拍平会丢掉结构化决策。
/// 新代码请直接用 [`RuleSet::decide`] 拿决策，交动作层执行。
pub struct RuleSetPolicy<A: RuleOutput + HitId> {
    id: String,
    name: String,
    condition_desc: String,
    facts_key: String,
    rule_set: RuleSet<A>,
    judgement: Arc<dyn Judgement>,
}

impl<A: RuleOutput + HitId> RuleSetPolicy<A> {
    pub fn new(id: impl Into<String>, name: impl Into<String>, rule_set: RuleSet<A>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            condition_desc: "反射手册规则集命中".to_string(),
            facts_key: KEY_FACTS.to_string(),
            rule_set,
            judgement: Arc::new(NoopJudgement),
        }
    }

    /// 注入判定源，让规则集里的 `Policy(id)` 条件能复用现有策略集
    pub fn with_judgement(mut self, judgement: Arc<dyn Judgement>) -> Self {
        self.judgement = judgement;
        self
    }

    /// 覆盖事实桶 key（默认 [`KEY_FACTS`]）
    pub fn with_facts_key(mut self, key: impl Into<String>) -> Self {
        self.facts_key = key.into();
        self
    }
}

impl<A: RuleOutput + HitId> Policy for RuleSetPolicy<A> {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn condition_desc(&self) -> &str {
        &self.condition_desc
    }

    fn required_metrics(&self) -> Vec<String> {
        vec![self.facts_key.clone()]
    }

    fn evaluate(&self, metrics: &Metrics) -> Vec<String> {
        let Some(facts) = metrics.get_as::<Facts>(&self.facts_key) else {
            return Vec::new();
        };
        match self
            .rule_set
            .decide(facts, 0.0, Arc::clone(&self.judgement))
        {
            Some(action) => vec![format!("{}:{}", self.id, action.id())],
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests;
