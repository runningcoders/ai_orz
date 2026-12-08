//! 反射上行的来源分流：只回答「去哪」，不回答「怎么处理」。
//!
//! ⚠️ 这里刻意保持纯函数：`SensorSignal.source` 是开放字符串，不绑定 `MessageRole`
//! 或任何上层类型。游戏/设备实时刺激走决策脚本快反射；用户/Agent/系统的指导消息
//! 走旁路大脑（独立 prompt + 工具加载）。

use super::signal::SensorSignal;

/// 指导类来源：进旁路大脑（不是快反射）
pub const SOURCE_USER: &str = "user";
pub const SOURCE_AGENT: &str = "agent";
pub const SOURCE_SYSTEM: &str = "system";

/// 游戏实时刺激约定 source（开放值，此处只是常用值，不封闭枚举）
pub const SOURCE_GAME: &str = "game";

/// 上行处理路径
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflexRoute {
    /// 来自游戏/屏幕/设备的实时刺激 → 脚本快反射（wire 名沿用 `ruleset`）
    Ruleset,
    /// 来自用户/Agent/系统的指导消息 → 旁路大脑
    Brain,
}

impl ReflexRoute {
    /// 输出事件里用的稳定字符串（前端按它分流展示）
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ruleset => "ruleset",
            Self::Brain => "brain",
        }
    }
}

/// 单一分流判据：指导类 source 走大脑，其余（含 screen/keyboard/game）走脚本快反射。
pub fn route_signal(signal: &SensorSignal) -> ReflexRoute {
    match signal.source.as_str() {
        SOURCE_USER | SOURCE_AGENT | SOURCE_SYSTEM => ReflexRoute::Brain,
        // 开放值默认按实时刺激处理：新接入的游戏/设备不必改这里
        _ => ReflexRoute::Ruleset,
    }
}

#[cfg(test)]
#[path = "route_tests.rs"]
mod tests;
