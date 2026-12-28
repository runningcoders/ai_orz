use super::*;
use crate::models::message::Message;
use crate::service::domain::runtime::soma_business::test_support::{message, test_ctx};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};

type SentLog = Arc<Mutex<Vec<(String, String)>>>;
type SettledLog = Arc<Mutex<Vec<String>>>;

struct Sender {
    sent: SentLog,
    settled: SettledLog,
}

#[async_trait]
impl ReplySender for Sender {
    async fn send(&self, _run: &SomaRun, to: &Message, content: &str) -> Result<()> {
        self.sent
            .lock()
            .unwrap()
            .push((to.id().to_string(), content.to_string()));
        Ok(())
    }

    async fn after_reply(&self, _run: &SomaRun, to: &Message) -> Result<()> {
        self.settled.lock().unwrap().push(to.id().to_string());
        Ok(())
    }
}

fn effector() -> (ReplyEffector, SentLog, SettledLog) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let settled = Arc::new(Mutex::new(Vec::new()));
    (
        ReplyEffector::new(Arc::new(Sender {
            sent: sent.clone(),
            settled: settled.clone(),
        })),
        sent,
        settled,
    )
}

#[tokio::test]
async fn reply_delegates_trimmed_content_to_sender() {
    let ctx = test_ctx().await;
    let run = SomaRun::new("agent-1", "awaken", ctx);
    let (effector, sent, settled) = effector();
    effector
        .execute(
            &run,
            OrganismAction::Reply {
                to: Arc::new(message("m1")),
                content: "  hello  ".to_string(),
            },
        )
        .await
        .expect("答复投递不应失败");
    assert_eq!(
        sent.lock().unwrap().as_slice(),
        &[("m1".to_string(), "hello".to_string())]
    );
    assert_eq!(settled.lock().unwrap().as_slice(), &["m1".to_string()]);
}

#[tokio::test]
async fn reply_discards_empty_and_no_reply_sentinel() {
    let ctx = test_ctx().await;
    let run = SomaRun::new("agent-1", "awaken", ctx);
    let (effector, sent, settled) = effector();
    for content in ["", "   ", "NO_REPLY", " NO_REPLY ", "未回复"] {
        effector
            .execute(
                &run,
                OrganismAction::Reply {
                    to: Arc::new(message("m1")),
                    content: content.to_string(),
                },
            )
            .await
            .expect("哨兵过滤不应失败");
    }
    assert!(sent.lock().unwrap().is_empty());
    // 抑制发送不等于本轮未完成：收尾钩子对每种被抑制形态都触发
    assert_eq!(settled.lock().unwrap().len(), 5);
}
