use super::{Event, Result, handle};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

fn verify(actual: &Value, expected: &Value) -> Result<()> {
    for (k, v) in expected.as_object().ok_or("invalid expected fields")? {
        if &actual[k] != v {
            return Err(format!("field {k}: expected {v}, got {}", actual[k]).into());
        }
    }
    Ok(())
}

pub fn run(args: Vec<String>) -> Result<Value> {
    let [platform, suite, rest @ ..] = args.as_slice() else {
        return Err("trial PLATFORM CASES [--audit LEDGER]".into());
    };
    if !["openbot", "orca", "rakazo"].contains(&platform.as_str()) {
        return Err("unknown platform".into());
    }
    let suite = Path::new(suite);
    let raw = fs::read(suite)?;
    let cases: Vec<Value> = serde_json::from_slice(&raw)?;
    let (mut entries, mut expected) = (vec![], BTreeMap::new());
    for c in &cases {
        let mut v = json!({"chat":"demo-booking","sender":"tester","booking_date":"2026-11-21"});
        for (k, x) in c["event"].as_object().ok_or("invalid case")? {
            v[k] = x.clone();
        }
        if matches!(
            c["expected"]["status"].as_str(),
            Some("demo_booked" | "review")
        ) {
            expected
                .entry(v["id"].as_str().ok_or("invalid id")?.to_string())
                .or_insert((v.clone(), &c["expected"]));
        }
        entries.push(v);
    }
    let mut receipts = Vec::<Value>::new();
    let started = Instant::now();
    let ledger = match rest {
        [] => {
            let folder = suite
                .parent()
                .unwrap_or(Path::new("."))
                .join("runs")
                .join(format!(
                    "{}-{}",
                    SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
                    std::process::id()
                ));
            fs::create_dir_all(folder.parent().unwrap())?;
            fs::create_dir(&folder)?;
            let path = folder.join("trial.db");
            let mut db = Connection::open(&path)?;
            for (case, event) in cases.iter().zip(&entries) {
                let e: Event = serde_json::from_value(event.clone())?;
                let outcome = handle(&mut db, &e)?;
                verify(&outcome, &case["expected"])?;
                if outcome["status"] == "duplicate"
                    && receipts.first().map(|v| &v["outcome"]) != Some(&outcome["original"])
                {
                    return Err("duplicate receipt differs".into());
                }
                receipts.push(json!({"case":case["label"],"outcome":outcome}));
            }
            path
        }
        [flag, path] if flag == "--audit" => PathBuf::from(path),
        _ => return Err("invalid trial arguments".into()),
    };
    let elapsed = started.elapsed().as_secs_f64();
    let db = Connection::open_with_flags(&ledger, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = db.prepare("select id,payload,outcome from events")?;
    let mut rows = stmt.query([])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let (payload, outcome) = expected.get(&key).ok_or("unexpected ledger event")?;
        verify(&serde_json::from_str(&row.get::<_, String>(1)?)?, payload)?;
        verify(&serde_json::from_str(&row.get::<_, String>(2)?)?, outcome)?;
        count += 1;
    }
    if count != expected.len() {
        return Err("missing ledger records".into());
    }
    if !rest.is_empty() {
        return Ok(json!({"rows":count,"audit":"passed"}));
    }
    let report = json!({"runner":platform,"cases":cases.len(),"rows":count,"booked":receipts.iter().filter(|r|r["outcome"]["status"]=="demo_booked").count(),"engine_loop_seconds":elapsed,"ledger":ledger,"suite_sha256":format!("{:x}",Sha256::digest(raw)),"engine_sha256":format!("{:x}",Sha256::digest(fs::read(std::env::current_exe()?)?)),"receipts":receipts});
    fs::write(
        ledger.with_file_name("receipts.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    Ok(report)
}
