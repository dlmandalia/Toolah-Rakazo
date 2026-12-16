use super::*;
use crate::connector::{Connector, Sheet};
use rusqlite::OptionalExtension;
use std::time::Instant;
const EVENT: (&str, i64, &[&str]) = (
    "Booking activity",
    7223430,
    &[
        "Message ID",
        "WhatsApp message",
        "Result",
        "Party",
        "Question or confirmation",
        "Original booking",
        "Engine finished UTC",
        "PostgreSQL stored UTC",
        "Platform",
    ],
);
const DEAL: (&str, i64, &[&str]) = (
    "Booking balances",
    7223431,
    &[
        "Original booking",
        "Line",
        "Party",
        "Peti",
        "Premium per kg",
        "MCX rates per peti",
        "MCX pending peti",
        "Premium pending",
        "Last message ID",
        "Platform",
        "All-inclusive price per kg",
    ],
);
const PRICE: (&str, i64, &[&str]) = (
    "Booking pricing",
    7223432,
    &[
        "Message ID",
        "Platform",
        "Side",
        "Party",
        "Metal",
        "Method",
        "KG",
        "Quoted terms",
        "Rate before GST",
        "Rate with GST",
        "Bill",
    ],
);
type Tab = (&'static str, i64, &'static [&'static str]);
type Row = Vec<Value>;
fn read(sheet: &mut impl Sheet, id: &str, title: &str, range: &str) -> Result<Row> {
    let address = format!("'{}'!{range}", title.replace('\'', "''"));
    let result=sheet.call("get_spreadsheet_range",json!({"spreadsheet_id":id,"sheet_name":title,"range":address,"value_render_option":"UNFORMATTED_VALUE"}))?;
    let returned = result["range"].as_str().and_then(|range| range.rsplit_once('!'));
    ensure!(returned.is_some_and(|(tab, _)| tab.trim_matches('\'').replace("''", "'") == title),
        "Sheet readback did not address {title}");
    Ok(result["values"][0].as_array().cloned().unwrap_or_default())
}
fn update(gid: i64, index: i64, row: &Row) -> Value {
    let values = row
        .iter()
        .map(|v| {
            if v.is_number() {
                json!({"userEnteredValue":{"numberValue":v}})
            } else {
                json!({"userEnteredValue":{"stringValue":v.as_str().unwrap_or("")}})
            }
        })
        .collect::<Vec<_>>();
    json!({"updateCells":{"start":{"sheetId":gid,"rowIndex":index,"columnIndex":0},"rows":[{"values":values}],"fields":"userEnteredValue"}})
}
fn ensure_tabs(sheet: &mut impl Sheet, id: &str) -> Result<()> {
    let actual = sheet.call("get_spreadsheet_metadata", json!({"spreadsheet_id":id}))?;
    let tabs = actual["sheets"].as_array().context("missing Sheet tab metadata")?;
    for (title, gid, header) in [EVENT, DEAL, PRICE] {
        let row = header.iter().map(|s| json!(s)).collect();
        if let Some(tab) = tabs.iter().find(|tab| tab["properties"]["title"] == title) {
            ensure!(tab["properties"]["sheetId"] == gid, "unexpected tab ID in {title}");
        } else {
            ensure!(!tabs.iter().any(|tab| tab["properties"]["sheetId"] == gid),
                "reserved tab ID is already used by another tab in this Sheet");
            sheet.call("batch_update_spreadsheet",json!({"spreadsheet_id":id,"requests":[{"addSheet":{"properties":{"sheetId":gid,"title":title,"gridProperties":{"frozenRowCount":1}}}},update(gid,0,&row)]}))?;
        }
        let existing = read(sheet, id, title, "A1:K1")?;
        ensure!(existing == row, "unexpected header in {title}");
    }
    Ok(())
}
fn live_status(status: &str) -> &str {
    match status {
        "demo_booked" => "booked",
        "demo_fixed" => "fixed",
        "trial_modify" => "modified",
        "trial_void" => "cancelled",
        other => other,
    }
}
fn local(root: &Path) -> Result<Connection> {
    let db = database(&root.join("sheet-writer.db"))?;
    db.execute_batch("pragma journal_mode=wal;
      create table if not exists synced(platform text,source text,seq integer,write_ms integer,verified_ms integer,verified_at integer,primary key(platform,source));
      create table if not exists positions(platform text,source text,line integer,row_no integer,body text,primary key(platform,source,line),unique(platform,row_no));
      create table if not exists purchase_rows(platform text,source text,row_no integer,primary key(platform,source));")?;
    db.execute(
        "attach database ? as queue",
        [root
            .join("delivery.sqlite")
            .to_str()
            .context("invalid queue path")?],
    )?;
    Ok(db)
}
fn cell(v: &Value) -> Value {
    if v.is_null() { json!("") } else { v.clone() }
}
fn string(v: &Value) -> String {
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}
// Existing pricing rows use Python's sorted, ASCII JSON with spaces.
fn terms(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut pairs = map
                .iter()
                .map(|(k, v)| (k, format!("{}: {}", terms(&json!(k)), terms(v))))
                .collect::<Vec<_>>();
            pairs.sort_by_key(|(k, _)| *k);
            format!(
                "{{{}}}",
                pairs
                    .into_iter()
                    .map(|(_, s)| s)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        Value::Array(a) => format!("[{}]", a.iter().map(terms).collect::<Vec<_>>().join(", ")),
        Value::String(_) => v
            .to_string()
            .chars()
            .map(|c| {
                if c.is_ascii() && c != '\x7f' {
                    c.to_string()
                } else {
                    c.encode_utf16(&mut [0; 2])
                        .iter()
                        .map(|n| format!("\\u{n:04x}"))
                        .collect()
                }
            })
            .collect(),
        _ => v.to_string(),
    }
}
fn position(source: &str, line: usize, b: &Value, p: &str) -> Result<Row> {
    let qty = b["peti"].as_i64().context("missing peti")?;
    let kind = b["kind"].as_str().unwrap_or("");
    let fixed =
        b["fixed_peti"]
            .as_i64()
            .unwrap_or(if matches!(kind, "MCX_FIRST" | "PREMIUM_MCX") {
                qty
            } else {
                0
            });
    ensure!(qty >= 0 && (0..=qty).contains(&fixed), "invalid fixed peti");
    let rates = if let Some(rates) = b["rates_per_peti"].as_array() {
        ensure!(
            rates.len() == usize::try_from(fixed)?
                && rates
                    .iter()
                    .all(|r| r.as_i64().is_some_and(|n| (50_000..=500_000).contains(&n))),
            "invalid booking rate split"
        );
        rates.iter().map(string).collect()
    } else if b["mcx"].is_null() || b["mcx"] == 0 {
        Vec::new()
    } else {
        vec![string(&b["mcx"]); usize::try_from(fixed)?]
    };
    let pending = if matches!(kind, "GST_DIRECT" | "SPOT") {
        0
    } else {
        qty - rates.len() as i64
    };
    Ok(vec![
        json!(source),
        json!(line),
        json!(field(b, "party")?),
        json!(qty),
        cell(&b["signed_premium"]),
        json!(rates.join(", ")),
        json!(pending),
        json!(if kind == "MCX_FIRST" { "Yes" } else { "No" }),
        json!(source),
        json!(p),
        cell(&b["gst_inclusive_price"]),
    ])
}
fn pricing_row(parent: &str, platform: &str, outcome: &Value, price: &Value) -> Row {
    let mut quoted = price["terms"].clone();
    if let Some(purity) = price["purity"].as_str() {
        quoted["purity"] = json!(purity);
    }
    vec![
        json!(parent),
        json!(platform),
        cell(&price["side"]),
        cell(&outcome["party"]),
        cell(&price["metal"]),
        cell(&price["method"]),
        cell(&price["kg"]),
        json!(terms(&quoted)),
        cell(&price["net_rate"]),
        cell(&price["inclusive_rate"]),
        cell(&price["bill"]),
    ]
}
fn project(
    sheet: &mut impl Sheet,
    id: &str,
    p: &str,
    db: &mut Connection,
    seq: i64,
    msg: &Value,
    finished: &Value,
    record: &Value,
) -> Result<()> {
    let src = field(msg, "id")?;
    ensure!(
        src == field(record, "source_id")?,
        "PostgreSQL source mismatch"
    );
    let o = &record["outcome"];
    let status = field(o, "status")?;
    let index: i64 = db.query_row("select 1+count(*) from synced where platform=?", [p], |r| {
        r.get(0)
    })?;
    let event = vec![
        json!(src),
        json!(field(msg, "text")?),
        json!(live_status(status)),
        cell(&o["party"]),
        cell(o.get("customer_reply").unwrap_or(&o["reason"])),
        cell(&o["original_event_id"]),
        cell(finished),
        cell(&record["stored_at"]),
        json!(p),
    ];
    let mut rows: Vec<(Tab, i64, Row)> = vec![(EVENT, index, event)];
    let mut positions = vec![];
    if let Some(pr) = o.get("pricing") {
        let parent = o["original_event_id"].as_str().unwrap_or(src);
        let idx = if matches!(status, "purchase_fixed" | "gold_fixed") {
            db.query_row(
                "select row_no from purchase_rows where platform=? and source=?",
                params![p, parent],
                |r| r.get(0),
            )
            .context("missing original purchase sheet row")?
        } else {
            index
        };
        rows.push((PRICE, idx, pricing_row(parent, p, o, pr)));
    }
    if matches!(status, "demo_booked" | "mcx_open") {
        let base: i64 = db.query_row(
            "select coalesce(max(row_no),0) from positions where platform=?",
            [p],
            |r| r.get(0),
        )?;
        let bookings = o["bookings"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(std::slice::from_ref(o));
        for (line, b) in bookings.iter().enumerate() {
            positions.push((
                src,
                line as i64,
                base + 1 + line as i64,
                position(src, line, b, p)?,
            ));
        }
    } else if matches!(
        status,
        "demo_fixed" | "premium_completed" | "trial_void" | "trial_modify"
    ) {
        let parent = field(o, "original_event_id")?;
        let line = o["line"].as_i64().unwrap_or(0);
        let (idx, raw): (i64, String) = db
            .query_row(
                "select row_no,body from positions where platform=? and source=? and line=?",
                params![p, parent, line],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .context("missing original booking position")?;
        let mut row: Row = serde_json::from_str(&raw)?;
        ensure!(row.len() == 11, "invalid stored position");
        match status {
            "trial_modify" => {
                ensure!(
                    row[3] == o["previous_peti"] && row[10] == o["gst_inclusive_price"]
                        || row[8] == src
                            && row[3] == o["peti"]
                            && row[10] == o["gst_inclusive_price"],
                    "original quantity or direct price no longer matches"
                );
                row[3] = cell(&o["peti"]);
            }
            "trial_void" => {
                row[3..8].clone_from_slice(&[
                    json!(0),
                    json!(""),
                    json!(""),
                    json!(0),
                    json!("No"),
                ]);
                row[10] = json!("");
            }
            "demo_fixed" => {
                row[5] = json!(
                    o["rates_per_peti"]
                        .as_array()
                        .context("missing rates")?
                        .iter()
                        .map(string)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                row[6] = cell(&o["pending_peti"]);
            }
            _ => {
                row[4] = cell(&o["signed_premium"]);
                row[7] = json!("No");
            }
        }
        row[8] = json!(src);
        positions.push((parent, line, idx, row));
    }
    for (_, _, idx, row) in &positions {
        rows.push((DEAL, *idx, row.clone()));
    }
    let edits = rows
        .iter()
        .map(|(tab, i, row)| update(tab.1, *i, row))
        .collect::<Vec<_>>();
    let begin = Instant::now();
    sheet.call(
        "batch_update_spreadsheet",
        json!({"spreadsheet_id":id,"requests":edits}),
    )?;
    let written = begin.elapsed().as_millis() as i64;
    for ((title, _, _), i, expected) in rows {
        let n = i + 1;
        let end = char::from(b'A' + expected.len() as u8 - 1);
        let range = format!("A{n}:{end}{n}");
        let mut actual = read(sheet, id, title, &range)?
            .iter()
            .map(cell)
            .collect::<Vec<_>>();
        if actual.len() < expected.len() {
            actual.resize(expected.len(), json!(""));
        }
        ensure!(
            same_cells(&actual, &expected),
            "sheet readback mismatch {title} {range}"
        );
    }
    let verified = begin.elapsed().as_millis() as i64;
    let tx = db.transaction()?;
    if matches!(status, "purchase_booked" | "gold_booked") {
        tx.execute(
            "insert or ignore into purchase_rows values(?,?,?)",
            params![p, src, index],
        )?;
    }
    for (parent, line, idx, row) in positions {
        tx.execute(
            "insert or replace into positions values(?,?,?,?,?)",
            params![p, parent, line, idx, serde_json::to_string(&row)?],
        )?;
    }
    tx.execute(
        "insert into synced values(?,?,?,?,?,?)",
        params![p, src, seq, written, verified, timestamp()],
    )?;
    tx.commit()?;
    Ok(())
}
fn step(
    sheet: &mut impl Sheet,
    id: &str,
    p: &str,
    db: &mut Connection,
    cfg: &Value,
) -> Result<bool> {
    let pat = if cfg["production"] == true {
        "wa-%".to_owned()
    } else {
        format!("wa-{}-%", field(cfg, "group")?)
    };
    let after = cfg["after"]
        .as_i64()
        .context("missing projection starting row")?;
    let next=db.query_row("select d.rowid,d.payload,d.finished from queue.delivery d where d.platform=? and d.rowid>? and d.pg=1 and d.outcome is not null and json_extract(d.payload,'$.id') like ? and not exists(select 1 from synced s where s.platform=d.platform and s.source=json_extract(d.payload,'$.id')) order by d.rowid limit 1",params![p,after,pat],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))).optional()?;
    let Some((seq, payload, finished)) = next else {
        return Ok(false);
    };
    let raw = pg(format!(
        "select row_to_json(t) from (select source_id,outcome,stored_at from booking_results where platform={} and event_key={}) t;",
        literal(p),
        literal(&key(&payload))
    ))?;
    project(
        sheet,
        id,
        p,
        db,
        seq,
        &serde_json::from_str(&payload)?,
        &json!(finished),
        &serde_json::from_str(&raw)?,
    )?;
    Ok(true)
}
fn log(root: &Path, text: &str) {
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("sheet-writer.log"))
    {
        let _ = writeln!(f, "{} {text}", timestamp());
    }
}
fn serve(root: &Path, p: &str, id: &str, cfg: &Value) -> Result<()> {
    let mut db = local(root)?;
    let mut sheet = Connector::open(cfg)?;
    ensure_tabs(&mut sheet, id)?;
    log(root, &format!("{p} ready"));
    let mut next_change = Instant::now();
    loop {
        if !step(&mut sheet, id, p, &mut db, cfg)? {
            if p == "OpenBot" && Instant::now() >= next_change {
                let router = env::current_exe()?
                    .with_file_name(format!("bullion-router{}", env::consts::EXE_SUFFIX));
                let status = command(router)
                    .arg("--dispatch-approved")
                    .env("BULLION_ROOT", root)
                    .status()?;
                ensure!(status.success(), "approved change dispatch pending");
                next_change = Instant::now() + Duration::from_secs(10);
            }
            thread::sleep(Duration::from_millis(300));
        }
    }
}
pub fn worker(root: &Path) -> Result<()> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("sheet-writer.lock"))?;
    lock.try_lock()
        .context("another sheet writer has the lock")?;
    let ids = sheet_ids(root)?;
    let cfg = config(&root.join("sheet-writer-settings.json"))?;
    local(root)?;
    thread::scope(|scope| {
        for p in ["OpenBot", "Orca", "Rakazo"] {
            let Some(id) = ids[p].as_str() else { continue };
            let cfg = &cfg;
            scope.spawn(move || {
                loop {
                    if let Err(e) = serve(root, p, id, cfg) {
                        log(root, &format!("{p} pending: {e:#}"));
                    }
                    thread::sleep(Duration::from_secs(3));
                }
            });
        }
    });
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    #[derive(Default)]
    struct MemorySheet {
        rows: HashMap<(i64, i64), Row>,
        tabs: HashMap<i64, String>,
        bad_read: bool,
    }
    impl Sheet for MemorySheet {
        fn call(&mut self, tool: &str, args: Value) -> Result<Value> {
            if tool == "get_spreadsheet_metadata" {
                let sheets: Vec<_> = self.tabs.iter().map(|(id, title)| {
                    json!({"properties":{"sheetId":id,"title":title}})
                }).collect();
                return Ok(json!({"sheets":sheets}));
            }
            if tool == "batch_update_spreadsheet" {
                for request in args["requests"].as_array().unwrap() {
                    if let Some(properties) = request.pointer("/addSheet/properties") {
                        let id = properties["sheetId"].as_i64().unwrap();
                        let title = field(properties, "title")?;
                        ensure!(self.tabs.insert(id, title.to_owned()).is_none(), "duplicate tab");
                        continue;
                    }
                    let update = &request["updateCells"];
                    let start = &update["start"];
                    let row = update["rows"][0]["values"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| {
                            v["userEnteredValue"]
                                .as_object()
                                .unwrap()
                                .values()
                                .next()
                                .unwrap()
                                .clone()
                        })
                        .collect();
                    self.rows.insert(
                        (
                            start["sheetId"].as_i64().unwrap(),
                            start["rowIndex"].as_i64().unwrap(),
                        ),
                        row,
                    );
                }
                return Ok(json!({}));
            }
            if self.bad_read {
                return Ok(json!({"range":"Sheet1!A1:K1","values":[]}));
            }
            let tab = [EVENT, DEAL, PRICE]
                .into_iter()
                .find(|t| args["sheet_name"] == t.0)
                .unwrap();
            let range = field(&args, "range")?;
            let (_, cells) = range.rsplit_once('!').context("unqualified range")?;
            let idx: i64 = cells[1..].split(':').next().unwrap().parse()?;
            let values: Vec<_> = self.rows.get(&(tab.1, idx - 1)).into_iter().collect();
            Ok(json!({"range":range,"values":values}))
        }
    }
    #[test]
    fn readback_failure_retries_and_purchase_fix_reuses_original_row() -> Result<()> {
        let dir = env::temp_dir().join(format!(
            "bullion-sinks-{}-{}",
            std::process::id(),
            timestamp()
        ));
        fs::create_dir(&dir)?;
        let mut db = local(&dir)?;
        let mut sheet = MemorySheet {
            bad_read: true,
            ..Default::default()
        };
        let mut record = json!({"source_id":"one","stored_at":"now","outcome":{"status":"purchase_booked","party":"Sunrise","pricing":{"side":"purchase","metal":"silver","kg":60,"method":"mcx","terms":{"premium":100},"net_rate":"","inclusive_rate":"","bill":""}}});
        let first = json!({"id":"one","text":"60 kg"});
        assert!(
            project(
                &mut sheet,
                "id",
                "Orca",
                &mut db,
                1,
                &first,
                &json!("now"),
                &record
            )
            .is_err()
        );
        assert_eq!(
            db.query_row("select count(*) from synced", [], |r| r.get::<_, i64>(0))?,
            0
        );
        sheet.bad_read = false;
        project(
            &mut sheet,
            "id",
            "Orca",
            &mut db,
            1,
            &first,
            &json!("now"),
            &record,
        )?;
        record["source_id"] = json!("two");
        record["outcome"]["status"] = json!("purchase_fixed");
        record["outcome"]["original_event_id"] = json!("one");
        record["outcome"]["pricing"]["bill"] = json!("6200000");
        project(
            &mut sheet,
            "id",
            "Orca",
            &mut db,
            2,
            &json!({"id":"two","text":"fix"}),
            &json!("now"),
            &record,
        )?;
        assert_eq!(sheet.rows[&(PRICE.1, 1)][10], "6200000");
        assert!(!sheet.rows.contains_key(&(PRICE.1, 2)));
        assert_eq!(sheet.rows[&(EVENT.1, 2)][5], "one");
        assert_eq!(
            db.query_row("select count(*) from synced", [], |r| r.get::<_, i64>(0))?,
            2
        );
        drop(db);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn direct_and_part_fixed_positions() -> Result<()> {
        let mut lot = json!({"kind":"GST_DIRECT","party":"A","peti":3});
        assert_eq!(position("x", 0, &lot, "Orca")?[6], 0);
        lot["kind"] = json!("PREMIUM_MCX");
        lot["mcx"] = json!(90000);
        lot["fixed_peti"] = json!(1);
        let row = position("x", 0, &lot, "Orca")?;
        assert_eq!(row[5], "90000");
        assert_eq!(row[6], 2);
        lot["fixed_peti"] = json!(3);
        lot["rates_per_peti"] = json!([90000, 90000, 91000]);
        let split = position("x", 0, &lot, "OpenBot")?;
        assert_eq!(split[5], "90000, 90000, 91000");
        assert_eq!(split[6], 0);
        Ok(())
    }
}

// Compare existing rows without invoking the worker, tab creation, or either exporter.
pub fn reconcile_trial_trades(root: &Path, run: &str) -> Result<()> {
    ensure!(
        run.starts_with("guha-whatsapp-")
            && run.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid trial run"
    );
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("sheet-writer.lock"))?;
    lock.try_lock()
        .context("stop the trial Sheet worker before reconciling its rows")?;
    let cfg = config(&root.join("sheet-writer-settings.json"))?;
    let ids = sheet_ids(root)?;
    let mut db = local(root)?;
    let mut sheet = Connector::open(&cfg)?;
    for p in ["Orca", "OpenBot", "Rakazo"] {
        let events = {
            let mut query = db.prepare(
                "select d.payload,d.outcome from queue.delivery d
                 join synced s on s.platform=d.platform and s.source=json_extract(d.payload,'$.id')
                 where d.platform=? and d.pg=1 and s.verified_at is not null
                   and json_extract(d.payload,'$.native_trial')=?
                   and (json_extract(d.outcome,'$.status')='trial_modify'
                        or (json_extract(d.outcome,'$.status')='demo_booked'
                            and json_type(d.outcome,'$.original_event_id')='text'
                            and json_type(d.outcome,'$.rates_per_peti')='array'))
                 order by d.rowid",
            )?;
            query
                .query_map(params![p, run], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let Some(id) = ids[p].as_str() else { continue };
        let mut repairs = Vec::new();
        for (payload, outcome) in events {
            let msg: Value = serde_json::from_str(&payload)?;
            let o: Value = serde_json::from_str(&outcome)?;
            let source = field(&msg, "id")?;
            let recovering = o["status"] == "demo_booked";
            let reference = if recovering {
                source
            } else {
                field(&o, "original_event_id")?
            };
            let (index, body): (i64, String) = db.query_row(
                "select row_no,body from positions where platform=? and source=? and line=0",
                params![p, reference],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let old: Row = serde_json::from_str(&body)?;
            let mut new = old.clone();
            ensure!(
                old.len() == 11 && old[0] == reference && old[2] == o["party"],
                "projection identity mismatch"
            );
            if recovering {
                ensure!(
                    old[8] == source,
                    "recovered booking was subsequently changed"
                );
                new = position(source, 0, &o, p)?;
            } else {
                ensure!(
                    old[10] == o["gst_inclusive_price"]
                        && (old[8] == source && old[3] == o["peti"]
                            || old[8] == reference && old[3] == o["previous_peti"]),
                    "referenced booking price or current revision changed"
                );
                new[3] = cell(&o["peti"]);
                new[8] = json!(source);
            }
            if old == new {
                continue;
            }
            let stored = pg(format!(
                "select outcome from booking_results where platform={} and event_key={};",
                literal(p),
                literal(&key(&payload))
            ))?;
            ensure!(
                serde_json::from_str::<Value>(stored.trim())? == o,
                "trial outcome disagrees with PostgreSQL"
            );
            let n = index + 1;
            let addr = format!("A{n}:K{n}");
            let mut remote = read(&mut sheet, id, DEAL.0, &addr)?
                .iter()
                .map(cell)
                .collect::<Row>();
            remote.resize(11, json!(""));
            ensure!(
                same_cells(&remote, &old) || same_cells(&remote, &new),
                "trial Sheet row changed outside the writer"
            );
            repairs.push((reference.to_owned(), index, new));
        }
        if repairs.is_empty() {
            continue;
        }
        sheet.call("batch_update_spreadsheet",json!({"spreadsheet_id":id,"requests":repairs.iter().map(|(_,index,row)|update(DEAL.1,*index,row)).collect::<Vec<_>>()}))?;
        let tx = db.transaction()?;
        for (reference, index, new) in &repairs {
            let n = index + 1;
            let addr = format!("A{n}:K{n}");
            let mut remote = read(&mut sheet, id, DEAL.0, &addr)?
                .iter()
                .map(cell)
                .collect::<Row>();
            remote.resize(11, json!(""));
            ensure!(
                same_cells(&remote, new),
                "corrected trial Sheet position did not verify"
            );
            tx.execute(
                "update positions set body=? where platform=? and source=? and line=0",
                params![serde_json::to_string(new)?, p, reference],
            )?;
        }
        tx.commit()?;
        println!("{p}: {} original trial rows reconciled", repairs.len());
    }
    Ok(())
}

pub fn initialize(root: &Path, trial: bool) -> Result<()> {
    let cfg = config(&root.join("sheet-writer-settings.json"))?;
    let ids = sheet_ids(root)?;
    let mut sheet = Connector::open(&cfg)?;
    for id in ids.as_object().context("missing configured Sheets")?.values() {
        let id = id.as_str().context("invalid configured Sheet ID")?;
        if trial {
            let meta = sheet.call("get_spreadsheet_metadata", json!({"spreadsheet_id":id}))?;
            let tabs = meta["sheets"].as_array().context("missing Sheet tab metadata")?;
            ensure!(tabs.iter().all(|tab| {
                tab["properties"]["title"].as_str().is_some_and(|title|
                    ["Sheet1", EVENT.0, DEAL.0, PRICE.0].contains(&title))
            }), "Use a separate blank trial Sheet. This workbook contains other tabs.");
            if tabs.iter().any(|tab| tab["properties"]["title"] == "Sheet1") {
                let values = sheet.call("get_spreadsheet_range", json!({
                    "spreadsheet_id":id,"sheet_name":"Sheet1","range":"'Sheet1'!A1:Z1000",
                    "value_render_option":"FORMULA"
                }))?;
                ensure!(values["range"].as_str().is_some_and(|v| v.starts_with("Sheet1!") || v.starts_with("'Sheet1'!"))
                    && values["values"].as_array().is_none_or(|rows| rows.iter().all(|row|
                        row.as_array().is_some_and(|cells| cells.iter().all(|cell| cell.as_str() == Some("") || cell.is_null())))),
                    "Use a separate blank trial Sheet. Sheet1 is occupied or could not be verified.");
            }
        }
        ensure_tabs(&mut sheet, id)?;
    }
    Ok(())
}


pub fn configure_production(root: &Path) -> Result<()> {
    let settings = config(&root.join("sheet-writer-settings.json"))?;
    let ids = sheet_ids(root)?;
    let mut sheet = Connector::open(&settings)?;
    let objects = ids.as_object().context("missing production Sheet configuration")?;
    ensure!(objects.len() == 1, "production needs one Sheet");
    let id = objects.values().next().and_then(Value::as_str).context("missing production Sheet ID")?;
    let metadata = sheet.call("get_spreadsheet_metadata", json!({"spreadsheet_id":id}))?;
    let tabs = metadata["sheets"].as_array().context("missing Sheet tabs")?;
    ensure!(!tabs.iter().any(|tab| tab["properties"]["title"] == "Trial pricing"),
        "Use a live Sheet without beta tabs. Keep the beta workbook separate.");
    ensure_tabs(&mut sheet, id)?;
    const PARTIES: &str = "Booking parties";
    let header: Row = ["Alias", "Ledger party", "Authorized WhatsApp number"]
        .into_iter().map(|s| json!(s)).collect();
    if !tabs.iter().any(|tab| tab["properties"]["title"] == PARTIES) {
        let gid = 1938416304;
        ensure!(!tabs.iter().any(|tab| tab["properties"]["sheetId"] == gid),
            "reserved Booking parties tab ID is in use");
        sheet.call("batch_update_spreadsheet", json!({"spreadsheet_id":id,"requests":[
            {"addSheet":{"properties":{"sheetId":gid,"title":PARTIES,"gridProperties":{"frozenRowCount":1}}}},
            update(gid,0,&header)
        ]}))?;
    }
    let contacts = sheet.call("get_spreadsheet_range", json!({
        "spreadsheet_id":id, "sheet_name":PARTIES,"range":"'Booking parties'!A1:C",
        "value_render_option":"FORMATTED_VALUE"
    }))?;
    ensure!(contacts["range"].as_str().is_some_and(|s| s.starts_with("'Booking parties'!") || s.starts_with("Booking parties!")),
        "Booking parties readback did not name the correct tab");
    let rows = contacts["values"].as_array().context("missing Booking parties headers")?;
    ensure!(rows.first().and_then(Value::as_array) == Some(&header), "unexpected Booking parties headers");
    let mut aliases = std::collections::BTreeMap::new();
    let mut operators = std::collections::BTreeSet::new();
    for (i, row) in rows.iter().enumerate().skip(1) {
        let alias = row[0].as_str().unwrap_or("").trim().to_lowercase();
        let party = row[1].as_str().unwrap_or("").trim();
        let operator = row[2].as_str().unwrap_or("").trim();
        if alias.is_empty() && party.is_empty() && operator.is_empty() {
            continue;
        }
        if !alias.is_empty() || !party.is_empty() {
            ensure!(!alias.is_empty() && !party.is_empty() && alias.len() <= 100 && party.len() <= 100
                && !alias.chars().any(char::is_control) && !party.chars().any(char::is_control),
                "Invalid party in Booking parties row {}", i+1);
            ensure!(aliases.insert(alias, party.to_owned()).is_none_or(|old| old == party),
                "Conflicting alias in Booking parties row {}", i+1);
            let canonical = party.to_lowercase();
            ensure!(aliases.insert(canonical, party.to_owned()).is_none_or(|old| old == party),
                "Conflicting ledger party in Booking parties row {}", i+1);
        }
        if !operator.is_empty() {
            let phone = operator.trim_end_matches("@s.whatsapp.net").trim_start_matches('+');
            ensure!((8..=15).contains(&phone.len()) && phone.bytes().all(|b| b.is_ascii_digit()),
                "Use an international WhatsApp number in Booking parties row {}", i+1);
            operators.insert(format!("{phone}@s.whatsapp.net"));
        }
    }
    fs::write(root.join("production-parties.json"), serde_json::to_vec(&aliases)?)?;
    fs::write(root.join("production-operators.json"), serde_json::to_vec(&operators)?)?;
    println!("Live Sheet verified. {} party aliases and {} authorized booking numbers loaded.",aliases.len(),operators.len());
    Ok(())
}

pub fn verify(root: &Path) -> Result<()> {
    let cfg = config(&root.join("sheet-writer-settings.json"))?;
    let ids = sheet_ids(root)?;
    let open = |file: &str| {
        Connection::open_with_flags(root.join(file), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    };
    let mirror = open("sheet-writer.db")?;
    let queue = open("delivery.sqlite")?;
    let mut sheet = Connector::open(&cfg)?;
    for p in ["OpenBot", "Orca", "Rakazo"] {
        let Some(id) = ids[p].as_str() else { continue };
        for (title, _, header) in [EVENT, DEAL, PRICE] {
            let actual = read(&mut sheet, id, title, "A1:K1")?;
            ensure!(
                json!(actual) == json!(header),
                "{p} unexpected {title} header"
            );
        }
        let check = |sheet: &mut Connector, tab: Tab, n: i64, expected: Row| -> Result<()> {
            let end = char::from(b'A' + expected.len() as u8 - 1);
            let range = format!("A{n}:{end}{n}");
            let mut actual = read(sheet, id, tab.0, &range)?
                .iter()
                .map(cell)
                .collect::<Row>();
            if actual.len() < expected.len() {
                actual.resize(expected.len(), json!(""));
            }
            if !same_cells(&actual, &expected) {
                let columns = (0..expected.len())
                    .filter(|&i| {
                        !actual
                            .get(i)
                            .is_some_and(|v| same_cells(std::slice::from_ref(v), &expected[i..=i]))
                    })
                    .map(|i| tab.2[i])
                    .collect::<Vec<_>>();
                bail!("{p} {} {range} differs in {}", tab.0, columns.join(", "));
            }
            Ok(())
        };
        let mut synced =
            mirror.prepare("select seq,source from synced where platform=? order by seq desc")?;
        let rows = synced
            .query_map([p], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let (seq, source) = rows.first().context("no verified events")?;
        let (payload, finished): (String, Option<String>) = queue.query_row(
            "select payload,finished from delivery where platform=? and rowid=?",
            params![p, seq],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let msg: Value = serde_json::from_str(&payload)?;
        let raw = pg(format!(
            "select row_to_json(t) from (select source_id,outcome,stored_at from booking_results where platform={} and event_key={}) t;",
            literal(p),
            literal(&key(&payload))
        ))?;
        let record: Value = serde_json::from_str(&raw)?;
        ensure!(
            record["source_id"] == *source && msg["id"] == *source,
            "{p} event identity mismatch"
        );
        let o = &record["outcome"];
        let event = vec![
            json!(source),
            msg["text"].clone(),
            json!(live_status(field(o, "status")?)),
            cell(&o["party"]),
            cell(o.get("customer_reply").unwrap_or(&o["reason"])),
            cell(&o["original_event_id"]),
            cell(&json!(finished)),
            record["stored_at"].clone(),
            json!(p),
        ];
        check(&mut sheet, EVENT, rows.len() as i64 + 1, event)?;
        let last: Option<(i64, String)> = mirror
            .query_row(
                "select row_no,body from positions where platform=? order by row_no desc limit 1",
                [p],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((idx, raw)) = &last {
            check(&mut sheet, DEAL, idx + 1, serde_json::from_str(raw)?)?;
        }
        let mut purchases =
            mirror.prepare("select source,row_no from purchase_rows where platform=?")?;
        let mut remaining = purchases
            .query_map([p], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?;
        let count = remaining.len();
        for (seq, source) in rows {
            if remaining.is_empty() {
                break;
            }
            let raw: String = queue.query_row(
                "select outcome from delivery where platform=? and rowid=?",
                params![p, seq],
                |r| r.get(0),
            )?;
            let o: Value = serde_json::from_str(&raw)?;
            if !matches!(
                o["status"].as_str(),
                Some("purchase_booked" | "purchase_fixed" | "gold_booked" | "gold_fixed")
            ) {
                continue;
            }
            let parent = o["original_event_id"].as_str().unwrap_or(&source);
            if let Some(idx) = remaining.remove(parent) {
                check(
                    &mut sheet,
                    PRICE,
                    idx + 1,
                    pricing_row(parent, p, &o, &o["pricing"]),
                )?;
            }
        }
        ensure!(remaining.is_empty(), "{p} missing stored purchase events");
        println!(
            "{p}: three headers, latest PostgreSQL audit event, {} sale balance row and {count} purchase pricing rows matched",
            usize::from(last.is_some())
        );
    }
    Ok(())
}
