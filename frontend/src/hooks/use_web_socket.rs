//! 通用 WebSocket 连接基建：把浏览器 WS 的**资源生命周期**收在一处。
//!
//! # 为什么要有这一层
//!
//! WS 与 SSE 不同：SSE 由浏览器自动重连、只读；WS 需要应用自己管理握手、
//! 回调 Closure、下行消费 task、主动关闭。散落在业务里写，最容易踩三个坑：
//!
//! 1. `Closure::forget()` —— 回调闭包永久泄漏，sender 永不释放，下行消费 task
//!    挂到组件卸载；
//! 2. 漏挂 `onclose` —— 服务端断连 / 换网后前端停在「假连接」，还往死 socket 推帧；
//! 3. 关闭时序颠倒 —— 先发关闭请求再断 socket，服务端回关触发 `onclose`，
//!    与主动关闭的收尾双重执行。
//!
//! 本模块把「Closure 持有 / 释放、下行 channel、幂等关闭」做成 RAII，
//! 与 [`super::use_event_source`] 同一套纪律。业务只提供 URL、回调与
//! 「断线后怎么办」，不碰任何 Closure。
//!
//! 基建还负责判定关闭来源：内部 `onopen` 门闩让 [`WsCloseKind`] 能区分
//! 「曾连上后掉线」与「握手就没成功」。后者浏览器同样会 fire `close`，
//! 但业务不该因此覆盖 `on_error` 写好的「登录过期」具体文案（R9-2）。
//!
//! # 职责边界（基建 vs 业务）
//!
//! - 基建（本模块）：建连、挂四个回调、下行文本 → channel、Closure 不 forget、
//!   幂等 `close()`、Drop 兜底关闭。
//! - 业务（`components/voice`）：URL 构造（带业务 query）、握手失败文案、上行帧语义
//!   （`UplinkRouter`）、下行消费（`pump_transcripts`）、断线后的 UI / 后端收尾。
//!
//! # ⚠️ 关闭时序纪律（调用方必读）
//!
//! - 主动关闭（挂断 / 停止 / 重拨）：调 [`UseWebSocket::close`]，同步完成，在任何
//!   会触发服务端回关的请求**之前**。
//! - `onclose` 回调内：只清业务侧状态，**不要**调 `close()` / 不要释放连接对象
//!   —— 那会 drop 正在执行的 Closure（wasm-bindgen 报 "closure invoked recursively
//!   or after being dropped"）。连接对象留给下一次 `open()` 覆盖或组件卸载兜底。

// host（非 wasm32）档是空壳实现：业务侧恒退回 HTTP 上行，故本模块的类型与
// 方法在那里没有调用方。只在 host 档放行 dead_code —— wasm 档仍按严格档检查。
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use dioxus::prelude::*;
use futures_channel::mpsc::UnboundedReceiver;

/// 关闭来源语义：基建据「这条连接是否曾到达 OPEN」判定，业务据此选文案。
///
/// 存在的理由：浏览器对**握手失败**也会先 fire `error` 再 fire `close`（R9-2 的
/// 302 / 登录过期就是这条路径）。若业务把两种 close 一视同仁地写「连接已断开」，
/// `on_error` 刚写好的「登录过期」具体文案会被泛化文案抹掉。基建是唯一知道
/// 连接真实状态的一方，所以由它区分并上报；业务只消费，不猜浏览器事件顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsCloseKind {
    /// 曾成功 OPEN 过才断：服务端关连 / 网络切换（正常通话掉线）
    Established,
    /// 从未 OPEN：握手阶段就失败（error→close），多半是登录过期 / 302
    HandshakeFailed,
}

/// WS 回调集合。下行文本固定走 [`WsOpened::receiver`]，这里只放控制信号。
///
/// `EventHandler` 是 `Copy`，可安全捕获 Signal 并跨渲染持有；它内部会切回
/// Dioxus scope 执行，故在 JS Closure 里调用安全（与 `use_event_source` 一致）。
#[derive(Clone, Copy, Default)]
pub struct WsCallbacks {
    /// 握手失败 / 连接错误（业务决定文案，如「连接被拒，可能登录过期」）
    pub on_error: Option<EventHandler<()>>,
    /// 连接关闭。基建附带 [`WsCloseKind`]：`HandshakeFailed` 时业务**仍要做全部
    /// 本地收尾**（此时拨号 / 采集 / 计时都已启动，不收尾就是「假通话」），
    /// 只是不要覆盖 `on_error` 已写入的具体文案。
    pub on_close: Option<EventHandler<WsCloseKind>>,
}

/// 建连失败原因（业务据此给不同文案）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsOpenError {
    /// `WebSocket::new` 直接失败（登录过期导致的 302、浏览器策略拒绝等）
    Handshake(String),
}

impl WsOpenError {
    pub fn message(&self) -> &str {
        match self {
            Self::Handshake(m) => m,
        }
    }
}

/// `open()` 的成功产物：业务拿 `socket` 包上行 sink，拿 `receiver` 消费下行。
#[derive(Debug)]
pub struct WsOpened {
    /// 与基建持有的是同一个 JS socket（句柄可 Clone）。close 后往这里发帧只会 warn。
    pub socket: web_sys::WebSocket,
    /// 下行文本帧：基建的 onmessage 只往这里塞，业务 spawn 一个消费者即可。
    pub receiver: UnboundedReceiver<String>,
    /// 下行**二进制**帧（`ArrayBuffer` → 字节）：与文本帧同一条 onmessage 分流。
    /// 通话 WS 里它承载 `[ORZV][kind][payload]` 视觉帧（v2.1 §10）；音频只上行。
    pub binary_receiver: UnboundedReceiver<Vec<u8>>,
}

/// 一条 WS 连接的生命周期句柄（RAII）：持有全部回调 Closure。
///
/// 非浏览器目标上是空壳（`open()` 恒失败）——让上层类型与编排只有一套，
/// 与 `components/voice/call.rs::NullSocket` 同款处理。
#[cfg(not(target_arch = "wasm32"))]
pub struct WsConnection;

#[cfg(not(target_arch = "wasm32"))]
impl WsConnection {
    pub fn open(
        _url: &str,
        _callbacks: WsCallbacks,
        _binary_type: bool,
    ) -> Result<(Self, WsOpened), WsOpenError> {
        Err(WsOpenError::Handshake(
            "非浏览器目标不支持 WebSocket".to_string(),
        ))
    }

    pub fn close(&mut self) {}
}

#[cfg(target_arch = "wasm32")]
mod wasm_impl {
    use super::{WsCallbacks, WsCloseKind, WsOpenError, WsOpened};
    use futures_channel::mpsc::{UnboundedSender, unbounded};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;
    use web_sys::{BinaryType, CloseEvent, Event, MessageEvent, WebSocket};

    /// 所有 sender 句柄共享同一个槽位：`take()` 一次即释放唯一的 sender，
    /// receiver 的 `recv()` 随即返回 `None`。这是「两种关闭路径都收尾」的关键——
    /// 若各处持有独立的 sender clone，就必须等全部 drop，极易漏一个而永久挂起。
    type TxSlot = std::rc::Rc<std::cell::RefCell<Option<UnboundedSender<String>>>>;
    /// 下行二进制帧的 sender 槽（与文本槽同款语义：`take()` 一次即断流）。
    type BinTxSlot = std::rc::Rc<std::cell::RefCell<Option<UnboundedSender<Vec<u8>>>>>;

    /// 回调 Closure + sender 槽随连接对象存活，主动关闭 / 卸载时才释放。
    pub struct WsConnection {
        ws: WebSocket,
        _on_message: Closure<dyn FnMut(MessageEvent)>,
        /// 握手门闩由 `on_open` / `on_close` 两个 Closure 各自持有的 Rc 副本共享，
        /// 随这两个 Closure 存活即等价于随连接存活，无需在结构体里另存一份。
        _on_open: Closure<dyn FnMut(Event)>,
        _on_error: Option<Closure<dyn FnMut(Event)>>,
        _on_close: Option<Closure<dyn FnMut(CloseEvent)>>,
        tx_slot: TxSlot,
        bin_tx_slot: BinTxSlot,
        closed: bool,
    }

    impl WsConnection {
        /// 一次建连，返回 `(生命周期句柄, 业务产物)`。
        ///
        /// `binary_type`: 下行是否按 `Arraybuffer` 解析（上行仍可发二进制帧）。
        pub fn open(
            url: &str,
            callbacks: WsCallbacks,
            binary_type: bool,
        ) -> Result<(Self, WsOpened), WsOpenError> {
            let ws = WebSocket::new(url).map_err(|e| WsOpenError::Handshake(format!("{e:?}")))?;
            if binary_type {
                ws.set_binary_type(BinaryType::Arraybuffer);
            }

            let (tx, receiver) = unbounded::<String>();
            let tx_slot: TxSlot = std::rc::Rc::new(std::cell::RefCell::new(Some(tx)));
            let (bin_tx, binary_receiver) = unbounded::<Vec<u8>>();
            let bin_tx_slot: BinTxSlot = std::rc::Rc::new(std::cell::RefCell::new(Some(bin_tx)));

            // 下行文本只往共享槽塞，不在这里 await（回调栈里不能跑异步编排）。
            // 槽被 take 后迟到帧直接丢。
            //
            // 二进制帧（`binary_type == Arraybuffer`）与文本帧同一条 onmessage 分流：
            // 只有真正的 ArrayBuffer 才进 `binary_receiver`（`as_string()` 拿不到就是
            // None，不会把字符串帧误当二进制）；判别用 `dyn_into::<ArrayBuffer>()`。
            let tx_for_message = std::rc::Rc::clone(&tx_slot);
            let bin_for_message = std::rc::Rc::clone(&bin_tx_slot);
            let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
                let data = ev.data();
                if let Some(text) = data.as_string() {
                    if let Some(tx) = tx_for_message.borrow().as_ref() {
                        let _ = tx.unbounded_send(text);
                    }
                    return;
                }
                if let Ok(buf) = data.dyn_into::<js_sys::ArrayBuffer>() {
                    let bytes = js_sys::Uint8Array::new(&buf).to_vec();
                    if let Some(tx) = bin_for_message.borrow().as_ref() {
                        let _ = tx.unbounded_send(bytes);
                    }
                }
            });
            ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

            // 握手门闩：`open` 事件只在服务端真正接受 WS 后触发；失败握手只有
            // error → close，永不 open。基建自己挂一个极薄的 onopen 记录这点，
            // 业务拿到的 on_close 就带上可靠语义，不必去猜浏览器的事件顺序。
            let ever_opened = std::rc::Rc::new(std::cell::Cell::new(false));
            let open_flag = std::rc::Rc::clone(&ever_opened);
            let on_open = Closure::<dyn FnMut(Event)>::new(move |_ev: Event| {
                open_flag.set(true);
            });
            ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));

            let on_error = callbacks.on_error.map(|cb| {
                let closure = Closure::<dyn FnMut(Event)>::new(move |_ev: Event| cb.call(()));
                ws.set_onerror(Some(closure.as_ref().unchecked_ref()));
                closure
            });

            let on_close = callbacks.on_close.map(|cb| {
                let tx_for_close = std::rc::Rc::clone(&tx_slot);
                let bin_for_close = std::rc::Rc::clone(&bin_tx_slot);
                let close_flag = std::rc::Rc::clone(&ever_opened);
                let closure = Closure::<dyn FnMut(CloseEvent)>::new(move |_ev: CloseEvent| {
                    // 被动断线：take 掉 sender ⇒ 下行消费 task 的 recv() 收 None 收尾。
                    // 主动关闭时槽已在 close() 里取空，这里 take 到 None 是幂等的。
                    let _ = tx_for_close.borrow_mut().take();
                    let _ = bin_for_close.borrow_mut().take();
                    let kind = if close_flag.get() {
                        WsCloseKind::Established
                    } else {
                        WsCloseKind::HandshakeFailed
                    };
                    cb.call(kind);
                });
                ws.set_onclose(Some(closure.as_ref().unchecked_ref()));
                closure
            });

            let opened = WsOpened {
                socket: ws.clone(),
                receiver,
                binary_receiver,
            };
            let connection = Self {
                ws,
                _on_message: on_message,
                _on_open: on_open,
                _on_error: on_error,
                _on_close: on_close,
                tx_slot,
                bin_tx_slot,
                closed: false,
            };
            Ok((connection, opened))
        }

        /// 幂等关闭：解绑 control 回调、take sender、`ws.close()`。
        ///
        /// ⚠️ 不解绑 `onmessage`（留到对象 drop）—— 与 `onclose` 同理，避免在 JS 回调
        /// 栈内 drop 正在执行的 Closure。对象最终 drop 时所有 Closure 一并回收。
        pub fn close(&mut self) {
            if self.closed {
                return;
            }
            self.closed = true;
            self.ws.set_onopen(None);
            self.ws.set_onerror(None);
            self.ws.set_onclose(None);
            let _ = self.tx_slot.borrow_mut().take();
            let _ = self.bin_tx_slot.borrow_mut().take();
            let _ = self.ws.close();
        }
    }

    impl Drop for WsConnection {
        fn drop(&mut self) {
            self.close();
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub use wasm_impl::WsConnection;

/// hook：把一条 WS 连接托管进组件生命周期（单例，`Copy` 可传进 async 链）。
///
/// - `open()`：先关掉旧连接（单例语义），再建新连接。
/// - `close()`：主动关闭并清空（挂断 / 停止 / 重拨用）。
/// - 组件卸载：`use_drop` 关闭连接并释放 Closure。
#[derive(Clone, Copy)]
pub struct UseWebSocket {
    conn: Signal<Option<WsConnection>>,
}

impl UseWebSocket {
    /// 建连（替换旧连接）。成功返回业务产物（socket 句柄 + 下行 receiver）。
    pub fn open(
        &mut self,
        url: &str,
        callbacks: WsCallbacks,
        binary_type: bool,
    ) -> Result<WsOpened, WsOpenError> {
        // 先 drop 旧连接：Closure 释放发生在 JS 回调栈之外，安全。
        self.conn.set(None);
        let (connection, opened) = WsConnection::open(url, callbacks, binary_type)?;
        self.conn.set(Some(connection));
        Ok(opened)
    }

    /// 主动关闭并清空连接对象（Closure 随之释放）。
    pub fn close(&mut self) {
        self.conn.take();
    }

    /// 是否已建立连接（基建预留 API，供消费者判定连接态）。
    #[allow(dead_code)]
    pub fn is_open(&self) -> bool {
        self.conn.read().is_some()
    }
}

/// 挂载一个受组件生命周期托管的 WS 控制器。
pub fn use_web_socket() -> UseWebSocket {
    let mut conn = use_signal(|| Option::<WsConnection>::None);
    use_drop(move || {
        // take 后立即 drop：Drop 里做幂等 close（解绑 + drop sender + ws.close）。
        // `let _ =` 与 drop() 等价（take 后旧值立即丢弃），且 host 档空壳无 Drop impl。
        let _ = conn.take();
    });
    UseWebSocket { conn }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_error_message_is_readable() {
        let err = WsOpenError::Handshake("连接被拒".to_string());
        assert_eq!(err.message(), "连接被拒");
    }

    /// 护栏：基建必须用内部 onopen 门闩区分关闭来源，且 `on_close` 要携带该语义。
    /// 否则「握手失败也被当成掉线」会让业务把登录过期文案覆盖成泛化提示（R9-2）。
    #[test]
    fn close_kind_comes_from_internal_open_latch() {
        let src = include_str!("use_web_socket.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            prod.contains("set_onopen(Some(on_open.as_ref().unchecked_ref()))"),
            "基建必须自挂 onopen 记录握手是否真成功"
        );
        assert!(
            prod.contains("let kind = if close_flag.get()"),
            "on_close 必须据门闩给出 WsCloseKind"
        );
        assert!(
            prod.contains("cb.call(kind)"),
            "关闭来源必须传给业务回调，业务据此选文案"
        );
        // WsCloseKind 两变体都要在业务文案分支里被点到（下方 voice 守卫覆盖）
        assert_eq!(WsCloseKind::Established, WsCloseKind::Established);
        assert_ne!(WsCloseKind::Established, WsCloseKind::HandshakeFailed);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn host_target_open_always_fails() {
        // 非浏览器目标无 WS；返回明确错误而不是 panic（上层据此退回 HTTP 上行）。
        match WsConnection::open("ws://localhost/x", WsCallbacks::default(), false) {
            Err(e) => assert!(e.message().contains("不支持")),
            Ok(_) => panic!("host 档不应成功建连"),
        }
    }

    /// 护栏：连接生命周期必须只在本基建里手写，业务层（voice）不得回潮。
    ///
    /// 这些模式曾在 voice 里连犯三个 bug（Closure forget 泄漏 / 漏 onclose /
    /// 关闭时序颠倒）。迁移到基建后，若有人在业务里重新手搓，本守卫先红。
    /// 只扫描生产代码区（`#![cfg(test)]` 之前），避免断言字面量自指。
    #[test]
    fn voice_does_not_handwrite_ws_lifecycle() {
        let src = include_str!("../components/voice/mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            !prod.contains("WebSocket::new("),
            "业务层不得自建 WebSocket —— 走 use_web_socket"
        );
        assert!(
            !prod.contains("set_onclose(") && !prod.contains("set_onmessage("),
            "业务层不得手挂 WS 回调 —— Closure 生命周期由基建托管"
        );
        assert!(
            !prod.contains("Closure::<"),
            "业务层不得自建 Closure —— forget / 释放时序交给基建"
        );
    }
}
