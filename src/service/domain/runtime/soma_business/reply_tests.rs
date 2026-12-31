use super::*;
use crate::models::message::Message;
use crate::service::domain::runtime::soma_business::test_support::{message, test_ctx};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};

type SentLog = Arc<Mutex<Vec<(String, String)>>>;
type ProducedLog = Arc<Mutex<Vec<(String, String)>>>;
type SettledLog = Arc<Mutex<Vec<String>>>;

struct Sender {
    sent: SentLog,
    produced: ProducedLog,
    settled: SettledLog,
}

#[async_trait]
impl ReplySender for Sender {
    async fn send(
        &self,
        _run: &SomaRun,
        to: &Message,
        content: &str,
        produced: &[crate::models::produced_resource::ProducedResource],
    ) -> Result<()> {
        self.sent
            .lock()
            .unwrap()
            .push((to.id().to_string(), content.to_string()));
        for p in produced {
            self.produced
                .lock()
                .unwrap()
                .push((p.scheme.to_string(), p.id.clone()));
        }
        Ok(())
    }

    async fn after_reply(&self, _run: &SomaRun, to: &Message) -> Result<()> {
        self.settled.lock().unwrap().push(to.id().to_string());
        Ok(())
    }
}

fn effector_with_produced() -> (ReplyEffector, SentLog, ProducedLog, SettledLog) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let produced = Arc::new(Mutex::new(Vec::new()));
    let settled = Arc::new(Mutex::new(Vec::new()));
    (
        ReplyEffector::new(Arc::new(Sender {
            sent: sent.clone(),
            produced: produced.clone(),
            settled: settled.clone(),
        })),
        sent,
        produced,
        settled,
    )
}

fn effector() -> (ReplyEffector, SentLog, SettledLog) {
    let (effector, sent, _produced, settled) = effector_with_produced();
    (effector, sent, settled)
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
                produced: Vec::new(),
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
                    produced: Vec::new(),
                },
            )
            .await
            .expect("哨兵过滤不应失败");
    }
    assert!(sent.lock().unwrap().is_empty());
    // 抑制发送不等于本轮未完成：收尾钩子对每种被抑制形态都触发
    assert_eq!(settled.lock().unwrap().len(), 5);
}

/// Reply 动作的 produced 原样交给 ReplySender（回填在 sender 里做，效应器不截留）
#[tokio::test]
async fn reply_forwards_produced_resources_to_sender() {
    let ctx = test_ctx().await;
    let run = SomaRun::new("agent-1", "awaken", ctx);
    let (effector, sent, produced_log, _settled) = effector_with_produced();
    let produced = vec![crate::models::produced_resource::ProducedResource {
        scheme: "artifact",
        id: "art_1".into(),
        name: "报告".into(),
    }];
    effector
        .execute(
            &run,
            OrganismAction::Reply {
                to: Arc::new(message("m1")),
                content: "见附件".to_string(),
                produced,
            },
        )
        .await
        .expect("答复投递不应失败");
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert_eq!(
        produced_log.lock().unwrap().as_slice(),
        &[("artifact".to_string(), "art_1".to_string())],
        "produced 应原样交给 sender 做回填"
    );
}

/// 反例：NO_REPLY 哨兵判定在前 —— 即使带 produced 也不进 sender（正文回填不发生）
#[tokio::test]
async fn no_reply_sentinel_never_reaches_sender_even_with_produced() {
    let ctx = test_ctx().await;
    let run = SomaRun::new("agent-1", "awaken", ctx);
    let (effector, sent, settled) = effector();
    effector
        .execute(
            &run,
            OrganismAction::Reply {
                to: Arc::new(message("m1")),
                content: "NO_REPLY".to_string(),
                produced: vec![crate::models::produced_resource::ProducedResource {
                    scheme: "attachment",
                    id: "att_1".into(),
                    name: "图.png".into(),
                }],
            },
        )
        .await
        .expect("哨兵过滤不应失败");
    assert!(sent.lock().unwrap().is_empty(), "哨兵不得回填/投递");
    assert_eq!(settled.lock().unwrap().len(), 1);
}
