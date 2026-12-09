//! 内置片段（脚本基础库）的契约测试：能编译、能被 `ns::fn` 调到、行为符合说明。

use std::sync::{Arc, Mutex};

use serde_json::json;

use super::BUILTIN_FRAGMENTS;
use crate::pkg::reflex::script::{ScriptMemory, ScriptOutput, ScriptProgram, SharedModule};

fn shared_modules() -> Vec<SharedModule> {
    BUILTIN_FRAGMENTS
        .iter()
        .map(|fragment| {
            let module = crate::pkg::reflex::script::compile_module(fragment.body)
                .unwrap_or_else(|e| panic!("内置片段 {} 编译失败：{e}", fragment.name));
            (fragment.name.to_string(), module)
        })
        .collect()
}

fn memory() -> Arc<Mutex<ScriptMemory>> {
    Arc::new(Mutex::new(ScriptMemory::new("b1")))
}

fn eval(expr: &str) -> String {
    let shared = shared_modules();
    let source = format!(
        r#"fn decide(input) {{ #{{ route: "act", actions: ["game_action_wait"], reason: ({expr}).to_string() }} }}"#
    );
    let program = ScriptProgram::compile_with_shared(&source, &shared)
        .unwrap_or_else(|e| panic!("表达式 {expr} 编译失败：{e}"));
    let output: ScriptOutput = program
        .run(json!({}), memory())
        .unwrap_or_else(|e| panic!("表达式 {expr} 执行失败：{e}"));
    output.reason
}

/// 命名、说明、自包含：全部内置片段都必须满足的基础约定。
#[test]
fn every_fragment_is_named_described_and_self_contained() {
    let names: Vec<&str> = BUILTIN_FRAGMENTS.iter().map(|f| f.name).collect();
    assert_eq!(names.len(), 4, "内置片段数量变化时同步文档与技能引导");
    for fragment in BUILTIN_FRAGMENTS {
        assert!(
            fragment
                .name
                .starts_with(common::api::policy::POLICY_BUILTIN_FRAGMENT_PREFIX),
            "{} 必须用 builtin_ 前缀（工具侧只读）",
            fragment.name
        );
        assert!(
            fragment
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "{} 必须是合法 rhai 命名空间（不能带点）",
            fragment.name
        );
        assert!(
            fragment.description.contains("关键词"),
            "{} 的 description 缺少检索关键词",
            fragment.name
        );
        assert!(
            fragment.body.contains("fn "),
            "{} 没有定义函数",
            fragment.name
        );
        // 沙箱红线：基础库不该依赖时间 / 输出 / 求值，避免决策不可复现。
        for forbidden in [
            "timestamp(",
            "eval(",
            "import ",
            "print(",
            "debug(",
            "sleep(",
        ] {
            assert!(
                !fragment.body.contains(forbidden),
                "{} 不应使用 {forbidden}",
                fragment.name
            );
        }
    }
}

/// `builtin_value`：缺键兜底、路径下钻、投影、类型兜底。
#[test]
fn value_fragment_behaves_as_documented() {
    assert_eq!(eval(r#"builtin_value::get_or(#{a: 1}, "b", 7)"#), "7");
    assert_eq!(eval(r#"builtin_value::get_or(#{a: 1}, "a", 7)"#), "1");
    let dig = r#"#{ a: #{ b: [10, 20] } }"#;
    assert_eq!(
        eval(&format!(r#"builtin_value::dig({dig}, "a.b.0", -1)"#)),
        "10"
    );
    assert_eq!(
        eval(&format!(r#"builtin_value::dig({dig}, "a.x.0", -1)"#)),
        "-1",
        "缺键要回兜底"
    );
    assert_eq!(
        eval(&format!(r#"builtin_value::dig({dig}, "a.b.9", -1)"#)),
        "-1",
        "越界要回兜底"
    );
    assert_eq!(
        // ⚠️ rhai 的 Map 没有 `len`，取条目数要走 `keys().len`
        eval(&format!(
            r#"builtin_value::pick({dig}, ["a", "z"]).keys().len"#
        )),
        "1"
    );
    assert_eq!(eval(r#"builtin_value::num_or(" 42 ", 0)"#), "42");
    assert_eq!(eval(r#"builtin_value::num_or("abc", 9)"#), "9");
    assert_eq!(eval(r#"builtin_value::num_or(3.9, 0)"#), "3");
    assert_eq!(eval(r#"builtin_value::list_or(#{}, [1, 2]).len"#), "2");
}

/// `builtin_text`：切分清洗、任一命中、容错取整。
#[test]
fn text_fragment_behaves_as_documented() {
    assert_eq!(eval(r#"builtin_text::tokens(" a, ,b, ", ",").len"#), "2");
    assert_eq!(eval(r#"builtin_text::tokens(" a, ,b, ", ",")[1]"#), "b");
    assert_eq!(
        eval(r#"builtin_text::contains_any("hostile mob", ["ally", "mob"])"#),
        "true"
    );
    assert_eq!(
        eval(r#"builtin_text::contains_any("quiet", ["x", "y"])"#),
        "false"
    );
    assert_eq!(eval(r#"builtin_text::int_or(" 7 ", 0)"#), "7");
    assert_eq!(eval(r#"builtin_text::int_or("7.5", -1)"#), "-1");
}

/// `builtin_grid`：方向表、步进、邻接、距离、越界与夹取。
#[test]
fn grid_fragment_behaves_as_documented() {
    assert_eq!(eval("builtin_grid::dirs4().len"), "4");
    assert_eq!(eval("builtin_grid::dirs8().len"), "8");
    assert_eq!(eval("builtin_grid::neighbors4(0, 0).len"), "4");
    assert_eq!(eval(r#"builtin_grid::step(2, 3, #{dx: 0, dy: -1}).x"#), "2");
    assert_eq!(eval(r#"builtin_grid::step(2, 3, #{dx: 0, dy: -1}).y"#), "2");
    assert_eq!(eval("builtin_grid::manhattan(0, 0, 3, 4)"), "7");
    assert_eq!(eval("builtin_grid::chebyshev(0, 0, 3, 4)"), "4");
    assert_eq!(eval("builtin_grid::in_bounds(0, 0, 3, 3)"), "true");
    assert_eq!(eval("builtin_grid::in_bounds(3, 0, 3, 3)"), "false");
    assert_eq!(eval("builtin_grid::clamp(5, 0, 3)"), "3");
    assert_eq!(eval("builtin_grid::clamp(-5, 0, 3)"), "0");
    assert_eq!(eval("builtin_grid::clamp(2, 0, 3)"), "2");
}

/// `builtin_cache`：首次判定、计数、读写、有界日志都基于同一份会话记忆。
#[test]
fn cache_fragment_shares_session_memory() {
    let shared = shared_modules();
    let mem = memory();
    // 语句放在 `decide` 体内，表达式只负责观测结果；同一 `mem` 跨调用共享。
    let call = |setup: &str, expr: &str| -> String {
        let source = format!(
            r#"fn decide(input) {{ {setup} #{{ route: "act", actions: ["game_action_wait"], reason: ({expr}).to_string() }} }}"#
        );
        let program = ScriptProgram::compile_with_shared(&source, &shared)
            .unwrap_or_else(|e| panic!("{expr} 编译失败：{e}"));
        program
            .run(json!({}), Arc::clone(&mem))
            .unwrap_or_else(|e| panic!("{expr} 执行失败：{e}"))
            .reason
    };

    assert_eq!(call("", r#"builtin_cache::first_time("seen")"#), "true");
    assert_eq!(call("", r#"builtin_cache::first_time("seen")"#), "false");
    assert_eq!(call("", r#"builtin_cache::bump("n")"#), "1");
    assert_eq!(call("", r#"builtin_cache::bump("n")"#), "2");
    assert_eq!(
        call(
            r#"builtin_cache::store("phase", "play");"#,
            r#"builtin_cache::load("phase", "menu")"#,
        ),
        "play"
    );
    assert_eq!(call("", r#"builtin_cache::load("absent", "menu")"#), "menu");
    assert_eq!(
        call(
            r#"builtin_cache::log("trail", 1, 2);
               builtin_cache::log("trail", 2, 2);
               builtin_cache::log("trail", 3, 2);"#,
            r#"builtin_cache::load("trail", []).len"#,
        ),
        "2",
        "有界日志只保留最近 max 条"
    );
    assert_eq!(
        call(
            r#"builtin_cache::clear("n");"#,
            r#"builtin_cache::load("n", -1)"#
        ),
        "-1"
    );
}
