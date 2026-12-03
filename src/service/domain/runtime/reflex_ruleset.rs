//! 反射产物的可执行规则树装载（domain 层，GameAction 专用装配）
//!
//! 产物里的规则树是**自包含内联树**：只有 `Check / Act / Select / Sequence ...`，
//! 不含 `Ref`，所以不查三表、不走 loader 的配置快照展开，直接 `expand_inline` 即得
//! 可执行蓝图。装载失败 = 坏产物，宿主据此保留上一版快照，不打断快通道。
//!
//! ⚠️ 这里只做纯装配，不碰 DAL / DAO；三表装载仍由 `RuleSetDal` 负责（旧产物兼容）。

use crate::models::reflex_artifact::ReflexArtifact;
use crate::pkg::policy::rule_set::RuleSet;
use crate::pkg::policy::rule_set::game::GameAction;
use crate::pkg::policy::rule_set::loader::expand_inline;

/// 产物自带可执行树时装载成蓝图；无树 / 坏树返回 None（调用方决定回退或保留旧值）。
pub(crate) fn load_artifact_ruleset(artifact: &ReflexArtifact) -> Option<RuleSet<GameAction>> {
    let source = artifact.ruleset.as_ref()?;
    let behavior = expand_inline::<GameAction>(&source.name, &source.tree).ok()?;
    Some(RuleSet::new(behavior))
}

#[cfg(test)]
#[path = "reflex_ruleset_tests.rs"]
mod tests;
