//! 策略脚本片段（可复用函数库）HTTP 接口
//! 按方法粒度拆分，每个方法单独一个文件

pub mod disable_policy_fragment;
pub mod get_policy_fragment;
pub mod list_policy_fragments;
pub mod save_policy_fragment;

pub use disable_policy_fragment::disable_policy_fragment_handler;
pub use get_policy_fragment::get_policy_fragment_handler;
pub use list_policy_fragments::list_policy_fragments_handler;
pub use save_policy_fragment::save_policy_fragment_handler;
