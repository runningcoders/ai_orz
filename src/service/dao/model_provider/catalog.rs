//! 厂商能力目录 —— 上层查询「厂商 × 能力」的**唯一**业务面
//!
//! 为什么需要这一层：[`crate::pkg::provider`] 回答的是**协议层**问题
//! （「这个厂商用什么 wire 协议」「出站走不走 HTTP」）。上层真正要问的是
//! **业务结论**（「这个组合能不能配」「创建时缺不缺 base_url」「下拉里有哪些项」）。
//! 两者字面相似但归属不同：协议层换实现（加厂商、换协议族、本地引擎落地）时，
//! 语义与命名都会变；上层若直连 pkg，就得跟着一起改。
//!
//! 所以这里做两件事，且只做这两件：
//! 1. **翻译语义**：`requires_http_transport`（协议事实）→ [`Catalog::requires_base_url`]
//!    （业务结论：创建表单必填项）。
//! 2. **固定返回形态**：`Vec<ModelCapability>` / `Vec<(ProviderType, Vec<..>)>`，
//!    上层不接触 pkg 的内部枚举表。
//!
//! 判据本身不在这里重复实现——一律转发 `pkg::provider` 的分发表与能力表，
//! 否则「能配」与「能跑」会各说一套（历史缺陷）。

use common::enums::{ModelCapability, ProviderType};

/// 该厂商支持的能力（顺序即前端下拉顺序）
pub fn supported_capabilities(provider_type: ProviderType) -> Vec<ModelCapability> {
    crate::pkg::provider::supported_capabilities(provider_type)
}

/// 该厂商是否具备指定能力（判据 = 运行时确有实现，与创建入口用的是同一张分发表）
pub fn supports_capability(provider_type: ProviderType, capability: ModelCapability) -> bool {
    crate::pkg::provider::supports_capability(provider_type, capability)
}

/// 该厂商创建 / 更新时**必须**填写 `base_url`
///
/// 语义翻译：协议层说的是「出站走不走 HTTP」，业务层关心的是「表单这一栏必不必填」。
/// 本地引擎（进程内计算、无 wire 端点）不需要 base_url，其余厂商都要显式填写
/// （域名随付费渠道 / 代理 / 私有化部署变化，没有可安全推断的缺省值）。
pub fn requires_base_url(provider_type: ProviderType) -> bool {
    crate::pkg::provider::requires_http_transport(provider_type)
}

/// 全量能力矩阵（厂商 → 可用能力），供前端「先选厂商、再选能力」渲染
pub fn capability_matrix() -> Vec<(ProviderType, Vec<ModelCapability>)> {
    crate::pkg::provider::provider_capability_matrix()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 目录的判据必须与协议层**逐项一致**：这里只翻译语义，不另立标准。
    ///
    /// 反事实对照：若某人为了让下拉多一项而在本模块写 `true`，创建放行、
    /// 运行时 Unsupported——正是这层要防的漂移。
    #[test]
    fn catalog_agrees_with_protocol_layer() {
        for pt in crate::pkg::provider::ALL_PROVIDER_TYPES.iter().copied() {
            assert_eq!(
                supported_capabilities(pt),
                crate::pkg::provider::supported_capabilities(pt),
                "{pt} 的能力清单必须与分发表一致"
            );
            assert_eq!(
                requires_base_url(pt),
                crate::pkg::provider::requires_http_transport(pt),
                "{pt} 的 base_url 必填判据必须与 transport 事实一致"
            );
            for cap in crate::pkg::provider::ALL_CAPABILITIES.iter().copied() {
                assert_eq!(
                    supports_capability(pt, cap),
                    supported_capabilities(pt).contains(&cap),
                    "{pt} × {cap}：单点判定必须与清单同源"
                );
            }
        }
    }

    /// 矩阵必须覆盖全部厂商（前端靠它渲染下拉，漏一个厂商就等于该厂商不可配）
    #[test]
    fn matrix_covers_every_provider_type() {
        let matrix = capability_matrix();
        assert_eq!(matrix.len(), crate::pkg::provider::ALL_PROVIDER_TYPES.len());
        for pt in crate::pkg::provider::ALL_PROVIDER_TYPES.iter().copied() {
            assert!(matrix.iter().any(|(p, _)| *p == pt), "矩阵缺少厂商：{pt}");
        }
    }
}
