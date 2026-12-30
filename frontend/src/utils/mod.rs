//! 通用工具函数 - 按功能分模块组织
//!
//! - `time`: 时间格式化
//! - `file`: 文件大小格式化
//! - `message`: 消息类型常量、角色映射、乐观消息辅助
//! - `status`: 任务/项目/Agent 生命周期状态映射
//! - `agent_runtime`: Agent 运行时展示口径（状态/通路/场景/主路旁路判定的单一事实源）
//! - `doc_link`: Markdown 渲染期站内链接后处理（data-repo-href 预拼）
//! - `mention`: 消息 @ 提及文本协议（`[@名](agent:id)`）解析与 chip 渲染
//! - `number`: 数值紧凑格式化（大数进位 k/M、定点小数去尾零）
//! - `local_store`: 通用 localStorage 组件层（统一前缀 / 类型化读写 / 版本兼容 / 结构体集中）
//! - `think_path_graph`: 思考路径图映射（occurrences/routes → 去重节点 + 聚合转移边，纯函数）
//! - `clipboard`: 剪贴板复制唯一实现（安全上下文短路 + Reflect 探测 + call1 catch，三态结果）
//! - `dagre_layout`: dagre 分层布局适配（任务依赖图 / 思考轨迹图共用：Sugiyama 布局 + 画布映射）

pub mod agent_runtime;
pub mod avatar;
pub mod clipboard;
pub mod dagre_layout;
pub mod doc_link;
pub mod file;
pub mod local_store;
pub mod mention;
pub mod message;
pub mod number;
pub mod sse_events;
pub mod status;
pub mod think_path_graph;
pub mod time;
pub mod transcript;

// 重新导出所有公共 API，保持向后兼容（use crate::utils::xxx 不变）
pub use avatar::*;
pub use file::*;
pub use message::*;
pub use status::*;
pub use time::*;

use web_sys::window;

/// 获取 localStorage
pub fn local_storage() -> Option<web_sys::Storage> {
    window()?.local_storage().ok()?
}

/// 当前页面路径（不含 origin / query / hash）；取不到时返回空串
pub fn current_path() -> String {
    window()
        .and_then(|w| w.location().pathname().ok())
        .unwrap_or_default()
}

/// 当前文档里是否存在「非折叠」文本选区（用户刚拖选完文字）。
///
/// 判据：`document.get_selection()` 的选区 `range_count() > 0 && !is_collapsed()`。
/// 鼠标拖选松手后浏览器会补发一个 `click` —— 「这次 click 是不是拖选的尾巴」
/// 就用它判断（有选区时不该抢焦点、也不该开弹窗）。
pub fn has_active_text_selection() -> bool {
    window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_selection().ok().flatten())
        .is_some_and(|sel| sel.range_count() > 0 && !sel.is_collapsed())
}

/// 是否正停在接待页（`/login`）
///
/// 401 兜底跳转的目标就是这一页。鉴权失效的兜底逻辑若在**该页自己**发起，
/// 再写入一次 `location` 会把页面整个刷新一遍，于是「刷新 → 自检 → 401 → 刷新」
/// 闭成死循环（接待页自检 `/user/me`、App 根组件的登录态探活都跑在这一页）。
/// 需要整页跳转的兜底点一律先过这个门闩。
pub fn is_reception_page() -> bool {
    let path = current_path();
    path == "/login" || path == "/login/"
}

/// 页面当前是否不可见（后台标签页 / 最小化 / 切到别的应用）
///
/// 轮询类的兜底循环据此休眠：不可见时零请求，切回来自然在下一拍恢复。
/// 取不到 document 时按「可见」处理 —— 宁可多轮询一次，也不要让循环永久停摆。
pub fn page_hidden() -> bool {
    window()
        .and_then(|w| w.document())
        .is_some_and(|d| d.hidden())
}
