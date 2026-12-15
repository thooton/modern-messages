use super::*;
use crate::{media::MediaStore, sink::NoopWakeupDriver};

struct TestSink;

#[async_trait::async_trait]
impl MessageSink for TestSink {
    async fn deliver(&self, _client_id: &str, _body: Vec<u8>) -> Result<()> {
        Ok(())
    }
    async fn deliver_all(&self, _body: Vec<u8>) -> Result<()> {
        Ok(())
    }
    async fn deliver_connected(&self, _body: Vec<u8>) {}
    fn subscribe_connects(&self) -> tokio::sync::broadcast::Receiver<String> {
        unreachable!("test does not run a transport")
    }
    fn connected_client_ids(&self) -> Vec<String> {
        Vec::new()
    }
    fn media(&self) -> &Arc<MediaStore> {
        unreachable!("test does not handle attachments")
    }
}

fn fixture() -> (RcsHandle, mpsc::Receiver<()>, PathBuf, String) {
    let dir = std::env::temp_dir().join(format!("mm-rcs-test-{}", uuid::Uuid::new_v4()));
    let cfg = RcsCoreConfig {
        rcs_dir: dir.clone(),
        strip_media_metadata: false,
        sanitize_filenames: false,
        send_delivery_receipts: false,
        power_mode: RcsPowerMode::AlwaysStream,
        wakeup: Arc::new(NoopWakeupDriver),
    };
    let (handle, reload) = RcsHandle::new(&cfg, Arc::new(TestSink)).unwrap();
    let payload = serde_json::json!({
        "msisdn": "+15550100001",
        "tachyon_url": "rcs.example.invalid:443",
        "ft_url": "https://ft.example.invalid",
        "prov_auth_token_b64": "dGVzdA==",
        "valid_until_ms": now_epoch_ms() + 400_000_000,
    })
    .to_string();
    (handle, reload, dir, payload)
}

#[tokio::test]
async fn identical_credential_replay_keeps_connection() {
    let (handle, mut reload, dir, payload) = fixture();
    let status = handle.update_credentials(&payload).await.unwrap();
    assert!(!status.connected);
    assert_eq!(reload.try_recv(), Ok(()));
    let creds = RcsCredentials::load(&dir).unwrap().unwrap();
    handle.set_status_for(Some(&creds), true, REG_STATE_OK, "Connected").await;

    let status = handle.update_credentials(&payload).await.unwrap();
    assert!(status.connected);
    assert_eq!(status.detail, "Connected");
    assert_eq!(reload.try_recv(), Err(mpsc::error::TryRecvError::Empty));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_updates_keep_disk_and_memory_in_sync() {
    let (handle, _reload, dir, payload) = fixture();
    for n in 0..16 {
        let a = handle.clone();
        let b = handle.clone();
        let mut input: serde_json::Value = serde_json::from_str(&payload).unwrap();
        input["last_update_secs"] = n.into();
        let a = tokio::spawn(async move { a.update_credentials(&input.to_string()).await });
        let b = tokio::spawn(async move { b.clear_credentials().await });
        a.await.unwrap().unwrap();
        b.await.unwrap().unwrap();
        let stored = RcsCredentials::load(&dir).unwrap();
        assert!(stored == *handle.creds.read().await);
        let expected_msisdn = stored.as_ref().map_or("", |c| c.msisdn.as_str());
        assert_eq!(handle.status().await.msisdn, expected_msisdn);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn delayed_results_cannot_reconnect_a_disconnected_account() {
    let (handle, _reload, dir, payload) = fixture();
    handle.update_credentials(&payload).await.unwrap();
    let creds = RcsCredentials::load(&dir).unwrap().unwrap();
    handle.clear_credentials().await.unwrap();
    assert!(!handle.set_status_for(Some(&creds), true, REG_STATE_OK, "Connected").await);
    let status = handle.status().await;
    assert!(!status.connected);
    assert_eq!(status.state, REG_STATE_NEEDS_PHONE);
    assert_eq!(status.detail, "Not set up");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn changing_lines_clears_capabilities_but_renewing_the_same_line_keeps_them() {
    let (handle, _reload, dir, payload) = fixture();
    handle.update_credentials(&payload).await.unwrap();
    let peer = "+12025550123";
    let cap = PeerCap::from_online_status(ONLINE_STATUS_ONLINE, now_epoch_ms()).unwrap();
    handle.cap_cache.write().await.insert(peer.into(), cap);

    let mut next: serde_json::Value = serde_json::from_str(&payload).unwrap();
    next["last_update_secs"] = 100.into();
    handle.update_credentials(&next.to_string()).await.unwrap();
    assert!(handle.cap_cache.read().await.contains_key(peer));
    let renewed = handle.creds.read().await.clone().unwrap();
    assert!(handle.get_peer_cap(&renewed, peer).await.registered);

    next["msisdn"] = "+15550100002".into();
    handle.update_credentials(&next.to_string()).await.unwrap();
    assert!(handle.cap_cache.read().await.is_empty());
    assert!(!handle.get_peer_cap(&renewed, peer).await.registered);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn credentials_are_saved_privately_and_failed_saves_clean_up() {
    use std::os::unix::fs::PermissionsExt;

    let (_handle, _reload, dir, payload) = fixture();
    let creds = RcsCredentials::from_json_or_rcs_config(&payload).unwrap();
    creds.save(&dir).unwrap();
    let path = RcsCredentials::file_path(&dir);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let loaded = RcsCredentials::load(&dir).unwrap();
    assert!(loaded.as_ref() == Some(&creds));
    RcsCredentials::delete(&dir).unwrap();
    RcsCredentials::delete(&dir).unwrap();

    std::fs::create_dir(&path).unwrap();
    assert!(creds.save(&dir).is_err());
    let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert_eq!(entries.len(), 1, "a failed write must not leave another credential file");
    assert_eq!(entries.into_iter().next().unwrap().unwrap().path(), path);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn inconclusive_online_status_is_not_a_negative_cache_entry() {
    assert!(PeerCap::from_online_status(0, 5).is_none());
    assert!(PeerCap::from_online_status(999, 5).is_none());
    assert!(PeerCap::from_online_status(ONLINE_STATUS_OFFLINE, 5).unwrap().registered);
    assert!(PeerCap::from_online_status(ONLINE_STATUS_ONLINE, 5).unwrap().registered);
    let negative = PeerCap::from_online_status(ONLINE_STATUS_NOT_RCS, 5).unwrap();
    assert!(!negative.registered);
    assert_eq!(negative.updated_ms, 5);
}
