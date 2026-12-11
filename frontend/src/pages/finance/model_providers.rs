//! 模型提供商管理

use crate::components::hud::HudPanel;
use crate::components::hud::PageHeader;
use dioxus::prelude::*;

use crate::api::finance::{
    call_model_provider, create_model_provider, delete_model_provider, list_model_providers,
    switch_embedding_provider, test_model_provider_connection, toggle_model_provider,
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
    SwitchEmbeddingProviderRequest,
};
use common::enums::{
    AudioProtocol, ChatApiFlavor, ModelAccessMode, ModelCapability, ModelProviderStatus,
    ProviderType, ThinkingIntensity,
};
use dioxus_router::Link;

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
    // 出站协议（跨能力）：**默认 None = 不替用户选**。语音能力必须由用户显式选定，
    // 「默认替它选一族」正是本单要消灭的形态（缺省猜测会打到错误路径族，
    // 下游只回 400 空体，且不指向根因）。
    let mut new_protocol = use_signal(|| None::<AudioProtocol>);
    let new_protocol_str = match new_protocol() {
        Some(AudioProtocol::OpenAiCompatible) => "openai_compatible",
        Some(AudioProtocol::DashScopeNative) => "dashscope_native",
        None => "",
    };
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

    // 能力派生标志：rsx 与提交逻辑共用，避免同一表达式散落多处后各自漂移
    let is_agent_cap = new_capability() == ModelCapability::Agent as i32;
    let is_embedding_cap = new_capability() == ModelCapability::Embedding as i32;
    let is_decision_cap = new_capability() == ModelCapability::Decision as i32;
    // 语音五官（P0c）：耳朵（ASR）/ 嘴巴（TTS）。二者与 Agent/Embedding/Decision 互斥，
    // 且都没有对话上下文、vision、协议口味、思考强度这些「对话类」专属配置。
    let is_asr_cap = new_capability() == ModelCapability::Asr as i32;
    let is_tts_cap = new_capability() == ModelCapability::Tts as i32;
    // 哪些能力显示「出站协议」下拉，以及各自的可选项（Task P1-C 联动表）：
    //
    // | 能力 | 是否显示 | 可选项 |
    // |---|---|---|
    // | Agent | **不显示** | 走 `api_flavor`（Responses / ChatCompletions）——那是同一族内的协议细分 |
    // | Embedding | **不显示** | 只有 `/embeddings` 一族，无第二选项可选 |
    // | Decision | **不显示** | `decision-model` 只走兼容族 + `/systemone`，已由 base_url 承载 |
    // | Asr（耳朵） | **显示** | 只有 `dashscope_native` 一个值（另一族不承载该报文形状） |
    // | Tts（嘴巴） | **显示** | 同上 |
    //
    // 为什么语音只有一个可选值还要显示：**让「协议未被配置」这件事在界面上可见**。
    // 语音 provider 缺协议时 adapter 会硬失败，若界面根本不展示这个字段，用户看到
    // 报错也无从下手；显示为单选且只有正确值，等于把「必须是它」写在界面上。
    let show_protocol_select = is_asr_cap || is_tts_cap;
    // 「是否需要上下文窗口」的唯一前端判据（与后端 ModelCapability::requires_context_window()
    // 同口径）：只有 Agent / Decision 需要。用它替代原 `!is_embedding` 两态推论——否则
    // Asr/Tts 会被当成对话类被强制要求填上下文长度，第一次配置就卡死。
    let requires_context_window = is_agent_cap || is_decision_cap;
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
            loading.set(false);
        });
    });

    let handle_create = move |_| {
        spawn(async move {
            if name().is_empty() || model_name().is_empty() {
                toast.error("名称和模型名称不能为空");
                return;
            }
            // 对话模型必填上下文长度：缺失 → 压缩阈值算不出来 → Agent 永不压缩（静默降级）
            let is_embedding = is_embedding_cap;
            // 正向白名单：只有 Agent / Decision 需要上下文窗口。Asr/Tts 的上限是音频时长 /
            // 字符数（非 token 上下文），Embedding 不参与压缩 —— 三者一并豁免。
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
            creating.set(true);
            let req = CreateModelProviderRequest {
                name: name(),
                provider_type: provider_type(),
                capability: ModelCapability::from_i32(new_capability()),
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
                max_context_length: max_context_length().trim().parse::<i32>().ok(),
                recommended_context_length: recommended_context_length().trim().parse::<i32>().ok(),
                // 访问模式：Create 恒传（T2 §4.1/S3）；Embedding 隐藏时强制 stream 保持语义干净
                // 语音模型（Asr/Tts）没有 SSE 会话，与 Embedding 一样隐藏并强制 stream
                access_mode: Some(if is_embedding || is_asr_cap || is_tts_cap {
                    ModelAccessMode::Stream
                } else {
                    new_access_mode()
                }),
                // 批5-P2：vision 能力开关随创建上送；对话模型与决策模型（小脑）
                // 都可能接收图像，Embedding 隐藏并保守上送 false（沿 access_mode 先例防隐藏态残留）
                supports_vision: Some((is_agent_cap || is_decision_cap) && new_supports_vision()),
                // 协议口味只对对话模型有意义：Embedding 走 /embeddings、Decision 走小脑链路。
                // 非 Agent 下传 None（不落盘），避免把无关配置写进 config 后被误读——
                // 历史缺陷正是「Embedding 也写 api_flavor=Responses」导致向量化被路由错协议。
                api_flavor: is_agent_cap.then_some(new_api_flavor()),
                // 思考强度（仅对话模型有意义）：非 Agent 或未启用均传 None（不启用该能力开关）
                thinking_intensity: (is_agent_cap && new_thinking_intensity_enabled())
                    .then(|| ThinkingIntensity::new(new_thinking_intensity())),
                // 出站协议：语音能力必须显式（缺它 adapter 硬失败），其余能力不落盘
                // （Agent/Embedding/Decision 的协议由各自链路决定，写进来只会被误读）。
                protocol: show_protocol_select
                    .then_some(new_protocol().unwrap_or(AudioProtocol::DashScopeNative)),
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
                    new_protocol.set(None); // 重置为未选（语音能力必须重新显式选择）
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
                                                        if matches!(p.access_mode, ModelAccessMode::NonStream) {
                                                            span { class: "badge hud-badge badge-ghost badge-sm", "非流式" }
                                                        }
                                                        if p.supports_vision {
                                                            span { class: "badge hud-badge badge-ghost badge-sm", "图像" }
                                                        }
                                                        // 主线协议（Responses）不显徽标，仅回退态显式标注
                                                        if matches!(p.api_flavor, ChatApiFlavor::ChatCompletions) {
                                                            span { class: "badge hud-badge badge-ghost badge-sm", "Chat API" }
                                                        }
                                                        // 思考强度仅在已配置（能力开关开启）时标注
                                                        if let Some(intensity) = p.thinking_intensity {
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
                        span { class: "label-text font-medium", "类型" }
                    }
                    select { class: "select select-bordered w-full", value: "{provider_type_str}",
                        onchange: move |e| {
                            let pt = match e.value().as_str() {
                                "deepseek" => ProviderType::DeepSeek,
                                "qwen" => ProviderType::Qwen,
                                "doubao" => ProviderType::Doubao,
                                "ollama" => ProviderType::Ollama,
                                "custom" => ProviderType::Custom,
                                "fastembed" => ProviderType::FastEmbed,
                                "doubao_vision" => ProviderType::DoubaoVision,
                                "jev" => ProviderType::Jev,
                                _ => ProviderType::OpenAI,
                            };
                            provider_type.set(pt);
                            // 类型 → 能力联动：向量专用端点与决策模型只有唯一合法用途，
                            // 选类型即锁定能力，避免出现「DoubaoVision + Agent」这类非法组合
                            match pt {
                                ProviderType::DoubaoVision | ProviderType::FastEmbed => {
                                    new_capability.set(ModelCapability::Embedding as i32)
                                }
                                ProviderType::Jev => {
                                    new_capability.set(ModelCapability::Decision as i32)
                                }
                                _ => {}
                            }
                        },
                        // 类型选项按能力过滤：决策组允许 Jev / Qwen、向量专用端点仅 Embedding
                        if is_agent_cap {
                            option { value: "openai", "OpenAI" }
                            option { value: "custom", "OpenAI 兼容" }
                            option { value: "deepseek", "DeepSeek" }
                            option { value: "doubao", "豆包" }
                            option { value: "qwen", "通义千问" }
                            option { value: "ollama", "Ollama" }
                        }
                        if is_embedding_cap {
                            option { value: "openai", "OpenAI" }
                            option { value: "custom", "OpenAI 兼容" }
                            option { value: "deepseek", "DeepSeek" }
                            option { value: "doubao", "豆包" }
                            option { value: "doubao_vision", "豆包 Vision (多模态 Embedding)" }
                            option { value: "qwen", "通义千问" }
                            option { value: "ollama", "Ollama" }
                            option { value: "fastembed", "FastEmbed（本地向量模型）" }
                        }
                        if is_decision_cap {
                            option { value: "jev", "Jev（小脑决策模型）" }
                            option { value: "qwen", "通义千问" }
                        }
                        // 语音模型（耳朵/嘴巴）都在 qwen 系：只开这一个提供方
                        if is_asr_cap || is_tts_cap {
                            option { value: "qwen", "通义千问" }
                        }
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
                                // 能力 → 类型纠正：切到决策锁定 Jev；切出决策时 Jev 必须让位；
                                // 向量专用端点（DoubaoVision/FastEmbed）在 Agent 下非法
                                match ModelCapability::from_i32(v) {
                                    // 决策能力允许 Jev 或 Qwen 两种提供方：仅当当前类型两者都不是时才锁回 Jev。
                                    // 旧形态无条件 set，会把用户已选的 Qwen 在切回决策能力时立刻覆盖掉。
                                    ModelCapability::Decision => {
                                        if !matches!(
                                            provider_type(),
                                            ProviderType::Jev | ProviderType::Qwen
                                        ) {
                                            provider_type.set(ProviderType::Jev);
                                        }
                                    }
                                    ModelCapability::Embedding => {
                                        if provider_type() == ProviderType::Jev {
                                            provider_type.set(ProviderType::OpenAI);
                                        }
                                    }
                                    ModelCapability::Agent => {
                                        if matches!(
                                            provider_type(),
                                            ProviderType::Jev | ProviderType::FastEmbed
                                        ) {
                                            provider_type.set(ProviderType::OpenAI);
                                        } else if provider_type() == ProviderType::DoubaoVision {
                                            provider_type.set(ProviderType::Doubao);
                                        }
                                    }
                                    // 语音模型（耳朵/嘴巴）目前只有 qwen 系一个合法提供方：
                                    // 无条件设回 Qwen。与 Decision 不同——那里有 Jev/Qwen 两个
                                    // 合法选项才用「都不是才锁回」，这里只有一个，留旧值会造成
                                    // 「下拉只显示 qwen、提交却存旧类型」的静默错配。
                                    ModelCapability::Asr | ModelCapability::Tts => {
                                        provider_type.set(ProviderType::Qwen);
                                    }
                                }
                            }
                        },
                        option { value: "0", "Agent（对话 / 思考）" }
                        option { value: "1", "Embedding（向量化 / 语义搜索）" }
                        option { value: "2", "小脑/决策" }
                        option { value: "3", "耳朵（语音识别）" }
                        option { value: "4", "嘴巴（语音合成）" }
                    }
                }
                // 出站协议（仅语音能力可见）：DashScope 原生族 vs OpenAI 兼容族是
                // **两套互不兼容的端点口径**，同 host 并存且不可混拼。语音能力的
                // 报文形状只有原生族支持，故这里只有一个可选值——显示它的目的不是
                // 「让用户选」，而是把「这个 provider 必须显式声明协议」写在界面上
                // （缺协议时 adapter 会硬失败，界面若完全不展示，用户看到报错无从下手）。
                if show_protocol_select {
                    div { class: "form-control w-full",
                        label { class: "label",
                            span { class: "label-text font-medium", "出站协议 *" }
                        }
                        select {
                            class: "select select-bordered w-full",
                            "data-testid": "mp-create-protocol",
                            value: "{new_protocol_str}",
                            onchange: move |e| {
                                new_protocol.set(match e.value().as_str() {
                                    "dashscope_native" => Some(AudioProtocol::DashScopeNative),
                                    "openai_compatible" => Some(AudioProtocol::OpenAiCompatible),
                                    _ => None,
                                });
                            },
                            option { value: "", "请选择（语音能力必须显式声明）" }
                            option { value: "dashscope_native", "DashScope 原生（/api/v1/services/...）" }
                        }
                        p { class: "text-xs text-base-content/60",
                            "语音走 DashScope 原生族：base_url 只填域名（如 https://<网关域名>），路径由系统拼接。选成兼容族会被 adapter 拒绝——兼容族的 /chat/completions 不承载 input_audio 报文。"
                        }
                    }
                }
                if !is_embedding_cap {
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
                if is_agent_cap {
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
                // vision 能力位：对话模型与决策模型（小脑）都可能接收图像；
                // Embedding 不参与视觉输入，独立分支避免随 Agent 专属项误显。
                if is_agent_cap || is_decision_cap {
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
                            if is_embedding_cap {
                                "API Key（FastEmbed 无需填写）"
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
                // 语音模型（Asr/Tts）没有 token 上下文概念，整块面板隐藏，
                // 避免给「嘴巴」渲染一屏与它无关的 token 配置
                if !is_asr_cap && !is_tts_cap {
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
                        "最大上下文长度为模型支持的 token 上限，Agent / Decision 模型必填——压缩触发阈值以它为基准；推荐上下文长度可留空，届时按最大值 60% 自动计算"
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
        // Agent 分支恰 2（类型选项分组 + 表单独立分支）
        assert_eq!(code.matches("if is_agent_cap {").count(), 2);
        // 列表徽标：图像 badge 恰 1（true 显 false 隐）
        assert_eq!(code.matches("if p.supports_vision {").count(), 1);
        assert_eq!(code.matches("\"图像\"").count(), 1);
        // 提交上送恰 1：对话 + 决策都可开 vision，Embedding 保守上送 false
        assert_eq!(code.matches("supports_vision: Some(").count(), 1);
        assert!(code.contains("(is_agent_cap || is_decision_cap) && new_supports_vision()"));
        // 复选框独立分支：不随 Agent 专属项隐藏，Decision 也可配置
        assert_eq!(
            code.matches("if is_agent_cap || is_decision_cap {").count(),
            1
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
        // 创建上送恰 1：仅 Agent 能力下传，非 Agent 传 None（不落盘）
        assert_eq!(
            code.matches("api_flavor: is_agent_cap.then_some(new_api_flavor()),")
                .count(),
            1
        );
        // 列表仅回退态显徽标（主线不显，避免每行噪音）
        assert_eq!(
            code.matches("if matches!(p.api_flavor, ChatApiFlavor::ChatCompletions) {")
                .count(),
            1
        );
        // 下拉必须仍在唯一的「仅对话模型」分支内：Embedding 走 embed 端点、
        // Decision 走小脑链路，二者都无 chat 协议语义（防分支复制导致误显）
        // 2 = 类型选项分组 + 表单 Agent 分支
        assert_eq!(code.matches("if is_agent_cap {").count(), 2);
    }

    /// 类型 ↔ 能力联动守卫：选向量专用类型自动切 Embedding、选 Jev 自动切 Decision；
    /// 类型下拉按能力过滤且补回 FastEmbed option（历史缺陷：onchange 分支有、option 缺失）。
    #[test]
    fn provider_type_capability_linkage_anchors_present() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");

        // 类型 → 能力联动分支存在
        assert!(code.contains("ProviderType::DoubaoVision | ProviderType::FastEmbed => {"));
        assert!(code.contains("ProviderType::Jev => {"));
        assert!(
            code.contains("new_capability.set(ModelCapability::Embedding as i32)"),
            "向量专用类型必须自动切 Embedding"
        );
        assert!(
            code.contains("new_capability.set(ModelCapability::Decision as i32)"),
            "Jev 必须自动切 Decision"
        );
        // FastEmbed 选项存在（此前只有 onchange 分支，没有 option）
        assert_eq!(
            code.matches("option { value: \"fastembed\", \"FastEmbed（本地向量模型）\" }")
                .count(),
            1
        );
        // 类型选项按能力分组过滤：决策组恰 1，Embedding 组至少 1
        assert_eq!(code.matches("if is_decision_cap {").count(), 1);
    }
}

#[cfg(test)]
mod decision_provider_option_tests {
    /// 按 rsx 条件组切块：从命中 `cond` 的行起累计花括号直到配平归零。
    /// 断言只在切片内做，避免「全文件 contains」被前两组同名 option 命中造成假绿。
    fn rsx_group_block(code: &str, cond: &str) -> String {
        let mut depth: i32 = 0;
        let mut started = false;
        let mut out = String::new();
        for line in code.lines() {
            if !started {
                if line.contains(cond) {
                    started = true;
                } else {
                    continue;
                }
            }
            out.push_str(line);
            out.push('\n');
            depth += line.matches('{').count() as i32;
            depth -= line.matches('}').count() as i32;
            if depth == 0 {
                break;
            }
        }
        assert!(started, "未找到分组锚点：{cond}");
        assert_eq!(depth, 0, "分组未闭合：{cond}");
        out
    }

    /// 把搜索范围限定在「类型选项」下拉内部，不受表单里同名 `if is_agent_cap {` 分支干扰。
    fn type_options_zone(code: &str) -> &str {
        let at = code
            .find("// 类型选项按能力过滤")
            .expect("类型选项注释锚点");
        &code[at..]
    }

    /// 目标断言：决策（capability=Decision）组必须含 Qwen，且 Jev 仍在。
    #[test]
    fn decision_group_contains_qwen_option() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");
        let group = rsx_group_block(type_options_zone(code), "if is_decision_cap {");
        assert!(
            group.contains("value: \"jev\""),
            "决策组必须保留 Jev；实际切片：{group}"
        );
        assert!(
            group.contains("value: \"qwen\""),
            "决策组必须含 Qwen；实际切片：{group}"
        );
    }

    /// 非目标断言（成对）：Agent / Embedding 组各恰 1 处 Qwen，不因本次改动增减。
    #[test]
    fn non_decision_groups_keep_single_qwen_option() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");
        let zone = type_options_zone(code);
        let agent = rsx_group_block(zone, "if is_agent_cap {");
        let after_agent = &zone[zone.find("if is_agent_cap {").expect("agent 组") + agent.len()..];
        let embedding = rsx_group_block(after_agent, "if is_embedding_cap {");
        assert_eq!(
            agent.matches("value: \"qwen\"").count(),
            1,
            "Agent 组 Qwen 应恰 1 处；实际切片：{agent}"
        );
        assert_eq!(
            embedding.matches("value: \"qwen\"").count(),
            1,
            "Embedding 组 Qwen 应恰 1 处；实际切片：{embedding}"
        );
    }

    /// 联动语义（成对）：选 Decision 不再无条件锁回 Jev，改为「两者都不是才锁回」。
    #[test]
    fn decision_capability_no_longer_forces_jev_unconditionally() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");
        assert!(
            !code.contains("ModelCapability::Decision => provider_type.set(ProviderType::Jev),"),
            "旧形态（无条件锁回 Jev）必须消失，否则会把已选 Qwen 抹掉"
        );
        assert!(
            code.contains("ProviderType::Jev | ProviderType::Qwen"),
            "决策分支必须显式允许 Jev / Qwen"
        );
        assert_eq!(
            code.matches("provider_type.set(ProviderType::Jev);")
                .count(),
            1,
            "锁回 Jev 只应保留条件分支内一处"
        );
    }
}

#[cfg(test)]
mod voice_capability_tests {
    /// 语音五官接线守卫（P0c）：耳朵/嘴巴必须在能力下拉出现，
    /// 且两处 match 已补齐 Asr/Tts 分支（穷尽 match 的后端等价物）。
    #[test]
    fn voice_capability_options_and_matches_present() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");

        // 能力下拉 +2 项，各恰 1
        assert_eq!(
            code.matches("option { value: \"3\", \"耳朵（语音识别）\" }")
                .count(),
            1,
            "能力下拉必须出现「耳朵（语音识别）」"
        );
        assert_eq!(
            code.matches("option { value: \"4\", \"嘴巴（语音合成）\" }")
                .count(),
            1,
            "能力下拉必须出现「嘴巴（语音合成）」"
        );
        // 两处 match 的 Asr/Tts 分支（调用测试 prompt + 能力→类型纠正）
        //
        // 计数口径说明：合并 arm `ModelCapability::Asr | ModelCapability::Tts => {`
        // 里含有 `ModelCapability::Tts => {` 这个子串，直接数它会把「合并 arm」
        // 误算成「独立 arm」（首轮实测 2 vs 1 就是踩的这个坑）。故独立分支的
        // 存在性用**各分支独有的文案**作锚点：合并 arm 没有分支体，文案不可能
        // 从其内部出现，因此文案唯一即等价于「独立 arm 存在」。
        assert!(
            code.contains("ModelCapability::Asr => {"),
            "调用测试 prompt match 必须含独立 Asr 分支"
        );
        assert!(
            code.contains("ModelCapability::Tts => {"),
            "调用测试 prompt match 必须含独立 Tts 分支"
        );
        assert_eq!(
            code.matches("\"这是一段语音识别连通性测试\"").count(),
            1,
            "Asr 独立分支体必须存在且唯一"
        );
        assert_eq!(
            code.matches("\"这是一次语音合成连通性测试\"").count(),
            1,
            "Tts 独立分支体必须存在且唯一"
        );
        assert_eq!(
            code.matches("ModelCapability::Asr | ModelCapability::Tts =>")
                .count(),
            1,
            "能力→类型纠正必须合并处理 Asr/Tts"
        );
        // 两态布尔旁新增 asr/tts 两态
        assert!(code.contains("let is_asr_cap = new_capability() == ModelCapability::Asr as i32;"));
        assert!(code.contains("let is_tts_cap = new_capability() == ModelCapability::Tts as i32;"));
        // 语音归 qwen 组（能力→类型纠正用的是 `is_asr_cap || is_tts_cap` 的另一形态，不冲突）
        assert_eq!(
            code.matches("if is_asr_cap || is_tts_cap {").count(),
            1,
            "类型选项组必须有语音独立分组"
        );
    }

    /// 两态谓词改正向守卫（P0c）：上下文长度必填与面板显隐必须走
    /// `requires_context_window`（Agent/Decision 正向白名单），
    /// 禁止残留「非 Embedding 即对话类」的两态推论 —— 那会让 Asr/Tts 被要求填 token 上限。
    #[test]
    fn context_window_uses_positive_whitelist() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");

        assert_eq!(
            code.matches("let requires_context_window = is_agent_cap || is_decision_cap;")
                .count(),
            1,
            "正向白名单判据必须存在且唯一"
        );
        assert_eq!(
            code.matches("if requires_context_window").count(),
            2,
            "提交校验 + 标签显隐各一处"
        );
        // 旧两态形态必须消失
        assert!(
            !code.contains("if !is_embedding\n"),
            "handle_create 不得残留 `if !is_embedding` 的两态推断"
        );
        // 上下文面板对语音隐藏
        assert_eq!(
            code.matches("if !is_asr_cap && !is_tts_cap {").count(),
            1,
            "上下文长度面板必须对语音隐藏"
        );
        // 语音强制 stream（防隐藏态残留）
        assert!(
            code.contains("if is_embedding || is_asr_cap || is_tts_cap {"),
            "access_mode 必须对语音强制 stream"
        );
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
mod protocol_ui_tests {
    /// P1-C 可达性守卫：出站协议下拉**对语音能力可见、对其它能力不出现**，
    /// 且创建提交真的把它带上（不是只加了个 signal）。
    ///
    /// 为什么用源码结构断言：本仓前端无 DOM 测试运行时（wasm 侧无 headless 宿主），
    /// 而「字段已加」本身不是证据——真正要钉的是三件事同时成立：
    /// ① 渲染门（`if show_protocol_select`）存在且只由语音能力派生；
    /// ② 提交构造点（`protocol: show_protocol_select.then_some(...)`）存在；
    /// ③ 下拉的 `data-testid` 唯一（可被 e2e 定位）。
    #[test]
    fn protocol_select_visible_only_for_voice_capabilities() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");

        // ① 渲染门：由 is_asr_cap || is_tts_cap 派生，不是 !is_embedding 两态推论
        assert_eq!(
            code.matches("let show_protocol_select = is_asr_cap || is_tts_cap;")
                .count(),
            1,
            "协议下拉的渲染门必须由语音能力正面派生"
        );
        assert_eq!(
            code.matches("if show_protocol_select {").count(),
            1,
            "协议下拉必须恰好有一个渲染门"
        );
        // 反证：不得用「非 Embedding 即显示」这类两态推论
        assert!(
            !code.contains("if !is_embedding_cap && \"protocol\""),
            "不得用两态推论决定协议下拉可见性"
        );

        // ② 提交构造点：真的把协议写进请求（不是只加了 signal）。
        // 断言按「关键片段」而非整行：rustfmt 会把长表达式折行，整行字面量必然漂移
        // （本测试首版就栽在这：fmt 之后该表达式被折成两行）。
        assert!(
            code.contains("protocol: show_protocol_select")
                && code.contains(
                    ".then_some(new_protocol().unwrap_or(AudioProtocol::DashScopeNative))"
                ),
            "创建提交必须带上 protocol 字段（按能力门有的放矢，不是恒传）"
        );

        // ③ testid 唯一，可被 e2e 定位
        assert_eq!(
            code.matches("\"data-testid\": \"mp-create-protocol\"")
                .count(),
            1,
            "创建协议下拉必须有唯一 testid"
        );

        // 重置语义：能力切换后回到未选，避免上一条 provider 的协议被静默复用
        assert_eq!(
            code.matches("new_protocol.set(None);").count(),
            1,
            "创建成功后协议必须重置为未选"
        );
    }

    /// 协议下拉的选项集：语音能力只列 DashScope 原生族（另一个族不承载语音报文形状）。
    ///
    /// 「列出唯一正确选项」不是多余——它把「必须是它」写在界面上，用户不会去找
    /// 一个根本不存在的第二选项，也不会因为找不到就以为配好了。
    #[test]
    fn protocol_select_offers_native_family_for_voice() {
        let src = include_str!("model_providers.rs");
        let code = src.split("#[cfg(test)]").next().expect("code region");
        assert!(
            code.contains(
                "option { value: \"dashscope_native\", \"DashScope 原生（/api/v1/services/...）\" }"
            ),
            "必须列出 DashScope 原生族选项"
        );
        assert!(
            code.contains("option { value: \"\", \"请选择（语音能力必须显式声明）\" }"),
            "必须有一个「未选」态：语音能力不能被默认替选"
        );
    }
}
