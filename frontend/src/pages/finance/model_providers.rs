//! 模型提供商管理

use crate::components::hud::HudPanel;
use crate::components::hud::PageHeader;
use dioxus::prelude::*;

use crate::api::finance::{
    call_model_provider, create_model_provider, delete_model_provider, get_model_capability_matrix,
    list_model_providers, switch_embedding_provider, test_model_provider_connection,
    toggle_model_provider,
};
use crate::api::system::rebuild_vectors_and_wait;
use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::modal::Modal;
use crate::components::state::{EmptyState, Loading};
use crate::components::thinking_intensity_field::{
    ThinkingIntensityField, thinking_intensity_label,
};
use crate::layouts::app_layout::AppLayout;
use crate::store::toast::use_toast;
use common::api::{
    CallModelRequest, CreateModelProviderRequest, ListModelProvidersResponseItem,
    ModelCapabilityMatrixItem, SwitchEmbeddingProviderRequest,
};
use common::enums::{
    ChatApiFlavor, ModelAccessMode, ModelCapability, ModelProviderStatus, ProviderConfigField,
    ProviderType, ThinkingIntensity,
};
use dioxus_router::Link;

/// 厂商展示名（`ProviderType::Display` 是线上取值契约，这里是独立 UI 文案）
///
/// 详情页编辑弹窗也复用它：两处各写一份文案就会漂移（同一厂商两个名字）。
pub(crate) fn provider_type_label(provider_type: ProviderType) -> &'static str {
    match provider_type {
        ProviderType::OpenAI => "OpenAI",
        ProviderType::DeepSeek => "DeepSeek",
        ProviderType::Qwen => "通义千问",
        ProviderType::Doubao => "豆包",
        ProviderType::DoubaoVision => "豆包 Vision（多模态 Embedding）",
        ProviderType::Ollama => "Ollama",
        ProviderType::Custom => "OpenAI 兼容（自建网关）",
        ProviderType::FastEmbed => "FastEmbed（本地向量模型，尚未接入）",
        ProviderType::Jev => "Jev（小脑决策模型）",
    }
}

/// 能力展示名
fn capability_label(capability: ModelCapability) -> &'static str {
    match capability {
        ModelCapability::Agent => "Agent（对话 / 思考）",
        ModelCapability::Embedding => "Embedding（向量化 / 语义搜索）",
        ModelCapability::Decision => "小脑 / 决策",
        ModelCapability::Asr => "耳朵（语音识别）",
        ModelCapability::Tts => "嘴巴（语音合成）",
    }
}

/// 创建表单的厂商选项（固定全集；可选能力由后端矩阵决定，前端不再按能力反向过滤厂商）
const PROVIDER_OPTIONS: [ProviderType; 9] = [
    ProviderType::OpenAI,
    ProviderType::DeepSeek,
    ProviderType::Qwen,
    ProviderType::Doubao,
    ProviderType::DoubaoVision,
    ProviderType::Ollama,
    ProviderType::Custom,
    ProviderType::FastEmbed,
    ProviderType::Jev,
];

#[component]
pub fn FinanceModelProviders() -> Element {
    let mut providers = use_signal(Vec::<ListModelProvidersResponseItem>::new);
    let mut loading = use_signal(|| true);
    let toast = use_toast();
    let mut show_modal = use_signal(|| false);

    let mut name = use_signal(String::new);
    let mut provider_type = use_signal(|| ProviderType::OpenAI);
    let mut new_capability = use_signal(|| 0i32); // 0=Agent(对话) 1=Embedding(向量) 2=Decision(小脑决策)
    // 访问模式（T1 方案 §五 / T2 设计 §4.1）：默认 stream；Embedding 切换隐藏但不清除
    let mut new_access_mode = use_signal(|| ModelAccessMode::Stream);
    let mut new_supports_vision = use_signal(|| false); // 批5-P2：vision 能力开关（创建 Modal，默认不勾选）
    // 协议口味：默认 Responses（平台主线；与 ChatApiFlavor::default() 同语义）
    let mut new_api_flavor = use_signal(|| ChatApiFlavor::Responses);
    // 能力矩阵（后端 pkg::provider 分发表派生）：创建表单「先选提供商 → 再选能力」
    // 的唯一过滤依据。协议已由厂商决定，不再有独立的协议下拉。
    let mut capability_matrix = use_signal(Vec::<ModelCapabilityMatrixItem>::new);
    // 思考强度：默认不启用（None = 请求体不下发该字段，保持存量行为）；
    // 启用后平台统一 0–100 分，下游六档由 Provider 配置推导
    let mut new_thinking_intensity_enabled = use_signal(|| false);
    let mut new_thinking_intensity = use_signal(|| ThinkingIntensity::DEFAULT.score());
    let new_access_mode_str = match new_access_mode() {
        ModelAccessMode::Stream => "stream",
        ModelAccessMode::NonStream => "non_stream",
    };
    let new_api_flavor_str = match new_api_flavor() {
        ChatApiFlavor::Responses => "responses",
        ChatApiFlavor::ChatCompletions => "chat_completions",
    };
    let mut model_name = use_signal(String::new);
    let mut api_key = use_signal(String::new);
    let mut base_url = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut max_context_length = use_signal(String::new);
    let mut recommended_context_length = use_signal(String::new);
    let mut creating = use_signal(|| false);

    // 配置项 × 能力：**单一事实源**在 common（`ModelCapability::supports_field`），
    // 后端 create/update 的落盘归一化调的是同一处。表单这边只拿来判「该不该渲染」，
    // 不再写 `if is_agent_cap` 一大堆、更不用 `!is_embedding` 这种负面判据
    // （每次新增能力都会静默把新能力划进「对话类」，语音五官当初就是这么被误伤的）。
    let cap = ModelCapability::from_i32(new_capability());
    // 上下文窗口：Agent / Embedding / Decision 都有 token 上限。
    // Agent 拿它算压缩阈值，Decision 定小脑 prompt 预算，Embedding 是**输入上限**
    //（向量模型按 token 截断，超长服务端直接报错）。
    let has_context_window = cap.supports_field(ProviderConfigField::ContextWindow);
    // 「必填」是「可配」的收紧：只有 Agent / Decision 缺这值会静默降级
    //（压缩阈值算不出来）；Embedding 可留空，由服务端上限兜底。
    let requires_context_window = cap.requires_context_window();
    // 流式是 chat SSE 概念：只有 Agent 的 chat 协议有会话
    let has_access_mode = cap.supports_field(ProviderConfigField::AccessMode);
    // Responses / ChatCompletions 是 chat 报文变体
    let has_api_flavor = cap.supports_field(ProviderConfigField::ApiFlavor);
    // 图像输入有三条通道：Agent 的 chat 多模态消息、Embedding 的多模态向量
    //（DoubaoVision `/embeddings/multimodal`）、Decision 的 state 视觉 part。
    let has_vision = cap.supports_field(ProviderConfigField::SupportsVision);
    // reasoning 字段只出现在 chat 请求体
    let has_thinking = cap.supports_field(ProviderConfigField::ThinkingIntensity);
    // `Voice` 不在本表单出现（音色是 Tts 合成参数，创建时留空、到详情页再编辑），
    // 但它的判据同样来自这张矩阵，详情页调的是同一个 supports_field。
    // 当前厂商支持的能力集合（来自后端矩阵；空 = 该厂商暂无可配置能力）。
    // 表单顺序固定为「先选提供商 → 再选能力」，能力下拉只渲染这里面的项，
    // 从根上消除「DoubaoVision + Agent」这类非法组合，而不是提交前再纠正。
    let supported_caps: Vec<ModelCapability> = capability_matrix()
        .iter()
        .find(|item| item.provider_type == provider_type())
        .map(|item| item.capabilities.clone())
        .unwrap_or_default();
    // 组合可用性提示（「该提供商支持：…」）
    let supported_caps_text = supported_caps
        .iter()
        .map(|capability| capability_label(*capability))
        .collect::<Vec<_>>()
        .join(" / ");
    // 厂商下拉只列「至少有一种可配置能力」的项，判据仍来自后端矩阵。
    // 为什么要过滤：本地引擎（FastEmbed）当前没有任何已接入实现，矩阵里能力清单为空，
    // 列出来只会让用户选到一个永远空的能力下拉、提交必 400。矩阵未就绪时退回固定全集，
    // 避免加载态把下拉清空。
    let provider_options: Vec<ProviderType> = if capability_matrix().is_empty() {
        PROVIDER_OPTIONS.to_vec()
    } else {
        PROVIDER_OPTIONS
            .iter()
            .copied()
            .filter(|pt| {
                capability_matrix()
                    .iter()
                    .any(|item| item.provider_type == *pt && !item.capabilities.is_empty())
            })
            .collect()
    };
    // Base URL 占位符随类型变化：只填根路径。域名因付费渠道/代理网关而异，
    // 不再给出任何具体域名示例，避免把用户引向错误的服务地址。
    let base_url_placeholder = match provider_type() {
        ProviderType::Doubao | ProviderType::DoubaoVision => {
            "例如：https://<你的方舟网关域名>/api/v3"
        }
        ProviderType::FastEmbed => "本地模型无需填写",
        _ => "例如：https://<你的网关域名>/v1",
    };

    let mut show_test_modal = use_signal(|| false);
    let mut test_provider_id = use_signal(String::new);
    let mut test_capability = use_signal(|| ModelCapability::Agent);
    let mut test_prompt = use_signal(|| "你好，请介绍一下自己".to_string());
    let mut test_response = use_signal(String::new);
    let mut test_loading = use_signal(|| false);

    let mut show_switch_modal = use_signal(|| false);
    let mut switch_provider_id = use_signal(String::new);
    let mut switch_provider_name = use_signal(String::new);
    let mut switch_loading = use_signal(|| false);
    // 切换完成后二次确认：是否同步触发向量重建（两个模型向量空间可能一致）
    let mut show_rebuild_prompt = use_signal(|| false);

    // ===== 删除确认对话框 =====
    let mut show_delete_confirm = use_signal(|| false);
    let mut pending_delete_id = use_signal(String::new);

    use_effect(move || {
        loading.set(true);
        spawn(async move {
            match list_model_providers().await {
                Ok(list) => providers.set(list.providers),
                Err(e) => toast.error(&e),
            }
            // 能力矩阵只影响创建表单的可选项；拉取失败不阻塞列表展示，
            // 此时「能力」下拉为空并提示——后端 create 仍会兜底拒绝非法组合。
            match get_model_capability_matrix().await {
                Ok(matrix) => capability_matrix.set(matrix.items),
                Err(e) => toast.error(format!("加载能力矩阵失败: {}", e)),
            }
            loading.set(false);
        });
    });

    let handle_create = move |_| {
        spawn(async move {
            if name().is_empty() || model_name().is_empty() {
                toast.error("名称和模型名称不能为空");
                return;
            }
            // 上下文窗口必填：只有 Agent / Decision 缺这值会静默降级
            //（压缩阈值算不出来 → 永不压缩）；Embedding 可留空。
            if requires_context_window
                && max_context_length()
                    .trim()
                    .parse::<i32>()
                    .map_or(true, |v| v <= 0)
            {
                toast.error("请填写最大上下文长度（Agent / Decision 模型必填，正整数 token 数）");
                return;
            }
            // Base URL 必填（FastEmbed 纯本地嵌入除外）：域名随付费渠道/网关而异，
            // 后端已无默认域名兜底，留空会在运行时直接失败
            if provider_type() != ProviderType::FastEmbed && base_url().trim().is_empty() {
                toast.error("请填写 Base URL（模型服务根地址，如 https://<你的网关域名>/v1）");
                return;
            }
            // 组合可用性：能力下拉只列当前厂商支持的项，这里再校验一次——
            // 防止矩阵尚未加载或被绕过时提交非法组合（后端 create 亦会兜底拒绝）。
            let capability = ModelCapability::from_i32(new_capability());
            let supported = capability_matrix()
                .iter()
                .find(|item| item.provider_type == provider_type())
                .map(|item| item.capabilities.clone())
                .unwrap_or_default();
            if !supported.contains(&capability) {
                toast.error("当前提供商不支持所选能力，请先选择提供商，再选择其支持的能力");
                return;
            }
            creating.set(true);
            let req = CreateModelProviderRequest {
                name: name(),
                provider_type: provider_type(),
                capability,
                model_name: model_name(),
                api_key: api_key(),
                base_url: if base_url().is_empty() {
                    None
                } else {
                    Some(base_url())
                },
                description: if description().is_empty() {
                    None
                } else {
                    Some(description())
                },
                // 以下所有「能力相关」字段：该能力不接受就传 None（不落盘），
                // 与后端 create 的归一化同源。不要沿用「隐藏时强制塞默认值」的旧写法——
                // 那会把 `access_mode:"stream"` / `supports_vision:false` /
                // `api_flavor:"responses"` 写进无关能力的 config，成为排障噪声
                // （历史缺陷：Embedding 带 api_flavor 导致向量化被路由错协议）。
                max_context_length: has_context_window
                    .then(|| max_context_length().trim().parse::<i32>().ok())
                    .flatten(),
                recommended_context_length: has_context_window
                    .then(|| recommended_context_length().trim().parse::<i32>().ok())
                    .flatten(),
                access_mode: has_access_mode.then_some(new_access_mode()),
                supports_vision: has_vision.then_some(new_supports_vision()),
                api_flavor: has_api_flavor.then_some(new_api_flavor()),
                thinking_intensity: (has_thinking && new_thinking_intensity_enabled())
                    .then(|| ThinkingIntensity::new(new_thinking_intensity())),
                // 音色（voice）是语音合成（Tts）参数，本期创建表单不开放输入——
                // 恒传 None（不配置），创建后再到详情页编辑设置。
                // 注意这里是**常量**，不是 Detail 侧那条带 editing_is_tts 门的表达式：
                // 创建表单没有音色输入框，不存在「为空 vs 未改」的歧义。
                voice: None,
            };
            match create_model_provider(req).await {
                Ok(resp) => {
                    show_modal.set(false);
                    name.set(String::new());
                    model_name.set(String::new());
                    api_key.set(String::new());
                    base_url.set(String::new());
                    description.set(String::new());
                    max_context_length.set(String::new());
                    recommended_context_length.set(String::new());
                    new_access_mode.set(ModelAccessMode::Stream);
                    new_supports_vision.set(false); // 批5-P2：重置 vision checkbox
                    new_api_flavor.set(ChatApiFlavor::Responses); // 重置为主线协议
                    new_thinking_intensity_enabled.set(false); // 重置为不启用
                    new_thinking_intensity.set(ThinkingIntensity::DEFAULT.score());
                    toast.success("创建成功");
                    if resp.rebuild_task_id.is_some() {
                        toast.info("已触发向量索引全量重建，期间语义搜索可能不完整");
                    } else if resp.status == ModelProviderStatus::Disabled as i32 {
                        toast.info("已创建为未启用状态；在列表点「启用」并确认切换后生效，向量重建可在切换后自行决定");
                    }
                    // FastEmbed 是本地模型、无远程端点，创建后无法做连通性测试；
                    // 其余能力（Agent/Embedding/Decision）后端各有对应探针
                    let should_test_connection = provider_type() != ProviderType::FastEmbed;
                    new_capability.set(0);
                    // 类型随能力一起回到默认，避免下次创建继承「向量专用类型 + Agent」非法组合
                    provider_type.set(ProviderType::OpenAI);
                    match list_model_providers().await {
                        Ok(list) => providers.set(list.providers),
                        Err(e) => toast.error(&e),
                    }
                    if should_test_connection {
                        spawn(async move {
                            match test_model_provider_connection(&resp.id).await {
                                Ok(_) => toast.success("创建成功，连接测试通过"),
                                Err(e) => toast.error(format!("创建成功但测试失败: {}", e)),
                            }
                        });
                    }
                }
                Err(e) => toast.error(format!("创建失败: {}", e)),
            }
            creating.set(false);
        });
    };

    let handle_test_send = move |_| {
        spawn(async move {
            test_loading.set(true);
            match call_model_provider(CallModelRequest {
                id: test_provider_id(),
                prompt: test_prompt(),
            })
            .await
            {
                Ok(resp) => test_response.set(resp.result),
                Err(e) => toast.error(format!("调用测试失败: {}", e)),
            }
            test_loading.set(false);
        });
    };

    let handle_switch_confirm = move |_| {
        spawn(async move {
            switch_loading.set(true);
            let id = switch_provider_id();
            match switch_embedding_provider(SwitchEmbeddingProviderRequest { id, confirm: true })
                .await
            {
                Ok(resp) => {
                    show_switch_modal.set(false);
                    toast.success(format!("Embedding Provider 已切换为 {}", resp.name));
                    show_rebuild_prompt.set(true);
                    match list_model_providers().await {
                        Ok(list) => providers.set(list.providers),
                        Err(e) => toast.error(&e),
                    }
                }
                Err(e) => {
                    show_switch_modal.set(false);
                    toast.error(format!("切换失败: {}", e));
                }
            }
            switch_loading.set(false);
        });
    };

    // 切换成功后的二次确认：立即触发全量向量重建，或暂不重建
    let handle_rebuild_confirm = move |_| {
        show_rebuild_prompt.set(false);
        spawn(async move {
            match rebuild_vectors_and_wait(Default::default(), |_| {}).await {
                Ok(()) => toast.success("向量索引重建完成"),
                Err(e) => toast.error(format!("向量索引重建失败：{}", e)),
            }
        });
    };

    let providers_list = providers.read().clone();

    let provider_type_str = provider_type().to_string();

    rsx! {
        AppLayout {
            HudPanel { signal: Some(true),
                div { class: "card-body",
                    PageHeader {
                        eyebrow: Some("FINANCE".to_string()),
                        title: "模型提供商管理".to_string(),
                        actions: Some(rsx!{
                        button { class: "btn hud-btn btn-primary", onclick: move |_| show_modal.set(true), "+ 添加提供商" }
                        }),
                    },

                if loading() {
                    Loading {}
                } else if providers_list.is_empty() {
                    EmptyState { icon: "🧠".to_string(), message: "暂无模型提供商".to_string() }
                } else {
                    div { class: "overflow-x-auto",
                        table { class: "table hud-table table-zebra table-pin-rows",
                            thead { tr {
                                th { "名称" }
                                th { "类型" }
                                th { "能力" }
                                th { "模型" }
                                th { "状态" }
                                th { "操作" }
                            }}
                            tbody {
                                for p in providers_list.iter() {
                                    {
                                        let id = p.id.clone();
                                        let pname = p.name.clone();
                                        let pmodel = p.model_name.clone();
                                        let ptype_str = p.provider_type.to_string();
                                        let id_delete = id.clone();
                                        let id_test = id.clone();
                                        let id_detail = id.clone();
                                        let id_toggle = id.clone();
                                        let is_embedding = p.capability.is_embedding();
                                        let p_capability = p.capability;
                                        let is_enabled = p.status == 1;
                                        let toggle_id = id.clone();
                                        let toggle_name = pname.clone();

                                        rsx! {
                                            tr { key: "{id}",
                                                td { class: "font-semibold",
                                                    Link { to: crate::pages::Route::FinanceModelProviderDetail { id: id_detail.clone() }, "{pname}" }
                                                }
                                                td {
                                                    div { class: "flex items-center gap-1",
                                                        span { class: "badge orz-tag badge-sm", "{ptype_str}" }
                                                        // 徽标同样走配置项矩阵：这些字段只对 Agent 有语义，
                                                        // 存量脏数据（旧版本往 Embedding 里写过 api_flavor）
                                                        // 不该在列表上显示成「有效配置」。
                                                        if p_capability.supports_field(ProviderConfigField::AccessMode)
                                                            && matches!(p.access_mode, ModelAccessMode::NonStream) {
                                                            span { class: "badge hud-badge badge-ghost badge-sm", "非流式" }
                                                        }
                                                        if p_capability.supports_field(ProviderConfigField::SupportsVision)
                                                            && p.supports_vision {
                                                            span { class: "badge hud-badge badge-ghost badge-sm", "图像" }
                                                        }
                                                        // 主线协议（Responses）不显徽标，仅回退态显式标注
                                                        if p_capability.supports_field(ProviderConfigField::ApiFlavor)
                                                            && matches!(p.api_flavor, ChatApiFlavor::ChatCompletions) {
                                                            span { class: "badge hud-badge badge-ghost badge-sm", "Chat API" }
                                                        }
                                                        // 思考强度仅在已配置（能力开关开启）时标注
                                                        if p_capability.supports_field(ProviderConfigField::ThinkingIntensity)
                                                            && let Some(intensity) = p.thinking_intensity {
                                                            span { class: "badge hud-badge badge-ghost badge-sm",
                                                                {thinking_intensity_label(intensity)}
                                                            }
                                                        }
                                                    }
                                                }
                                                td {
                                                    span { class: "badge orz-tag badge-sm", "{p.capability}" }
                                                }
                                                td { class: "font-mono", "{pmodel}" }
                                                td {
                                                    if is_enabled {
                                                        span { class: "badge hud-badge badge-success", "启用" }
                                                    } else {
                                                        span { class: "badge hud-badge badge-neutral", "禁用" }
                                                    }
                                                }
                                                td { class: "flex gap-2 items-center flex-wrap",
                                                    if is_enabled {
                                                        button { class: "btn hud-btn btn-outline btn-sm",
                                                            onclick: {
                                                                let id = id_toggle.clone();
                                                                move |_| {
                                                                    let id = id.clone();
                                                                    spawn(async move {
                                                                        // Disabled=2：真禁用（条目保留可再启用）；软删除走「删除」按钮
                                                                        if let Ok(()) = toggle_model_provider(&id, ModelProviderStatus::Disabled as i32).await {}
                                                                        match list_model_providers().await {
                                                                            Ok(list) => providers.set(list.providers),
                                                                            Err(e) => toast.error(&e),
                                                                        }
                                                                    });
                                                                }
                                                            },
                                                            "禁用"
                                                        }
                                                    } else {
                                                        button {
                                                            class: "btn hud-btn btn-sm btn-primary",
                                                            onclick: {
                                                                let id = toggle_id.clone();
                                                                let name = toggle_name.clone();
                                                                move |_| {
                                                                    let id = id.clone();
                                                                    let name = name.clone();
                                                                    let is_emb = is_embedding;
                                                                    spawn(async move {
                                                                        if is_emb {
                                                                            match toggle_model_provider(&id, 1).await {
                                                                                Ok(()) => {
                                                                                    toast.success("已启用");
                                                                                    match list_model_providers().await {
                                                                                        Ok(list) => providers.set(list.providers),
                                                                                        Err(e) => toast.error(&e),
                                                                                    }
                                                                                }
                                                                                Err(e) => {
                                                                                    if e.error_code.as_deref() == Some("embedding_provider_switch_required") {
                                                                                        switch_provider_id.set(id);
                                                                                        switch_provider_name.set(name);
                                                                                        show_switch_modal.set(true);
                                                                                    } else {
                                                                                        toast.error(format!("启用失败: {}", e));
                                                                                    }
                                                                                }
                                                                            }
                                                                        } else {
                                                                            match toggle_model_provider(&id, 1).await {
                                                                                Ok(()) => {
                                                                                    toast.success("已启用");
                                                                                    match list_model_providers().await {
                                                                                        Ok(list) => providers.set(list.providers),
                                                                                        Err(e) => toast.error(&e),
                                                                                    }
                                                                                }
                                                                                Err(e) => {
                                                                                    toast.error(format!("启用失败: {}", e));
                                                                                }
                                                                            }
                                                                        }
                                                                    });
                                                                }
                                                            },
                                                            "启用"
                                                        }
                                                    }
                                                    button { class: "btn hud-btn btn-outline btn-sm",
                                                        onclick: move |_| {
                                                            test_provider_id.set(id_test.clone());
                                                            test_capability.set(p_capability);
                                                            test_prompt.set(match p_capability {
                                                                ModelCapability::Embedding => {
                                                                    "connectivity test".to_string()
                                                                }
                                                                ModelCapability::Decision => {
                                                                    "这是一次连通性测试".to_string()
                                                                }
                                                                ModelCapability::Agent => {
                                                                    "你好，请介绍一下自己".to_string()
                                                                }
                                                                // 语音模型没有对话端点，用能体现该能力的最小探测文本
                                                                ModelCapability::Asr => {
                                                                    "这是一段语音识别连通性测试".to_string()
                                                                }
                                                                ModelCapability::Tts => {
                                                                    "这是一次语音合成连通性测试".to_string()
                                                                }
                                                            });
                                                            test_response.set(String::new());
                                                            show_test_modal.set(true);
                                                        },
                                                        "调用测试"
                                                    }
                                                    button { class: "btn hud-btn btn-error btn-sm",
                                                        onclick: move |_| {
                                                            pending_delete_id.set(id_delete.clone());
                                                            show_delete_confirm.set(true);
                                                        },
                                                        "删除"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Modal {
            title: "添加模型提供商".to_string(),
            show: show_modal(),
            on_close: move |_| show_modal.set(false),
            footer: rsx! {
                button { class: "btn hud-btn btn-ghost", onclick: move |_| show_modal.set(false), "取消" }
                button { class: "btn hud-btn btn-primary", disabled: creating(), onclick: handle_create,
                    if creating() { "创建中..." } else { "创建" }
                }
            },
            div { class: "space-y-4",
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "名称 *" }
                    }
                    input { class: "input input-bordered w-full", value: "{name}",
                        oninput: move |e| name.set(e.value()), placeholder: "如：OpenAI 主账号" }
                }
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "提供商（厂商）*" }
                    }
                    select { class: "select select-bordered w-full", value: "{provider_type_str}",
                        "data-testid": "mp-create-provider",
                        onchange: move |e| {
                            let pt = PROVIDER_OPTIONS
                                .into_iter()
                                .find(|pt| pt.to_string() == e.value())
                                .unwrap_or(ProviderType::OpenAI);
                            provider_type.set(pt);
                            // 提供商先行：当前能力不被该厂商支持时，自动落到它的第一个可用能力。
                            // 反方向（能力→改厂商）已删除——那会让用户选的厂商被静默改掉。
                            let supported = capability_matrix()
                                .iter()
                                .find(|item| item.provider_type == pt)
                                .map(|item| item.capabilities.clone())
                                .unwrap_or_default();
                            if !supported.contains(&ModelCapability::from_i32(new_capability()))
                                && let Some(first) = supported.first()
                            {
                                new_capability.set(*first as i32);
                            }
                        },
                        for pt in provider_options {
                            option {
                                value: "{pt}",
                                selected: provider_type() == pt,
                                "{provider_type_label(pt)}"
                            }
                        }
                    }
                    p { class: "text-xs text-base-content/60",
                        "厂商决定协议与端点：同一厂商的同一能力只有一套实现，无需另行选择协议。"
                    }
                }
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "能力类型 *" }
                    }
                    select {
                        class: "select select-bordered w-full",
                        "data-testid": "mp-create-capability",
                        value: "{new_capability}",
                        onchange: move |e| {
                            if let Ok(v) = e.value().parse::<i32>() {
                                new_capability.set(v);
                            }
                        },
                        // 只列当前厂商支持的能力：不可用组合在界面上不可达，
                        // 而不是先让用户选错、提交前再纠正。
                        if supported_caps.is_empty() {
                            option { value: "-1", disabled: true, "该提供商暂无可配置能力" }
                        }
                        for cap in supported_caps.iter().copied() {
                            option {
                                value: "{cap as i32}",
                                selected: new_capability() == cap as i32,
                                "{capability_label(cap)}"
                            }
                        }
                    }
                    p { class: "text-xs text-base-content/60",
                        if supported_caps.is_empty() {
                            "该厂商当前没有任何能力的协议实现，暂不可创建。"
                        } else {
                            "当前组合可用：{provider_type_label(provider_type())} × {capability_label(ModelCapability::from_i32(new_capability()))}"
                        }
                    }
                    if !supported_caps_text.is_empty() {
                        p { class: "text-xs text-base-content/50", "该提供商支持：{supported_caps_text}" }
                    }
                }
                // 访问模式（流式 / 非流式）：只有 Agent 的 chat 协议有 SSE 会话。
                // 旧判据是 !is_embedding（负面）——Asr/Tts/Decision 会看到一个
                // 对它们毫无作用的下拉，且上送侧还偷偷强制成 stream。
                if has_access_mode {
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "访问模式" }
                        }
                        select {
                            class: "select select-bordered w-full",
                            "data-testid": "mp-create-access-mode",
                            value: "{new_access_mode_str}",
                            onchange: move |e| {
                                new_access_mode.set(match e.value().as_str() {
                                    "non_stream" => ModelAccessMode::NonStream,
                                    _ => ModelAccessMode::Stream,
                                });
                            },
                            option { value: "stream", "流式" }
                            option { value: "non_stream", "非流式" }
                        }
                        p { class: "text-xs text-base-content/60",
                            "仅当下游网关不支持 SSE 流式时选择非流式"
                        }
                    }
                }
                if has_api_flavor {
                    // 协议口味（仅对话模型有意义：Embedding 走 embed 端点、Decision 走小脑链路）
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "调用协议" }
                        }
                        select {
                            class: "select select-bordered w-full",
                            "data-testid": "mp-create-api-flavor",
                            value: "{new_api_flavor_str}",
                            onchange: move |e| {
                                new_api_flavor.set(match e.value().as_str() {
                                    "chat_completions" => ChatApiFlavor::ChatCompletions,
                                    _ => ChatApiFlavor::Responses,
                                });
                            },
                            option { value: "responses", "Responses（推荐）" }
                            option { value: "chat_completions", "Chat Completions（兼容回退）" }
                        }
                        p { class: "text-xs text-base-content/60",
                            "Responses 支持工具调用、推理项回传与上下文缓存；自建网关或老旧兼容层无 /responses 端点时改选 Chat Completions"
                        }
                    }
                    // 思考强度（Provider 默认值；不启用时请求体完全不下发该字段）
                    ThinkingIntensityField {
                        enabled: new_thinking_intensity_enabled(),
                        score: new_thinking_intensity(),
                        label: "思考强度".to_string(),
                        testid: "mp-create-thinking-intensity".to_string(),
                        on_toggle: move |v| new_thinking_intensity_enabled.set(v),
                        on_score: move |v| new_thinking_intensity.set(v),
                    }
                }
                // vision 能力位：三条图像通道都显示——Agent 的 chat 多模态消息、
                // Embedding 的多模态向量（DoubaoVision `/embeddings/multimodal`）、
                // Decision 的 state 视觉 part（`dal/brain.rs` 按此位剥图）。
                if has_vision {
                    label { class: "flex cursor-pointer select-none items-center gap-2",
                        input {
                            class: "checkbox checkbox-sm checkbox-primary",
                            r#type: "checkbox",
                            checked: new_supports_vision(),
                            onchange: move |e| new_supports_vision.set(e.checked()),
                        }
                        span { class: "text-sm font-medium", "支持图像输入（vision）" }
                    }
                }
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "模型名称 *" }
                    }
                    input { class: "input input-bordered w-full", value: "{model_name}",
                        oninput: move |e| model_name.set(e.value()), placeholder: "如：gpt-4o" }
                }
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium",
                            // 判据是**厂商**不是能力：任一 Embedding（OpenAI 的也一样）
                            // 都要 api_key，只有本地引擎 FastEmbed 不需要。
                            if provider_type() == ProviderType::FastEmbed {
                                "API Key（本地模型无需填写）"
                            } else {
                                "API Key *"
                            }
                        }
                    }
                    input { class: "input input-bordered w-full", r#type: "password", value: "{api_key}",
                        oninput: move |e| api_key.set(e.value()), placeholder: "sk-..." }
                }
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "Base URL *" }
                    }
                    input { class: "input input-bordered w-full", value: "{base_url}",
                        oninput: move |e| base_url.set(e.value()), placeholder: "{base_url_placeholder}" }
                    p { class: "text-xs text-base-content/60",
                        "只填 API 根地址，勿包含 /embeddings、/chat/completions 等端点路径（系统会自动拼接）"
                    }
                }
                div { class: "form-control w-full",
                    label { class: "label",
                        span { class: "label-text font-medium", "描述" }
                    }
                    input { class: "input input-bordered w-full", value: "{description}",
                        oninput: move |e| description.set(e.value()), placeholder: "可选" }
                }
                // 上下文窗口：Agent / Embedding / Decision 都有 token 上限。
                // Agent 用于压缩阈值、Decision 定小脑 prompt 预算、Embedding 是输入上限；
                // Asr/Tts 的上限是音频时长 / 合成字符数——不渲染。
                if has_context_window {
                    div { class: "grid grid-cols-2 gap-4",
                        div { class: "form-control w-full",
                            label { class: "label",
                                span { class: "label-text font-medium",
                                    if requires_context_window {
                                        "最大上下文长度 *"
                                    } else {
                                        "最大上下文长度"
                                    }
                                }
                            }
                            input { class: "input input-bordered w-full", r#type: "number",
                                value: "{max_context_length}",
                                oninput: move |e| max_context_length.set(e.value()),
                                placeholder: "如：128000" }
                        }
                        div { class: "form-control w-full",
                            label { class: "label",
                                span { class: "label-text font-medium", "推荐上下文长度" }
                            }
                            input { class: "input input-bordered w-full", r#type: "number",
                                value: "{recommended_context_length}",
                                oninput: move |e| recommended_context_length.set(e.value()),
                                placeholder: "留空按最大值 60% 计算" }
                        }
                    }
                    p { class: "text-xs text-base-content/60",
                        if requires_context_window {
                            "最大上下文长度为模型支持的 token 上限，Agent / Decision 模型必填——压缩触发阈值以它为基准；推荐上下文长度可留空，届时按最大值 60% 自动计算"
                        } else {
                            "向量模型的输入上限（token 数），超出后服务端会截断或直接报错；建议按厂商文档填写（如 8191）。可留空，由服务端上限兜底"
                        }
                    }
                }
            }
        }

        Modal {
            title: "调用测试".to_string(),
            show: show_test_modal(),
            on_close: move |_| show_test_modal.set(false),
            footer: rsx! {
                button { class: "btn hud-btn btn-ghost", onclick: move |_| show_test_modal.set(false), "关闭" }
                button { class: "btn hud-btn btn-primary", disabled: test_loading(), onclick: handle_test_send,
                    if test_loading() {
                        "测试中..."
                    } else if test_capability() == ModelCapability::Embedding {
                        "开始测试"
                    } else {
                        "发送"
                    }
                }
            },
            div { class: "space-y-4",
                if test_capability() == ModelCapability::Embedding {
                    // 向量模型没有对话端点：用固定短句探测，结果展示维度与耗时
                    p { class: "text-sm text-base-content/70",
                        "向量模型没有对话端点，将使用固定短句做向量化连通测试，返回向量维度与耗时。"
                    }
                } else {
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium",
                                if test_capability() == ModelCapability::Decision {
                                    "待判定内容"
                                } else {
                                    "Prompt"
                                }
                            }
                        }
                        textarea { class: "textarea textarea-bordered w-full", rows: "4", value: "{test_prompt}",
                            oninput: move |e| test_prompt.set(e.value()) }
                    }
                }
                if !test_response().is_empty() {
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium",
                                if test_capability() == ModelCapability::Agent {
                                    "响应"
                                } else {
                                    "测试结果"
                                }
                            }
                        }
                        textarea { class: "textarea textarea-bordered w-full", rows: "6", readonly: true, value: "{test_response}" }
                    }
                }
            }
        }

        Modal {
            title: "切换 Embedding Provider".to_string(),
            show: show_switch_modal(),
            on_close: move |_| show_switch_modal.set(false),
            footer: rsx! {
                button { class: "btn hud-btn btn-ghost", onclick: move |_| show_switch_modal.set(false), "取消" }
                button { class: "btn hud-btn btn-warning", disabled: switch_loading(), onclick: handle_switch_confirm,
                    if switch_loading() { "切换中..." } else { "确认切换" }
                }
            },
            div {
                p { class: "mb-3 leading-relaxed",
                    "当前已有启用的 Embedding Provider，切换到 "
                    strong { "{switch_provider_name}" }
                    " 将会："
                }
                ul { class: "pl-5 leading-loose text-base-content/70 list-disc",
                    li { "禁用当前的 Embedding Provider" }
                    li { "启用新的 Embedding Provider" }
                    li { "切换完成后可自行决定是否同步重建向量索引" }
                }
                p { class: "mt-3 text-base-content/60",
                    "若新旧模型向量空间一致（例如仅计费方式或接入参数不同），无需重建。"
                }
            }
        }

        Modal {
            title: "是否同步重建向量索引？".to_string(),
            show: show_rebuild_prompt(),
            on_close: move |_| show_rebuild_prompt.set(false),
            footer: rsx! {
                button { class: "btn hud-btn btn-ghost", onclick: move |_| show_rebuild_prompt.set(false), "暂不重建" }
                button { class: "btn hud-btn btn-warning", onclick: handle_rebuild_confirm, "立即重建" }
            },
            div {
                p { class: "mb-2 leading-relaxed",
                    "Embedding Provider 已切换为 "
                    strong { "{switch_provider_name}" }
                    "，旧 Provider 已禁用。"
                }
                p { class: "leading-relaxed text-base-content/70",
                    "若两个模型向量空间一致（例如仅计费方式不同），可直接跳过；若模型本身不同，需要重建才能让已有数据匹配新的向量空间。"
                }
                p { class: "mt-3 text-warning font-medium",
                    "⚠️ 全量重建可能耗时较长，期间向量检索结果可能不完整"
                }
            }
        }

        ConfirmDialog {
            show: show_delete_confirm(),
            title: "确认删除".to_string(),
            message: {
                let id = pending_delete_id();
                let is_embedding = providers.read().iter()
                    .any(|p| p.id == id && p.capability.is_embedding());
                if is_embedding {
                    "确定删除此模型提供商？若它是使用中的向量模型，删除后语义搜索将失效，需重新配置并全量重建向量索引。".to_string()
                } else {
                    "确定删除此模型提供商？此操作不可撤销。".to_string()
                }
            },
            on_confirm: move |_| {
                let id = pending_delete_id();
                show_delete_confirm.set(false);
                spawn(async move {
                    if let Err(e) = delete_model_provider(&id).await {
                        toast.error(format!("删除失败: {}", e));
                    } else {
                        toast.success("已删除");
                        match list_model_providers().await {
                            Ok(list) => providers.set(list.providers),
                            Err(e) => toast.error(&e),
                        }
                    }
                });
            },
            on_cancel: move |_| {
                show_delete_confirm.set(false);
            }
        }
        }
    }
}

#[cfg(test)]
mod batch5_p2_tests {
    /// 批5-P2 结构守卫：创建 Modal vision checkbox 与列表徽标锚点存在且唯一。
    /// 源码结构断言（include_str!，零运行时依赖），任一渲染面回退即失败。
    #[test]
    fn batch5_p2_vision_ui_anchors_present() {
        let src = include_str!("model_providers.rs");

        // 断言仅作用于首个测试模块之前的代码区（切出测试模块自身，防测试字面量自匹配——批3 同款教训规避）
        let code = src.split("#[cfg(test)]").next().expect("code region");
        // checkbox 事件绑定各恰 1
        assert_eq!(code.matches("checked: new_supports_vision(),").count(), 1);
        assert_eq!(
            code.matches("onchange: move |e| new_supports_vision.set(e.checked()),")
                .count(),
            1
        );
        // SSE hint 先于 checkbox（checkbox 位于访问模式块之后）
        let hint_pos = code
            .find("仅当下游网关不支持 SSE 流式时选择非流式")
            .expect("access_mode hint");
        let cb_pos = code
            .find("checked: new_supports_vision(),")
            .expect("vision checkbox");
        assert!(hint_pos < cb_pos, "vision checkbox 应位于访问模式块之后");
        // 渲染门走配置项矩阵：`ProviderConfigField::SupportsVision`（仅 Agent）
        assert_eq!(
            code.matches("if has_vision {").count(),
            1,
            "vision 复选框必须由 supports_field(SupportsVision) 派生"
        );
        // 列表徽标：图像 badge 恰 1（true 显 false 隐，且走同一矩阵门）
        assert_eq!(
            code.matches("p_capability.supports_field(ProviderConfigField::SupportsVision)")
                .count(),
            1
        );
        assert_eq!(code.matches("\"图像\"").count(), 1);
        // 提交上送恰 1：`has_vision.then_some(..)`（不支持即 None，不落盘）
        assert!(code.contains("supports_vision: has_vision.then_some(new_supports_vision()),"));
        assert!(
            !code.contains("is_agent_cap || is_decision_cap"),
            "旧的「对话类」合并判据必须消失：Decision 的 vision 走独立字段门，不与 Agent 共用一个布尔"
        );
        // P1 机械接线注释已由 P2 接管
        assert!(!code.contains("批5-P1 机械接线"));
    }

    /// 协议口味 UI 守卫：创建 Modal 下拉存在且唯一、默认主线 Responses、
    /// 列表仅回退态显徽标，且下拉位于「仅对话模型」分支内。
    #[test]
    fn api_flavor_ui_anchors_present_and_defaults_to_responses() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");

        // 下拉与两个 option 各恰 1（主线在前，回退在后）
        assert_eq!(
            code.matches("\"data-testid\": \"mp-create-api-flavor\",")
                .count(),
            1
        );
        assert_eq!(
            code.matches("option { value: \"responses\", \"Responses（推荐）\" }")
                .count(),
            1
        );
        assert_eq!(
            code.matches(
                "option { value: \"chat_completions\", \"Chat Completions（兼容回退）\" }"
            )
            .count(),
            1
        );
        // 默认主线协议：初值与重置值均为 Responses（与 ChatApiFlavor::default() 同语义）
        assert!(code.contains("use_signal(|| ChatApiFlavor::Responses)"));
        assert!(code.contains("new_api_flavor.set(ChatApiFlavor::Responses);"));
        // 创建上送恰 1：`has_api_flavor.then_some(..)`（非 Agent 即 None，不落盘）
        assert!(
            code.contains("api_flavor: has_api_flavor.then_some(new_api_flavor()),"),
            "api_flavor 上送必须走 supports_field(ApiFlavor)"
        );
        // 列表仅回退态显徽标（主线不显，避免每行噪音）
        assert_eq!(
            code.matches("matches!(p.api_flavor, ChatApiFlavor::ChatCompletions)")
                .count(),
            1
        );
        // 下拉位于 ApiFlavor 判据分支内：Embedding 走 embed 端点、Decision 走小脑链路，
        // 二者都无 chat 协议语义（防分支复制导致误显）
        assert_eq!(code.matches("if has_api_flavor {").count(), 1);
        assert!(
            !code
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .any(|line| line.contains("is_agent_cap")),
            "创建表单不应再残留散装的 is_agent_cap 判据（注释里的历史说明不算）"
        );
    }

    /// 表单顺序守卫：**先选提供商 → 再选能力**，能力可选项由后端能力矩阵驱动。
    ///
    /// 旧形态是「能力 → 自动改厂商」的反向纠正（选 Decision 锁 Jev、选 Asr 锁 Qwen），
    /// 会在用户切能力时静默改掉已选厂商。本测试锁死它不再复活。
    #[test]
    fn provider_first_then_capability_from_matrix() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");

        // 提供商下拉的**取值来源**是固定全集 PROVIDER_OPTIONS，渲染时按后端矩阵过滤掉
        // 「一种能力都没有」的厂商（本地引擎未接入时能力清单为空）；
        // 能力下拉只渲染矩阵给出的 supported_caps
        assert!(code.contains("const PROVIDER_OPTIONS: [ProviderType;"));
        assert!(code.contains("for pt in provider_options {"));
        assert!(
            code.contains("item.provider_type == *pt && !item.capabilities.is_empty()"),
            "厂商下拉过滤必须以矩阵能力清单为准，不得写死厂商名"
        );
        assert!(code.contains("for cap in supported_caps.iter().copied() {"));
        // 反向纠正必须消失
        assert!(
            !code.contains("provider_type.set(ProviderType::Jev);"),
            "能力→厂商的反向纠正必须删除"
        );
        assert!(
            !code.contains("new_capability.set(ModelCapability::Embedding as i32)"),
            "能力不应被厂商硬编码切换，只有矩阵首个可用能力可作兜底"
        );
        // 组合可用性在提交前再校验一次
        assert!(code.contains("if !supported.contains(&capability)"));
    }
}

#[cfg(test)]
mod capability_badge_tests {
    /// 能力列必须走 ModelCapability 的 Display（agent/embedding/decision 三态），
    /// 禁止写死 if is_embedding else agent —— Decision 曾被误渲染为 agent。
    #[test]
    fn capability_badge_uses_enum_display() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");
        assert_eq!(
            code.matches("\"{p.capability}\"").count(),
            1,
            "能力徽标必须且只能用枚举 Display 渲染"
        );
        assert!(
            !code.contains("span { class: \"badge orz-tag badge-sm\", \"agent\" }"),
            "能力列写死 agent 的旧形态必须消失"
        );
    }
}

#[cfg(test)]
mod capability_matrix_form_tests {
    use super::capability_label;
    use common::enums::ModelCapability;

    /// 创建表单不再有协议下拉：协议由厂商决定（`pkg::provider` 分发表）。
    /// 重新引入「出站协议」字段，就意味着同厂商同能力还有第二套协议——
    /// 那种情况应新增 provider struct，而不是把协议变成用户要填的配置项。
    #[test]
    fn create_form_has_no_protocol_field() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");
        for forbidden in [
            "出站协议",
            "mp-create-protocol",
            "AudioProtocol",
            "new_protocol",
        ] {
            assert!(
                !code.contains(forbidden),
                "创建表单不应再有协议字段（命中：{forbidden}）"
            );
        }
    }

    /// 能力下拉文案必须覆盖五种能力（match 穷尽，新增能力时编译期即提醒补文案）。
    #[test]
    fn capability_labels_cover_all_capabilities() {
        for capability in [
            ModelCapability::Agent,
            ModelCapability::Embedding,
            ModelCapability::Decision,
            ModelCapability::Asr,
            ModelCapability::Tts,
        ] {
            assert!(
                !capability_label(capability).is_empty(),
                "{capability:?} 缺少展示文案"
            );
        }
    }
}
