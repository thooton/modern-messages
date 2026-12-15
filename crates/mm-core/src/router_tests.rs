use super::*;
use crate::media::MediaStore;
use tokio::sync::broadcast;
use tokio::time::{timeout, Duration};

struct TestSink {
    connects: broadcast::Sender<String>,
    replies: mpsc::UnboundedSender<AppBody>,
}

#[async_trait::async_trait]
impl MessageSink for TestSink {
    async fn deliver(&self, _client_id: &str, body: Vec<u8>) -> anyhow::Result<()> {
        self.replies.send(AppBody::decode(&body)?).unwrap();
        Ok(())
    }

    async fn deliver_all(&self, _body: Vec<u8>) -> anyhow::Result<()> {
        unreachable!()
    }

    async fn deliver_connected(&self, _body: Vec<u8>) {
        unreachable!()
    }

    fn subscribe_connects(&self) -> broadcast::Receiver<String> {
        self.connects.subscribe()
    }

    fn connected_client_ids(&self) -> Vec<String> {
        Vec::new()
    }

    fn media(&self) -> &Arc<MediaStore> {
        unreachable!()
    }
}

#[tokio::test]
async fn unavailable_rcs_replies_without_forwarding_to_apple() {
    let (replies, mut responses) = mpsc::unbounded_channel();
    let (connects, _) = broadcast::channel(1);
    let hub = Arc::new(TestSink { connects, replies });
    let (incoming, rx) = mpsc::channel(1);
    let (apple, mut apple_rx) = mpsc::channel(1);
    let router = tokio::spawn(run_router(hub, Some(apple), None, rx));
    let submit = |body: AppBody| {
        let incoming = &incoming;
        async move {
            incoming
                .send(IncomingClientMsg {
                    client_id: "test".into(),
                    seq: 0,
                    body: body.encode().unwrap(),
                })
                .await
                .unwrap();
        }
    };

    for body in [AppBody::RcsStatusReq, AppBody::RcsCreds { json: "{}".into() }] {
        submit(body).await;
        assert!(matches!(timeout(Duration::from_secs(1), responses.recv()).await.unwrap(),
            Some(AppBody::RcsStatus { connected: false, state: crate::body::REG_STATE_FAILED, .. })));
    }
    for body in [
        AppBody::SendMessage {
            client_msg_id: "send".into(),
            participants: vec![],
            sender_guid: Some(RCS_1TO1_GUID.into()),
            text: "test".into(),
            attachments: vec![],
        },
        AppBody::SendReaction {
            client_msg_id: "reaction".into(),
            participants: vec![],
            sender_guid: None,
            target_id: "rcs:target".into(),
            reaction: 0,
            emoji: None,
            enable: true,
            target_text: String::new(),
        },
        AppBody::SendEdit {
            client_msg_id: "edit".into(),
            participants: vec![],
            sender_guid: None,
            target_id: "rcs:target".into(),
            part: 0,
            text: "edit".into(),
        },
        AppBody::SendUnsend {
            client_msg_id: "unsend".into(),
            participants: vec![],
            sender_guid: None,
            target_id: "rcs:target".into(),
            parts: 1,
        },
    ] {
        submit(body).await;
        assert!(matches!(timeout(Duration::from_secs(1), responses.recv()).await.unwrap(),
            Some(AppBody::SendResult { ok: false, error: Some(_), .. })));
    }
    assert!(matches!(apple_rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    // The same socket must still work for Apple.
    submit(AppBody::GetHandles).await;
    let forwarded = timeout(Duration::from_secs(1), apple_rx.recv()).await.unwrap().unwrap();
    assert!(matches!(AppBody::decode(&forwarded.body).unwrap(), AppBody::GetHandles));
    drop(incoming);
    router.await.unwrap();
}
