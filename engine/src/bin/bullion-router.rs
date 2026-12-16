#[path = "shared/confirmation.rs"]
mod confirmation;
#[path = "shared/telemetry.rs"]
mod telemetry;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
#[path = "router/controls.rs"]
mod controls;
#[path = "router/queue.rs"]
mod queue;
#[path = "router/review.rs"]
mod review;
#[path = "router/sequential.rs"]
mod sequential;
#[path = "router/support.rs"]
mod support;
#[cfg(test)]
#[path = "router/tests.rs"]
mod tests;
use support::*;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Routes = BTreeMap<String, Vec<String>>;

fn init(db: &mut Connection) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch("create table if not exists delivery(platform text,payload text,receipt text,unique(platform,payload));
        create table if not exists stopped_delivery_trials(source_id text primary key)")?;
    let cols = tx
        .prepare("pragma table_info(delivery)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (col, kind) in [
        ("native", "text"),
        ("started", "text"),
        ("finished", "text"),
        ("outcome", "text"),
        ("pg", "integer default 0"),
        ("sheet", "integer default 0"),
    ] {
        if !cols.iter().any(|x| x == col) {
            tx.execute_batch(&format!("alter table delivery add column {col} {kind}"))?;
        }
    }
    tx.commit()?;
    Ok(())
}
fn export(platform: &str) -> Result<()> {
    command(
        &[sibling("bullion-sinks")?, "export".into(), platform.into()],
        "",
        120,
    )?;
    Ok(())
}
fn decide(
    root: &Path,
    db: &Connection,
    name: &str,
    route: &[String],
    seq: i64,
    payload: &str,
) -> Result<Value> {
    let event: Value = serde_json::from_str(payload)?;
    let id = string(&event, "id")?;
    let text = string(&event, "text")?;
    if event["edited"] == true || event["forwarded"] == true
        || event["quoted"] == true && event["quoted_id"].as_str().is_none_or(str::is_empty)
    {
        return Ok(json!({"status":"clarification","customer_reply":"Please send the order as a new message, or reply to the original trade in this chat to change it."}));
    }
    let configured = group(id, &config(root, "conversation-test-group.json")?);
    let book = configured.then_some(
        if event["native_trial"]
            .as_str()
            .is_some_and(|v| !v.is_empty())
        {
            "Native platform trial"
        } else {
            "Bullion Trial"
        },
    );
    let report = if configured && event["edited"] != true && event["media"] != true {
        domain("report-request", json!({"text":text}))?
    } else {
        Value::Null
    };
    if configured
        && (!domain("ledger-subject", json!({"text":text}))?.is_null()
            || !report.is_null()
            || text.to_lowercase().contains("purchase"))
    {
        export(name)?;
        let missing:i64=db.query_row("select count(*) from delivery where platform=? and rowid<? and pg=0 and json_extract(payload,'$.id') like ? and json_extract(payload,'$.id') not in(select source_id from stopped_delivery_trials)",params![name,seq,format!("{}-%",review::thread_id(id))],|r|r.get(0))?;
        if missing != 0 {
            return Err("Prior entries awaiting PostgreSQL".into());
        }
    }
    let input = json!({"event":event,"platform":name,"book":book});
    let purchase = domain("purchase-change", input.clone())?;
    if !purchase.is_null() {
        return Ok(purchase);
    }
    if !report.is_null() {
        if let Some(q) = report["clarify"].as_str() {
            return Ok(json!({"status":"clarification","customer_reply":q}));
        }
        let reply = domain(
            "reply-report",
            json!({"platform":name,"book":book,"event_day":event["booking_date"],"request":report}),
        )?;
        let body = reply[0].as_str().ok_or("Missing report reply")?;
        return Ok(json!({"status":"book_report","source":"PostgreSQL","customer_reply":body}));
    }
    let mut input = input;
    input["total_balance"] = json!(controls::preference(root, &event, "total_balance", "on")?);
    let balance = domain("ledger-answer", input)?;
    if !balance.is_null() {
        return Ok(balance);
    }
    let mut target = route.to_vec();
    if name == "Rakazo" {
        start_container(route)?
    }
    if configured {
        let ledger = target.last_mut().ok_or("Missing engine ledger")?;
        *ledger = ledger.replace("whatsapp-trial.db", "whatsapp-conversation.db");
    }
    let mut outcome: Value = serde_json::from_str(&command(&target, payload, 20)?)?;
    if outcome["status"] == "duplicate" && !outcome["original"].is_null() {
        outcome = outcome["original"].take()
    }
    Ok(outcome)
}
fn drain(root: &Path, name: &str, route: &[String]) -> Result<()> {
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(format!("{name}.lock")))?;
    match lock.try_lock() {
        Ok(()) => (),
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    let db = connect(root, "delivery.sqlite")?;
    let mut q=db.prepare("select rowid,payload from delivery where platform=? and receipt is null and json_extract(payload,'$.id') not in(select source_id from stopped_delivery_trials) order by rowid")?;
    let rows = q
        .query_map([name], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (seq, payload) in rows {
        let started = utc();
        let outcome = match decide(root, &db, name, route, seq, &payload) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{name} engine pending: {e}");
                break;
            }
        };
        db.execute(
            "update delivery set receipt=?,outcome=?,started=?,finished=? where rowid=?",
            params![
                string(&outcome, "status")?,
                outcome.to_string(),
                started,
                utc(),
                seq
            ],
        )?;
    }
    export(name)?;
    review::wake(root, &db, name, route.last().ok_or("Missing ledger")?)
}
fn value_text(v: &Value) -> String {
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}
fn signed(v: &Value) -> Result<String> {
    let n = v.as_i64().ok_or("Missing integer premium")?;
    Ok(format!("{n:+}"))
}
fn response(rows: &[(String, Option<String>, i64)]) -> Result<String> {
    if !["Orca", "OpenBot", "Rakazo"]
        .iter()
        .all(|name| rows.iter().any(|r| r.0 == *name))
        || rows.len() != 3
        || rows.iter().any(|r| r.1.is_none())
    {
        return Ok("pending".into());
    }
    let outcomes = rows
        .iter()
        .filter_map(|r| r.1.as_ref())
        .map(|r| serde_json::from_str::<Value>(r))
        .collect::<serde_json::Result<Vec<_>>>()?;
    let d = &outcomes[0];
    if outcomes.iter().any(|o| o != d) {
        return Ok("review".into());
    }
    let say = |s: String| {
        if rows.iter().all(|r| r.2 != 0) {
            format!("say:{s}")
        } else {
            "pending".into()
        }
    };
    if let Some(s) = d["customer_reply"].as_str().filter(|s| !s.is_empty()) {
        return Ok(say(s.into()));
    }
    Ok(match d["status"].as_str() {
        Some("ignored") => "ignored".into(),
        Some("demo_fixed") => {
            let rates = d["rates_per_peti"]
                .as_array()
                .ok_or("Missing rates")?
                .iter()
                .map(value_text)
                .collect::<Vec<_>>()
                .join(", ");
            say(format!(
                "{} ki {} peti ka MCX fix ho gaya. Rate {rates}. {} peti pending.",
                string(d, "party")?,
                d["fixed_peti"],
                d["pending_peti"]
            ))
        }
        Some("demo_booked") if d["kind"] == "PREMIUM" => say(format!(
            "{} ki {} peti {} pe book ho gayi. MCX pending hai.",
            string(d, "party")?,
            d["peti"],
            signed(&d["signed_premium"])?
        )),
        Some("demo_booked") => {
            let mut lines = Vec::new();
            for b in d["bookings"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(std::slice::from_ref(d))
            {
                let mut terms = Vec::new();
                if !b["signed_premium"].is_null() {
                    terms.push(format!("premium {}", signed(&b["signed_premium"])?));
                }
                if b["mcx"].as_i64().is_some_and(|x| x != 0) {
                    terms.push(format!(
                        "MCX {} · {} peti fixed",
                        b["mcx"],
                        b.get("fixed_peti").unwrap_or(&b["peti"])
                    ));
                }
                if b["gst_inclusive_price"].as_i64().is_some_and(|x| x != 0) {
                    terms.push(format!("all-inclusive {} per kg", b["gst_inclusive_price"]));
                }
                lines.push(format!(
                    "{} ki {} peti book ho gayi. {}",
                    string(b, "party")?,
                    b["peti"],
                    terms.join(", ")
                ));
            }
            say(lines.join(" / "))
        }
        _ => "review".into(),
    })
}
fn routed(root: &Path, args: &[String]) -> Result<(Value, bool)> {
    if let [flag, path, action] = args
        && flag == "--queue"
    {
        return Ok((queue::run(root, path, action)?, false));
    }
    if let [flag, platform, id] = args
        && flag == "--verified-confirmation"
    {
        let ledger = Connection::open_with_flags(
            root.join("delivery.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let raw:String=ledger.query_row("select outcome from delivery where platform=? and pg=1 and json_extract(payload,'$.id')=?",params![platform,id],|r|r.get(0))?;
        let body = confirmation::verified(root, platform, id, &serde_json::from_str(&raw)?)?
            .ok_or("No verified silver confirmation")?;
        return Ok((json!({"text":body}), false));
    }
    let routes: Routes = serde_json::from_value(config(root, "routes.json")?)?;
    let mut db = connect(root, "delivery.sqlite")?;
    init(&mut db)?;
    let mut receipt = None;
    if args.is_empty() {
        let started = millis() as i64;
        let mut raw = String::new();
        std::io::stdin().read_to_string(&mut raw)?;
        let mut e: Value = serde_json::from_str(&raw)?;
        if config(root, "native-broadcast.json")?["production"] == true {
            let configured = config(root, "production-operators.json")?;
            let sender = string(&e, "sender")?;
            if !configured.as_array().is_some_and(|senders| senders.iter().any(|id| id == sender)) {
                return Ok((json!({"status":"handled","group_response":"say:Please ask your booking administrator to register this WhatsApp number."}),false));
            }
            if controls::platform_change_request(string(&e, "text")?) {
                return Ok((json!({"status":"handled","group_response":"say:Open Modifier inside Rakazo for software, rule, or reply-format changes."}),false));
            }
            if let Some(reply) = controls::role_request(root, &e)? {
                return Ok((reply,false));
            }
            if string(&e,"text")?.split_once(':').is_some_and(|(prefix, _)| {
                ["Modifier","Nala","File Processing","Guha","Role trial"].iter().any(|role|
                    prefix.eq_ignore_ascii_case(role) || prefix.to_lowercase().starts_with(&format!("{} ",role.to_lowercase())))
            }) {
                return Ok((json!({"status":"handled","group_response":"say:This number handles bookings, price fixing and booking reports."}),false));
            }
            let native = call("bullion-native", "handle", &e)?;
            if native.is_null() {
                return Ok((json!({"status":"handled","group_response":"say:Please send a booking, price fixing or booking report request."}),false));
            }
            return Ok((native,false));
        }
        if let Some(mut reply) = controls::role_request(root, &e)? {
            if let Some(body) = reply["group_response"]
                .as_str()
                .filter(|s| s.starts_with("say:"))
            {
                reply["group_response"] = json!(format!(
                    "{body}{}",
                    telemetry::footer(None, Some(started), Some(millis() as i64), Some(0))
                ));
            }
            return Ok((reply, false));
        }
        if let Some(reply) = controls::role_trial(root, &e)? {
            return Ok((reply, false));
        }
        if let Some(reply) = controls::manage(root, &e)? {
            return Ok((
                json!({"status":"handled","group_response":format!("say:{reply}{}", telemetry::footer(None, Some(started), Some(millis() as i64), Some(0)))}),
                false,
            ));
        }
        let native = call("bullion-native", "handle", &e)?;
        if !native.is_null() {
            return Ok((native, false));
        }
        if sequential::run(root, &e, &routes)? {
            return Ok((json!({"status":"trial","group_response":"trial"}), false));
        }
        let groups = config(root, "delivery-groups.json")?;
        let id = string(&e, "id")?;
        if groups
            .as_array()
            .is_some_and(|gs| gs.iter().any(|g| group(id, g)))
        {
            e["chat"] = json!("demo-delivery")
        }
        let payload = ascii_json(&e);
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut changes = 0;
        for name in routes.keys() {
            changes += tx.execute(
                "insert or ignore into delivery(platform,payload) values(?,?)",
                params![name, payload],
            )?
        }
        tx.commit()?;
        receipt = Some((payload, e, changes == 0));
    } else if args == ["--retry"] {
        db.execute(
            "update delivery set native=null where native='awaiting_model'",
            [],
        )?;
    } else if args != ["--status"] {
        return Err("Use --retry, --status or a JSON event on stdin".into());
    }
    if args != ["--status"] {
        std::thread::scope(|s| {
            for (name, route) in &routes {
                s.spawn(move || {
                    if let Err(e) = drain(root, name, route) {
                        eprintln!("{name} delivery pending: {e}");
                    }
                });
            }
        });
    }
    if let Some((payload, e, duplicate)) = receipt {
        let mut q=db.prepare("select platform,receipt,pg,sheet,outcome,rowid from delivery where payload=? order by rowid")?;
        let rows = q
            .query_map([&payload], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let pending = rows.iter().any(|r| r.1.is_none());
        let outcomes = rows
            .iter()
            .map(|r| (r.0.clone(), r.4.clone(), r.2))
            .collect::<Vec<_>>();
        let mut answer = response(&outcomes)?;
        if answer == "review"
            && let Some(q) = review::question(&db, &payload, &e)?
        {
            answer = format!("say:{q}")
        }
        answer = controls::format_reply(root, &e, answer)?;
        let settings = config(root, "sheet-writer-settings.json")?;
        if answer != "ignored"
            && answer != "pending"
            && group(string(&e, "id")?, &settings["group"])
            && rows
                .first()
                .is_some_and(|r| settings["after"].as_i64().is_some_and(|cut| r.5 > cut))
        {
            let mirror = connect(root, "sheet-writer.db")?;
            let until = Instant::now() + Duration::from_secs(40);
            loop {
                let synced: i64 = mirror.query_row(
                    "select count(distinct platform) from synced where source=?",
                    [string(&e, "id")?],
                    |r| r.get(0),
                )?;
                if synced == routes.len() as i64 {
                    if answer.starts_with("say:")
                        && outcomes.iter().all(|x| x.2 != 0 && x.1 == outcomes[0].1)
                    {
                        if let Some(raw) = outcomes[0].1.as_deref() {
                            if let Some(body) = confirmation::verified(
                                root,
                                "Orca",
                                string(&e, "id")?,
                                &serde_json::from_str(raw)?,
                            )? {
                                answer = format!("say:{body}");
                            }
                        }
                    }
                    break;
                }
                if Instant::now() > until {
                    answer = "pending".into();
                    break;
                }
                std::thread::sleep(Duration::from_millis(120));
            }
        }
        let routes: Vec<_> = rows.iter().map(|r| json!([r.0, r.1, r.2, r.3])).collect();
        Ok((
            json!({"status":if pending{"pending"}else if duplicate{"duplicate"}else{"delivered"},"group_response":answer,"routes":routes}),
            pending,
        ))
    } else {
        let mut q=db.prepare("select platform,receipt,count(*),sum(pg),sum(sheet) from delivery group by platform,receipt")?;
        let rows = q
            .query_map([], |r| {
                Ok(json!([
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?
                ]))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let pending:i64=db.query_row("select count(*) from delivery where receipt is null or(outcome is not null and(pg=0 or(sheet=0 and ?)))",[root.join("sheets.json").exists()],|r|r.get(0))?;
        Ok((json!(rows), pending != 0))
    }
}
fn main() {
    let run = || -> Result<_> {
        let exe = std::env::current_exe()?;
        let root = std::env::var_os("BULLION_ROOT")
            .or_else(|| std::env::var_os("BULLION_RUNTIME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| exe.parent().unwrap().into());
        routed(&root, &std::env::args().skip(1).collect::<Vec<_>>())
    };
    match run() {
        Ok((v, pending)) => {
            println!("{v}");
            if pending {
                std::process::exit(1)
            }
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2)
        }
    }
}
