use super::*;

#[test]
fn mixed_message_sequence_keeps_quoted_receipts_out_of_new_bookings() {
    let trial = Trial::new();
    let d = db(&trial.root()).unwrap();
    let run = "guha-whatsapp-test";
    let receipt = "wa-123@g.us-ORIGINAL";
    let pending = "wa-123@g.us-QUESTION";
    let mut event = json!({"id":"wa-123@g.us-NEXT","chat_jid":"123@g.us","sender":"543@lid"});
    let order = json!({"action":"book","party":"NORTHSTAR","qty":5,"premium":-2990,"fixed":0});
    for (source, raw) in [(receipt, order.clone()),(pending,json!({"action":"ask","reply":"Which premium?"}))] {
        d.execute("insert into native_comparison(run,platform,source,event,raw,finished) values(?,?,?,?,?,'verified')",params![run,"Orca",source,event.to_string(),raw.to_string()]).unwrap();
    }

    for field in ["forwarded", "edited", "quoted"] {
        let mut invalid = event.clone();
        invalid["text"] = json!("Cancel ref ABC123");
        invalid[field] = json!(true);
        let decision = local_decision(&d,"Orca",run,&invalid).unwrap().unwrap();
        assert_eq!(decision["action"], "ask", "{field}");
        assert!(decision["committed_change"].is_null());
    }

    event["text"] = json!("Do not book Northstar 5 peti -2990");
    assert_eq!(fast::guard_model_booking(&d,"Orca",run,&event,order.clone()).unwrap()["action"],"ask");
    event["text"] = json!("Make that five peti");
    event["quoted_id"] = json!(receipt);
    assert_eq!(fast::guard_model_booking(&d,"Orca",run,&event,order.clone()).unwrap()["action"],"ask");
    event["text"] = json!("minus 2990");
    event["quoted_id"] = json!(pending);
    assert_eq!(fast::guard_model_booking(&d,"Orca",run,&event,order.clone()).unwrap()["_resolves"],pending);
    d.execute("insert into native_comparison(run,platform,source,event,raw,finished) values(?,?,?,?,?,'verified')",params![run,"Orca","wa-123@g.us-HANDLED",event.to_string(),json!({"action":"book","_resolves":pending}).to_string()]).unwrap();
    assert_eq!(fast::guard_model_booking(&d,"Orca",run,&event,order).unwrap()["action"],"ask");
}

#[test]
fn split_fix_cannot_replace_the_initial_mcx_rate() {
    let trial = Trial::new();
    let d = db(&trial.root()).unwrap();
    let run = "guha-whatsapp-test";
    let source = "wa-123@g.us-ABC";
    let booking = json!({"id":source,"chat_jid":"123@g.us","sender":"543@lid","text":"Northstar 5 peti -2990"});
    let outcome = json!({"status":"demo_booked","kind":"PARTIAL_MCX","party":"NORTHSTAR","peti":5,"signed_premium":-2990,"fixed_peti":3,"mcx":151200});
    d.execute("insert into native_comparison(run,platform,source,event,finished) values(?,?,?,?,'verified')",params![run,"Orca",source,booking.to_string()]).unwrap();
    d.execute("insert into delivery(platform,payload,outcome,pg) values(?,?,?,1)",params!["Orca",delivery_payload(run,&booking),outcome.to_string()]).unwrap();
    let mut event = json!({"id":"wa-123@g.us-NEXT","chat_jid":"123@g.us","sender":"543@lid","text":"Confirm ref ABC: premium -2990, 3 peti at MCX 151300 and 2 peti at MCX 151400"});
    let rejected = trade_change::decide(&d,"Orca",run,&event).unwrap().unwrap();
    assert_eq!(rejected["action"],"ask");
    assert!(rejected["committed_change"].is_null());
    event["text"] = json!("Confirm ref ABC: premium -2990, 3 peti at MCX 151200 and 2 peti at MCX 151400");
    let accepted = trade_change::decide(&d,"Orca",run,&event).unwrap().unwrap();
    assert_eq!(accepted["committed_change"]["rates_per_peti"],json!([151200,151200,151200,151400,151400]));
}

#[test]
fn quantity_change_and_cancellation_require_the_original_trial_trade() {
    let trial = Trial::new();
    let d = db(&trial.root()).unwrap();
    let run = "guha-whatsapp-test";
    let chat = "123@g.us";
    let source = "wa-123@g.us-3EB0";
    let original = json!({"id":source,"chat_jid":chat,"sender":"543:2@lid","text":"5 peti silver"});
    let outcome = json!({"status":"demo_booked","kind":"GST_DIRECT","party":"NORTHSTAR","peti":5,"gst_inclusive_price":156001});
    d.execute("insert into native_comparison(run,platform,source,event,finished) values(?,?,?,?, 'verified')",
        params![run,"Orca",source,original.to_string()]).unwrap();
    d.execute(
        "insert into delivery(platform,payload,outcome,pg) values(?,?,?,1)",
        params![
            "Orca",
            delivery_payload(run, &original),
            outcome.to_string()
        ],
    )
    .unwrap();
    let mut event = json!({"id":"wa-123@g.us-NEW","chat_jid":chat,"sender":"543:4@lid","quoted_id":source,"text":"Change this from 5 to 4 peti, same rate."});
    let fixed = trade_change::decide(&d, "Orca", run, &event)
        .unwrap()
        .unwrap();
    assert_eq!(fixed["committed_change"]["original_event_id"], source);
    assert_eq!(fixed["committed_change"]["peti"], 4);
    assert_eq!(fixed["committed_change"]["gst_inclusive_price"], 156001);
    event["text"] = json!("Cancel this.");
    assert_eq!(
        trade_change::decide(&d, "Orca", run, &event)
            .unwrap()
            .unwrap()["committed_change"]["status"],
        "trial_void"
    );
    event["sender"] = json!("544@lid");
    assert_eq!(
        trade_change::decide(&d, "Orca", run, &event)
            .unwrap()
            .unwrap()["action"],
        "ask"
    );
}

#[test]
fn quoted_mcx_fixes_the_original_premium_once() {
    let trial = Trial::new();
    let d = db(&trial.root()).unwrap();
    let run = "guha-whatsapp-test";
    let source = "wa-123@g.us-BASE";
    let original = json!({"id":source,"chat_jid":"123@g.us","sender":"543@lid","text":"Northstar premium booking"});
    let outcome = json!({"status":"demo_booked","kind":"PREMIUM","party":"NORTHSTAR","peti":3,"pending_peti":3,"signed_premium":-2700});
    d.execute("insert into native_comparison(run,platform,source,event,finished) values(?,?,?,?, 'verified')",
        params![run,"Orca",source,original.to_string()]).unwrap();
    d.execute(
        "insert into delivery(platform,payload,outcome,pg) values(?,?,?,1)",
        params![
            "Orca",
            delivery_payload(run, &original),
            outcome.to_string()
        ],
    )
    .unwrap();
    let event = json!({"id":"wa-123@g.us-FIX","chat_jid":"123@g.us","sender":"543@lid","quoted_id":source,"text":"MCX ₹1,60,475 pe fix kar do."});
    let fix = trade_change::decide(&d, "Orca", run, &event)
        .unwrap()
        .unwrap()["committed_change"]
        .clone();
    assert_eq!(fix["original_event_id"], source);
    assert_eq!(fix["rates_per_peti"], json!([160475, 160475, 160475]));
    assert_eq!(fix["pending_peti"], 0);
    assert_eq!(fix["signed_premium"], -2700);
    d.execute(
        "insert into delivery(platform,payload,outcome,pg) values(?,?,?,1)",
        params!["Orca", delivery_payload(run, &event), fix.to_string()],
    )
    .unwrap();
    let mut repeat = event.clone();
    repeat["id"] = json!("wa-123@g.us-REPEAT");
    assert_eq!(
        trade_change::decide(&d, "Orca", run, &repeat)
            .unwrap()
            .unwrap()["action"],
        "ask"
    );
}

#[test]
fn retries_reuse_the_partial_fix_already_staged_for_this_platform_and_run() {
    let trial = Trial::new();
    let d = db(&trial.root()).unwrap();
    let event = json!({"id":"wa-chat-fixing","text":"Fix 3 peti at 156001"});
    let payload = delivery_payload("trial-a", &event);
    let outcome = json!({
        "status":"demo_fixed","original_event_id":"wa-chat-trade",
        "peti":5,"fixed_peti":3,"pending_peti":2,
        "rates_per_peti":[156001,156001,156001]
    });
    assert_eq!(
        recorded_outcome(&d, "Orca", &payload, "receipt").unwrap(),
        None
    );
    d.execute(
        "insert into delivery(platform,payload,outcome,native,pg) values(?,?,?,?,1)",
        params!["Orca", payload, outcome.to_string(), "receipt"],
    )
    .unwrap();
    assert_eq!(
        recorded_outcome(&d, "Orca", &payload, "receipt").unwrap(),
        Some(outcome)
    );
    assert!(recorded_outcome(&d, "Orca", &payload, "another-receipt").is_err());
    assert_eq!(
        recorded_outcome(&d, "OpenBot", &payload, "receipt").unwrap(),
        None
    );
    let another_run = delivery_payload("trial-b", &event);
    assert_eq!(
        recorded_outcome(&d, "Orca", &another_run, "receipt").unwrap(),
        None
    );
}

struct Trial(PathBuf);
impl Trial {
    fn new() -> Self {
        let base = env::temp_dir().join(format!(
            "bullion-native-test-{}-{}",
            std::process::id(),
            epoch().as_nanos()
        ));
        fs::create_dir_all(base.join("runtime")).unwrap();
        Self(base)
    }
    fn root(&self) -> PathBuf {
        self.0.join("runtime")
    }
    fn config(&self, name: &str, v: V) {
        fs::write(self.root().join(name), v.to_string()).unwrap();
    }
}
impl Drop for Trial {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn suite_requires_owner_and_previous_platform_receipts() {
    let t = Trial::new();
    let root = t.root();
    let platforms = json!(["Orca", "OpenBot", "Rakazo"]);
    t.config(
        "booking-owner.json",
        json!({"owner":"buyer","group":"group"}),
    );
    t.config(
        "native50.json",
        json!({"run":"suite","platforms":platforms,"messages":["one","two"],"scenes":[1,2]}),
    );
    t.config(
        "native-broadcast.json",
        json!({"run":"suite","platforms":platforms,"expires":epoch().as_secs()+100,"suite":true}),
    );
    let first = json!({"id":"wa-group-1","sender":"buyer","text":"one"});
    let second = json!({"id":"wa-group-2","sender":"buyer","text":"two"});
    let mut foreign = first.clone();
    foreign["sender"] = json!("other");
    assert_eq!(enqueue(&root, &foreign).unwrap(), V::Null);
    for _ in 0..2 {
        assert_eq!(enqueue(&root, &first).unwrap()["group_response"], "trial");
    }
    let d = db(&root).unwrap();
    let count = || {
        d.query_row("select count(*) from native_comparison", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(count(), 3);
    assert_eq!(enqueue(&root, &second).unwrap(), V::Null);
    for p in PLATFORMS {
        assert_eq!(enqueue(&root, &second).unwrap(), V::Null);
        d.execute(
            "update native_comparison set finished='verified' where platform=?",
            [p],
        )
        .unwrap();
    }
    assert_eq!(enqueue(&root, &second).unwrap()["status"], "native_fanout");
    assert_eq!(count(), 6);
}
#[test]
fn excluded_platform_gets_only_withdrawal() {
    let t = Trial::new();
    let root = t.root();
    t.config("booking-owner.json", json!({"owner":"u","group":"g"}));
    t.config("native-broadcast.json",json!({"run":"r","platforms":["Rakazo"],"expires":epoch().as_secs()+100,"opening":"open","followup":"next"}));
    let e = json!({"id":"wa-g-1","sender":"u","text":"open"});
    enqueue(&root, &e).unwrap();
    let f = folder(&root, "wa-g-1").unwrap();
    assert!(f.join("OpenBot.withdrawn").exists());
    assert!(f.join("Orca.withdrawn").exists());
    assert!(!f.join("Rakazo.withdrawn").exists());
    let d = db(&root).unwrap();
    let n: String = d
        .query_row("select platform from native_comparison", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, "Rakazo");
}
#[test]
fn all_native_proposals_require_customer_evidence_and_cannot_attach_a_commit() {
    let t = Trial::new();
    let root = t.root();
    let ctx = rules::Context {
        turns: vec![json!({"customer":"Clearwater do peti -1100 mcx 165000"})],
        deals: json!({}),
        suite: false,
        spot: false,
        purchase: false,
        reports: false,
    };
    for p in PLATFORMS {
        let proposal = json!({"tag":"abc","action":"book","reply":"book","party":"Clearwater","peti":2,"signed_premium":-1100,"mcx":165000,"committed_change":{"status":"demo_fixed"}});
        let valid =
            rules::validate(&root, p, "r", &V::Null, &ctx, "abc", &proposal.to_string()).unwrap();
        let r = rules::outcome(&root, p, &ctx, &valid).unwrap();
        assert_eq!(r["status"], "demo_booked");
        assert_eq!(r["party"], "CLEARWATER");
        assert_eq!(r["pending_peti"], 0);
        for (k, bad) in [
            ("signed_premium", json!(1100)),
            ("peti", json!(5)),
            ("mcx", json!(65000)),
            ("party", json!("DEMO ALLOY")),
            ("tag", json!("other")),
        ] {
            let mut forged = proposal.clone();
            forged[k] = bad;
            assert!(
                rules::validate(&root, p, "r", &V::Null, &ctx, "abc", &forged.to_string()).is_err()
            );
        }
    }
}
#[test]
fn legacy_payload_keys_include_python_unicode_escaping() {
    assert_eq!(
        canonical_json(&json!({"z":"₹😀","b":"\n"})),
        r#"{"b":"\n","z":"\u20b9\ud83d\ude00"}"#
    );
}

#[test]
fn independent_group_never_waits_for_another_platform_to_admit_a_message() {
    let trial = Trial::new();
    trial.config(
        "booking-owner.json",
        json!({"owner":"owner","group":"test"}),
    );
    trial.config(
        "native-broadcast.json",
        json!({"mode":"independent","run":"r"}),
    );
    for i in 1..=2 {
        let e =
            json!({"sender":"member","id":format!("wa-test-{i}"),"text":format!("booking {i}")});
        assert_eq!(
            enqueue(&trial.root(), &e).unwrap()["status"],
            "native_fanout"
        );
        enqueue(&trial.root(), &e).unwrap();
    }
    let d = db(&trial.root()).unwrap();
    assert_eq!(
        d.query_row("select count(*) from native_comparison", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        6
    );
    assert!(
        enqueue(
            &trial.root(),
            &json!({"sender":"member","id":"wa-outside-1","text":"elsewhere"})
        )
        .unwrap()
        .is_null()
    );
}

#[test]
fn retry_preserves_unconfirmed_receipts_and_caps_new_model_runs() {
    let t = Trial::new();
    let d = db(&t.root()).unwrap();
    d.execute(
        "insert into native_comparison(run,platform,source,receipt) values('r','Rakazo','s','one')",
        [],
    )
    .unwrap();
    assert!(defer_rakazo(&d, "r", "s", 120, None, true).unwrap());
    let state = || {
        d.query_row(
            "select retries,generation,failed_runs from platform_recovery where source='s'",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .unwrap()
    };
    assert_eq!(state(), (0, 0, "[]".to_string()));
    assert!(
        d.query_row("select until_s from platform_cooldown", [], |r| r
            .get::<_, i64>(0))
            .unwrap()
            >= epoch().as_secs() as i64 + 119
    );
    for (old, new_id) in [("one", "two"), ("two", "three")] {
        assert!(defer_rakazo(&d, "r", "s", 10, Some(old), false).unwrap());
        assert_eq!(
            d.execute(
                "update native_comparison set receipt=? where receipt is null",
                [new_id]
            )
            .unwrap(),
            1
        );
    }
    assert!(!defer_rakazo(&d, "r", "s", 10, Some("three"), false).unwrap());
    assert_eq!(state(), (2, 2, r#"["one","two"]"#.to_string()));
}

#[test]
fn confirmation_footer_reports_queue_and_unreported_usage() {
    assert_eq!(
        confirmation_footer(
            Some("2026-12-14T10:00:00.000Z"),
            "2026-12-14T10:00:01.250Z",
            "2026-12-14T10:00:04.500Z",
            Some(0),
        ),
        "\n\n⏱️ 4.50 s to confirmation · 1.25 s queued · 3.25 s processing\n🧮 0 AI tokens",
    );
    assert_eq!(
        confirmation_footer(None, "2026-12-14T10:00:01Z", "2026-12-14T10:00:02Z", None),
        "\n\n⏱️ 1.00 s processing\n🧮 AI tokens not yet reported",
    );
    assert!(
        confirmation_footer(
            None,
            "2026-12-14T10:00:01Z",
            "2026-12-14T10:00:02Z",
            Some(50_000)
        )
        .ends_with("🔥 50000 AI tokens")
    );
}
