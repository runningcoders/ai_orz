//! Agent 通路 Busy 状态的 RAII guard
//!
//! 确保无论 run 返回成功还是失败（包括 ? 提早返回和 panic），
//! 该 run 所在通路的 Busy 状态都会被清理为 Idle。
//! 修复 set_busy 与 set_idle 之间的状态泄漏 bug。
//!
//! ⚠️ guard 按**通路**（lane）收尾：常规 run 的 guard 只清常规通路的槽，反射 run 的
//! guard 只清反射通路的槽，绝不会把另一条并行 run 的状态/思考运行时清掉。

use crate::pkg::agent_runtime_state::AgentRuntimeStateManager;
use common::enums::AgentRuntimeMode;

/// RAII guard：创建时无需设置 Busy（调用方已设置），drop 时自动让**本通路**回到 Idle
///
/// 使用方式：
/// ```ignore
/// AgentRuntimeStateManager::global().set_busy(&agent_id, &message_id, None, None);
/// let _guard = BusyGuard::new(agent_id);
/// // ... 后续所有 ? 提早返回都会触发 guard drop → set_idle
/// ```
pub struct BusyGuard {
    agent_id: String,
    lane: AgentRuntimeMode,
}

impl BusyGuard {
    /// 常规通路 guard（旧入口，只服务常规 run）
    pub fn new(agent_id: String) -> Self {
        Self::for_lane(agent_id, AgentRuntimeMode::Standard)
    }

    /// 指定通路的 guard：drop 只清理自己这条通路的槽
    pub fn for_lane(agent_id: String, lane: AgentRuntimeMode) -> Self {
        Self { agent_id, lane }
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        // 先清理本通路的 think_runtime（让观察者立即看到思考结束），再置本通路 Idle
        let mgr = AgentRuntimeStateManager::global();
        mgr.clear_think_runtime_in(&self.agent_id, self.lane);
        mgr.set_idle_in(&self.agent_id, self.lane);
    }
}
