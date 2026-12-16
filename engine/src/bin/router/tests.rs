use super::*;
#[test]
fn stable_payload_replays_existing_unicode_booking() {
    let value = json!({"text":"सोना 🪙","edited":false,"id":"a"});
    assert_eq!(
        ascii_json(&value),
        r#"{"edited":false,"id":"a","text":"\u0938\u094b\u0928\u093e \ud83e\ude99"}"#
    );
}
#[test]
fn acknowledge_only_matching_committed_platforms() {
    let outcome = json!({"status":"demo_booked","kind":"PREMIUM","party":"NORTHSTAR","peti":2,"signed_premium":-100});
    let mut rows =
        ["Orca", "OpenBot", "Rakazo"].map(|name| (name.to_string(), Some(outcome.to_string()), 1));
    assert_eq!(
        response(&rows).unwrap(),
        "say:NORTHSTAR ki 2 peti -100 pe book ho gayi. MCX pending hai."
    );
    rows[1].2 = 0;
    assert_eq!(response(&rows).unwrap(), "pending");
    rows[1].1 = Some(json!({"status":"ignored"}).to_string());
    assert_eq!(response(&rows).unwrap(), "review");
    rows[1].1 = None;
    assert_eq!(response(&rows).unwrap(), "pending");
}
#[test]
fn owner_policy_requires_approval_and_replays_once() -> Result<()> {
    let dir = std::env::temp_dir().join(format!(
        "bullion-router-controls-{}-{}",
        std::process::id(),
        millis()
    ));
    fs::create_dir(&dir)?;
    fs::write(
        dir.join("booking-owner.json"),
        r#"{"group":"group","owner":"12345@lid"}"#,
    )?;
    let mut event = json!({"id":"wa-group-1","sender":"other","text":"require customer name"});
    assert!(
        controls::manage(&dir, &event)?
            .unwrap()
            .contains("Only the booking owner")
    );
    event["sender"] = json!("12345:96@s.whatsapp.net");
    assert!(
        controls::manage(&dir, &event)?
            .unwrap()
            .contains("Only the booking owner")
    );
    event["sender"] = json!("12345:96@lid");
    let proposal = controls::manage(&dir, &event)?.unwrap();
    assert!(proposal.contains("Proposed change"));
    assert_eq!(controls::manage(&dir, &event)?, Some(proposal));
    assert_eq!(
        controls::preference(&dir, &event, "total_balance", "on")?,
        "on"
    );
    event["id"] = json!("wa-group-2");
    event["text"] = json!("yes");
    assert!(
        controls::manage(&dir, &event)?
            .unwrap()
            .contains("Changed.")
    );
    assert_eq!(
        controls::preference(&dir, &event, "total_balance", "on")?,
        "off"
    );
    event["id"] = json!("wa-group-3");
    event["text"] = json!("please use separate lines format");
    assert!(
        controls::manage(&dir, &event)?
            .unwrap()
            .contains("lines format")
    );
    assert_eq!(
        controls::format_reply(&dir, &event, "say:Booked. Two pending.".into())?,
        "say:Booked.\nTwo pending."
    );
    fs::remove_file(dir.join("booking-owner.json"))?;
    fs::remove_file(dir.join("booking-controls.db"))?;
    fs::remove_dir(dir)?;
    Ok(())
}

#[test]
fn specialist_trial_is_enabled_only_for_an_approved_case_and_owner() -> Result<()> {
    let dir =
        std::env::temp_dir().join(format!("bullion-role-{}-{}", std::process::id(), millis()));
    let root = dir.join("runtime");
    fs::create_dir_all(&root)?;
    let mut event = json!({
        "id":"wa-test-group-1","chat_jid":"test-group","sender":"owner@lid",
        "text":"Role trial: CASE demo","document_context":{"status":"matched"}
    });
    assert!(controls::role_trial(&root, &event)?.is_none());
    let owner_file = root.join("booking-owner.json");
    let trial_file = root.join("role-trial.json");
    fs::write(&owner_file, r#"{"group":"test-group","owner":"owner@lid"}"#)?;
    fs::write(&trial_file, r#"{"cases":["CASE"]}"#)?;
    for (key, wrong) in [
        ("sender", json!("another@lid")),
        ("chat_jid", json!("another-group")),
        ("edited", json!(true)),
        ("text", json!("Role trial: OTHER demo")),
    ] {
        let original = event[key].clone();
        event[key] = wrong;
        assert!(controls::role_trial(&root, &event)?.is_none());
        event[key] = original;
    }
    let queue_folder = dir.join("training/sequential");
    let request_folder = queue_folder.join(hash("wa-test-group-1"));
    let request = request_folder.join("role-request.json");
    for _ in 0..2 {
        let result = controls::role_trial(&root, &event)?.unwrap();
        assert_eq!(result["group_response"], "trial");
        let stored: Value = serde_json::from_slice(&fs::read(&request)?)?;
        assert_eq!(stored["case"], "CASE");
        assert_eq!(stored["document_context"]["status"], "matched");
        assert!(stored.get("sender").is_none());
    }
    for file in [owner_file, trial_file, request] {
        fs::remove_file(file)?;
    }
    for folder in [
        request_folder,
        queue_folder,
        dir.join("training"),
        root,
        dir,
    ] {
        fs::remove_dir(folder)?;
    }
    Ok(())
}

#[test]
fn captionless_pdf_queues_the_file_role_without_bookings() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bullion-pdf-{}-{}", std::process::id(), millis()));
    let root = dir.join("runtime");
    fs::create_dir_all(&root)?;
    let owner = root.join("booking-owner.json");
    let service = root.join("role-service.json");
    fs::write(&owner, r#"{"group":"test-group","owner":"owner@lid"}"#)?;
    fs::write(
        &service,
        r#"{"files":{"Orca":"processor"},"booking":{"Orca":"booker"},"delivery":{"Orca":"delivery"}}"#,
    )?;
    let mut event = json!({
        "id":"wa-test-group-1","chat_jid":"test-group","sender":"owner@lid",
        "text":"PDF attachment","media":false,
        "document_context":{"status":"matched","pages":[{"page":1,"text":"packing list"}]}
    });
    assert!(controls::role_request(&root, &event)?.is_none());
    event["media"] = json!(true);
    assert_eq!(
        controls::role_request(&root, &event)?.unwrap()["group_response"],
        "trial"
    );
    let key = hash("wa-test-group-1");
    let inbox = root.join("role-inbox");
    let file = inbox.join(format!("{key}.json"));
    let job: Value = serde_json::from_slice(&fs::read(&file)?)?;
    assert_eq!(job["role"], "files");
    assert_eq!(job["targets"]["Orca"], "processor");
    assert_eq!(job["booking"]["Orca"], "booker");
    assert_eq!(job["delivery"]["Orca"], "delivery");
    assert!(!root.join("delivery.sqlite").exists());
    let outbox = dir.join("training/sequential");
    let pending = outbox.join(key);
    for file in [
        owner,
        service,
        file,
        pending.join("OpenBot.withdrawn"),
        pending.join("Rakazo.withdrawn"),
    ] {
        fs::remove_file(file)?;
    }
    for folder in [pending, outbox, dir.join("training"), inbox, root, dir] {
        fs::remove_dir(folder)?;
    }
    Ok(())
}
