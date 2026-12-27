//! `legacy_awaken` 蓝图的拓扑不变量测试
//!
//! 这些用例不碰 I/O，只锁住「图本身是否还成立」——老链路里这些约束
//! 全部藏在 `match think_result` 的分支里，漏一个分支就是静默丢路径；
//! 现在是显式的边，可以被断言。

use super::blueprint::{
    MAX_LOOP_ROUNDS, declared_loops, derived_max_activations, legacy_awaken_blueprint,
};
use super::discover_node::MAX_DISCOVERY_ROUNDS;
use super::nodes::{
    EXIT_CANCELLED, EXIT_MAX_ROUNDS, SIGNAL_CANCELLED, map_think_result, sample_results,
};
use super::poll_node::{NODE_POLL_EXIT, NODE_POLL_FRONT};
use crate::pkg::think_path::ThinkPathBlueprint;
use crate::service::domain::runtime::inbox::MAX_ABSORPTIONS_PER_WAKE;
use crate::service::domain::runtime::types::{ThinkLoopResult, WakeUsage};

/// discover 轨迹行：同一 token 预算下 CJK 与拉丁留下**不同字符数**
///
/// 改造前单行固定截断 200 **字符**：CJK 200 字符 = 200 token，拉丁 200 字符 = 50 token
/// —— 同一预算在英文上白扔 3/4 额度。改后按 token 裁 ⇒ 拉丁留 ~800 字符。
/// 静态依据在旧树（`to_summary_text(TRAIL_SUMMARY_CHARS)` + `truncate_str` 按 chars 截），
/// 未把断言搬到旧树实跑 ⇒ R66 档②「改前应红」，不是「改前必红」。
#[test]
fn discover_trail_line_budget_counts_tokens_not_chars() {
    use super::discover_node::trail_line;
    use crate::models::cortex_types::ChatMessage;
    use crate::pkg::tokens::estimate_tokens;

    let cjk = ChatMessage::User {
        content: "字".repeat(1_000),
    };
    let latin = ChatMessage::User {
        content: "a".repeat(2_000),
    };

    let cjk_line = trail_line(&cjk, Some(200));
    let latin_line = trail_line(&latin, Some(200));

    assert!(
        estimate_tokens(&cjk_line) <= 200,
        "截断后必须满足预算: {}",
        estimate_tokens(&cjk_line)
    );
    assert!(
        estimate_tokens(&latin_line) <= 200,
        "截断后必须满足预算: {}",
        estimate_tokens(&latin_line)
    );
    // 同一 200 token 预算：CJK 剩 ~199 字符，拉丁剩 ~795 字符
    assert!(
        latin_line.chars().count() > cjk_line.chars().count() * 3,
        "字符口径下两者都是 200 字符；token 口径下应当差 3 倍以上: cjk={} latin={}",
        cjk_line.chars().count(),
        latin_line.chars().count()
    );

    // 容量未配 ⇒ 不裁（整行原样，含 1_000 个 CJK 字）
    let unset = trail_line(&cjk, None);
    assert_eq!(
        unset.chars().count(),
        "[user] ".chars().count() + 1_000,
        "未配容量时不得截断: {}",
        unset.chars().count()
    );
}

fn blueprint() -> ThinkPathBlueprint {
    legacy_awaken_blueprint().expect("legacy_awaken blueprint")
}

fn edges_from(bp: &ThinkPathBlueprint, from: &str) -> Vec<(String, Option<String>)> {
    bp.edges
        .iter()
        .filter(|e| e.from == from)
        .map(|e| (e.to.clone(), e.on.clone()))
        .collect()
}

#[test]
fn entry_and_nodes_are_declared() {
    let bp = blueprint();
    assert_eq!(bp.entry, "intent");
    let ids: Vec<&str> = bp.nodes.iter().map(|n| n.id.as_str()).collect();
    for expected in [
        "intent",
        NODE_POLL_FRONT,
        "retrieve",
        "prepare",
        "deliberate",
        "compact",
        "force_compact",
        "discover",
        NODE_POLL_EXIT,
        "consolidate",
    ] {
        assert!(ids.contains(&expected), "{expected} missing: {ids:?}");
    }
}

/// 终止性护栏：每个节点都必须显式声明激活预算
///
/// 图 + 回环没有静态环检测，预算是唯一的停车手段（且默认是「只跑一次」）。
/// 新增节点而忘记声明预算，是「上线后跑不完」的最常见原因。
#[test]
fn every_node_declares_an_activation_budget() {
    for node in &blueprint().nodes {
        assert!(
            node.budget.max_activations.is_some(),
            "node {} has no explicit max_activations",
            node.id
        );
    }
}

/// 每节点预算必须与 `declared_loops()` 的推导完全一致，且总和受 `max_steps` 兜底
#[test]
fn activation_budgets_are_derived_from_declared_loops() {
    let bp = blueprint();
    let loops = declared_loops();
    let mut total = 0usize;
    for node in &bp.nodes {
        let derived = derived_max_activations(&node.id, &loops);
        assert_eq!(
            node.budget.max_activations,
            Some(derived),
            "node {} budget is not derived from declared loops",
            node.id
        );
        total += derived;
    }
    assert!(
        bp.limits.max_steps >= total,
        "max_steps {} < derived budgets sum {}",
        bp.limits.max_steps,
        total
    );
}

/// 回边覆盖：边集里静态可见的每个环，都必须被某条已声明回环覆盖
///
/// 这是「新增回边忘记同步预算表」的机制化拦截：故障从运行期 Internal
/// 前移成测试失败，而不是等上线后在「无合法候选」处收场。
#[test]
fn every_back_edge_is_covered_by_a_declared_loop() {
    let bp = blueprint();
    let loops = declared_loops();
    let reachable = |start: &str, target: &str| -> bool {
        let mut stack = vec![start];
        let mut seen = std::collections::HashSet::new();
        while let Some(cur) = stack.pop() {
            if cur == target {
                return true;
            }
            if !seen.insert(cur) {
                continue;
            }
            stack.extend(
                bp.edges
                    .iter()
                    .filter(|e| e.from == cur)
                    .map(|e| e.to.as_str()),
            );
        }
        false
    };
    for e in &bp.edges {
        // 回边：`to` 能沿其它边走回 `from`
        if reachable(&e.to, &e.from) {
            let covered = loops.iter().any(|l| {
                l.members.contains(&e.from.as_str()) && l.members.contains(&e.to.as_str())
            });
            assert!(
                covered,
                "back edge {} -> {} lies on a cycle but is not covered by any declared loop",
                e.from, e.to
            );
        }
    }
}

#[test]
fn loop_nodes_budget_is_explicitly_loosened() {
    let bp = blueprint();
    let budget_of = |id: &str| -> Option<usize> {
        bp.nodes
            .iter()
            .find(|n| n.id == id)
            .and_then(|n| n.budget.max_activations)
    };
    // 回环上的节点必须允许多次出现；其余默认一次。
    // 预算 = 1 + Σ 所在回环上限：prepare/deliberate 同时在 overflow、
    // discovery、absorption 三条环上；compact 不在 discovery 环上。
    // ⚠️ 断言的是常量推导式而不是抄下来的字面量 —— 抄一份数字到这里就是第三份真相。
    assert_eq!(
        budget_of("prepare"),
        Some(1 + MAX_LOOP_ROUNDS + MAX_DISCOVERY_ROUNDS + MAX_ABSORPTIONS_PER_WAKE)
    );
    assert_eq!(
        budget_of("deliberate"),
        Some(1 + MAX_LOOP_ROUNDS + MAX_DISCOVERY_ROUNDS + MAX_ABSORPTIONS_PER_WAKE)
    );
    assert_eq!(
        budget_of("compact"),
        Some(1 + MAX_LOOP_ROUNDS + MAX_ABSORPTIONS_PER_WAKE)
    );
    assert_eq!(budget_of("intent"), Some(1 + MAX_ABSORPTIONS_PER_WAKE));
    assert_eq!(
        budget_of(NODE_POLL_FRONT),
        Some(1 + MAX_ABSORPTIONS_PER_WAKE)
    );
    assert_eq!(
        budget_of(NODE_POLL_EXIT),
        Some(1 + MAX_ABSORPTIONS_PER_WAKE)
    );
    assert_eq!(budget_of("consolidate"), Some(1));
}

/// `Deliberate` 可能产出的每个信号都必须有一条从它出发的边
///
/// ⚠️ 这里**从真实映射函数穷举**，不用手写字面量数组。
/// 老写法是把 `["done","overflow","max_rounds","cancelled"]` 抄一份到测试里 ——
/// 那是第三份真相：改了 `map_think_result` 而测试没跟着改，断言照样绿，
/// 运行时却因无候选而静默终止（不写 Trace、不报统计、不发事件）。
#[test]
fn every_deliberate_exit_signal_has_an_edge() {
    let bp = blueprint();
    let outs = edges_from(&bp, "deliberate");
    for result in sample_results() {
        let mapped = map_think_result(result);
        let tag = mapped.signal.tag().to_string();
        assert!(
            outs.iter()
                .any(|(_, on)| on.as_deref() == Some(tag.as_str())),
            "deliberate yields signal `{tag}` but no edge declares it: {outs:?}"
        );
    }
}

/// 反向：蓝图声明的每条 `deliberate` 出边，都必须有手段真的产出这个 Tag
///
/// 只测「产出都有边」还不够 —— 反过来，「边存在但没人产出」同样危险：
/// 那意味着配置了一条永远走不到的路径，压缩或收尾逻辑形同虚设。
#[test]
fn every_deliberate_edge_signal_is_reachable() {
    let bp = blueprint();
    let produced: Vec<String> = sample_results()
        .into_iter()
        .map(|r| map_think_result(r).signal.tag().to_string())
        .collect();
    for (to, on) in edges_from(&bp, "deliberate") {
        let Some(tag) = on else { continue };
        assert!(
            produced.contains(&tag),
            "edge deliberate→{to} declares signal `{tag}` but no ThinkLoopResult yields it: {produced:?}"
        );
    }
}

/// `Artifacts.exit` 是 `Consolidate` 的唯一分支依据：它必须能消化的每个值都自洽
///
/// `Consolidate` 目前只特判 `final` 与 `cancelled`，其余走通用分支。
/// 关键在于「哪些 exit 真的会被送到 `Consolidate`」——这是由图拓扑决定的：
/// `overflow` 必须先过 `compact → prepare` 回环，不可能直达收尾。
#[test]
fn consolidate_only_sees_exits_the_graph_can_deliver() {
    let bp = blueprint();
    // 能直达 consolidate 的前驱
    let direct: Vec<&str> = bp
        .edges
        .iter()
        .filter(|e| e.to == "consolidate")
        .map(|e| e.from.as_str())
        .collect();
    assert!(
        direct.contains(&"deliberate"),
        "deliberate(cancelled) should feed consolidate directly"
    );
    // 正常收尾统一经过出口检查：force_compact / final / direct / clarify
    // 都不能绕过 `poll_exit`，否则会把已作废的答复发出去
    assert!(
        direct.contains(&NODE_POLL_EXIT),
        "poll_exit should feed consolidate"
    );
    // T5：取消短路边按**信号**断言，不按前驱存在性断言 —— 守卫仍是
    // 「正常收尾必须过 poll_exit」，不是放宽成「force_compact/compact 可以直达」。
    // 合法性：两条边都只带 SIGNAL_CANCELLED；取消分支不写 artifacts.content
    // （CompactNode::run 取消赢 → exit=EXIT_CANCELLED、不设 content），且
    // consolidate 对 EXIT_CANCELLED 的判定在通用分支之前 → 已作废的答复不会发出。
    let signals_of = |from: &str, to: &str| -> Vec<&str> {
        bp.edges
            .iter()
            .filter(|e| e.from == from && e.to == to)
            .map(|e| e.on.as_deref().unwrap_or(""))
            .collect()
    };
    assert_eq!(
        signals_of("force_compact", "consolidate"),
        vec![SIGNAL_CANCELLED],
        "force_compact→consolidate 只允许取消信号（正常收尾仍只经 poll_exit）"
    );
    assert_eq!(
        signals_of("compact", "consolidate"),
        vec![SIGNAL_CANCELLED],
        "compact→consolidate 只允许取消信号（overflow 正常路径仍走 compact→prepare 回环）"
    );
    // 不得有 done 直达：这两条取消边不能变成绕过出口检查的旁路。
    assert!(
        !bp.edges.iter().any(|e| {
            (e.from == "force_compact" || e.from == "compact")
                && e.to == "consolidate"
                && e.on.as_deref() != Some(SIGNAL_CANCELLED)
        }),
        "force_compact/compact 到达 consolidate 的所有边都必须是 cancelled 信号"
    );

    // ForceCompact 会把 exit 改写成 max_rounds，这是 Consolidate 必见的一个值。
    // 断言的是**监控口径**：Trace 元数据用原值、统计事件用小写，合起来必须与
    // 老 `awaken` 完全一致 —— 否则同一个退出原因会在看板上分裂成两个标签。
    assert_eq!(EXIT_MAX_ROUNDS, "MaxRoundsExceeded");
    assert_eq!(EXIT_MAX_ROUNDS.to_lowercase(), "maxroundsexceeded");
}

/// 取消终态出口：`ThinkLoopResult::Cancelled` → `EXIT_CANCELLED`（→ consolidate 走
/// `finalize_abort(AbortKind::Cancelled)`）。
///
/// T1 的三条取消路径（轮首兜底 / LLM await 竞争 / 小脑 await 竞争）都汇到
/// `ThinkLoopResult::Cancelled`，出口映射必须把三者一致地送到 `EXIT_CANCELLED`——
/// 若落到普通失败出口，consumer 会把它当失败重投。
#[test]
fn cancelled_result_maps_to_exit_cancelled() {
    let mapped = map_think_result(ThinkLoopResult::Cancelled {
        messages: Vec::new(),
        total_rounds: 2,
    });
    assert_eq!(
        mapped.exit, EXIT_CANCELLED,
        "Cancelled 结果必须映射到 EXIT_CANCELLED 出口（consolidate 凭它走 finalize_abort(Cancelled)）"
    );
    assert_eq!(
        mapped.signal.tag(),
        "cancelled",
        "deliberate 产出信号必须是 cancelled（蓝图 deliberate→consolidate 的边由它命中）"
    );
}

/// 唤醒级轮次记账：四个退出分支一律**原样透传绝对轮次**，不再做分支加减法
///
/// 老口径（每周期 `start_round = 0`）必须在映射里区分「Final 不累加 / overflow
/// 累加 / max_rounds 覆盖 / cancelled 累加」四套加减法——任何一套写错都会让
/// Trace 的 `rounds_used` 与兜底存档静默跑偏，且没有任何测试会替你发现。
///
/// 改成唤醒级累计后，`start_round` 已带上前几个周期的量，四个分支统一
/// 「结果里是多少就是多少」。这条测试盯的正是「有没有人把累加加回来」。
#[test]
fn exit_mappings_passthrough_absolute_rounds() {
    for result in sample_results() {
        let expected = match &result {
            ThinkLoopResult::Final { rounds_used, .. } => *rounds_used,
            ThinkLoopResult::ContextOverflow { rounds_used, .. } => *rounds_used,
            ThinkLoopResult::MaxRoundsExceeded { total_rounds, .. } => *total_rounds,
            ThinkLoopResult::Cancelled { total_rounds, .. } => *total_rounds,
        };
        let mapped = map_think_result(result);
        assert_eq!(
            mapped.rounds, expected,
            "轮次必须与结果携带的绝对轮次一致（禁止再叠加基准值）"
        );
    }
}

/// 唤醒级用量：两个周期共用一个计量表，第二轮必须接着第一轮算
///
/// 这是「轮次上限平摊到整次唤醒」的核心契约：可用量 = 总预算 − 已用，
/// 而不是每个周期各自重发一份满额预算。
#[test]
fn wake_usage_accumulates_across_cycles() {
    let meter = WakeUsage::shared();
    assert_eq!(WakeUsage::snapshot(&meter), WakeUsage::default());

    // 周期 1：跑了 6 轮 / 1200 token / 45s
    let cycle1 = WakeUsage {
        rounds: 6,
        tokens: 1200,
        elapsed_secs: 45,
    };
    WakeUsage::store(&meter, cycle1);
    let base = WakeUsage::snapshot(&meter);
    assert_eq!(base, cycle1);

    // 周期 2 进来时看到的是**累计值**：总预算 10 → 只剩 4 轮
    let total_rounds: usize = 10;
    assert_eq!(
        total_rounds.saturating_sub(base.rounds),
        4,
        "第二轮只能拿到剩余 4 轮，不能重发满额 10 轮"
    );
    // 时长 / token 同口径：策略比较的是累计用量与总预算
    assert!(base.elapsed_secs > 0 && base.tokens > 0);
}

#[test]
fn every_exit_route_reaches_consolidate() {
    let bp = blueprint();
    let reachable_from = |start: &str| -> Vec<String> {
        let mut seen = vec![start.to_string()];
        let mut queue = vec![start.to_string()];
        while let Some(current) = queue.pop() {
            for (to, _) in edges_from(&bp, &current) {
                if !seen.contains(&to) {
                    seen.push(to.clone());
                    queue.push(to);
                }
            }
        }
        seen
    };
    for exit in ["consolidate", "force_compact", "compact"] {
        assert!(
            reachable_from(exit).contains(&"consolidate".to_string()),
            "{exit} cannot reach consolidate"
        );
    }
}

/// 进入 `prepare` 的边只有三条：retrieve 首装、compact 回环、poll_exit 转向
///
/// `prepare` 是最贵的节点之一（全量装配），任何新的入边都意味着一次
/// 额外的全量重装配成本，必须是有意为之——这是防意外回环的哨兵。
#[test]
fn prepare_is_fed_only_by_retrieve_compaction_or_poll_exit() {
    let bp = blueprint();
    let mut feeds: Vec<&str> = bp
        .edges
        .iter()
        .filter(|e| e.to == "prepare")
        .map(|e| e.from.as_str())
        .collect();
    feeds.sort_unstable();
    assert_eq!(feeds, vec!["compact", NODE_POLL_EXIT, "retrieve"]);
}

/// 完整思考图的走线锁：主链、压缩回环、新发现回环、无新息退出一次性断言
///
/// 与上面按信号穷举的用例互补：那些锁「deliberate 的每个信号有边可走」，
/// 这里锁「三条循环边各自接到正确的下一跳」——边接错节点时那些用例
/// 照样绿（信号有边即可），只有这里会红。
#[test]
fn thinking_graph_blueprint_wires_full_loop() {
    let bp = blueprint();
    assert_eq!(bp.entry, "intent");
    let has = |from: &str, to: &str, on: &str| {
        bp.edges
            .iter()
            .any(|e| e.from == from && e.to == to && e.on.as_deref() == Some(on))
    };
    // 主链：意图后先过新输入检查，再检索
    assert!(has("intent", NODE_POLL_FRONT, "done"));
    assert!(has(NODE_POLL_FRONT, "retrieve", "done"));
    assert!(has(NODE_POLL_FRONT, "intent", "new_input"));
    // 简单问题直答 / 信息不足澄清：先到出口检查，再收尾
    assert!(has("intent", NODE_POLL_EXIT, "direct"));
    assert!(has("intent", NODE_POLL_EXIT, "clarify"));
    assert!(has("retrieve", "prepare", "done"));
    assert!(has("prepare", "deliberate", "done"));
    // 正常收尾与转向：已执行过只做尾插后继续，未检索才回意图
    assert!(has("deliberate", NODE_POLL_EXIT, "done"));
    assert!(has(NODE_POLL_EXIT, "consolidate", "exit_done"));
    assert!(has(NODE_POLL_EXIT, "prepare", "rethink"));
    assert!(has(NODE_POLL_EXIT, "intent", "new_input"));
    // 既有压缩回环
    assert!(has("deliberate", "compact", "overflow"));
    assert!(has("compact", "prepare", "done"));
    // 新发现循环边：max_rounds 进 discover，有新词回 retrieve，无新词走压缩退出
    assert!(has("deliberate", "discover", "max_rounds"));
    assert!(has("discover", "retrieve", "new_findings"));
    assert!(has("discover", "force_compact", "no_new_findings"));
    assert!(has("force_compact", NODE_POLL_EXIT, "done"));
    assert!(has("deliberate", "consolidate", "cancelled"));
    // 节点数：intent/poll_front/retrieve/prepare/deliberate/compact/force_compact/
    // discover/poll_exit/consolidate
    assert_eq!(bp.nodes.len(), 10);
    // 预算：retrieve/discover/意图回退与新输入注入显式放开
    let budget = |id: &str| {
        bp.nodes
            .iter()
            .find(|n| n.id == id)
            .unwrap()
            .budget
            .max_activations
    };
    // 回环配对预算：N 轮再识别 = N 次新词回检索 + 1 次初始检索；discover 再多
    // 1 次激活留给软预算优雅退出（硬预算 = 软预算 + 1，见 blueprint.rs）
    // 回 intent 后 retrieve 会重跑，预算再叠加 MAX_ABSORPTIONS_PER_WAKE
    assert_eq!(
        budget("retrieve"),
        Some(MAX_DISCOVERY_ROUNDS + 1 + MAX_ABSORPTIONS_PER_WAKE)
    );
    assert_eq!(
        budget("discover"),
        Some(MAX_DISCOVERY_ROUNDS + 1 + MAX_ABSORPTIONS_PER_WAKE)
    );
    assert_eq!(
        budget("prepare"),
        Some(1 + MAX_LOOP_ROUNDS + MAX_DISCOVERY_ROUNDS + MAX_ABSORPTIONS_PER_WAKE)
    );
}

// ==================== retrieve_node::diff_terms 纯函数 ====================

/// visited 差集：去重 + 剔除已查词（discover 回环下不重复检索的关键）
#[test]
fn diff_terms_dedupes_and_drops_visited() {
    let candidates = vec!["a".to_string(), "a".to_string(), "b".to_string()];
    let queried = vec!["a".to_string()];
    // 重复的 a、已查过的 a 都被剔掉，只留新词 b
    assert_eq!(
        super::retrieve_node::diff_terms(&candidates, &queried),
        vec!["b".to_string()]
    );
}

/// 候选词先 trim：空串 / 纯空白剔除，避免拼出 `keyword = "  "` 这类空查询
#[test]
fn diff_terms_trims_and_skips_blank() {
    let candidates = vec![
        " b ".to_string(),
        String::new(),
        "  ".to_string(),
        "a".to_string(),
    ];
    // " b " trim 成 b；空串与纯空白不产生条目；顺序保持候选原序
    assert_eq!(
        super::retrieve_node::diff_terms(&candidates, &[]),
        vec!["b".to_string(), "a".to_string()]
    );
}

// ==================== discover_node::parse_discovery_json 纯函数 ====================

/// 宽容解析三层：markdown 代码块包裹 / 混入脏字段 / 纯散文 → 全部有兜底
///
/// 关键契约：**全失败不报错**（返回 default = 无新息，走退出路径）——
/// 模型输出抖动不该炸主流程（discover 是增强，不是闸门）。
#[test]
fn parse_discovery_json_lenient() {
    // Layer 2 生效：markdown 代码块包裹 + 前后散文
    let wrapped = concat!(
        "经过分析：\n```json\n",
        r#"{"new_key_terms":["新线索"],"prior_thinking_summary":"已尝试检索"}"#,
        "\n```\n以上。"
    );
    let outcome = super::discover_node::parse_discovery_json(wrapped);
    assert_eq!(outcome.new_key_terms, vec!["新线索".to_string()]);
    assert_eq!(outcome.prior_thinking_summary, "已尝试检索");

    // Layer 3 生效：数组混入非字符串（数字/布尔照 intent 先例转字符串，null 丢弃）
    let dirty =
        r#"{"new_key_terms":["a",42,true,null],"prior_thinking_summary":"s","confidence":"high"}"#;
    let outcome = super::discover_node::parse_discovery_json(dirty);
    assert_eq!(
        outcome.new_key_terms,
        vec!["a".to_string(), "42".to_string(), "true".to_string()]
    );
    assert_eq!(outcome.prior_thinking_summary, "s");

    // 纯散文（无任何 JSON）→ default：空 new_key_terms，不 panic 不报错
    let prose = "我认为没有任何新线索了，可以直接收尾。";
    let outcome = super::discover_node::parse_discovery_json(prose);
    assert!(outcome.new_key_terms.is_empty());
    assert_eq!(outcome.prior_thinking_summary, "");
}
