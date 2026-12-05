//! 反射技能的规则集源文件（`reflex.ruleset.json`）
//!
//! 产物只做选路与跨轮工作记忆，规则集本体的动态演进必须落回技能：旁路大脑用
//! `update_skill_file_content` 写本文件，domain 解析后经 `PolicyDal::save_set`
//! 写策略三表并同步 `reflex.ruleset` 声明。这样大脑只用一个已放通的工具，
//! 不暴露策略治理面。
//!
//! ⚠️ 规则树是 loader 的**配置格式**：叶子是单键 `{"Check":...}` / `{"Act":...}` /
//! `{"Ref":...}`，不能混 `Behavior` 的 `{"Action":{...}}` 格式（那是代码常量用的）。

use common::error::{Result, bail_err, err};

/// 内置全局规则集前缀：反射技能只能引用，不得改写，避免一个 Agent 污染所有技能。
pub const BUILTIN_RULESET_PREFIX: &str = "builtin.";

/// `reflex.ruleset.json` 的内容信封。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ReflexRulesetSource {
    /// 目标规则集名；留空时沿用技能当前 `reflex.ruleset` 声明。
    #[serde(default)]
    pub name: String,
    /// 根树 JSON（loader 配置格式）。
    pub tree: serde_json::Value,
}

impl ReflexRulesetSource {
    /// 解析并做与三表写侧一致的形状预检，避免坏内容先落进技能文件。
    pub fn parse(text: &str) -> Result<Self> {
        let source: Self = serde_json::from_str(text)
            .map_err(|e| err!(InvalidRequest, "规则集源文件不是合法 JSON: {}", e))?;
        if !source.tree.is_object() {
            bail_err!(InvalidRequest, "规则集源文件的 tree 必须是 JSON 对象");
        }
        Ok(source)
    }

    /// 信封未指定 name 时回退到技能当前声明。
    pub fn resolved_name<'a>(&'a self, current: &'a str) -> &'a str {
        let name = self.name.trim();
        if name.is_empty() {
            current.trim()
        } else {
            name
        }
    }
}

/// 反射技能可写的规则集名：非空、且不能以 `builtin.` 开头。
pub fn validate_reflex_ruleset_name(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        bail_err!(InvalidRequest, "反射规则集名不能为空");
    }
    if name.starts_with(BUILTIN_RULESET_PREFIX) {
        bail_err!(
            InvalidRequest,
            "反射技能不能改写 {} 开头的全局规则集: {}",
            BUILTIN_RULESET_PREFIX,
            name
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ruleset_source_and_resolve_name() {
        let source = ReflexRulesetSource::parse(
            r#"{"name":"bomberman-reflex","tree":{"Select":[{"Act":"Wait"}]}}"#,
        )
        .expect("规则集源文件应可解析");
        assert_eq!(source.resolved_name("old-name"), "bomberman-reflex");
        assert!(source.tree.is_object());
    }

    #[test]
    fn empty_name_falls_back_to_current_declaration() {
        let source = ReflexRulesetSource::parse(r#"{"tree":{"Select":[{"Act":"Wait"}]}}"#).unwrap();
        assert_eq!(
            source.resolved_name("  bomberman-reflex  "),
            "bomberman-reflex"
        );
    }

    #[test]
    fn reject_bad_tree_and_builtin_name() {
        assert!(ReflexRulesetSource::parse(r#"{"tree":[]}"#).is_err());
        assert!(validate_reflex_ruleset_name("builtin.guard_timeout").is_err());
        assert!(validate_reflex_ruleset_name("   ").is_err());
        assert!(validate_reflex_ruleset_name("bomberman-reflex").is_ok());
    }
}
