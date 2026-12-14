//! `/api/voice` 的判据测试集（设计 v2.0 §3.3 / §9.1）。
//!
//! 用 `#[path]` 而非 mod.rs 注册：保住 `mod voice_tests` 层级，
//! 让 `super::*` 能直接拿到父模块的私有项（`collect_speakable` / 常量）。
//!
//! 核心证据形态不是「我写了断言所以对」，而是
//! [`speech_validate_catches_broken_planner`]：构造一个**故意有缺陷**的 planner，
//! 证明这条断言在缺陷下真的会红。

use super::*;

/// 构造一段起于 `at_ms` 的实质内容段。
fn seg(text: &str, at_ms: i64) -> SpeechSegment {
    SpeechSegment {
        text: text.to_string(),
        at_ms,
        filler: false,
    }
}

/// 首段的预计朗读时长（毫秒），供「两段间隔 = X」的构造使用。
fn duration(text: &str) -> i64 {
    i64::from(SpeechTimeline::est_duration_ms(&seg(text, 0)))
}

// ==================== C1 · serde 往返 ====================

#[test]
fn speech_segment_serde_roundtrip_keeps_every_field() {
    for original in [
        SpeechSegment {
            text: "我先去把那页实时识别的文档翻出来。".to_string(),
            at_ms: 1_791_111_112_345,
            filler: false,
        },
        SpeechSegment {
            text: "嗯，我看下".to_string(),
            at_ms: 0,
            filler: true,
        },
    ] {
        let wire = serde_json::to_string(&original).expect("序列化不应失败");
        let back: SpeechSegment = serde_json::from_str(&wire).expect("反序列化不应失败");
        assert_eq!(back, original, "往返后必须逐字段相等，线格式 {wire}");
    }
}

#[test]
fn speech_timeline_serde_roundtrip_keeps_every_field() {
    let original = SpeechTimeline {
        segments: vec![seg("我先查一下。", 1_000), seg("稍等。", 5_000)],
    };
    let wire = serde_json::to_string(&original).expect("序列化不应失败");
    let back: SpeechTimeline = serde_json::from_str(&wire).expect("反序列化不应失败");
    assert_eq!(back, original, "往返后必须逐字段相等，线格式 {wire}");
}

// ==================== C2 · 七条判据 ====================

#[test]
fn speech_plan_splits_on_terminal_punct() {
    // 中文句末标点
    let zh = plan_speech("我先查一下。稍等。", 0);
    assert_eq!(zh.segments.len(), 2, "两个句号应切成 2 段");
    assert_eq!(zh.segments[0].text, "我先查一下。");
    assert_eq!(zh.segments[1].text, "稍等。");

    // 英文句末标点（. ! ? ;）逐类都要切
    let en = plan_speech("look.know!why?done;ok", 0);
    assert_eq!(
        en.segments
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>(),
        vec!["look.", "know!", "why?", "done;", "ok"],
        "英文句末标点与尾部残句都要成段"
    );

    // 换行也是句边界
    let nl = plan_speech("第一句\n第二句", 0);
    assert_eq!(nl.segments.len(), 2);
    assert_eq!(nl.segments[0].text, "第一句");
    assert_eq!(nl.segments[1].text, "第二句");

    // 9 个句末字符**逐个**断言：删掉 is_terminal_punct 里任意一个，本测试必红。
    //
    // 上一版只覆盖了 。 . ! ? ; \n 六个，全角 ！？； 零覆盖 —— 从字符集里删掉
    // 全角叹号/问号/分号中任意一个，当时 7 条测试全部保持绿色，判据声称覆盖、
    // 证据实际为零。这里改成逐元素断言，与 C3「断言在缺陷下真会红」同一把尺子。
    for punct in ['。', '！', '？', '；', '.', '!', '?', ';', '\n'] {
        let input = format!("前{punct}后");
        let timeline = plan_speech(&input, 0);
        let texts: Vec<String> = timeline.segments.iter().map(|s| s.text.clone()).collect();
        assert_eq!(
            texts,
            vec![format!("前{punct}").trim().to_string(), "后".to_string()],
            "句末字符 {punct:?} 必须切段（输入 {input:?}）"
        );
    }
}

#[test]
fn speech_plan_keeps_clause_intact() {
    // 无标点的长句不因长度自行切碎
    let plain = "我把那页实时识别的文档翻出来看看";
    let timeline = plan_speech(plain, 0);
    assert_eq!(timeline.segments.len(), 1, "无句末标点必须保持 1 段");
    assert_eq!(timeline.segments[0].text, plain);

    // 逗号不是切分点：切在逗号上会让朗读断在气口中间
    let with_comma = "我先去把那页文档翻出来，看看有没有流式档";
    let timeline = plan_speech(with_comma, 0);
    assert_eq!(timeline.segments.len(), 1, "逗号不得切碎");
    assert_eq!(timeline.segments[0].text, with_comma);
}

#[test]
fn speech_plan_inserts_filler_when_gap_would_exceed_2s() {
    let first = seg("我先查一下。", 0);
    let mut timeline = SpeechTimeline {
        segments: vec![
            first.clone(),
            seg("稍等。", duration("我先查一下。") + 3_500),
        ],
    };

    assert_eq!(timeline.gap_ms(1), Some(3_500));
    assert_eq!(
        timeline.validate(),
        Err(SpeechViolation::SilenceTooLong {
            at_index: 1,
            gap_ms: 3_500,
        }),
        "3500ms 静默必须被判据拦下"
    );

    let before = timeline.segments.len();
    fill_gaps(&mut timeline, 0);

    assert_eq!(timeline.validate(), Ok(()), "补 filler 后必须合规");
    assert!(
        timeline.segments.len() > before,
        "补白必须真的插入新段（{before} → {}）",
        timeline.segments.len()
    );
    assert!(
        timeline.segments.iter().skip(1).any(|s| s.filler),
        "插入的段必须标记 filler=true"
    );
    assert!(
        timeline.segments.iter().all(|s| !s.text.trim().is_empty()),
        "filler 段不得为空段"
    );
    assert!(
        timeline
            .segments
            .windows(2)
            .all(|w| w[0].at_ms <= w[1].at_ms),
        "补白后时间轴必须保持升序"
    );
}

#[test]
fn fill_gaps_terminates_when_now_ms_is_far_ahead() {
    // 回归坑位：缺陷形态 = 「插入后不推进 i」+「锚点被 prev_end.max(now_ms) 钳制」。
    // 当 now_ms 晚于 prev_end 超过 MAX_SILENCE_GAP_MS 时，每轮插入的 filler 都被钳到
    // 同一时刻 → gap_ms(i) 恒定 → 插入次数无上界（实测 200001 次插入仍未收敛，
    // segments.len() 涨到 200002）。旧版测试全传 now_ms = 0，恰好落在安全区，故全绿。
    //
    // 本测试断言的是「有限步内返回 + 产出可解释」：死循环不 panic，所以绝不能写成
    // 「调一次没 panic 就算过」。若实现退回旧形态，这里不会走到断言而是挂死
    // （取证方式见执行结果里的 shell `timeout` 实测）。

    // 用例一：单洞，整条静默都落在 now_ms 之前
    let mut timeline = SpeechTimeline {
        segments: vec![
            seg("我先查一下。", 0),
            seg("稍等。", duration("我先查一下。") + 3_500),
        ],
    };
    let before: Vec<SpeechSegment> = timeline.segments.clone();
    let now_ms = 2 * i64::from(MAX_SILENCE_GAP_MS) + 1_000; // 5000 > 4700，整洞已过去
    assert!(
        now_ms > timeline.segments[1].at_ms,
        "前提：now_ms 必须晚于整条时间轴，才落在缺陷触发区"
    );

    fill_gaps(&mut timeline, now_ms);

    assert_eq!(
        timeline.segments, before,
        "洞已整体过去时不得硬插（硬插会插到下一段之后，破坏升序且原地重试不收敛）"
    );
    assert_eq!(
        timeline.validate(),
        Err(SpeechViolation::SilenceTooLong {
            at_index: 1,
            gap_ms: 3_500,
        }),
        "不可补的洞必须如实报出（「过去已发生、不可追补」），而不是伪造合规"
    );

    // 用例二：多段累积（原缺陷报告里的第二种形态）
    let mut multi = SpeechTimeline {
        segments: vec![
            seg("我先查一下。", 0),
            seg("稍等。", duration("我先查一下。") + 3_500),
            seg("我看下。", duration("我先查一下。") + 3_500 + 600 + 2_700),
        ],
    };
    let multi_before = multi.segments.len();
    fill_gaps(&mut multi, 15_000);
    assert_eq!(
        multi.segments.len(),
        multi_before,
        "多段场景同样不得无界插入"
    );
    assert!(
        matches!(
            multi.validate(),
            Err(SpeechViolation::SilenceTooLong { .. })
        ),
        "多个洞都在过去 → 如实报出第一个超限静默，实际 {:?}",
        multi.validate()
    );
}

#[test]
fn fill_gaps_converges_when_hole_crosses_now_ms() {
    // 洞横跨 now_ms：now_ms 之前的部分不可补，之后的部分必须补满并收敛为 Ok。
    // 这条与上一条构成一对：证明「跳过已过去的部分」不等于「整条洞都放弃」。
    //
    // 可补满的前提（重要，V4 接线要知道）：首段结束 + MAX_SILENCE_GAP_MS >= now_ms。
    // 一旦 now_ms 晚于该上界，filler 的落脚点与上一段的间距本身已超 2s，
    // 而 2s 之前的区间已经过去、不允许补 → 这个洞**数学上补不满**，
    // fill_gaps 仍会补满 now_ms 之后的残余、但 validate() 会如实报出那段过去的静默。
    // 这不是补白失效，是「过去不可追补」的必然结果（见 fill_gaps 文档）。
    let now_ms = 2_500; // <= duration(首段) + 2000，属于可补满区
    let mut timeline = SpeechTimeline {
        segments: vec![
            seg("我先查一下。", 0),
            seg("稍等。", 8_000), // 洞 = 8000 - 1200 = 6800ms
        ],
    };
    assert_eq!(
        timeline.gap_ms(1),
        Some(6_800),
        "前提：这是一个 6800ms 的大洞"
    );

    fill_gaps(&mut timeline, now_ms);

    assert_eq!(
        timeline.validate(),
        Ok(()),
        "可补区间内的洞必须被补满到合规"
    );
    let fillers: Vec<&SpeechSegment> = timeline.segments.iter().filter(|s| s.filler).collect();
    assert!(!fillers.is_empty(), "必须真的插入了 filler");
    assert!(
        fillers.iter().all(|s| s.at_ms >= now_ms),
        "filler 不得早于 now_ms（过去不补声音），实际 {:?}",
        fillers.iter().map(|s| s.at_ms).collect::<Vec<_>>()
    );
    assert!(
        fillers.iter().all(|s| s.filler && s.text == FILLER_TEXT),
        "插入段必须是 FILLER_TEXT 且 filler=true"
    );
    assert!(
        timeline
            .segments
            .windows(2)
            .all(|w| w[0].at_ms <= w[1].at_ms),
        "补白后时间轴必须保持升序"
    );
    // step = filler_duration_ms() = 1000ms（"嗯，我看下" 5 字 ÷ 5 字/秒）：
    // filler 落点 2500 → 3500 → 4500 → 5500，末段结束 6500，
    // 距下一段 8000 只剩 1500ms <= 2000，停止。共 4 段。
    assert_eq!(fillers.len(), 4, "按 1000ms 步长恰好 4 段补满该洞");
    assert_eq!(
        fillers.iter().map(|s| s.at_ms).collect::<Vec<_>>(),
        vec![2_500, 3_500, 4_500, 5_500],
        "每插一段，剩余缺口严格下降一个 filler 时长"
    );
}

#[test]
fn speech_plan_allows_exactly_2s() {
    // 判据是「超」不是「达」：gap 恰好 2000ms 仍然合规
    let timeline = SpeechTimeline {
        segments: vec![
            seg("我先查一下。", 0),
            seg("稍等。", duration("我先查一下。") + 2_000),
        ],
    };
    assert_eq!(timeline.gap_ms(1), Some(i64::from(MAX_SILENCE_GAP_MS)));
    assert_eq!(timeline.validate(), Ok(()), "gap == 2000ms 必须放行");
}

#[test]
fn speech_plan_rejects_gap_over_2s() {
    // C4 后一半：与 speech_plan_allows_exactly_2s 构成边界对 ——
    // 2001ms 必须拦下，证明判据卡在「超」2000 而不是「达」2000
    let timeline = SpeechTimeline {
        segments: vec![
            seg("我先查一下。", 0),
            seg("稍等。", duration("我先查一下。") + 2_001),
        ],
    };
    assert_eq!(
        timeline.validate(),
        Err(SpeechViolation::SilenceTooLong {
            at_index: 1,
            gap_ms: 2_001,
        })
    );
}

#[test]
fn speech_plan_rejects_over_2000_chars() {
    // validate 侧：2001 字 → TooLong，2000 字 → Ok（同上「超」不是「达」）
    let over = SpeechTimeline {
        segments: vec![seg(&"我".repeat(MAX_SPEECH_CHARS + 1), 0)],
    };
    assert_eq!(over.validate(), Err(SpeechViolation::TooLong));

    let exact = SpeechTimeline {
        segments: vec![seg(&"我".repeat(MAX_SPEECH_CHARS), 0)],
    };
    assert_eq!(exact.validate(), Ok(()), "恰好 2000 字必须放行");

    // plan 侧：防失控截断 —— 超限输入不得产出超限时间轴
    let planned = plan_speech(&"我".repeat(MAX_SPEECH_CHARS + 500), 0);
    let produced: usize = planned
        .segments
        .iter()
        .map(|s| s.text.chars().count())
        .sum();
    assert_eq!(produced, MAX_SPEECH_CHARS, "超限输入必须截断到上限");
    assert_eq!(planned.validate(), Ok(()), "截断后的产出必须自洽合规");
}

#[test]
fn speech_plan_rejects_empty_segment() {
    // 空段与纯空白段都必须被判据识别（空白段朗读出来是静默，等于没说话）
    for blank in ["", "   ", "\n\t "] {
        let timeline = SpeechTimeline {
            segments: vec![seg(blank, 0)],
        };
        assert_eq!(
            timeline.validate(),
            Err(SpeechViolation::EmptySegment),
            "text = {blank:?} 必须判为空段"
        );
    }

    // plan_speech 不产出空段：切分时就已 trim 并跳过纯空白片
    let planned = plan_speech("  。  \n 。 ", 0);
    assert!(planned.segments.iter().all(|s| !s.text.trim().is_empty()));
    assert_eq!(planned.validate(), Ok(()));
}

#[test]
fn speech_plan_rejects_message_copy() {
    // 无标点长句 → 整段不切 → 该段 text 与 message 逐字相同 = 正文复制
    let message = "我".repeat(MESSAGE_COPY_MIN_CHARS + 1);
    let timeline = plan_speech(&message, 0);
    assert_eq!(timeline.segments.len(), 1);
    assert_eq!(
        timeline.segments[0].text, message,
        "前提：该段确实是正文原文"
    );
    assert_eq!(
        timeline.validate_against_message(&message),
        Err(SpeechViolation::DuplicatedMessage),
        "逐字复制正文必须被拦下（红线：TTS 只念 speech 不念 message）"
    );

    // 免责长度内不判复制：日常说话本来就会与正文重合
    let short = "收到，我马上办";
    let planned = plan_speech(short, 0);
    assert_eq!(planned.segments[0].text, short);
    assert_eq!(
        planned.validate_against_message(short),
        Ok(()),
        "短句重合是正常说话，不是正文复制"
    );

    // 改写过的口语化 speech 不报：同一 message 不同措辞必须放行
    let rewritten = SpeechTimeline {
        segments: vec![seg("我先去把那页文档翻出来，看看流式档有没有。", 0)],
    };
    assert_eq!(rewritten.validate_against_message(&message), Ok(()));
}

// ==================== C3 · 缺陷注入自证（本期核心证据） ====================

/// 故意有缺陷的 planner：切段正确，但把每段之间强行拉开 3500ms，且**从不补 filler**。
///
/// 它模拟的是「实现者忘了落实静默判据」这一真实缺陷形态。
struct BrokenPlanner;

impl BrokenPlanner {
    fn plan(message: &str, now_ms: i64) -> SpeechTimeline {
        let mut segments = Vec::new();
        let mut cursor = now_ms;
        for text in collect_speakable(message) {
            let current = seg(&text, cursor);
            cursor += i64::from(SpeechTimeline::est_duration_ms(&current)) + 3_500;
            segments.push(current);
        }
        SpeechTimeline { segments }
    }
}

#[test]
fn speech_validate_catches_broken_planner() {
    let message = "我先查一下。稍等。";

    // 前提一：正常实现产出的时间轴必须过判据，否则这条断言没有区分力
    let good = plan_speech(message, 0);
    assert_eq!(good.validate(), Ok(()), "plan_speech 自己的产出必须合规");
    assert_eq!(good.segments.len(), 2, "前提：正常实现不额外插段（无缺口）");

    // 前提二：缺陷实现确实没插 filler（证明它真的是缺陷，不是另一个好实现）
    let broken = BrokenPlanner::plan(message, 0);
    assert_eq!(broken.segments.len(), 2, "缺陷实现切段数正确，问题只在静默");
    assert!(
        !broken.segments.iter().any(|s| s.filler),
        "缺陷实现一个 filler 都没插"
    );

    // 核心断言：判据在缺陷下真的会红
    let err = broken
        .validate()
        .expect_err("缺陷时间轴必须被判据拦下 —— 这条断言若通过，说明判据是摆设");
    assert_eq!(
        err,
        SpeechViolation::SilenceTooLong {
            at_index: 1,
            gap_ms: 3_500,
        },
        "必须精确定位到第 1 段的 3500ms 静默，实际 {err:?}"
    );

    // 对照：同一缺陷时间轴补上 filler 后必须转 Ok —— 证明拦下它的确实是静默判据
    let mut repaired = BrokenPlanner::plan(message, 0);
    fill_gaps(&mut repaired, 0);
    assert_eq!(repaired.validate(), Ok(()), "补齐 filler 后必须转绿");
}

// ==================== C4 · 时钟由调用方注入 ====================

#[test]
fn speech_plan_shifts_with_injected_now_ms() {
    let message = "我先查一下。稍等。";

    // 首段 at_ms 恒等于注入值：plan_speech 不内部取时
    assert_eq!(plan_speech(message, 1_000).segments[0].at_ms, 1_000);
    assert_eq!(plan_speech(message, 1_000_000).segments[0].at_ms, 1_000_000);

    // 同输入 + 同 now_ms → 逐字段全等（函数体内若读时钟，这条会随机失败）
    assert_eq!(plan_speech(message, 1_000), plan_speech(message, 1_000));
}

#[test]
fn est_duration_follows_chars_per_sec() {
    assert_eq!(SpeechTimeline::est_duration_ms(&seg("", 0)), 0);
    assert_eq!(
        SpeechTimeline::est_duration_ms(&seg("12345", 0)),
        1_000,
        "5 字符 / 5 字符每秒 = 1000ms"
    );
    // 不足一秒向上取整到毫秒，不截断成 0
    assert_eq!(
        SpeechTimeline::est_duration_ms(&seg("1", 0)),
        200,
        "1 字符 = 1000/5 = 200ms"
    );
    // 多字节字符按字符数算，不按字节数
    assert_eq!(
        SpeechTimeline::est_duration_ms(&seg("一二三四五", 0)),
        1_000,
        "中文按字符计，与 ASCII 同口径"
    );
}

// ==================== C6 · 违反形态是枚举，可被逐条区分 ====================

#[test]
fn speech_violations_are_distinguishable_variants() {
    // 四种违反必须彼此可区分（字符串错误做不到「逐条断言是哪一条被触发」）
    let all = [
        SpeechViolation::EmptySegment,
        SpeechViolation::TooLong,
        SpeechViolation::SilenceTooLong {
            at_index: 1,
            gap_ms: 3_500,
        },
        SpeechViolation::DuplicatedMessage,
    ];
    for (i, left) in all.iter().enumerate() {
        for (j, right) in all.iter().enumerate() {
            if i == j {
                assert_eq!(left, right, "同变体必须相等");
            } else {
                assert_ne!(left, right, "第 {i} 与第 {j} 个变体必须可区分");
            }
        }
    }

    // 带载荷变体：载荷不同即为不同违反（at_index / gap_ms 都要参与判等）
    assert_ne!(
        SpeechViolation::SilenceTooLong {
            at_index: 1,
            gap_ms: 2_001
        },
        SpeechViolation::SilenceTooLong {
            at_index: 2,
            gap_ms: 2_001
        }
    );
    assert_ne!(
        SpeechViolation::SilenceTooLong {
            at_index: 1,
            gap_ms: 2_001
        },
        SpeechViolation::SilenceTooLong {
            at_index: 1,
            gap_ms: 2_002
        }
    );
}
