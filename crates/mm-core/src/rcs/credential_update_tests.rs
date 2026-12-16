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

#[tokio::test]
async fn phone_registration_fields_import_and_newer_bridge_token_wins() {
    let (handle, mut reload, dir, payload) = fixture();
    let mut incoming: serde_json::Value = serde_json::from_str(&payload).unwrap();
    incoming["phone_auth_token_b64"] = "b2xkLXRva2Vu".into();
    incoming["phone_token_expires_ms"] = (now_epoch_ms() + 100_000).into();
    incoming["reg_id"] = "reg-uuid-1".into();
    incoming["pub_key_b64"] = "cHVi".into();
    incoming["priv_key_b64"] = "cHJpdg==".into();
    incoming["phone_key_type"] = 1.into();
    incoming["phone_server_registration_id_b64"] = "c2VydmVy".into();
    incoming["phone_registration_properties_b64"] = "cHJvcHM=".into();
    handle.update_credentials(&incoming.to_string()).await.unwrap();
    let _ = reload.try_recv();
    let imported = RcsCredentials::load(&dir).unwrap().unwrap();
    assert_eq!(imported.phone_auth_token_b64.as_deref(), Some("b2xkLXRva2Vu"));
    assert_eq!(imported.phone_key_type, 1);
    assert_eq!(imported.priv_key_b64.as_deref(), Some("cHJpdg=="));
    assert_eq!(
        imported.phone_registration_properties_b64.as_deref(),
        Some("cHJvcHM=")
    );

    // Simulate the bridge refreshing the phone token, then a slow phone replay with the old one.
    let bridge_expiry = now_epoch_ms() + 9_000_000;
    let mut on_disk = imported.clone();
    on_disk.phone_auth_token_b64 = Some("bmV3ZXItdG9rZW4=".into());
    on_disk.phone_token_expires_ms = bridge_expiry;
    on_disk.save(&dir).unwrap();
    *handle.creds.write().await = Some(on_disk);
    let mut stale = incoming;
    stale["phone_token_expires_ms"] = (now_epoch_ms() + 50_000).into();
    handle.update_credentials(&stale.to_string()).await.unwrap();
    let after = RcsCredentials::load(&dir).unwrap().unwrap();
    assert_eq!(after.phone_auth_token_b64.as_deref(), Some("bmV3ZXItdG9rZW4="));
    assert_eq!(after.phone_token_expires_ms, bridge_expiry);
    assert_eq!(after.priv_key_b64.as_deref(), Some("cHJpdg=="));

    // A later phone config renewal with a new provisioned token still must not roll back a
    // bridge-refreshed phone token and its identity keys.
    let mut renewal = stale.clone();
    renewal["prov_auth_token_b64"] = "bmV3LXByb3YtdG9rZW4=".into();
    renewal["phone_auth_token_b64"] = "b2xkZXItdG9rZW4=".into();
    renewal["phone_token_expires_ms"] = (now_epoch_ms() + 40_000).into();
    renewal["pub_key_b64"] = "b2xkLXB1Yg==".into();
    renewal["priv_key_b64"] = "b2xkLXByaXY=".into();
    handle.update_credentials(&renewal.to_string()).await.unwrap();
    let renewed = RcsCredentials::load(&dir).unwrap().unwrap();
    assert_eq!(renewed.prov_auth_token_b64, "bmV3LXByb3YtdG9rZW4=");
    assert_eq!(renewed.phone_auth_token_b64.as_deref(), Some("bmV3ZXItdG9rZW4="));
    assert_eq!(renewed.phone_token_expires_ms, bridge_expiry);
    assert_eq!(renewed.pub_key_b64.as_deref(), Some("cHVi"));
    assert_eq!(renewed.priv_key_b64.as_deref(), Some("cHJpdg=="));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn phone_registration_survives_config_replay_but_not_token_change() {
    let (handle, mut reload, dir, payload) = fixture();
    handle.update_credentials(&payload).await.unwrap();
    let _ = reload.try_recv();
    let creds = RcsCredentials::load(&dir).unwrap().unwrap();
    handle
        .set_status_for(Some(&creds), true, REG_STATE_OK, "Connected")
        .await;
    handle
        .creds
        .write()
        .await
        .as_mut()
        .unwrap()
        .phone_auth_token_b64 = Some("cGhvbmU=".into());
    handle
        .creds
        .write()
        .await
        .as_mut()
        .unwrap()
        .phone_token_expires_ms = now_epoch_ms() + 7_000_000;
    let registered = handle.creds.read().await.clone().unwrap();
    registered.save(&dir).unwrap();

    // A telemetry/reconnect replay of the same provisioned config must not wipe the
    // bridge's short-lived registration token or restart the stream.
    let status = handle.update_credentials(&payload).await.unwrap();
    assert!(status.connected);
    assert_eq!(reload.try_recv(), Err(mpsc::error::TryRecvError::Empty));
    let stored = RcsCredentials::load(&dir).unwrap().unwrap();
    assert_eq!(stored.phone_auth_token_b64.as_deref(), Some("cGhvbmU="));
    assert_eq!(stored.phone_token_expires_ms, registered.phone_token_expires_ms);

    // A later provisioning renewal for the same line must keep the bridge-refreshed phone
    // registration (its Curve25519 keys and server state stay valid across ACS token grants).
    let mut renewed: serde_json::Value = serde_json::from_str(&payload).unwrap();
    renewed["prov_auth_token_b64"] = "bmV3".into();
    handle.update_credentials(&renewed.to_string()).await.unwrap();
    let stored = RcsCredentials::load(&dir).unwrap().unwrap();
    assert_eq!(stored.prov_auth_token_b64, "bmV3");
    assert_eq!(stored.phone_auth_token_b64.as_deref(), Some("cGhvbmU="));
    assert_eq!(stored.phone_token_expires_ms, registered.phone_token_expires_ms);

    // A newer phone-supplied registration token still replaces it (fresh setup on the phone).
    let mut fresh: serde_json::Value = serde_json::from_str(&payload).unwrap();
    fresh["prov_auth_token_b64"] = "bmV3".into();
    fresh["phone_auth_token_b64"] = "ZnJlc2g=".into();
    fresh["phone_token_expires_ms"] = (registered.phone_token_expires_ms + 1_000).into();
    handle.update_credentials(&fresh.to_string()).await.unwrap();
    let stored = RcsCredentials::load(&dir).unwrap().unwrap();
    assert_eq!(stored.phone_auth_token_b64.as_deref(), Some("ZnJlc2g="));
    assert_eq!(
        stored.phone_token_expires_ms,
        registered.phone_token_expires_ms + 1_000
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn rejected_phone_token_is_cleared_without_touching_provisioned_token() {
    let (handle, mut reload, dir, payload) = fixture();
    handle.update_credentials(&payload).await.unwrap();
    let _ = reload.try_recv();
    let mut creds = handle.creds.read().await.clone().unwrap();
    creds.phone_auth_token_b64 = Some("b2xk".into());
    creds.phone_token_expires_ms = now_epoch_ms() + 60_000;
    creds.pub_key_b64 = Some("b2xkLXB1Yg==".into());
    creds.priv_key_b64 = Some("b2xkLXByaXY=".into());
    creds.phone_key_type = 1;
    creds.save(&dir).unwrap();
    *handle.creds.write().await = Some(creds.clone());

    let updated = handle.invalidate_phone_token(&creds).await.unwrap();
    assert!(updated.phone_auth_token_b64.is_none());
    assert_eq!(updated.phone_token_expires_ms, 0);
    assert_eq!(updated.prov_auth_token_b64, creds.prov_auth_token_b64);
    assert_eq!(RcsCredentials::load(&dir).unwrap(), Some(updated.clone()));
    assert_eq!(updated.phone_token_rejected_b64.as_deref(), Some("b2xk"));
    assert!(handle.invalidate_phone_token(&creds).await.is_none());

    // A slow/stale phone replay of the rejected token (with its old keys) must stay inactive,
    // while a fresh registration token from a new setup is accepted.
    let mut stale: serde_json::Value = serde_json::from_str(&payload).unwrap();
    stale["phone_auth_token_b64"] = "b2xk".into();
    stale["phone_token_expires_ms"] = (now_epoch_ms() + 50_000).into();
    stale["pub_key_b64"] = "b2xkLXB1Yg==".into();
    stale["priv_key_b64"] = "b2xkLXByaXY=".into();
    stale["phone_key_type"] = 1.into();
    handle.update_credentials(&stale.to_string()).await.unwrap();
    let stored = RcsCredentials::load(&dir).unwrap().unwrap();
    assert!(stored.phone_auth_token_b64.is_none());
    assert_eq!(stored.phone_token_expires_ms, 0);
    assert_eq!(stored.phone_token_rejected_b64.as_deref(), Some("b2xk"));
    assert_eq!(stored.pub_key_b64.as_deref(), Some("b2xkLXB1Yg=="));

    let mut fresh = stale.clone();
    fresh["phone_auth_token_b64"] = "ZnJlc2g=".into();
    fresh["phone_token_expires_ms"] = (now_epoch_ms() + 80_000).into();
    handle.update_credentials(&fresh.to_string()).await.unwrap();
    let stored = RcsCredentials::load(&dir).unwrap().unwrap();
    assert_eq!(stored.phone_auth_token_b64.as_deref(), Some("ZnJlc2g="));
    assert_eq!(stored.phone_token_rejected_b64, None);

    *handle.creds.write().await = Some(creds.clone());
    creds.save(&dir).unwrap();
    let _ = reload.try_recv();
    handle
        .set_status_for(Some(&creds), true, REG_STATE_OK, "Connected")
        .await;
    handle
        .handle_send_error(&creds, "RPC failed: NEEDS_TACHYGRAM_REGISTER", Some("+15550100002"))
        .await;
    assert_eq!(reload.try_recv(), Ok(()));
    let status = handle.status().await;
    assert!(!status.connected);
    assert_eq!(status.state, REG_STATE_NEEDS_PHONE);
    let stored = RcsCredentials::load(&dir).unwrap().unwrap();
    assert!(stored.phone_auth_token_b64.is_none());
    assert_eq!(stored.prov_auth_token_b64, creds.prov_auth_token_b64);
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
fn inconclusive_target_lookup_is_not_reported_as_unregistered() {
    let mut map = HashMap::new();
    map.insert(
        "tel:+15550001".to_string(),
        PeerCap { registered: true, updated_ms: 10, ..PeerCap::default() },
    );
    map.insert(
        "tel:+15550002".to_string(),
        PeerCap { registered: false, updated_ms: 11, ..PeerCap::default() },
    );
    let to_query = vec![
        ("tel:+15550001".to_string(), "tel:+15550001".to_string()),
        ("tel:+15550002".to_string(), "tel:+15550002".to_string()),
        ("tel:+15550003".to_string(), "tel:+15550003".to_string()),
    ];
    let (reg, unreg, updates) = classify_target_results(&to_query, &map);
    assert_eq!(reg, vec!["tel:+15550001"]);
    assert_eq!(unreg, vec!["tel:+15550002"]);
    assert_eq!(updates.len(), 2);
    assert!(updates.iter().all(|(target, _)| target != "tel:+15550003"));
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
