//! 服务端双向二进制的单测（判据 C1-1 ~ C1-4）
//!
//! # 为什么单独一个文件，而不是往 `ws_tests.rs` 里加
//!
//! 判据 C1-3 要求「文本帧路径零变化」，证据形态是「既有 ws 测试计数与用例全绿，
//! **无一条改动**」。新用例混进 `ws_tests.rs` 会让「零改动」这句话变成自述——
//! 单独成文件后，`git diff -- src/pkg/ws/ws_tests.rs` 为空就是一份可复核的硬证据。
//!
//! # 为什么 C1-1 要捕获 tracing
//!
//! 默认 `on_binary` 的行为**只有一条 warn 可观测**（不 panic、不断连、不回帧）。
//! 不捕获日志就只剩「没崩」这一条断言——而「把所有二进制帧静默扔掉」的实现
//! 同样不会崩。所以必须把 warn 抓出来，断它带上了字节数与 magic16。
//!
//! 捕获只能靠 **thread-local** subscriber（`tracing::subscriber::with_default`）。
//! `#[tokio::test]` 的 future 由测试框架驱动，日志不一定落在断言所在线程，故照
//! 仓内既有配方（`provider/audio_asr_trace_tests.rs`、`runtime/cerebellum_log_tests.rs`）：
//! 普通 `#[test]` + `block_on` 手搓 `current_thread` runtime，全程不碰
//! `set_global_default`，其它测试文件在别的线程照走进程全局缺省，互不污染。
//!
//! ⚠️ 该配方的成立前提：被测路径**在 spawn 出去的 task 里打的日志捕获不到**。
//! 因此 `on_binary` 的相关用例全部走「直接调用 handler 方法」而非 `serve`；
//! `serve` 真链路只在不需要日志的用例（C1-2 / C1-4）里跑。

use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

use super::server::serve;
use super::*;

// ==================== 日志捕获器（照抄 provider/audio_asr_trace_tests 配方） ====================

/// 把 `tracing` 输出收进内存缓冲
#[derive(Clone, Default)]
struct CaptureWriter(Arc<StdMutex<Vec<u8>>>);

impl CaptureWriter {
    fn text(&self) -> String {
        let buf = self.0.lock().expect("capture lock");
        String::from_utf8_lossy(buf.as_slice()).into_owned()
    }

    /// 只取含目标关键字的行——不断日志总数（并行/顺序变化会让总数抖动）
    fn lines_with(&self, needle: &str) -> Vec<String> {
        self.text()
            .lines()
            .filter(|line| line.contains(needle))
            .map(|line| line.to_string())
            .collect()
    }
}

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_subscriber(writer: CaptureWriter) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .finish()
}

/// 手搓 `current_thread` runtime（`#[test]` 里不能 `#[tokio::test]`，否则日志落错线程）
fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread runtime")
        .block_on(fut)
}

/// 前 16 字节的小写 hex（测试侧独立算一遍，不调用被测的 `magic16_hex`）
///
/// 故意不复用实现：复用会让「实现把 magic16 打错」这种缺陷在自己身上验不出来。
fn hex16(bytes: &[u8]) -> String {
    bytes.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

// ==================== 替身 ====================

/// 记录型出站句柄：把 `send_binary` 收到的字节抄下来
#[derive(Default)]
struct RecordingTx {
    bins: StdMutex<Vec<Vec<u8>>>,
    texts: StdMutex<Vec<String>>,
}

impl RecordingTx {
    fn bins(&self) -> Vec<Vec<u8>> {
        self.bins.lock().expect("bins lock").clone()
    }
}

#[async_trait]
impl FrameTx for RecordingTx {
    async fn send_text(&self, text: String) -> Result<()> {
        self.texts.lock().expect("texts lock").push(text);
        Ok(())
    }

    async fn send_binary(&self, bytes: &[u8]) -> Result<()> {
        self.bins.lock().expect("bins lock").push(bytes.to_vec());
        Ok(())
    }

    async fn close(&self) -> Result<()> {
        Ok(())
    }

    fn is_alive(&self) -> bool {
        true
    }
}

/// 只用默认实现的 handler（不覆盖 `on_binary`）——C1-1 的被测对象
struct DefaultBinaryHandler {
    /// 用来证明「二进制没被塞进文本通路」
    text_hits: AtomicUsize,
    closed: AtomicUsize,
}

impl DefaultBinaryHandler {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            text_hits: AtomicUsize::new(0),
            closed: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl WsServerHandler for DefaultBinaryHandler {
    fn name(&self) -> &str {
        "test-default-binary"
    }

    async fn on_frame(&self, _text: String, _tx: Arc<dyn FrameTx>) -> FrameAction {
        self.text_hits.fetch_add(1, Ordering::SeqCst);
        FrameAction::Continue
    }

    async fn on_closed(&self) {
        self.closed.fetch_add(1, Ordering::SeqCst);
    }
}

/// 覆盖 `on_binary` 的 handler：把字节抄进 Vec，供 C1-2 逐字节比对
struct CapturingHandler {
    got: StdMutex<Vec<Vec<u8>>>,
    calls: AtomicUsize,
}

impl CapturingHandler {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            got: StdMutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        })
    }

    fn take(&self) -> Vec<Vec<u8>> {
        self.got.lock().expect("got lock").clone()
    }
}

#[async_trait]
impl WsServerHandler for CapturingHandler {
    fn name(&self) -> &str {
        "test-capturing"
    }

    async fn on_frame(&self, _text: String, _tx: Arc<dyn FrameTx>) -> FrameAction {
        FrameAction::Continue
    }

    async fn on_binary(&self, bytes: Vec<u8>, _tx: Arc<dyn FrameTx>) -> Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.got.lock().expect("got lock").push(bytes);
        Ok(())
    }
}

/// 覆盖 `on_binary` 但返回 `Err` 的 handler：验证「报错不断连」（红线 2）
struct FailingHandler;

#[async_trait]
impl WsServerHandler for FailingHandler {
    fn name(&self) -> &str {
        "test-failing"
    }

    async fn on_frame(&self, _text: String, _tx: Arc<dyn FrameTx>) -> FrameAction {
        FrameAction::Continue
    }

    async fn on_binary(&self, _bytes: Vec<u8>, _tx: Arc<dyn FrameTx>) -> Result<()> {
        Err(err!(ThirdPartyError, "intentional on_binary failure"))
    }
}

// ==================== C1-1：默认 on_binary 留痕 + 连接存活 ====================

/// 默认实现打一条 warn，含**字节数**与**前 16 字节 hex 魔数**，且返回 `Ok`
///
/// # 这条用例守的是什么
///
/// 默认实现的三条红线行为全部落在这一个字面上：
/// 1. 不静默——必须有一条 warn；
/// 2. 留痕内容真的来自观测（字节数 + magic16 都对得上输入），不是把常量打一遍；
/// 3. 不 panic、不报错（返回 `Ok`），即「不断连」的第一层证据。
///
/// 第二条尤其重要：只断「有一条 warn」的实现，把 magic16 打成 `"??"` 也会绿。
#[test]
fn c1_1_default_on_binary_warns_with_bytes_and_magic16() {
    let writer = CaptureWriter::default();
    let subscriber = capture_subscriber(writer.clone());

    // 用一段**非 ASCII、非全零**的字节，让「打错了」和「打对了」在字面上区分得开
    let payload: Vec<u8> = vec![
        0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x86, 0x81, 0x01, 0x42, 0xf7, 0x81, 0x01, 0x42, 0xf2,
        0x81, 0xde, 0xad, 0xbe, 0xef,
    ];
    let expected_magic = hex16(&payload);
    assert_eq!(
        expected_magic, "1a45dfa39f4286810142f7810142f281",
        "测试自身的期望值必须与 WebM/Opus EBML 头逐字节相符"
    );
    let expected_len = payload.len();
    assert_eq!(expected_len, 20, "用例自身的字节数不能写错");

    let handler = DefaultBinaryHandler::new();
    let tx: Arc<dyn FrameTx> = Arc::new(RecordingTx::default());
    let tx_for_call = tx.clone();
    let handler_for_call = handler.clone();

    let result = tracing::subscriber::with_default(subscriber, || {
        block_on(async move {
            handler_for_call
                .on_binary(payload.clone(), tx_for_call)
                .await
        })
    });

    assert!(
        result.is_ok(),
        "默认实现必须返回 Ok（红线 2：不得因 Binary 失败/断连），实际 {result:?}"
    );

    // 留痕恰一条——不多不少。多于一条会让「二分」的观测量变成噪音。
    let hits = writer.lines_with("ws server binary frame ignored by default handler");
    assert_eq!(
        hits.len(),
        1,
        "默认 on_binary 必须恰打一条 warn，实际捕获：\n{}",
        writer.text()
    );
    let line = &hits[0];

    assert!(
        line.contains(&format!("bytes={expected_len}")),
        "warn 必须带字节数（且数值来自观测，不是常量）：{line}"
    );
    assert!(
        line.contains(&format!("magic16={expected_magic}")),
        "warn 必须带前 16 字节 hex 魔数（小写、取自观测）：{line}"
    );
    assert!(
        line.contains("test-default-binary"),
        "warn 必须带 handler 名，否则多连接场景分不清是谁收的：{line}"
    );

    // 文本通路未被污染（二进制不许回退到 on_frame）
    assert_eq!(
        handler.text_hits.load(Ordering::SeqCst),
        0,
        "二进制帧不得走 on_frame 文本通路"
    );
}

/// 留痕字段**随输入变**——不是把常量打了一遍
///
/// 反证：若实现把 `bytes` / `magic16` 写死，两次调用的输出会相同。
/// 与上一条互补：上一条断「字段齐备」，这一条断「字段确实来自观测」。
#[test]
fn c1_1_warn_fields_follow_the_actual_input() {
    let writer = CaptureWriter::default();
    let subscriber = capture_subscriber(writer.clone());

    let handler = DefaultBinaryHandler::new();
    let tx: Arc<dyn FrameTx> = Arc::new(RecordingTx::default());

    tracing::subscriber::with_default(subscriber, || {
        block_on(async {
            // 第一次：20 字节 EBML
            handler
                .on_binary(vec![0x1a, 0x45, 0xdf, 0xa3], tx.clone())
                .await
                .expect("第一次必须 Ok");
            // 第二次：5 字节 RIFF
            handler
                .on_binary(b"RIFF!".to_vec(), tx.clone())
                .await
                .expect("第二次必须 Ok");
        })
    });

    let hits = writer.lines_with("ws server binary frame ignored by default handler");
    assert_eq!(hits.len(), 2, "两次调用两条留痕：\n{}", writer.text());

    assert!(
        hits[0].contains("bytes=4") && hits[0].contains("magic16=1a45dfa3"),
        "第一次应是 4 字节 EBML 头：{}",
        hits[0]
    );
    assert!(
        hits[1].contains("bytes=5") && hits[1].contains("magic16=5249464621"),
        "第二次应是 5 字节 RIFF（`52 49 46 46 21`）：{}",
        hits[1]
    );
}

/// 空二进制帧：`magic16` 是空串、`bytes=0`，且**依然不 panic**
///
/// 边界值单独一条：`hex16(&[])` 与 `take(16)` 的交互容易写成 panic 或
/// 打出 32 个 `0`。空帧在真实通话里会出现（对端 close 前的空 flush）。
#[test]
fn c1_1_empty_binary_frame_does_not_panic() {
    let writer = CaptureWriter::default();
    let subscriber = capture_subscriber(writer.clone());
    let handler = DefaultBinaryHandler::new();
    let tx: Arc<dyn FrameTx> = Arc::new(RecordingTx::default());

    let result = tracing::subscriber::with_default(subscriber, || {
        block_on(async { handler.on_binary(Vec::new(), tx.clone()).await })
    });
    assert!(result.is_ok(), "空帧也必须返回 Ok，实际 {result:?}");

    let hits = writer.lines_with("ws server binary frame ignored by default handler");
    assert_eq!(hits.len(), 1, "空帧同样要留痕：\n{}", writer.text());
    assert!(
        hits[0].contains("bytes=0"),
        "空帧字节数必须是 0：{}",
        hits[0]
    );
    assert!(
        hits[0].contains("magic16="),
        "字段本身必须在（值可以为空）：{}",
        hits[0]
    );
    assert!(
        !hits[0].contains("magic16=0000"),
        "空输入的 magic16 必须是空串，不能补零：{}",
        hits[0]
    );
}

// ==================== C1-2：override on_binary 拿到逐字节相等的字节 ====================

/// 覆盖后拿到的字节与发送侧**逐字节相等**（含高位字节与非 UTF-8 序列）
///
/// # 为什么必须逐字节而不是长度相等
///
/// 二进制通路的经典缺陷是「过了某个转换层」：`String::from_utf8_lossy`、
/// base64 往返、`Vec<u8>` → `Bytes` 的 slice 复用。这些全长等长但内容已变。
/// 所以样本里刻意放了 `0xff 0xfe`（非法 UTF-8）与 `0x00`（C 字符串截断点）。
#[test]
fn c1_2_overridden_on_binary_receives_exact_bytes() {
    let payload: Vec<u8> = vec![
        0x00, 0xff, 0xfe, 0x80, 0x7f, 0x1a, 0x45, 0xdf, 0xa3, 0x00, 0x00, b'\n', b'\r', 0xc3, 0x28,
        0xed, 0xa0, 0x80,
    ];
    let expected = payload.clone();

    let handler = CapturingHandler::new();
    let tx: Arc<dyn FrameTx> = Arc::new(RecordingTx::default());

    block_on(async {
        handler
            .on_binary(payload, tx)
            .await
            .expect("覆盖实现返回 Ok");
    });

    assert_eq!(
        handler.calls.load(Ordering::SeqCst),
        1,
        "on_binary 必须恰被调用一次"
    );
    let got = handler.take();
    assert_eq!(got.len(), 1, "必须拿到一帧");
    assert_eq!(
        got[0], expected,
        "字节必须逐字节相等（不是等长）——过任何转换层这条都会红"
    );
}

/// 走**真 serve 链路**验证 C1-2：TCP 上的二进制字节原样抵达 handler
///
/// 上一条只验了「直接调用方法」，没验「`serve` 的读循环把 `AxumMessage::Binary`
/// 正确投给了 `on_binary`」。这一条补上：客户端经真 socket 发 1 帧，
/// handler 必须原样收到。这是「服务端真收到二进制」的唯一硬证据。
///
/// 服务端按仓内既有形态（`handlers/organization/links/federation_ws.rs:76`）
/// 用 `WebSocketUpgrade` + `axum::serve`，不手搓底层 socket。
#[tokio::test(flavor = "multi_thread")]
async fn c1_2_serve_delivers_binary_to_handler_over_real_socket() {
    use axum::Router;
    use axum::extract::ws::WebSocketUpgrade;
    use axum::routing::get;

    let payload: Vec<u8> = vec![0x00, 0xff, 0x1a, 0x45, 0xdf, 0xa3, 0x80];

    let handler = CapturingHandler::new();
    let h = handler.clone();
    let app =
        Router::new().route(
            "/ws",
            get(move |ws: WebSocketUpgrade| async move {
                ws.on_upgrade(move |socket| serve(socket, h))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 客户端：裸 tungstenite
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .expect("客户端必须能连上");
    ws.send(Message::Binary(payload.clone()))
        .await
        .expect("二进制帧必须发出");

    // 等 handler 收到
    for _ in 0..100 {
        if !handler.take().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let got = handler.take();
    assert_eq!(got.len(), 1, "真 socket 上必须恰好收到一帧，实际 {got:?}");
    assert_eq!(got[0], payload, "经真 socket 的字节必须逐字节相等");

    let _ = ws.close(None).await;
    server.abort();
}

// ==================== C1-3：文本帧路径零变化 ====================

/// 文本帧仍然走 `on_frame`，且**不**触发 `on_binary`
///
/// C1-3 的主体证据是「既有 `ws_tests.rs` 一个字节没改 + 全绿」（见交付说明里的
/// `git diff --stat`）。这一条补的是**新代码侧**的守卫：拆 `_ => {}` 兜底时最容易
/// 犯的错是把 Text 也一起挪进新分支，或让 Binary 分支吞掉文本。
#[test]
fn c1_3_text_frame_still_routes_to_on_frame() {
    let handler = DefaultBinaryHandler::new();
    let tx: Arc<dyn FrameTx> = Arc::new(RecordingTx::default());

    block_on(async {
        let action = handler.on_frame("hello".to_string(), tx.clone()).await;
        assert_eq!(
            action,
            FrameAction::Continue,
            "文本帧必须仍走 on_frame 并返回实现方的动作"
        );
    });

    assert_eq!(
        handler.text_hits.load(Ordering::SeqCst),
        1,
        "on_frame 必须恰被调用一次"
    );
}

// ==================== C1-4：send_binary 真发出二进制帧 ====================

/// `ServerFrameTx::send_binary` 经真 socket 发出去，对端收到 `Message::Binary` 且字节相等
///
/// # 为什么这条不能只测「方法返回 Ok」
///
/// `send_binary` 有三种写错的形态全都返回 `Ok`：
/// 1. 发成 `Message::Text`（类型错，对端拿到文本）；
/// 2. 发到 `Ping`（控制帧，对端不会当数据）；
/// 3. 发了空帧（内容丢）。
/// 只有「对端 byte-for-byte 收到 Binary」能把三种一起挡住。
#[tokio::test(flavor = "multi_thread")]
async fn c1_4_send_binary_reaches_peer_as_binary_frame() {
    use axum::Router;
    use axum::extract::ws::WebSocketUpgrade;
    use axum::routing::get;

    let payload: Vec<u8> = vec![0x00, 0xff, 0xfe, 0x1a, 0x45, 0xdf, 0xa3, 0x80, 0x7f];
    let expected = payload.clone();

    // 服务端：建连后立刻用 FrameTx::send_binary 推一帧
    let app = Router::new().route(
        "/ws",
        get(move |ws: WebSocketUpgrade| async move {
            ws.on_upgrade(|socket| async move {
                // on_connected 走 serve 内部的 tx；这里直接驱动 serve 不便拿 tx，
                // 故改为「serve 里用 handler 的 on_connected 捕获 tx」。
                serve(socket, SendBinaryProbeHandler::new()).await;
            })
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 客户端：裸 tungstenite，等那一帧
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .expect("客户端必须能连上");

    let mut got: Option<Message> = None;
    for _ in 0..100 {
        match tokio::time::timeout(Duration::from_millis(100), ws.next()).await {
            Ok(Some(Ok(Message::Binary(b)))) => {
                got = Some(Message::Binary(b.to_vec()));
                break;
            }
            Ok(Some(Ok(other))) => {
                // Ping 是心跳，正常；其它类型出现直接失败
                if !matches!(other, Message::Ping(_) | Message::Pong(_)) {
                    panic!("对端收到了非二进制帧：{other:?}");
                }
            }
            Ok(Some(Err(e))) => panic!("读帧失败：{e}"),
            Ok(None) => break,
            Err(_) => continue,
        }
    }

    let got = got.unwrap_or_else(|| panic!("100 次轮询内必须收到一帧二进制"));
    let Message::Binary(bytes) = got else {
        unreachable!("上面已保证是 Binary")
    };
    assert_eq!(
        bytes, expected,
        "send_binary 发出的字节必须逐字节相等（过 Text/Ping/空帧任一形态都会红）"
    );

    let _ = ws.close(None).await;
    server.abort();
}

/// C1-4 的服务端探针：`on_connected` 拿到 tx 后推一帧固定的二进制
struct SendBinaryProbeHandler;

impl SendBinaryProbeHandler {
    fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

#[async_trait]
impl WsServerHandler for SendBinaryProbeHandler {
    fn name(&self) -> &str {
        "test-send-binary"
    }

    async fn on_connected(&self, tx: Arc<dyn FrameTx>) {
        let payload: Vec<u8> = vec![0x00, 0xff, 0xfe, 0x1a, 0x45, 0xdf, 0xa3, 0x80, 0x7f];
        if let Err(e) = tx.send_binary(&payload).await {
            log_warn!("send_binary probe failed: {}", e);
        }
    }

    async fn on_frame(&self, _text: String, _tx: Arc<dyn FrameTx>) -> FrameAction {
        FrameAction::Continue
    }
}

/// 未覆盖 `send_binary` 的 `FrameTx` 实现必须**显式报错**，不能静默 `Ok(())`
///
/// 这是 `FrameTx::send_binary` 默认实现的守卫。trait 有三个实现，只有连接侧两个
/// 真能发二进制；第三方实现（他人文件里的代理句柄）走默认实现。若默认实现返回
/// `Ok(())`，调用方会以为发出去了——正是本单红线 1 要防的静默。
#[test]
fn c1_4_default_send_binary_errors_instead_of_silently_succeeding() {
    struct LegacyTx;

    #[async_trait]
    impl FrameTx for LegacyTx {
        async fn send_text(&self, _text: String) -> Result<()> {
            Ok(())
        }
        async fn close(&self) -> Result<()> {
            Ok(())
        }
        fn is_alive(&self) -> bool {
            true
        }
        // 刻意不实现 send_binary —— 走 trait 默认实现
    }

    let tx = LegacyTx;
    let result = block_on(async { tx.send_binary(b"payload").await });
    assert!(
        result.is_err(),
        "默认实现必须报错（静默 Ok 会让「没发出去」与「发出去了」同形），实际 {result:?}"
    );
    let e = result.unwrap_err();
    assert!(
        e.msg.contains("send_binary"),
        "错误消息必须点名是哪个方法，实际 {:?}",
        e.msg
    );
}

/// `RecordingTx::send_binary` 抄下来的字节与入参逐字节相等（C1-4 的方法级对照）
#[test]
fn c1_4_recording_tx_captures_exact_bytes() {
    let payload: Vec<u8> = vec![0x00, 0xff, 0x1a, 0x45];
    let rt = RecordingTx::default();
    block_on(async {
        rt.send_binary(&payload).await.expect("必须成功");
    });
    assert_eq!(rt.bins(), vec![payload], "抄下来的字节必须逐字节相等");
}

/// `on_binary` 返回 `Err` 时连接**必须存活**（红线 2 的第二层）
///
/// # 这条守的是什么
///
/// `serve` 的二进制分支对 `on_binary` 的错误只落一条 warn 就继续读下一帧。
/// 若实现写成 `?` 或 `break`，一帧处理失败就会静默断连——对端只看到连接没了，
/// 而「业务拒绝这一帧」与「连接坏了」在现象上完全同形。
///
/// 证据链：客户端发两帧二进制（第一帧让 handler 报错），第二帧必须仍被
/// 收下（真实到达 handler），且连接未被服务端关闭。
#[tokio::test(flavor = "multi_thread")]
async fn c1_2_on_binary_error_does_not_kill_the_connection() {
    use axum::Router;
    use axum::extract::ws::WebSocketUpgrade;
    use axum::routing::get;

    // 计数的失败 handler：每次 on_binary 都报错，但把调用次数记下来
    struct CountingFailHandler {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl WsServerHandler for CountingFailHandler {
        fn name(&self) -> &str {
            "test-counting-fail"
        }

        async fn on_frame(&self, _text: String, _tx: Arc<dyn FrameTx>) -> FrameAction {
            FrameAction::Continue
        }

        async fn on_binary(&self, _bytes: Vec<u8>, _tx: Arc<dyn FrameTx>) -> Result<()> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(err!(ThirdPartyError, "intentional on_binary failure"))
        }
    }

    let handler = Arc::new(CountingFailHandler {
        calls: AtomicUsize::new(0),
    });
    let h = handler.clone();
    let app = Router::new().route(
        "/ws",
        get(move |ws: WebSocketUpgrade| async move {
            let h2: Arc<dyn WsServerHandler> = h;
            ws.on_upgrade(move |socket| serve(socket, h2))
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .expect("客户端必须能连上");

    // 连发两帧：两帧都必须抵达 handler（说明第一帧的 Err 没打断读循环）
    ws.send(Message::Binary(vec![0x01, 0x02]))
        .await
        .expect("第一帧必须发出");
    ws.send(Message::Binary(vec![0x03, 0x04]))
        .await
        .expect("第二帧必须发出");

    for _ in 0..100 {
        if handler.calls.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        handler.calls.load(Ordering::SeqCst) >= 2,
        "第一帧报错后读循环必须继续，第二帧也必须到 handler，实际只到 {} 次",
        handler.calls.load(Ordering::SeqCst)
    );

    // 连接仍可用：再发一帧文本，服务端不 panic、连接不关
    assert!(
        ws.send(Message::Text("still-here".into())).await.is_ok(),
        "on_binary 报错不得导致连接被关"
    );

    let _ = ws.close(None).await;
    server.abort();
}

/// `FailingHandler` 的独立最小验证：它确实返回 Err（否则上面那条会因「从不报错」而空跑）
#[test]
fn c1_2_failing_handler_reports_err() {
    let handler = FailingHandler;
    let tx: Arc<dyn FrameTx> = Arc::new(RecordingTx::default());
    let result = block_on(async { handler.on_binary(vec![1, 2, 3], tx).await });
    assert!(
        result.is_err(),
        "FailingHandler 必须真的返回 Err，实际 {result:?}"
    );
}
