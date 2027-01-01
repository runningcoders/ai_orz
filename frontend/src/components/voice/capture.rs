//! 视觉采集状态机（**纯逻辑部分，零浏览器 API**）
//!
//! # 两件事，别混
//!
//! | 职责 | 归谁 |
//! |---|---|
//! | 「视觉这一路现在在什么状态」（空闲 / 请求中 / 在采集） | [`CaptureMachine`]（本文件） |
//! | 「真去调 `getUserMedia({video:true})` / `getDisplayMedia`」 | [`super::runtime`] |
//!
//! 真正的浏览器调用在 [`super::runtime`]，本文件一行浏览器 API 都不碰 ——
//! 这是判据 P8 的结构前提（纯逻辑在 host 上真跑单测）。
//!
//! # 为什么要有这台状态机
//!
//! - **请求中是异步的**：`getUserMedia` / `getDisplayMedia` 都返回 Promise，
//!   从点到结果回来之间必须有一个 `Requesting` 态撑住 UI（按钮 disabled +
//!   `⏳ 授权中 / ⏳ 选择中`），否则用户连点两下会并发拉起两路采流。
//! - **两路互斥**：摄像头与共享屏幕同一时刻最多一路（视觉预算 4 张 / 10MB
//!   是同一条消息共享的）。互斥已由 [`super::call::CallControls`] 的期望
//!   状态保证；本机再守一道「非 Idle 不接受新的 begin」。
//! - **浏览器可以单方面结束**：共享屏幕的 `track.onended`（用户在浏览器
//!   浮条上点了「停止共享」/ 关掉了标签页）与摄像头挂起，都会在用户没有
//!   点我们按钮的情况下把轨道结束掉。此时必须回到 `Idle`，UI 才能自动
//!   回关态 —— 否则出现「按钮显示在共享、其实早就断了」的假开态。

/// 视觉源：摄像头 / 共享屏幕（同一时刻最多一路）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    /// 摄像头：`getUserMedia({video: true})`
    Camera,
    /// 共享屏幕：`getDisplayMedia`
    Screen,
}

impl CaptureSource {
    /// UI 文案里的中文名（提示串用）
    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "摄像头",
            Self::Screen => "共享屏幕",
        }
    }
}

/// 视觉采集状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureState {
    /// 空闲：没有任何视觉采集
    Idle,
    /// 已发起请求、等浏览器授权/用户选源回来
    Requesting(CaptureSource),
    /// 在采集：轨道已拿到
    Active(CaptureSource),
}

/// 视觉采集状态机。**不做任何浏览器调用**，只记状态与校验迁移。
#[derive(Debug)]
pub struct CaptureMachine {
    state: CaptureState,
}

impl Default for CaptureMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureMachine {
    /// 初始态：空闲
    pub fn new() -> Self {
        Self {
            state: CaptureState::Idle,
        }
    }

    /// 当前状态
    pub fn state(&self) -> CaptureState {
        self.state
    }

    /// 发起采集请求。**只有 `Idle` 能发起**：请求中连点、或已有一路在采集时
    /// 返回 `None`（调用方据此早退，不再发起第二个 Promise）。
    pub fn begin(&mut self, source: CaptureSource) -> Option<CaptureSource> {
        if self.state != CaptureState::Idle {
            return None;
        }
        self.state = CaptureState::Requesting(source);
        Some(source)
    }

    /// 授权成功、轨道已到手：`Requesting(source)` → `Active(source)`。
    ///
    /// 只认与请求同源的这次回调（迟到的旧回调不许把状态顶成别的源）。
    pub fn on_ok(&mut self, source: CaptureSource) {
        if self.state == CaptureState::Requesting(source) {
            self.state = CaptureState::Active(source);
        }
    }

    /// 授权失败 / 被拒 / 拿不到轨道：`Requesting(source)` → `Idle`。
    ///
    /// 回调迟到时（状态已不是这次请求）是 no-op —— 不影响当前那一路。
    pub fn on_fail(&mut self, source: CaptureSource) {
        if self.state == CaptureState::Requesting(source) {
            self.state = CaptureState::Idle;
        }
    }

    /// 轨道被结束（`screen track.onended` / 摄像头挂起 / 用户点关闭）→ `Idle`。
    ///
    /// 幂等：已经在 `Idle` 就是 no-op。
    pub fn on_stopped(&mut self) {
        self.state = CaptureState::Idle;
    }

    /// 正在采集的源（`None` = 没在采集）
    pub fn active(&self) -> Option<CaptureSource> {
        match self.state {
            CaptureState::Active(s) => Some(s),
            _ => None,
        }
    }

    /// 正在请求中的源（`None` = 没有在飞的请求）
    pub fn requesting(&self) -> Option<CaptureSource> {
        match self.state {
            CaptureState::Requesting(s) => Some(s),
            _ => None,
        }
    }

    /// 复位成空闲（挂断 / 强制收尾用）
    pub fn reset(&mut self) {
        self.state = CaptureState::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 断什么：New 之后不是 Idle（默认就在请求/采集）。
    #[test]
    fn v2_capture_starts_idle() {
        let m = CaptureMachine::new();
        assert_eq!(m.state(), CaptureState::Idle);
        assert!(m.active().is_none());
        assert!(m.requesting().is_none());
    }

    /// 断什么：请求中连点两次会并发拉起两个 Promise（点了摄像头，再点一次
    /// 也能 begin 成功）。
    #[test]
    fn v2_capture_begin_only_from_idle() {
        let mut m = CaptureMachine::new();
        assert_eq!(m.begin(CaptureSource::Camera), Some(CaptureSource::Camera));
        assert_eq!(m.state(), CaptureState::Requesting(CaptureSource::Camera));
        // 请求中再 begin 一律 None（无论同一路还是另一路）
        assert_eq!(m.begin(CaptureSource::Camera), None);
        assert_eq!(m.begin(CaptureSource::Screen), None);
        assert_eq!(m.state(), CaptureState::Requesting(CaptureSource::Camera));
    }

    /// 断什么：授权成功后没进 Active（UI 永远停在「授权中」）。
    #[test]
    fn v2_capture_on_ok_moves_to_active() {
        let mut m = CaptureMachine::new();
        m.begin(CaptureSource::Screen);
        m.on_ok(CaptureSource::Screen);
        assert_eq!(m.state(), CaptureState::Active(CaptureSource::Screen));
        assert_eq!(m.active(), Some(CaptureSource::Screen));
        // 在采集中不再接受新的 begin
        assert_eq!(m.begin(CaptureSource::Camera), None);
    }

    /// 断什么：授权被拒后卡在 Requesting（按钮永久 disabled，用户点不回来）。
    #[test]
    fn v2_capture_on_fail_returns_idle() {
        let mut m = CaptureMachine::new();
        m.begin(CaptureSource::Camera);
        m.on_fail(CaptureSource::Camera);
        assert_eq!(m.state(), CaptureState::Idle);
        // 失败后能再次发起
        assert_eq!(m.begin(CaptureSource::Camera), Some(CaptureSource::Camera));
    }

    /// 断什么：迟到的旧回调（已换源/已停止）把当前状态顶错。
    #[test]
    fn v2_capture_stale_callbacks_are_ignored() {
        let mut m = CaptureMachine::new();
        m.begin(CaptureSource::Camera);
        // 摄像头还没回来，就收到「屏幕成功」的迟到回调 → 不许变 Active(Screen)
        m.on_ok(CaptureSource::Screen);
        assert_eq!(m.state(), CaptureState::Requesting(CaptureSource::Camera));
        // 也不许被「屏幕失败」打回 Idle
        m.on_fail(CaptureSource::Screen);
        assert_eq!(m.state(), CaptureState::Requesting(CaptureSource::Camera));
    }

    /// 断什么：浏览器单方面结束轨道（onended / 挂起）后状态不回 Idle，
    /// UI 停在「共享中」的假开态。
    #[test]
    fn v2_capture_on_stopped_returns_idle_from_active_and_requesting() {
        let mut m = CaptureMachine::new();
        m.begin(CaptureSource::Screen);
        m.on_ok(CaptureSource::Screen);
        m.on_stopped();
        assert_eq!(m.state(), CaptureState::Idle);
        // on_stopped 幂等
        m.on_stopped();
        assert_eq!(m.state(), CaptureState::Idle);

        // 请求中被外部停掉（挂断）也要回 Idle
        m.begin(CaptureSource::Camera);
        m.on_stopped();
        assert_eq!(m.state(), CaptureState::Idle);
    }

    /// 断什么：reset 后仍残留请求中/采集中。
    #[test]
    fn v2_capture_reset_clears() {
        let mut m = CaptureMachine::new();
        m.begin(CaptureSource::Camera);
        m.on_ok(CaptureSource::Camera);
        m.reset();
        assert_eq!(m.state(), CaptureState::Idle);
        assert!(m.active().is_none());
    }

    /// 断什么：两路源的 label 弄混（提示串里报错源不对）。
    #[test]
    fn v2_capture_source_labels() {
        assert_eq!(CaptureSource::Camera.label(), "摄像头");
        assert_eq!(CaptureSource::Screen.label(), "共享屏幕");
    }
}
