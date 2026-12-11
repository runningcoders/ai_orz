//! Handler: GET /api/v1/finance/model-providers/capabilities
//!
//! 输出 provider × capability 能力矩阵：前端「先选提供商 → 再选能力」时用它过滤
//! 可选值，避免前端另维护一张厂商-能力表与实际协议实现漂移。
//!
//! 单一事实源是 `pkg::provider` 的各能力分发表（`supports_capability` 直接问分发表），
//! 因此这里只做形状转换，不做任何业务判断。

use crate::pkg::RequestContext;
use ai_orz_macros::generate_http_handler;
use common::api::{
    GetModelCapabilityMatrixRequest, ModelCapabilityMatrixItem, ModelCapabilityMatrixResponse,
};
use common::error::Result;

/// 查询能力矩阵
#[generate_http_handler]
pub async fn get_capability_matrix(
    _ctx: RequestContext,
    _params: GetModelCapabilityMatrixRequest,
) -> Result<ModelCapabilityMatrixResponse> {
    let items = crate::pkg::provider::provider_capability_matrix()
        .into_iter()
        .map(|(provider_type, capabilities)| ModelCapabilityMatrixItem {
            provider_type,
            capabilities,
        })
        .collect();

    Ok(ModelCapabilityMatrixResponse { items })
}
