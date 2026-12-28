use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "backupduck-access-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        )))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn access_hold_preserves_pending_preparation_and_user_intent_across_restart() {
    let root = Temp::new();
    let host = SenderHost::open(&root.0).unwrap();
    host.maintenance
        .lock()
        .unwrap()
        .register_preparation(&maintenance::PreparationRegistration {
            receiver_id: "pixel".into(),
            request_id: "request".into(),
            source: "photo".into(),
            revision: Some("1".into()),
            repeat: false,
            captured_at_ms: Some(1),
            error: None,
        })
        .unwrap();
    assert_eq!(
        host.pending_sources("pixel").unwrap()["preparations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    host.set_access(true, Some(0)).unwrap();
    let state = host.execution_status().unwrap();
    assert_eq!(state["paused"], false);
    assert_eq!(state["access_allowed"], true);
    assert_eq!(state["access_valid_until"], 0);
    assert_eq!(state["execution_blocked"], true);
    assert_eq!(host.pending_sources("pixel").unwrap()["count"], 1);
    assert_eq!(
        host.pending_sources("pixel").unwrap()["preparations"],
        json!([])
    );
    assert_eq!(
        host.source_preparations(Some("pixel"), true, 5).unwrap(),
        json!([])
    );
    assert_eq!(
        host.source_preparations(Some("pixel"), false, 5)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    drop(host);
    let host = SenderHost::open(&root.0).unwrap();
    assert_eq!(host.execution_status().unwrap(), state);
    host.pause(true).unwrap();
    host.set_access(true, None).unwrap();
    assert_eq!(host.execution_status().unwrap()["execution_blocked"], true);
    assert_eq!(
        host.pending_sources("pixel").unwrap()["preparations"],
        json!([])
    );
    host.pause(false).unwrap();
    assert_eq!(
        host.pending_sources("pixel").unwrap()["preparations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn original_preparation_refills_after_receipt_and_respects_the_receiver_window() {
    let root = Temp::new();
    let host = SenderHost::open(&root.0).unwrap();
    {
        let m = host.maintenance.lock().unwrap();
        for receiver in ["pixel", "other"] {
            for i in 0..10 {
                m.register_preparation(&maintenance::PreparationRegistration {
                    receiver_id: receiver.into(),
                    request_id: format!("request-{i}"),
                    source: format!("photo-{i}"),
                    revision: Some("rev".into()),
                    repeat: i == 9,
                    captured_at_ms: Some(i),
                    error: None,
                })
                .unwrap();
            }
        }
    }
    let page = host.next_export("pixel").unwrap();
    assert_eq!(page["preparations"].as_array().unwrap().len(), 1);
    assert_eq!(page["preparations"][0]["request_id"], "request-9");
    assert_eq!(page["preparations"][0]["repeat"], true);
    assert_eq!(page["preparations"][0]["revision"], "rev");
    host.pause(true).unwrap();
    assert_eq!(
        host.next_export("pixel").unwrap()["preparations"],
        json!([])
    );
    host.pause(false).unwrap();
    host.set_bundle_upload("pixel", true).unwrap();
    host.set_concurrent_uploads(2).unwrap();
    let path = root.0.join("photo.jpg");
    fs::write(&path, b"temporary").unwrap();
    for i in 0..4 {
        assert_eq!(host.next_export("pixel").unwrap()["count"], 10);
        assert!(!host.next_export("pixel").unwrap()["preparations"]
            .as_array()
            .unwrap()
            .is_empty());
        let (asset, sources) = manifest(
            format!("prepared-{i}"),
            "1".into(),
            AssetKind::Photo,
            BTreeMap::new(),
            vec![ExportedResource {
                role: ResourceRole::Photo,
                filename: "photo.jpg".into(),
                media_type: "image/jpeg".into(),
                path: path.clone(),
            }],
        )
        .unwrap();
        host.enqueue("pixel", asset, sources).unwrap();
    }
    let job = host
        .sender
        .lock()
        .unwrap()
        .claim_native("pixel", now())
        .unwrap()
        .unwrap();
    assert_eq!(
        host.next_export("pixel").unwrap()["preparations"],
        json!([])
    );
    assert_eq!(host.next_export("pixel").unwrap()["count"], 10);
    assert_eq!(
        host.next_export("other").unwrap()["preparations"][0]["source"],
        "photo-9"
    );
    let receipt = AssetStatus {
        asset_id: job.asset.id().unwrap(),
        receipt: ReceiptState::Received,
        processing: ProcessingState::Pending,
        processing_error: None,
        resources: job
            .asset
            .resources
            .iter()
            .map(|r| ResourceStatus {
                sha256: r.sha256.clone(),
                offset: r.size,
                complete: true,
            })
            .collect(),
    };
    host.sender
        .lock()
        .unwrap()
        .acknowledge(&job.attempt(), &receipt)
        .unwrap();
    assert_eq!(
        host.next_export("pixel").unwrap()["preparations"][0]["source"],
        "photo-9"
    );
    host.set_access(false, None).unwrap();
    assert_eq!(
        host.next_export("pixel").unwrap()["preparations"],
        json!([])
    );
}

#[test]
fn low_space_sends_only_a_manifest_and_preserves_preparations() {
    let root = Temp::new();
    let host = SenderHost::open(&root.0).unwrap();
    let file = root.0.join("photo.jpg");
    fs::write(&file, vec![42; 1 << 20]).unwrap();
    let (mut asset, sources) = manifest(
        "first".into(),
        "1".into(),
        AssetKind::Photo,
        BTreeMap::new(),
        vec![ExportedResource {
            role: ResourceRole::Photo,
            filename: "photo.jpg".into(),
            media_type: "image/jpeg".into(),
            path: file.clone(),
        }],
    )
    .unwrap();
    host.set_bundle_upload("pixel", true).unwrap();
    for i in 0..5 {
        asset.source_id = format!("asset-{i}");
        host.enqueue("pixel", asset.clone(), sources.clone())
            .unwrap();
    }
    host.maintenance
        .lock()
        .unwrap()
        .register_preparation(&maintenance::PreparationRegistration {
            receiver_id: "pixel".into(),
            request_id: "later".into(),
            source: "later".into(),
            revision: Some("1".into()),
            repeat: false,
            captured_at_ms: Some(1),
            error: None,
        })
        .unwrap();
    {
        let mut s = host.sender.lock().unwrap();
        let rejected = s.claim_native("pixel", 0).unwrap().unwrap();
        s.fail(&rejected.attempt(), Failure::LowSpace, now() - 61)
            .unwrap();
    }
    // Even an unavailable original must not be opened to test admission.
    fs::remove_file(file).unwrap();
    let request = host.prepare_native("pixel").unwrap().unwrap();
    assert_eq!(request.transfer_mode, "space_probe");
    assert_eq!(request.path, "/v2/assets");
    let bytes = fs::read(&request.body_file).unwrap();
    assert!(bytes.len() < 1024);
    serde_json::from_slice::<Asset>(&bytes).unwrap();
    assert!(host.prepare_native("pixel").unwrap().is_none());
    host.bind_native(&request.attempt, "probe").unwrap();
    let job = host
        .finish_native(
            &request.attempt,
            "probe",
            507,
            r#"{"code":"low_space"}"#,
            None,
            false,
        )
        .unwrap();
    assert_eq!(job.error_code.as_deref(), Some("low_space"));
    assert_eq!(
        host.next_export("pixel").unwrap()["preparations"],
        json!([])
    );
    assert!(host.prepare_native("pixel").unwrap().is_none());
    let pending = host.pending_sources("pixel").unwrap();
    assert_eq!(pending["count"], 1);
    assert_eq!(pending["preparations"], json!([]));
    assert_eq!(
        host.source_preparations(Some("pixel"), true, 5).unwrap(),
        json!([])
    );
    assert_eq!(
        host.source_preparations(Some("pixel"), false, 5)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn native_access_hold_preserves_late_receipt_and_blocks_subsequent_requests() {
    let root = Temp::new();
    let host = SenderHost::open(&root.0).unwrap();
    let file = root.0.join("photo.jpg");
    fs::write(&file, b"synthetic original").unwrap();
    let (asset, sources) = manifest(
        "photo".into(),
        "1".into(),
        AssetKind::Photo,
        BTreeMap::new(),
        vec![ExportedResource {
            role: ResourceRole::Photo,
            filename: "photo.jpg".into(),
            media_type: "image/jpeg".into(),
            path: file,
        }],
    )
    .unwrap();
    host.set_access(false, None).unwrap();
    assert!(matches!(
        host.enqueue_prepared_with_gate("pixel", asset.clone(), sources.clone(), None, true),
        Err(Error::Cancelled)
    ));
    assert!(host.list(0).unwrap().is_empty());
    host.set_access(true, None).unwrap();
    let job = host.enqueue("pixel", asset, sources).unwrap();
    let request = host.prepare_native("pixel").unwrap().unwrap();
    host.set_access(false, None).unwrap();
    assert!(host.bind_native(&request.attempt, "before-hold").is_err());
    host.abandon_native(&request.attempt).unwrap();
    assert!(host.prepare_native("pixel").unwrap().is_none());
    host.set_access(true, None).unwrap();
    let request = host.prepare_native("pixel").unwrap().unwrap();
    host.bind_native(&request.attempt, "late-receipt").unwrap();
    host.set_access(false, None).unwrap();
    let status = AssetStatus {
        asset_id: job.asset.id().unwrap(),
        receipt: ReceiptState::Received,
        processing: ProcessingState::Pending,
        processing_error: None,
        resources: job
            .asset
            .resources
            .iter()
            .map(|r| ResourceStatus {
                sha256: r.sha256.clone(),
                offset: r.size,
                complete: true,
            })
            .collect(),
    };
    let completed = host
        .finish_native(
            &request.attempt,
            "late-receipt",
            200,
            &serde_json::to_string(&status).unwrap(),
            None,
            false,
        )
        .unwrap();
    assert_eq!(completed.state, backupduck_sender::JobState::Received);
    assert_eq!(completed.confirmed_bytes, 18);
    assert!(host.prepare_native("pixel").unwrap().is_none());
    assert_eq!(host.execution_status().unwrap()["paused"], false);
}

#[test]
fn access_command_uses_optional_unix_seconds_and_rejects_invalid_deadline() {
    let command: Command = serde_json::from_value(
        json!({"op":"set_sender_access", "allowed":true, "valid_until":1234}),
    )
    .unwrap();
    assert!(matches!(
        command,
        Command::SetSenderAccess {
            allowed: true,
            valid_until: Some(1234)
        }
    ));
    let unrestricted: Command =
        serde_json::from_value(json!({"op":"set_sender_access", "allowed":true})).unwrap();
    assert!(matches!(
        unrestricted,
        Command::SetSenderAccess {
            allowed: true,
            valid_until: None
        }
    ));
    let root = Temp::new();
    let host = SenderHost::open(&root.0).unwrap();
    host.set_access(false, Some(1234)).unwrap();
    assert!(host.set_access(true, Some(-1)).is_err());
    let status = host.execution_status().unwrap();
    assert_eq!(status["access_allowed"], false);
    assert_eq!(status["access_valid_until"], 1234);
}
