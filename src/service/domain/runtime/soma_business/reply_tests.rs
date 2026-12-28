use super::*;
use crate::models::message::Message;
use crate::service::domain::runtime::soma_business::test_support::{message, test_ctx};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};

type SentLog = Arc<Mutex<Vec<(String, String)>>>;

struct Sender {
    sent: SentLog,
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
}

fn effector() -> (ReplyEffector, SentLog) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    (
        ReplyEffector::new(Arc::new(Sender { sent: sent.clone() })),
        sent,
    )
}

#[tokio::test]
async fn reply_delegates_trimmed_content_to_sender() {
    let ctx = test_ctx().await;
    let run = SomaRun::new("agent-1", "awaken", ctx);
    let (effector, sent) = effector();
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
}

#[tokio::test]
async fn reply_discards_empty_and_no_reply_sentinel() {
    let ctx = test_ctx().await;
    let run = SomaRun::new("agent-1", "awaken", ctx);
    let (effector, sent) = effector();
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
}
