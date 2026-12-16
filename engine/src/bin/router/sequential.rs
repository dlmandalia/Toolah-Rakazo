#[path = "../../postgres.rs"]
mod postgres;
use super::*;
pub fn run(root: &Path, e: &Value, routes: &Routes) -> Result<bool> {
    let base = root
        .parent()
        .ok_or("Missing runtime parent")?
        .join("training/sequential");
    if base.join("closed").exists() || !base.join("cases.json").exists() {
        return Ok(false);
    }
    let cases = config(&base, "cases.json")?;
    let id = string(e, "id")?;
    let Some(case) = cases
        .as_array()
        .ok_or("Expected cases array")?
        .iter()
        .find(|c| c["text"] == e["text"] && group(id, &c["chat"]))
    else {
        return Ok(false);
    };
    let key = hash(id);
    let dir = base.join(&key);
    fs::create_dir_all(&dir)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("case.lock"))?;
    lock.lock()?;
    let arrival = dir.join("arrival");
    let start = if arrival.exists() {
        fs::read_to_string(&arrival)?.parse::<u64>()?
    } else {
        let now = millis();
        fs::write(&arrival, now.to_string())?;
        now
    };
    std::thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::new();
        for (name, command) in routes {
            let dir = &dir;
            let key = &key;
            handles.push(scope.spawn(move || platform(dir, key, case, e, name, command, start)));
        }
        for handle in handles {
            handle.join().map_err(|_| "Platform worker panicked")??;
        }
        Ok(())
    })?;
    Ok(true)
}

fn platform(
    dir: &Path,
    key: &str,
    case: &Value,
    event: &Value,
    name: &str,
    route: &[String],
    arrival: u64,
) -> Result<()> {
    let path = dir.join(format!("{name}.json"));
    if path.try_exists()? {
        return Ok(());
    }
    let mut target = route.to_vec();
    let ledger = target.last_mut().ok_or("Missing ledger")?;
    *ledger = ledger.replace("whatsapp-trial.db", "whatsapp-sequential-01.db");
    if name == "Rakazo" {
        start_container(&target)?;
    }
    let started = utc();
    let raw = command(&target, &event.to_string(), 20)?;
    let finished = utc();
    let mut outcome: Value = serde_json::from_str(&raw)?;
    if outcome["status"] == "duplicate" {
        outcome = outcome.get("original").ok_or("Missing original")?.clone();
    }
    let id = string(event, "id")?;
    let mut message = event.clone();
    message
        .as_object_mut()
        .ok_or("Missing event")?
        .remove("evidence");
    let record = json!({"platform":name,"source_id":id,"event_key":key,"message":message,
        "outcome":outcome,"engine_started_at":started,"engine_finished_at":finished});
    let mut row = store(&record)?;
    if row["outcome"] != outcome || row["source_id"] != id {
        return Err("PostgreSQL readback mismatch".into());
    }
    for field in ["case", "group", "text", "expected"] {
        row[field] = case[field].clone();
    }
    row["arrival"] = json!(arrival);
    row["key"] = json!(key);
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, row.to_string())?;
    fs::rename(tmp, path)?;
    Ok(())
}
fn store(record: &Value) -> Result<Value> {
    let blob = b64(&record.to_string());
    let platform = b64(string(record, "platform")?);
    let key = string(record, "event_key")?;
    let sql = format!("with src as (select * from jsonb_populate_record(null::booking_results,convert_from(decode('{blob}','base64'),'UTF8')::jsonb))
        insert into booking_results(platform,event_key,source_id,message,outcome,engine_started_at,engine_finished_at)
        select platform,event_key,source_id,message,outcome,engine_started_at,engine_finished_at from src on conflict do nothing;
        select row_to_json(t) from (select platform,source_id,outcome,extract(epoch from stored_at)*1000 as pg,
        extract(epoch from engine_started_at)*1000 as es,extract(epoch from engine_finished_at)*1000 as ef from booking_results
        where platform=convert_from(decode('{platform}','base64'),'UTF8') and event_key='{key}') t;");
    let args = postgres::args();
    Ok(serde_json::from_str(&command(&args, &sql, 15)?)?)
}
