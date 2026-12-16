mod book;
mod conversation;
mod dictionary;
mod fixing;
mod purchase;
mod silver;
mod trial;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Read},
    path::Path,
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Event {
    #[serde(default, skip_serializing)]
    evidence: Option<Evidence>,
    id: String,
    chat: String,
    sender: String,
    text: String,
    #[serde(default)]
    edited: bool,
    #[serde(default)]
    quoted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    media: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    booking_date: Option<String>,
}
#[derive(Deserialize, Serialize)]
struct Evidence {
    thread: String,
    at: i64,
    history: Vec<dictionary::Turn>,
}
fn classify(e: &Event) -> Value {
    if let Some(c) = &e.evidence {
        if c.history.len() <= 4 && c.thread.len() <= 160 && c.at > 0 {
            return classify_context(e, &c.thread, c.at, &c.history);
        }
        return json!({"status":"review","reason":"invalid_context","owner":"Sugriva"});
    }
    classify_context(e, "", 0, &[])
}
fn classify_context(e: &Event, thread: &str, at: i64, history: &[dictionary::Turn]) -> Value {
    if e.chat == "demo-delivery" {
        return json!({"status":"review","reason":"delivery_review","owner":"Guha"});
    }
    if e.chat != "demo-booking" {
        return json!({"status":"ignored","reason":"chat_not_enabled"});
    }
    if e.media {
        return json!({"status":"review","reason":"media_attachment","owner":"Sugriva"});
    }
    if e.edited || e.quoted {
        return json!({"status":"review","reason":"edit_or_reply","owner":"Sugriva"});
    }
    let text = e.text.to_ascii_lowercase();
    if let Some(sale) = dictionary::formatted_sale(&text, e.booking_date.as_deref()) {
        return sale;
    }
    if let Some(sale) = purchase::partial_sale(&text) {
        return sale;
    }
    if text.contains("purchase") || text.contains("supplier") {
        return json!({"status":"review","reason":"supplier_purchase","owner":"Sugriva"});
    }
    if let Some(sale) = dictionary::parse(
        &text,
        e.booking_date.as_deref(),
        &e.sender,
        thread,
        at,
        history,
    ) {
        return sale;
    }
    if let Some(sale) = silver::parse(&text, e.booking_date.as_deref()) {
        return sale;
    }
    if text.contains("mcx") || text.trim().parse::<u64>().is_ok() {
        return json!({"status":"review","reason":"price_fix_requires_booking_reference","owner":"Sugriva"});
    }
    if text.contains("delivery") || text.contains("packing list") || text.contains("allotment") {
        return json!({"status":"review","reason":"delivery_review","owner":"Guha"});
    }
    let words: Vec<_> = text.split_whitespace().collect();
    if words.iter().filter(|w| **w == "peti").count() > 1 {
        return json!({"status":"review","reason":"multiple_bookings","owner":"Sugriva"});
    }
    if let [_, "peti", p, party @ ..] = words.as_slice() {
        if p.starts_with(['+', '-'])
            && !party.is_empty()
            && !text.contains("demo metals")
            && !text.contains("dm test")
        {
            return json!({"status":"review","reason":"unknown_party","owner":"Sugriva"});
        }
    }
    json!({"status":"review","reason":"unrecognized_format","owner":"Sugriva"})
}
fn handle(db: &mut Connection, e: &Event) -> Result<Value> {
    if [&e.id, &e.chat, &e.sender]
        .iter()
        .any(|x| x.is_empty() || x.len() > 160)
        || e.text.len() > 8192
    {
        return Err("invalid envelope".into());
    }
    let mut outcome = classify(e);
    if outcome["status"] == "ignored" {
        return Ok(outcome);
    }
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA synchronous=FULL; CREATE TABLE IF NOT EXISTS events(chat TEXT NOT NULL,id TEXT NOT NULL,payload TEXT NOT NULL,outcome TEXT NOT NULL,created TEXT DEFAULT CURRENT_TIMESTAMP,PRIMARY KEY(chat,id));")?;
    let db_path = db.path().map(str::to_owned);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let payload = serde_json::to_string(e)?;
    if let Some((prev, result)) = tx
        .query_row(
            "SELECT payload,outcome FROM events WHERE chat=? AND id=?",
            params![e.chat, e.id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        return Ok(if prev == payload {
            json!({"status":"duplicate","original":serde_json::from_str::<Value>(&result)?})
        } else {
            json!({"status":"review","reason":"id_conflict","owner":"Sugriva"})
        });
    }
    if let Some(reference) = outcome["booking_reference"].as_str() {
        let scope =
            e.id.rsplit_once('-')
                .map_or(e.chat.as_str(), |(thread, _)| thread);
        tx.execute_batch("CREATE TABLE IF NOT EXISTS formatted_sale_refs(scope TEXT, ref TEXT, event_id TEXT, PRIMARY KEY(scope,ref))")?;
        let previous:Option<String>=tx.query_row("SELECT e.outcome FROM formatted_sale_refs r JOIN events e ON e.chat=? AND e.id=r.event_id WHERE scope=? AND ref=?",params![e.chat,scope,reference],|r|r.get(0)).optional()?;
        if let Some(raw) = previous {
            let prior: Value = serde_json::from_str(&raw)?;
            let same = ["party", "peti", "signed_premium", "delivery_day"]
                .iter()
                .all(|k| prior[*k] == outcome[*k]);
            outcome = if same {
                json!({"status":"already_recorded","customer_reply":format!("Booking {reference} for {} is already recorded.",prior["party"].as_str().unwrap_or(""))})
            } else {
                json!({"status":"clarification","customer_reply":format!("Booking {reference} already exists with different details. Is this a correction?")})
            };
        } else {
            tx.execute(
                "INSERT INTO formatted_sale_refs VALUES(?,?,?)",
                params![scope, reference, e.id],
            )?;
        }
    }
    if outcome["status"] == "review" {
        if let Some(reply) = conversation::respond(&tx, e)? {
            outcome = reply;
        }
    }
    if outcome["reason"] == "price_fix_requires_booking_reference" {
        if let Some(fixed) = fixing::resolve(&tx, e)? {
            outcome = fixed;
        }
    }
    // The reserved writer lock keeps the prior committed view stable for the snapshot.
    if outcome["status"] == "demo_booked" || outcome["status"] == "demo_fixed" {
        if let Some(path) = db_path.filter(|p| !p.is_empty() && p != ":memory:") {
            let count: i64 = tx.query_row("SELECT count(*) FROM events", [], |r| r.get(0))?;
            let snapshot_dir = Path::new(&path).with_extension("snapshots");
            std::fs::create_dir_all(&snapshot_dir)?;
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let target = snapshot_dir.join(format!("before-{count}-{stamp}.db"));
            Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?
                .backup("main", target, None)?;
        }
    }
    tx.execute(
        "INSERT INTO events(chat,id,payload,outcome) VALUES(?,?,?,?)",
        params![e.chat, e.id, payload, outcome.to_string()],
    )?;
    let stored: String = tx.query_row(
        "SELECT outcome FROM events WHERE chat=? AND id=?",
        params![e.chat, e.id],
        |r| r.get(0),
    )?;
    if stored != outcome.to_string() {
        return Err("read-back mismatch".into());
    }
    tx.commit()?;
    Ok(outcome)
}
fn run() -> Result<Value> {
    let mut a = env::args().skip(1);
    let cmd = a.next().ok_or("expected classify, process or backup")?;
    if cmd == "trial" {
        return trial::run(a.collect());
    }
    if cmd == "backup" {
        let src = a.next().ok_or("missing source")?;
        let dest = a.next().ok_or("missing target")?;
        if Path::new(&dest).exists() {
            return Err("backup target exists".into());
        }
        Connection::open_with_flags(src, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?
            .backup("main", dest, None)?;
        return Ok(json!({"status":"backed_up"}));
    }
    if cmd == "classify-stream" {
        use std::io::BufRead;
        #[derive(Deserialize)]
        struct Input {
            event: Event,
            thread: String,
            at: i64,
            #[serde(default)]
            trusted_reply: bool,
        }
        let mut history = std::collections::VecDeque::new();
        for line in io::stdin().lock().lines() {
            let v: Input = serde_json::from_str(&line?)?;
            let result = classify_context(&v.event, &v.thread, v.at, history.make_contiguous());
            println!("{}", result);
            if history.len() == 4 {
                history.pop_front();
            }
            let blocked = v.event.edited || v.event.media || v.event.chat != "demo-booking";
            history.push_back(dictionary::Turn {
                text: if blocked { String::new() } else { v.event.text },
                sender: v.event.sender,
                thread: v.thread,
                at: v.at,
                trusted_reply: v.trusted_reply && !blocked,
            });
        }
        return Ok(serde_json::Value::Null);
    }
    let mut data = Vec::new();
    io::stdin().take(131073).read_to_end(&mut data)?;
    if data.len() > 131072 {
        return Err("payload too large".into());
    }
    if matches!(
        cmd.as_str(),
        "purchase-change"
            | "report-request"
            | "read-book"
            | "reply-report"
            | "ledger-subject"
            | "ledger-answer"
    ) {
        let v: Value = serde_json::from_slice(&data)?;
        let text = v["text"].as_str().unwrap_or("");
        return Ok(match cmd.as_str() {
            "purchase-change" => book::purchase_change(&v)?,
            "report-request" => book::report_request(text),
            "read-book" => book::read_book(&v)?,
            "reply-report" => book::reply_report(&v)?,
            "ledger-subject" => book::ledger_subject(text),
            _ => book::ledger_answer(&v)?,
        });
    }
    if cmd == "price" {
        return Ok(purchase::price(&serde_json::from_slice(&data)?)?);
    }
    if cmd == "partial-sale" {
        let e: Value = serde_json::from_slice(&data)?;
        return Ok(
            if e["chat"] == "demo-booking"
                && ["edited", "media", "quoted"]
                    .iter()
                    .all(|key| e[*key].is_null() || e[*key] == false)
            {
                purchase::partial_sale(e["text"].as_str().ok_or("missing text")?)
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            },
        );
    }
    let e: Event = serde_json::from_slice(&data)?;
    match cmd.as_str() {
        "classify" => Ok(classify(&e)),
        "process" => handle(
            &mut Connection::open(a.next().ok_or("missing demo database path")?)?,
            &e,
        ),
        _ => Err("unknown command".into()),
    }
}
fn main() {
    match run() {
        Ok(Value::Null) if env::args().nth(1).as_deref() == Some("classify-stream") => (),
        Ok(v) => println!("{v}"),
        Err(e) => {
            eprintln!("Booking demo: {e}");
            std::process::exit(2)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn event(t: &str) -> Event {
        Event {
            id: "1".into(),
            chat: "demo-booking".into(),
            sender: "test".into(),
            text: t.into(),
            edited: false,
            quoted: false,
            media: false,
            booking_date: None,
            evidence: None,
        }
    }
    #[test]
    fn formatted_premium_booking_is_distinct_from_fixing_and_review() {
        let mut db = Connection::open_in_memory().unwrap();
        let msg = "157 — C B PARTNERS HARBOR: Added 3 peti / 90 kg at MCX −₹2,700/kg.\n\n- Promised delivery: Thursday\n- ✅ Silver Booking verified\n- ⏳ MCX fixing pending";
        let mut e = event(msg);
        let o = handle(&mut db, &e).unwrap();
        assert_eq!(o["status"], "demo_booked");
        assert_eq!(o["party"], "C B PARTNERS HARBOR");
        assert_eq!(o["signed_premium"], -2700);
        assert_eq!(o["pending_peti"], 3);
        assert_eq!(o["delivery_day"], "Thursday");
        e.id = "2".into();
        assert_eq!(handle(&mut db, &e).unwrap()["status"], "already_recorded");
        e.id = "3".into();
        e.text = msg.replace("2,700", "2,900");
        assert_eq!(handle(&mut db, &e).unwrap()["status"], "clarification");
        for t in [
            msg.replace("90 kg", "60 kg"),
            format!("Example:\n{msg}"),
            format!("{msg}?"),
        ] {
            assert_ne!(classify(&event(&t))["status"], "demo_booked");
        }
    }
    #[test]
    fn replay() {
        let mut db = Connection::open_in_memory().unwrap();
        let e = event("2 peti -1100 DM TEST");
        assert_eq!(handle(&mut db, &e).unwrap()["status"], "demo_booked");
        assert_eq!(handle(&mut db, &e).unwrap()["status"], "duplicate");
        assert_eq!(
            handle(&mut db, &event("3 peti -1100 demo metals")).unwrap()["reason"],
            "id_conflict"
        );
    }
    #[test]
    fn exceptions() {
        for s in [
            "PURCHASE 2 peti -100 demo metals",
            "2 peti -1100 unknown",
            "MCX 169151",
            "2 peti -1100 demo metals cancel",
            "0 peti +8 demo metals",
            "2 peti -2147483648 demo metals",
        ] {
            assert_eq!(classify(&event(s))["status"], "review");
        }
        let mut e = event("1 peti +20 demo metals");
        e.quoted = true;
        assert_eq!(classify(&e)["status"], "review");
        e.chat = "other".into();
        assert_eq!(classify(&e)["status"], "ignored");
    }
}
