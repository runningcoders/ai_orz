//! 规则集装载器：把「配置态」的三层定义展开成引擎可执行的纯树。
//!
//! ⚠️ 纯计算层：只依赖本模块的类型，不碰 DAO、DB、models。
//! 上层 DAL 负责从 DAO 读 PO 并转成 [`ConfigSnapshot`]，再调 [`expand`]。
//!
//! 配置树里 `{"Ref":"name"}` 是唯一的新节点：
//! - 指向策略定义 → 展开成 `Check` 节点（算子判定）
//! - 指向片段/策略集 → 递归展开成子树
//!
//! 展开后交给引擎的树只有 `Check / Policy / Act / Acts`，运行时零 I/O。

use super::{CheckSpec, Comparison, RuleNode, RuleOutput};
use bonsai_bt::Behavior;
use std::collections::{HashMap, HashSet};

/// 配置态的算子定义（DAL 从 PO 转换而来）
#[derive(Clone, Debug)]
pub struct DefinitionConfig {
    pub name: String,
    /// 算子的条件表达式（DAL 按 kind + params 解释后填入）
    pub check: CheckSpec,
}

/// 配置态的片段/根树 JSON（含 `Ref` 节点）
#[derive(Clone, Debug)]
pub struct TreeConfig {
    pub name: String,
    pub tree_json: String,
}

/// 一次性装载的输入快照
#[derive(Clone, Debug, Default)]
pub struct ConfigSnapshot {
    pub definitions: Vec<DefinitionConfig>,
    pub fragments: Vec<TreeConfig>,
    pub sets: Vec<TreeConfig>,
}

/// 展开一棵**自包含内联树**（产物快照用）：只有 `Check / Act / Select / Sequence ...`，
/// 不含 `Ref / Policy`，因此不需要 definitions / fragments / sets 上下文，零 I/O。
///
/// 与 [`expand`] 的区别：`expand` 按 set 名从三表快照里取根树并允许引用；
/// 本函数直接展开调用方给出的树，引用节点会因索引为空而报错——这正是产物快照
/// 「自包含、不许引用外部配置」的校验点。
pub fn expand_inline<A: RuleOutput>(
    name: &str,
    tree: &serde_json::Value,
) -> Result<Behavior<RuleNode<A>>, ExpandError> {
    let index = HashSet::new();
    let sets = HashMap::new();
    let frags = HashMap::new();
    let defs = HashMap::new();
    let mut visiting = vec![name.to_string()];
    expand_value(tree, &index, &sets, &frags, &defs, &mut visiting)
}

/// 展开错误
#[derive(Debug, Clone, PartialEq)]
pub enum ExpandError {
    MissingRef { from: String, to: String },
    Cycle { chain: Vec<String> },
    InvalidJson { name: String, reason: String },
    DuplicateName(String),
}

impl std::fmt::Display for ExpandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingRef { from, to } => write!(f, "规则引用不存在：{from} 引用了 {to}"),
            Self::Cycle { chain } => write!(f, "规则循环引用：{}", chain.join(" → ")),
            Self::InvalidJson { name, reason } => write!(f, "规则 {name} JSON 非法：{reason}"),
            Self::DuplicateName(name) => write!(f, "规则名在三表间重复：{name}"),
        }
    }
}

impl std::error::Error for ExpandError {}

/// 把一棵配置树展开成运行时行为树。
pub fn expand<A: RuleOutput>(
    set_name: &str,
    snapshot: &ConfigSnapshot,
) -> Result<Behavior<RuleNode<A>>, ExpandError> {
    let index = build_index(snapshot)?;
    let sets: HashMap<&str, &str> = snapshot
        .sets
        .iter()
        .map(|s| (s.name.as_str(), s.tree_json.as_str()))
        .collect();
    let frags: HashMap<&str, &str> = snapshot
        .fragments
        .iter()
        .map(|f| (f.name.as_str(), f.tree_json.as_str()))
        .collect();
    let defs: HashMap<&str, &CheckSpec> = snapshot
        .definitions
        .iter()
        .map(|d| (d.name.as_str(), &d.check))
        .collect();

    let root_json = sets
        .get(set_name)
        .copied()
        .ok_or_else(|| ExpandError::MissingRef {
            from: "<root>".to_string(),
            to: set_name.to_string(),
        })?;

    let mut visiting = Vec::new();
    expand_tree(root_json, &index, &sets, &frags, &defs, &mut visiting)
}

fn build_index(snapshot: &ConfigSnapshot) -> Result<HashSet<String>, ExpandError> {
    let mut index = HashSet::new();
    for name in snapshot
        .definitions
        .iter()
        .map(|d| d.name.as_str())
        .chain(snapshot.fragments.iter().map(|f| f.name.as_str()))
        .chain(snapshot.sets.iter().map(|s| s.name.as_str()))
    {
        if !index.insert(name.to_string()) {
            return Err(ExpandError::DuplicateName(name.to_string()));
        }
    }
    Ok(index)
}

#[allow(clippy::too_many_arguments)]
fn expand_tree<A: RuleOutput>(
    json: &str,
    index: &HashSet<String>,
    sets: &HashMap<&str, &str>,
    frags: &HashMap<&str, &str>,
    defs: &HashMap<&str, &CheckSpec>,
    visiting: &mut Vec<String>,
) -> Result<Behavior<RuleNode<A>>, ExpandError> {
    let raw: serde_json::Value =
        serde_json::from_str(json).map_err(|e| ExpandError::InvalidJson {
            name: visiting.last().cloned().unwrap_or_default(),
            reason: e.to_string(),
        })?;
    expand_value(&raw, index, sets, frags, defs, visiting)
}

#[allow(clippy::too_many_arguments)]
fn expand_value<A: RuleOutput>(
    raw: &serde_json::Value,
    index: &HashSet<String>,
    sets: &HashMap<&str, &str>,
    frags: &HashMap<&str, &str>,
    defs: &HashMap<&str, &CheckSpec>,
    visiting: &mut Vec<String>,
) -> Result<Behavior<RuleNode<A>>, ExpandError> {
    let obj = raw.as_object().ok_or_else(|| ExpandError::InvalidJson {
        name: visiting.last().cloned().unwrap_or_default(),
        reason: "节点必须是对象".to_string(),
    })?;

    // 单键节点：叶子（Ref/Check/Policy/Act）直接处理
    if obj.len() == 1 {
        let (key, value) = obj.iter().next().expect("len==1");
        match key.as_str() {
            "Ref" => {
                let name = value.as_str().ok_or_else(|| ExpandError::InvalidJson {
                    name: key.clone(),
                    reason: "Ref 必须是字符串".to_string(),
                })?;
                return expand_ref(name, index, sets, frags, defs, visiting);
            }
            "Check" => {
                let spec = serde_json::from_value::<CheckSpec>(value.clone()).map_err(|e| {
                    ExpandError::InvalidJson {
                        name: key.clone(),
                        reason: e.to_string(),
                    }
                })?;
                return Ok(Behavior::Action(RuleNode::Check(spec)));
            }
            "Policy" => {
                let id = value.as_str().ok_or_else(|| ExpandError::InvalidJson {
                    name: key.clone(),
                    reason: "Policy 必须是字符串".to_string(),
                })?;
                return Ok(Behavior::Action(RuleNode::Policy(id.to_string())));
            }
            "Act" => {
                let action = serde_json::from_value::<A>(value.clone()).map_err(|e| {
                    ExpandError::InvalidJson {
                        name: key.clone(),
                        reason: e.to_string(),
                    }
                })?;
                return Ok(Behavior::Action(RuleNode::Act(action)));
            }
            "Acts" => {
                let actions = serde_json::from_value::<Vec<A>>(value.clone()).map_err(|e| {
                    ExpandError::InvalidJson {
                        name: key.clone(),
                        reason: e.to_string(),
                    }
                })?;
                if actions.is_empty() {
                    return Err(ExpandError::InvalidJson {
                        name: key.clone(),
                        reason: "Acts 不能为空".to_string(),
                    });
                }
                return Ok(Behavior::Action(RuleNode::Acts(actions)));
            }
            _ => {}
        }
    }

    // 复合节点：Select / Sequence / While / Timeout
    //
    // ⚠️ 节点对象必须**恰好一个**键。多键对象（如同时写 `Select` 与 `Sequence`）
    // 语义歧义；旧实现遍历全部键、后写覆盖前写，配置写错也不报错。这里显式拒绝。
    if obj.len() != 1 {
        return Err(ExpandError::InvalidJson {
            name: String::new(),
            reason: format!("节点对象必须恰好一个键，实际 {} 个", obj.len()),
        });
    }
    let (key, value) = obj.iter().next().expect("len==1");
    Ok(match key.as_str() {
        "Select" => Behavior::Select(expand_children(
            value, key, index, sets, frags, defs, visiting,
        )?),
        "Sequence" => Behavior::Sequence(expand_children(
            value, key, index, sets, frags, defs, visiting,
        )?),
        "While" => {
            let arr = value.as_array().ok_or_else(|| ExpandError::InvalidJson {
                name: key.clone(),
                reason: "While 必须是二元数组 [条件, 循环体]".to_string(),
            })?;
            if arr.len() != 2 {
                return Err(ExpandError::InvalidJson {
                    name: key.clone(),
                    reason: "While 必须是二元数组 [条件, 循环体]".to_string(),
                });
            }
            Behavior::While(
                Box::new(expand_value(&arr[0], index, sets, frags, defs, visiting)?),
                expand_children(&arr[1], key, index, sets, frags, defs, visiting)?,
            )
        }
        "Timeout" => {
            let arr = value.as_array().ok_or_else(|| ExpandError::InvalidJson {
                name: key.clone(),
                reason: "Timeout 必须是二元数组 [秒数, 子树]".to_string(),
            })?;
            if arr.len() != 2 {
                return Err(ExpandError::InvalidJson {
                    name: key.clone(),
                    reason: "Timeout 必须是二元数组 [秒数, 子树]".to_string(),
                });
            }
            let secs = arr[0].as_f64().ok_or_else(|| ExpandError::InvalidJson {
                name: key.clone(),
                reason: "Timeout 秒数必须是数字".to_string(),
            })?;
            Behavior::Timeout(
                secs,
                Box::new(expand_value(&arr[1], index, sets, frags, defs, visiting)?),
            )
        }
        _ => {
            return Err(ExpandError::InvalidJson {
                name: key.clone(),
                reason: format!("未知节点类型 {key}"),
            });
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn expand_children<A: RuleOutput>(
    value: &serde_json::Value,
    key: &str,
    index: &HashSet<String>,
    sets: &HashMap<&str, &str>,
    frags: &HashMap<&str, &str>,
    defs: &HashMap<&str, &CheckSpec>,
    visiting: &mut Vec<String>,
) -> Result<Vec<Behavior<RuleNode<A>>>, ExpandError> {
    let arr = value.as_array().ok_or_else(|| ExpandError::InvalidJson {
        name: key.to_string(),
        reason: format!("{key} 必须是数组"),
    })?;
    arr.iter()
        .map(|child| expand_value(child, index, sets, frags, defs, visiting))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn expand_ref<A: RuleOutput>(
    name: &str,
    index: &HashSet<String>,
    sets: &HashMap<&str, &str>,
    frags: &HashMap<&str, &str>,
    defs: &HashMap<&str, &CheckSpec>,
    visiting: &mut Vec<String>,
) -> Result<Behavior<RuleNode<A>>, ExpandError> {
    if !index.contains(name) {
        return Err(ExpandError::MissingRef {
            from: visiting.last().cloned().unwrap_or_default(),
            to: name.to_string(),
        });
    }
    if visiting.iter().any(|n| n == name) {
        visiting.push(name.to_string());
        return Err(ExpandError::Cycle {
            chain: visiting.clone(),
        });
    }

    // 策略定义 → Check 节点（算子判定）
    if let Some(spec) = defs.get(name) {
        return Ok(Behavior::Action(RuleNode::Check((*spec).clone())));
    }

    // 片段 / 策略集 → 递归展开子树
    let target =
        frags
            .get(name)
            .or_else(|| sets.get(name))
            .ok_or_else(|| ExpandError::MissingRef {
                from: visiting.last().cloned().unwrap_or_default(),
                to: name.to_string(),
            })?;
    visiting.push(name.to_string());
    let result = expand_tree(target, index, sets, frags, defs, visiting);
    visiting.pop();
    result
}

/// 扫描一棵行为树实际读取的 key（诊断用，DAL 写回 required_facts）
pub fn collect_reads<A: RuleOutput>(behavior: &Behavior<RuleNode<A>>) -> Vec<String> {
    fn walk<A: RuleOutput>(b: &Behavior<RuleNode<A>>, out: &mut Vec<String>) {
        match b {
            Behavior::Action(RuleNode::Check(CheckSpec::Key(k))) => push_unique(out, k),
            Behavior::Action(RuleNode::Check(CheckSpec::Condition(cond))) => {
                push_unique(out, &cond.fact);
                match &cond.op {
                    Comparison::GteField(other) | Comparison::LtField(other) => {
                        push_unique(out, other);
                    }
                    _ => {}
                }
            }
            Behavior::Action(RuleNode::Policy(id)) => push_unique(out, id),
            Behavior::Action(RuleNode::Act(_)) => {}
            Behavior::Select(children) | Behavior::Sequence(children) => {
                for child in children {
                    walk(child, out);
                }
            }
            Behavior::While(cond, body) => {
                walk(cond, out);
                for child in body {
                    walk(child, out);
                }
            }
            Behavior::Timeout(_, inner) => walk(inner, out),
            Behavior::Invert(inner) | Behavior::AlwaysSucceed(inner) => walk(inner, out),
            Behavior::If(cond, yes, no) => {
                walk(cond, out);
                walk(yes, out);
                walk(no, out);
            }
            _ => {}
        }
    }
    fn push_unique(out: &mut Vec<String>, key: &str) {
        if !out.iter().any(|k| k == key) {
            out.push(key.to_string());
        }
    }
    let mut out = Vec::new();
    walk(behavior, &mut out);
    out
}

#[cfg(test)]
#[path = "loader_tests.rs"]
mod tests;
