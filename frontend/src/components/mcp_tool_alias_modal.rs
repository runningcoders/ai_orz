//! MCP 同步命名冲突弹窗（列表页 + 详情页共用）
//!
//! 同步接口在写库前预校验子命令名，发现 `help` 保留名 / 非法名 / 壳内重名时**整批不写**
//! 并返回 `conflicts`（含 `suggested_alias`）。本组件把冲突渲染成可编辑别名列表，
//! 用户确认后把 `远端名 → 本地子命令名` 映射回传，父页带同一接口重放同步。
//!
//! 由父页条件渲染挂载（每次冲突都重新挂载，别名从 `suggested_alias` 正确预填）。

use dioxus::prelude::*;

use crate::components::modal::Modal;
use common::api::McpToolNameConflict;

/// 冲突行 → (远端名, 当前别名) 初值：建议别名由后端按同一套命名规则生成
fn initial_rows(conflicts: &[McpToolNameConflict]) -> Vec<(String, String)> {
    conflicts
        .iter()
        .map(|conflict| {
            (
                conflict.remote_name.clone(),
                conflict.suggested_alias.clone(),
            )
        })
        .collect()
}

/// 再校验一遍别名清单，返回第一条错误（前端拦一次，后端仍是权威）
fn validate_rows(rows: &[(String, String)]) -> Result<(), String> {
    let mut seen: Vec<String> = Vec::with_capacity(rows.len());
    for (remote_name, alias) in rows {
        let alias = alias.trim();
        common::models::validate_action_name(alias)
            .map_err(|reason| format!("{} 的别名不合法：{}", remote_name, reason))?;
        if seen.iter().any(|name| name == alias) {
            return Err(format!("子命令名 {} 重复，请换一个", alias));
        }
        seen.push(alias.to_string());
    }
    Ok(())
}

#[component]
pub fn McpToolAliasModal(
    server_name: String,
    conflicts: Vec<McpToolNameConflict>,
    /// 回传 (远端名, 本地子命令名) 清单；父页据此重放同步
    on_confirm: EventHandler<Vec<(String, String)>>,
    on_close: EventHandler<()>,
) -> Element {
    let conflict_rows = conflicts.clone();
    let mut rows = use_signal(move || initial_rows(&conflicts));
    let mut error = use_signal(String::new);

    let handle_confirm = move |_| {
        let current = rows();
        match validate_rows(&current) {
            Ok(()) => {
                on_confirm.call(
                    current
                        .into_iter()
                        .map(|(remote_name, alias)| (remote_name, alias.trim().to_string()))
                        .collect(),
                );
            }
            Err(reason) => error.set(reason),
        }
    };

    rsx! {
        Modal {
            title: format!("工具命名冲突：{server_name}"),
            show: true,
            on_close: move |_| on_close.call(()),
            footer: rsx! {
                button { class: "btn hud-btn btn-ghost", onclick: move |_| on_close.call(()), "取消" }
                button { class: "btn hud-btn btn-primary", onclick: handle_confirm, "确认并同步" }
            },
            div { class: "max-h-[70vh] overflow-y-auto space-y-3 pr-1",
                p { class: "text-sm text-base-content/70",
                    "以下远端工具名与本地子命令规则冲突，本次同步未写入任何子命令。请为每条指定本地子命令名（字母、数字、下划线、短横线，且不能是 help），确认后按别名重新同步。"
                }
                for (idx, conflict) in conflict_rows.iter().enumerate() {
                    div { class: "border border-base-300 rounded-box p-3 space-y-2", key: "{idx}",
                        div { class: "flex flex-wrap items-center gap-2 text-sm",
                            code { class: "bg-base-200 rounded px-1", "{conflict.remote_name}" }
                            span { class: "text-warning", "{conflict.reason}" }
                        }
                        input {
                            class: "input input-bordered input-sm w-full",
                            value: "{rows()[idx].1}",
                            placeholder: "本地子命令名",
                            oninput: move |e| {
                                let value = e.value();
                                let mut current = rows.write();
                                if let Some(row) = current.get_mut(idx) {
                                    row.1 = value;
                                }
                            },
                        }
                    }
                }
                if !error().is_empty() {
                    p { class: "text-xs text-error", "{error}" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conflict(remote: &str, suggested: &str) -> McpToolNameConflict {
        McpToolNameConflict {
            remote_name: remote.to_string(),
            reason: "与系统保留子命令 help 同名".to_string(),
            suggested_alias: suggested.to_string(),
        }
    }

    #[test]
    fn initial_rows_prefill_suggested_aliases() {
        let rows = initial_rows(&[conflict("help", "help_tool"), conflict("a.b", "a_b")]);
        assert_eq!(
            rows,
            vec![
                ("help".to_string(), "help_tool".to_string()),
                ("a.b".to_string(), "a_b".to_string()),
            ]
        );
    }

    #[test]
    fn validate_rows_rejects_illegal_and_duplicate_aliases() {
        assert!(
            validate_rows(&[("help".to_string(), "help".to_string())]).is_err(),
            "业务别名不得占用保留子命令"
        );
        assert!(validate_rows(&[("a.b".to_string(), "a b".to_string())]).is_err());
        assert!(
            validate_rows(&[("a".to_string(), String::new())]).is_err(),
            "空别名必须拒绝"
        );
        assert!(
            validate_rows(&[
                ("one".to_string(), "same".to_string()),
                ("two".to_string(), "same".to_string()),
            ])
            .is_err()
        );
        assert!(
            validate_rows(&[
                ("one".to_string(), "first".to_string()),
                ("two".to_string(), " second ".to_string()),
            ])
            .is_ok()
        );
    }
}
