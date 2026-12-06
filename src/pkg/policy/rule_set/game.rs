//! 游戏领域的通用动作 IR：跨游戏复用的「操作意图」。
//!
//! ⚠️ 契约（与本体 `game_action_*` 类对齐）：
//! - 变体只表达**通用意图**，不含任何具体游戏的专属动作（如放炸弹归到 `Interact`）；
//! - [`GameAction::term_key`] = 本体规范词（如 `game_action_move`），供认知对齐与统计分组；
//! - [`GameAction::action_key`] = 协议 binding key（`game_action_move.up`），供 IDL 翻译；
//! - [`HitId::id`] 与 `action_key` 同值，兼容桥拍平命中 id 时口径一致。
//!
//! 引擎本身不认识这些变体——换领域时另写一份 `RuleOutput` 实现即可，规则集格式不变。
//! 游戏专属差异不在这里，而在各游戏的输入协议（IDL）里声明。

use super::HitId;
use serde::{Deserialize, Serialize};

/// 本体 term_key：操作意图的规范词（与 seed 的 `game_action_*` 类一一对应）
pub const TERM_MOVE: &str = "game_action_move";
pub const TERM_INTERACT: &str = "game_action_interact";
pub const TERM_WAIT: &str = "game_action_wait";
/// 元动作：规则命中后升级到小脑裁决（不进协议 binding，由决策层拦截）。
pub const TERM_ASK_CEREBELLUM: &str = "reflex.ask_cerebellum";
/// 元动作：规则命中后升级到大脑改策略（不进协议 binding，由决策层拦截）。
pub const TERM_ASK_BRAIN: &str = "reflex.ask_brain";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GameAction {
    /// 朝指定方向位移（通用意图；具体映射哪个键由游戏协议决定）
    Move(Direction),
    /// 与游戏对象交互或确认（放炸弹、开门、对话等专属语义由此 IR 收敛）
    Interact,
    /// 原地等待
    Wait,
    /// 元动作：历史事实触发守护条件时，把本帧升级给小脑裁决。
    /// ⚠️ 不是游戏操作，不翻译协议、不下发工具；只作为升级信号。
    AskCerebellum,
    /// 元动作：同场景反复升级小脑仍无改善时，交大脑重写规则集。
    /// ⚠️ 不是游戏操作，不翻译协议、不下发工具；只作为升级信号。
    AskBrain,
}

impl GameAction {
    /// 本体规范词（认知对齐 / 统计分组用）
    ///
    /// 所有方向都收敛到 `game_action_move`——方向是实例参数，不是另一类操作。
    pub fn term_key(&self) -> &'static str {
        match self {
            Self::Move(_) => TERM_MOVE,
            Self::Interact => TERM_INTERACT,
            Self::Wait => TERM_WAIT,
            Self::AskCerebellum => TERM_ASK_CEREBELLUM,
            Self::AskBrain => TERM_ASK_BRAIN,
        }
    }

    /// 元动作判定：升级信号不是游戏操作，决策层据此拦截、不下发工具。
    pub fn is_meta(&self) -> bool {
        matches!(self, Self::AskCerebellum | Self::AskBrain)
    }

    /// 协议 binding key（IDL 翻译用）：本体 term_key + 实例参数
    ///
    /// 无参动作为裸 term_key；带参动作用 `.` 接参数，如 `game_action_move.up`。
    /// 这个 key 是规则集（内部语义）与游戏协议（外部输入）之间唯一的接口。
    pub fn action_key(&self) -> &'static str {
        match self {
            Self::Move(Direction::Up) => "game_action_move.up",
            Self::Move(Direction::Down) => "game_action_move.down",
            Self::Move(Direction::Left) => "game_action_move.left",
            Self::Move(Direction::Right) => "game_action_move.right",
            Self::Interact => TERM_INTERACT,
            Self::Wait => TERM_WAIT,
            Self::AskCerebellum => TERM_ASK_CEREBELLUM,
            Self::AskBrain => TERM_ASK_BRAIN,
        }
    }
}

// RuleOutput 是无方法 marker，blanket impl 已覆盖，无需手写。
impl HitId for GameAction {
    fn id(&self) -> &'static str {
        self.action_key()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn term_key_converges_directions_to_ontology_class() {
        assert_eq!(GameAction::Move(Direction::Up).term_key(), TERM_MOVE);
        assert_eq!(GameAction::Move(Direction::Left).term_key(), TERM_MOVE);
        assert_eq!(GameAction::Interact.term_key(), TERM_INTERACT);
        assert_eq!(GameAction::Wait.term_key(), TERM_WAIT);
    }

    #[test]
    fn action_key_distinguishes_parameterized_actions() {
        assert_eq!(
            GameAction::Move(Direction::Up).action_key(),
            "game_action_move.up"
        );
        assert_eq!(GameAction::Interact.action_key(), "game_action_interact");
        assert_eq!(GameAction::Wait.action_key(), "game_action_wait");
    }

    #[test]
    fn hit_id_matches_action_key_for_bridge_consistency() {
        for action in [
            GameAction::Move(Direction::Up),
            GameAction::Move(Direction::Down),
            GameAction::Interact,
            GameAction::Wait,
            GameAction::AskCerebellum,
            GameAction::AskBrain,
        ] {
            assert_eq!(HitId::id(&action), action.action_key());
        }
    }

    #[test]
    fn meta_actions_have_reserved_keys_and_are_flagged() {
        assert_eq!(GameAction::AskCerebellum.action_key(), TERM_ASK_CEREBELLUM);
        assert_eq!(GameAction::AskBrain.action_key(), TERM_ASK_BRAIN);
        assert!(GameAction::AskCerebellum.is_meta());
        assert!(GameAction::AskBrain.is_meta());
        assert!(!GameAction::Wait.is_meta());
        assert_eq!(
            serde_json::to_string(&GameAction::AskCerebellum).unwrap(),
            "\"AskCerebellum\""
        );
    }
}
