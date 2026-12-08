//! 片段命名空间校验的边界用例。

use super::{
    POLICY_BUILTIN_FRAGMENT_PREFIX, POLICY_BUILTIN_PREFIX, is_builtin_asset,
    validate_fragment_namespace,
};

#[test]
fn accepts_identifier_like_namespaces() {
    for name in ["frame_lib", "lib2", "_private", "Parse"] {
        assert!(validate_fragment_namespace(name).is_ok(), "{name} 应被接受");
    }
}

#[test]
fn rejects_builtin_prefix() {
    let err = validate_fragment_namespace("builtin.frame").unwrap_err();
    assert!(err.contains(POLICY_BUILTIN_PREFIX), "{err}");
    assert!(validate_fragment_namespace(POLICY_BUILTIN_PREFIX).is_err());
}

/// 内置片段的命名空间（`builtin_value` 这类）同样只读：它们是脚本基础库，
/// 被 Agent 覆盖会让所有引用方静默变形。
#[test]
fn rejects_builtin_fragment_prefix() {
    for name in ["builtin_value", "builtin_grid"] {
        let err = validate_fragment_namespace(name).unwrap_err();
        assert!(err.contains(POLICY_BUILTIN_FRAGMENT_PREFIX), "{err}");
        assert!(is_builtin_asset(name));
    }
    assert!(is_builtin_asset("builtin.think_exit.script"));
    assert!(!is_builtin_asset("frame_lib"));
    assert!(!is_builtin_asset("builtinx"));
}

#[test]
fn rejects_invalid_identifiers() {
    for name in [
        "",
        "  ",
        "1abc",
        "frame.lib",
        "frame lib",
        "frame-lib",
        "中文",
    ] {
        assert!(
            validate_fragment_namespace(name).is_err(),
            "{name:?} 应被拒绝"
        );
    }
}

#[test]
fn rejects_rhai_keywords() {
    for name in ["fn", "let", "if", "import", "eval", "true"] {
        assert!(
            validate_fragment_namespace(name).is_err(),
            "{name} 是保留字，应被拒绝"
        );
    }
}
