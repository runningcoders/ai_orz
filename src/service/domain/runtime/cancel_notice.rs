//! 取消提示消息：「停在哪 / 最近一次行动 / 仍在跑的进程 / 之后怎么处理」
//!
//! 取消思考后，以 Agent→User 普通消息写进消息链（`to_role=User`：只投递、不唤醒）。
//! 文案**纯函数**拼装（[`build_cancel_notice`]），进程清单**按 in-flight call_id
//! 精确过滤**（[`running_processes_for_call`]）—— registry 里还有用户显式
//! `background` 起的其它进程，不能一把扫全表混进提示。

use crate::pkg::agent_runtime_state::{AgentThinkRuntime, InFlightAction};
use crate::pkg::process::{ProcessEntry, ProcessStatus};

/// 拼装取消提示消息的输入（纯数据，便于单测断言）
#[derive(Debug, Clone)]
pub(crate) struct CancelNoticeInput<'a> {
    /// 取消时已消耗的思考轮次数（`BudgetState.total_rounds`；0 = 轮次还没开始）
    pub rounds: usize,
    /// 取消时正在 await 的那次工具调用（None = 模型调用 / 轮次之间）
    pub in_flight: Option<&'a InFlightAction>,
    /// 本次 in-flight 调用名下的进程条目（已按 call_id 精确过滤、只留 Running）
    pub processes: &'a [ProcessEntry],
    /// 当前时刻（epoch ms，用于算已跑时长）
    pub now_ms: u64,
}

/// 按 in-flight call_id 精确取「仍在跑」的进程（不扫全表）
///
/// - 只按 `call_id` 过滤：`shell_exec` 的进程条目用 `ctx.tool_call_id()` 作 call_id，
///   dispatch 预分配并注入的那个正是 in-flight 槽里的 `call_id`；
/// - 只留 `Running`：已退出的不进清单。
pub(crate) fn running_processes_for_call(call_id: &str) -> Vec<ProcessEntry> {
    crate::pkg::process::registry()
        .list_by_call_id(call_id)
        .into_iter()
        .filter(|e| e.status == ProcessStatus::Running)
        .collect()
}

/// 从运行时读 in-flight 槽并拼出取消提示文案（consolidate 与单测共用同一链路）
///
/// 取消时 in-flight 槽**不清**（dispatch 的取消出口保留了它），所以取消返回后
/// 这里仍能读到「最后在 await 的那个工具」。读不到（取消发生在模型调用 /
/// 轮次之间）→ `in_flight = None`，文案写明「无后台进程在跑」。
pub(crate) fn notice_from_runtime(
    rt: &AgentThinkRuntime,
    total_rounds: usize,
    now_ms: u64,
) -> String {
    let in_flight = rt.in_flight();
    notice_from_parts(total_rounds, in_flight.as_ref(), now_ms)
}

/// 按「轮次数 + 在飞行动」直接拼装取消提示（运行态句柄不可得时的兜底入口）
///
/// 进程清单仍按在飞行动的 `call_id` 精确过滤；`in_flight` 为空写明无后台进程在跑。
pub(crate) fn notice_from_parts(
    total_rounds: usize,
    in_flight: Option<&InFlightAction>,
    now_ms: u64,
) -> String {
    let processes = in_flight
        .map(|action| running_processes_for_call(&action.call_id))
        .unwrap_or_default();
    build_cancel_notice(&CancelNoticeInput {
        rounds: total_rounds,
        in_flight,
        processes: &processes,
        now_ms,
    })
}

/// 已跑时长（秒）：`now_ms` 与起点的差，向下取整
fn elapsed_secs(now_ms: u64, started_at: u64) -> u64 {
    now_ms.saturating_sub(started_at) / 1000
}

/// 截断过长命令（避免提示消息被超长命令行撑爆）
fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let cut: String = text.chars().take(max_chars).collect();
    format!("{cut}…")
}

/// 拼装取消提示消息（纯函数）
///
/// 四段：停在哪（阶段 + 第几轮）/ 最近一次行动（含已跑时长、PID、log 路径）/
/// Running 进程清单（只列本次调用）/ 之后怎么处理。
///
/// 无 in-flight 行动（取消发生在模型 await / 轮次之间）时明确写
/// 「无后台进程在跑」——不能让用户以为还有进程挂着。
pub(crate) fn build_cancel_notice(input: &CancelNoticeInput<'_>) -> String {
    let mut out = String::new();

    let rounds_part = if input.rounds == 0 {
        "尚未开始思考轮次".to_string()
    } else {
        format!("第 {} 轮", input.rounds)
    };

    match input.in_flight {
        Some(action) => {
            // ---- 停在哪 ----
            out.push_str(&format!(
                "⏹ 思考已取消（{rounds_part} · 工具执行阶段：{} 尚未返回）。\n\n",
                action.tool_name
            ));

            // ---- 最近一次行动 ----
            let elapsed = elapsed_secs(input.now_ms, action.started_at);
            out.push_str(&format!(
                "最近一次行动：{} · 已运行 {elapsed} 秒\n",
                action.tool_name
            ));
            out.push_str(&format!(
                "  入参：{}\n",
                truncate_chars(&action.args_preview, 200)
            ));
            if let Some(first) = input.processes.first() {
                out.push_str(&format!(
                    "  PID：{} · 日志：{}\n",
                    first.pid, first.log_path
                ));
            }
            out.push('\n');

            // ---- Running 进程清单（按 in-flight call_id 精确过滤）----
            if input.processes.is_empty() {
                out.push_str(
                    "本次调用没有登记在跑的后台进程（不是 shell_exec 起的进程，或进程已退出）。\n\n",
                );
            } else {
                out.push_str(&format!(
                    "仍在后台运行的进程（本次调用，共 {} 个）：\n",
                    input.processes.len()
                ));
                for entry in input.processes {
                    let running_for = elapsed_secs(input.now_ms, entry.started_at);
                    out.push_str(&format!(
                        "- PID {} · {} · 已运行 {running_for} 秒 · 日志：{}\n",
                        entry.pid,
                        truncate_chars(&entry.command, 120),
                        entry.log_path
                    ));
                }
                out.push('\n');
            }
        }
        None => {
            // ---- 停在哪：无 in-flight 行动 ----
            out.push_str(&format!(
                "⏹ 思考已取消（{rounds_part} · 模型调用 / 轮次之间）。\n\n"
            ));
            // 边界要求：必须写明「无后台进程在跑」
            out.push_str("无后台进程在跑——取消发生在工具调用的间隙，没有正在执行的工具。\n\n");
        }
    }

    // ---- 之后怎么处理 ----
    if input.in_flight.is_some() && !input.processes.is_empty() {
        out.push_str(
            "之后的消息可以直接说怎么处理：让它继续跑（用 shell_status 查进度）、\
             或杀掉它（shell_kill）；也可以直接说下一步要做什么。\n",
        );
    } else {
        out.push_str("之后的消息可以直接说下一步要做什么，我会重新开始。\n");
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_flight_action(call_id: &str, tool: &str) -> InFlightAction {
        InFlightAction {
            call_id: call_id.to_string(),
            tool_name: tool.to_string(),
            args_preview: r#"{"command":"sleep 300"}"#.to_string(),
            started_at: 1_000_000,
        }
    }

    fn process_entry(pid: u32, call_id: &str, command: &str) -> ProcessEntry {
        ProcessEntry {
            pid,
            tool_id: "shell_exec".to_string(),
            call_id: call_id.to_string(),
            agent_id: Some("agent-1".to_string()),
            project_id: None,
            task_id: None,
            command: command.to_string(),
            working_dir: "/tmp".to_string(),
            log_path: format!("/tmp/logs/{call_id}.log"),
            background: false,
            started_at: 1_000_000,
            status: ProcessStatus::Running,
            exit_code: None,
            finished_at: None,
        }
    }

    #[test]
    fn notice_with_in_flight_contains_action_pid_and_log() {
        let action = in_flight_action("tc_abc", "shell_exec");
        let procs = vec![process_entry(4242, "tc_abc", "sleep 300")];
        let text = build_cancel_notice(&CancelNoticeInput {
            rounds: 2,
            in_flight: Some(&action),
            processes: &procs,
            now_ms: 1_000_000 + 15_000,
        });

        assert!(text.contains("第 2 轮"), "停在哪：轮次：{text}");
        assert!(text.contains("shell_exec"), "工具名：{text}");
        assert!(text.contains("已运行 15 秒"), "已跑时长：{text}");
        assert!(text.contains("4242"), "PID：{text}");
        assert!(text.contains("/tmp/logs/tc_abc.log"), "log 路径：{text}");
        assert!(text.contains("仍在后台运行的进程"), "进程清单：{text}");
        assert!(text.contains("sleep 300"), "命令摘要：{text}");
        assert!(text.contains("shell_kill"), "怎么处理：{text}");
    }

    #[test]
    fn notice_without_in_flight_says_no_background_process() {
        let text = build_cancel_notice(&CancelNoticeInput {
            rounds: 1,
            in_flight: None,
            processes: &[],
            now_ms: 1_000_000,
        });

        assert!(
            text.contains("无后台进程在跑"),
            "边界要求：无 in-flight 时必须写明无后台进程在跑：{text}"
        );
        assert!(text.contains("第 1 轮"), "停在哪：{text}");
        // 无 in-flight 时不出现「最近一次行动」段（没有行动可报）
        assert!(!text.contains("最近一次行动"));
    }

    #[test]
    fn notice_in_flight_without_process_says_none_registered() {
        let action = in_flight_action("tc_xyz", "tavily_search");
        let text = build_cancel_notice(&CancelNoticeInput {
            rounds: 1,
            in_flight: Some(&action),
            processes: &[],
            now_ms: 1_000_000 + 3_000,
        });

        assert!(text.contains("tavily_search"));
        assert!(text.contains("已运行 3 秒"));
        assert!(
            text.contains("没有登记在跑的后台进程"),
            "非 shell_exec 工具无进程条目：{text}"
        );
        assert!(
            !text.contains("仍在后台运行的进程"),
            "无进程时不该列清单：{text}"
        );
    }

    #[test]
    fn notice_rounds_zero_says_not_started() {
        let text = build_cancel_notice(&CancelNoticeInput {
            rounds: 0,
            in_flight: None,
            processes: &[],
            now_ms: 1_000_000,
        });
        assert!(text.contains("尚未开始思考轮次"), "{text}");
    }

    #[test]
    fn running_processes_only_returns_running_and_exact_call_id() {
        // 用全局 registry 造三条：两条同 call_id（一条已退出）、一条别的 call_id
        let reg = crate::pkg::process::registry();
        let mut running = process_entry(88011, "tc_notice_hit", "sleep 100");
        running.status = ProcessStatus::Running;
        let mut exited = process_entry(88012, "tc_notice_hit", "echo done");
        exited.status = ProcessStatus::Exited;
        let mut other = process_entry(88013, "tc_notice_other", "sleep 999");
        other.background = true; // 用户显式 background 的进程，不得混进清单
        reg.register(running.clone());
        reg.register(exited);
        reg.register(other.clone());

        let hit = running_processes_for_call("tc_notice_hit");
        assert_eq!(hit.len(), 1, "只留 Running 且 call_id 精确匹配：{hit:?}");
        assert_eq!(hit[0].pid, 88011);
        assert!(
            hit.iter().all(|e| e.pid != 88013),
            "不得混进其它 call_id 的 background 进程"
        );

        reg.remove(88011);
        reg.remove(88012);
        reg.remove(88013);
    }

    /// `notice_from_runtime`：取消时 in-flight 槽（未清）→ 文案带工具名 / 进程 PID /
    /// log 路径；进程按槽里的 call_id 精确过滤（别的 call_id 不混进来）。
    #[test]
    fn notice_from_runtime_reads_in_flight_slot_and_registry() {
        let rt =
            AgentThinkRuntime::new("agent-rt-notice".to_string(), "trace-rt-notice".to_string());
        rt.set_in_flight(InFlightAction {
            call_id: "tc_rt_hit".to_string(),
            tool_name: "shell_exec".to_string(),
            args_preview: r#"{"command":"sleep 300"}"#.to_string(),
            started_at: 1_000_000,
        });
        let reg = crate::pkg::process::registry();
        reg.register(process_entry(88101, "tc_rt_hit", "sleep 300"));
        reg.register(process_entry(88102, "tc_rt_other", "sleep 999"));

        let text = notice_from_runtime(&rt, 2, 1_015_000);

        assert!(text.contains("shell_exec"), "工具名：{text}");
        assert!(text.contains("第 2 轮"), "轮次：{text}");
        assert!(text.contains("88101"), "in-flight call_id 的进程：{text}");
        assert!(text.contains("/tmp/logs/tc_rt_hit.log"), "log 路径：{text}");
        assert!(text.contains("已运行 15 秒"), "已跑时长：{text}");
        assert!(
            !text.contains("88102"),
            "别的 call_id 的进程不得混进提示：{text}"
        );

        reg.remove(88101);
        reg.remove(88102);
    }

    /// 取消发生在模型调用 / 轮次之间（in-flight 槽为空）→ 文案写明「无后台进程在跑」
    #[test]
    fn notice_from_runtime_without_in_flight_says_no_background_process() {
        let rt = AgentThinkRuntime::new("agent-rt-empty".to_string(), "trace-rt-empty".to_string());
        let text = notice_from_runtime(&rt, 1, 1_000_000);
        assert!(text.contains("无后台进程在跑"), "{text}");
        assert!(text.contains("第 1 轮"), "{text}");
    }
}
