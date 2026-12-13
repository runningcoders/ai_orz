//! WS 服务端会话循环（pkg 通用组件）
//!
//! 与 client 侧对称：心跳、读循环、优雅关闭由 pkg 承载；帧语义由
//! `WsServerHandler` 实现方全权解释。服务端被动接受连接，**无 supervisor
//! 重连**（断开即结束，对端负责重拨）；握手鉴权在 upgrade 前由调用方完成。
//!
//! 用法：
//! ```ignore
//! // axum upgrade handler 内（鉴权后）：
//! ws::server::serve(socket, Arc::new(MyHandler)).await;
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::ws::{Message as AxumMessage, WebSocket};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::Mutex;

use common::error::{Result, err};

use super::FrameTx;

/// 心跳间隔（与 client 一致，低于常见企业代理 60s idle timeout）
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);

/// 单帧处置动作（与 client 侧同义）
pub use super::FrameAction;

/// WS 服务端会话处理器：帧语义由实现方全权解释
#[async_trait]
pub trait WsServerHandler: Send + Sync {
    /// 组件名（日志标识）
    fn name(&self) -> &str;

    /// 连接建立后回调（注册出站句柄用）
    async fn on_connected(&self, _tx: Arc<dyn FrameTx>) {}

    /// 处理一帧文本。返回 `FrameAction::Reconnect` 表示应关闭本连接
    /// （服务端无重连语义，等同 close；由对端决定是否重拨）。
    async fn on_frame(&self, text: String, tx: Arc<dyn FrameTx>) -> FrameAction;

    /// 处理一帧二进制。默认实现**留痕不静默**：打一条 warn（字节数 + 前 16 字节
    /// hex 魔数）后继续，不 panic、不断连。
    ///
    /// # 为什么默认实现必须留痕而不是空转
    ///
    /// 这是后续二分「帧没到」与「帧到了但会话没接」的**唯一**观测量。静默丢弃会让
    /// 两种完全不同的故障在日志里同形，排障时无法收敛。
    ///
    /// 需要二进制语义的实现方（语音通话等）覆盖本方法即可。返回 `Err` 只表示
    /// 「这一帧没被接住」——连接层照常继续（见 `serve` 的分派），
    /// 断连与否不由本方法决定。
    async fn on_binary(&self, bytes: Vec<u8>, _tx: Arc<dyn FrameTx>) -> Result<()> {
        log_warn!(
            "{} ws server binary frame ignored by default handler (bytes={} magic16={})",
            self.name(),
            bytes.len(),
            crate::pkg::provider::audio::magic16_hex(&bytes)
        );
        Ok(())
    }

    /// 连接关闭后回调（注销会话用）
    async fn on_closed(&self) {}
}

/// 运行一次服务端会话直到连接关闭
///
/// 调用方在 axum upgrade handler 内完成握手鉴权后调用；
/// 本函数阻塞至连接结束（读循环内不做业务——`on_frame` 实现方自行
/// 入队/异步消费）。
pub async fn serve(socket: WebSocket, handler: Arc<dyn WsServerHandler>) {
    let name = handler.name().to_string();
    let (write, mut read) = socket.split();
    let write = Arc::new(Mutex::new(write));

    let tx: Arc<dyn FrameTx> = Arc::new(ServerFrameTx {
        write: write.clone(),
        closed: AtomicBool::new(false),
    });
    handler.on_connected(tx.clone()).await;

    // 心跳任务：协议级 Ping（应用层心跳语义在信封里，不需要自定义帧）
    let heartbeat_write = write.clone();
    let heartbeat_handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
        loop {
            ticker.tick().await;
            let mut w = heartbeat_write.lock().await;
            if let Err(e) = w.send(AxumMessage::Ping(Vec::new().into())).await {
                log_warn!("ws server heartbeat send failed: {}", e);
                break;
            }
        }
    });

    // 接收循环
    loop {
        match read.next().await {
            Some(Ok(msg)) => match msg {
                AxumMessage::Text(text) => {
                    if handler.on_frame(text.to_string(), tx.clone()).await
                        == FrameAction::Reconnect
                    {
                        log_info!("{} ws server handler requested close", name);
                        break;
                    }
                }
                AxumMessage::Close(_) => {
                    log_info!("{} ws server received close frame", name);
                    break;
                }
                // 二进制帧：交给 handler 解释。错误只落日志、**不断连**
                // （红线：不得因为收到 Binary 而 panic / 断连）。默认实现已在
                // `on_binary` 内留痕，这里不再重复打字节数。
                AxumMessage::Binary(bytes) => {
                    if let Err(e) = handler.on_binary(bytes.to_vec(), tx.clone()).await {
                        log_warn!(
                            "{} ws server on_binary failed (connection kept): {}",
                            name,
                            e
                        );
                    }
                }
                // 协议级控制帧：Pong 由底层自动应答，本层显式忽略。
                // 不再压进通配——通配会让将来 axum 新增变体时静默漏帧。
                AxumMessage::Ping(_) | AxumMessage::Pong(_) => {}
            },
            Some(Err(e)) => {
                log_error!("{} ws server recv error: {}", name, e);
                break;
            }
            None => {
                log_info!("{} ws server stream closed", name);
                break;
            }
        }
    }

    let _ = tx.close().await;
    heartbeat_handle.abort();
    let _ = heartbeat_handle.await;
    handler.on_closed().await;
    log_info!("{} ws server session exited", name);
}

/// server 端帧发送句柄（内部包 axum 写端）
struct ServerFrameTx {
    write: Arc<Mutex<futures_util::stream::SplitSink<WebSocket, AxumMessage>>>,
    closed: AtomicBool,
}

#[async_trait]
impl FrameTx for ServerFrameTx {
    async fn send_text(&self, text: String) -> Result<()> {
        let mut w = self.write.lock().await;
        w.send(AxumMessage::Text(text.into()))
            .await
            .map_err(|e| err!(ThirdPartyError, "ws server send error: {}", e))
    }

    async fn send_binary(&self, bytes: &[u8]) -> Result<()> {
        let mut w = self.write.lock().await;
        w.send(AxumMessage::Binary(bytes.to_vec().into()))
            .await
            .map_err(|e| err!(ThirdPartyError, "ws server send binary error: {}", e))
    }

    async fn close(&self) -> Result<()> {
        self.closed.store(true, Ordering::SeqCst);
        let mut w = self.write.lock().await;
        let _ = w.close().await;
        Ok(())
    }

    fn is_alive(&self) -> bool {
        !self.closed.load(Ordering::SeqCst)
    }
}
