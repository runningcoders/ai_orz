//! 启动恢复单测（窄数据源注入，不依赖全局单例）

use super::*;
use crate::models::message::MessagePo;
use crate::pkg::RequestContext;
use common::error::{Error, Result};
use std::collections::VecDeque;
use std::sync::Mutex;

#[derive(Clone, Copy)]
enum Outcome {
    Redelivered,
    AlreadyQueued,
    NotPending,
    Failed,
}

struct FakeSource {
    pending: Vec<Message>,
    outcomes: Mutex<VecDeque<Outcome>>,
    republished: Mutex<Vec<String>>,
    list_args: Mutex<Option<(i64, usize)>>,
}

impl FakeSource {
    fn new(pending: Vec<Message>, outcomes: Vec<Outcome>) -> Self {
        Self {
            pending,
            outcomes: Mutex::new(outcomes.into()),
            republished: Mutex::new(Vec::new()),
            list_args: Mutex::new(None),
        }
    }
}

fn message(id: &str) -> Message {
    Message::from_po(MessagePo {
        id: id.to_string(),
        to_id: "agent-1".to_string(),
        ..Default::default()
    })
}

#[async_trait]
impl PendingMessageSource for FakeSource {
    async fn list_pending(
        &self,
        _ctx: RequestContext,
        cutoff: i64,
        limit: usize,
    ) -> Result<Vec<Message>> {
        *self.list_args.lock().unwrap() = Some((cutoff, limit));
        Ok(self.pending.clone())
    }

    async fn republish(&self, _ctx: RequestContext, message_id: &str) -> Result<RepublishOutcome> {
        self.republished
            .lock()
            .unwrap()
            .push(message_id.to_string());
        match self
            .outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Outcome::Redelivered)
        {
            Outcome::Redelivered => Ok(RepublishOutcome::Redelivered),
            Outcome::AlreadyQueued => Ok(RepublishOutcome::AlreadyQueued),
            Outcome::NotPending => Ok(RepublishOutcome::NotPending),
            Outcome::Failed => Err(Error::internal("重投失败")),
        }
    }
}

#[tokio::test]
async fn recovery_republishes_pending_messages_and_tallies_outcomes() {
    let source = FakeSource::new(
        vec![message("m1"), message("m2"), message("m3"), message("m4")],
        vec![
            Outcome::Redelivered,
            Outcome::AlreadyQueued,
            Outcome::NotPending,
            Outcome::Failed,
        ],
    );
    crate::pkg::storage::test_support::init_for_test().await;
    let ctx = RequestContext::new_system();

    let report = recover_from(&source, &ctx, 1234, 50).await.unwrap();

    assert_eq!(
        report,
        RecoveryReport {
            scanned: 4,
            redelivered: 1,
            already_queued: 1,
            skipped: 1,
            failed: 1,
        }
    );
    assert_eq!(*source.list_args.lock().unwrap(), Some((1234, 50)));
    assert_eq!(
        source.republished.lock().unwrap().as_slice(),
        &[
            "m1".to_string(),
            "m2".to_string(),
            "m3".to_string(),
            "m4".to_string()
        ]
    );
}

#[tokio::test]
async fn recovery_with_no_pending_messages_reports_zeroes() {
    let source = FakeSource::new(Vec::new(), Vec::new());
    crate::pkg::storage::test_support::init_for_test().await;
    let ctx = RequestContext::new_system();

    let report = recover_from(&source, &ctx, 0, SCAN_LIMIT).await.unwrap();

    assert_eq!(report, RecoveryReport::default());
    assert!(source.republished.lock().unwrap().is_empty());
}
