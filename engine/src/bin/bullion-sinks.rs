#[path = "../postgres.rs"]
mod postgres;
#[path = "sinks/connector.rs"]
mod connector;
#[path = "sinks/google.rs"]
mod google;
#[path = "sinks/guha_sheet.rs"]
mod guha_sheet;
#[path = "sinks/projection.rs"]
mod projection;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use wait_timeout::ChildExt;

fn config(path: &Path) -> Result<Value> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(serde_json::from_slice(
        bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
    )?)
}
fn field<'a>(data: &'a Value, key: &str) -> Result<&'a str> {
    data[key]
        .as_str()
        .with_context(|| format!("missing string {key}"))
}
fn timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn key(payload: &str) -> String {
    format!("{:x}", Sha256::digest(payload.as_bytes()))
}
fn same_cells(actual: &[Value], expected: &[Value]) -> bool {
    actual.len() == expected.len()
        && actual.iter().zip(expected).all(|(a, b)| {
            a == b
                || ((a.is_f64() || b.is_f64())
                    && a.is_number()
                    && b.is_number()
                    && a.as_f64() == b.as_f64())
        })
}
fn database(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(30))?;
    Ok(conn)
}
fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let cmd = Command::new(program);
    #[cfg(windows)]
    let cmd = {
        use std::os::windows::process::CommandExt;
        let mut cmd = cmd;
        cmd.creation_flags(0x08000000);
        cmd
    };
    cmd
}
fn pg(sql: String) -> Result<String> {
    let mut child = postgres::command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    let input_task = thread::spawn(move || input.write_all(sql.as_bytes()));
    let output_task = thread::spawn(move || {
        let mut out = String::new();
        output.read_to_string(&mut out).map(|_| out)
    });
    match child.wait_timeout(Duration::from_secs(15))? {
        None => {
            let _ = child.kill();
            let _ = child.wait();
            bail!("PostgreSQL timeout")
        }
        Some(status) => ensure!(status.success(), "PostgreSQL returned {status}"),
    }
    input_task
        .join()
        .map_err(|_| anyhow::anyhow!("psql input interrupted"))??;
    Ok(output_task
        .join()
        .map_err(|_| anyhow::anyhow!("psql output interrupted"))??)
}
fn literal(s: &str) -> String {
    format!(
        "convert_from(decode('{}','base64'),'UTF8')",
        STANDARD.encode(s)
    )
}
fn sheet_ids(root: &Path) -> Result<Value> {
    let ids = config(&root.join("sheets.json"))?;
    let mut seen = std::collections::HashSet::new();
    ensure!(
        ids.as_object().is_some_and(|m| !m.is_empty())
            && ids.as_object().is_some_and(|m| m.iter().all(|(p, value)| ["OpenBot", "Orca", "Rakazo"].contains(&p.as_str()) && value.as_str()
                .and_then(|s| google::sheet_id(s).ok())
                .is_some_and(|id| seen.insert(id)))),
        "configure a distinct spreadsheet for each enabled platform"
    );
    Ok(ids)
}
fn pg_receipt(queue: &Connection, root: &Path, seq: i64, data: &Value) -> Result<()> {
    let mut sql = format!(
        "BEGIN; INSERT INTO booking_results(platform,event_key,source_id,message,outcome,engine_started_at,engine_finished_at) SELECT platform,event_key,source_id,message,outcome,engine_started_at,engine_finished_at FROM jsonb_populate_record(NULL::booking_results,{}::jsonb) ON CONFLICT DO NOTHING;",
        literal(&data.to_string())
    );
    let group = root.join("conversation-test-group.json");
    let src = field(data, "source_id")?;
    let trial = data["message"]["native_trial"].as_str().unwrap_or("");
    if config(&root.join("native-broadcast.json")).is_ok_and(|c| c["production"] == true)
        && trial.starts_with("production-")
    {
        sql.push_str(&format!(
            "INSERT INTO ledger_membership(platform,event_key,book,seq)
             VALUES({},{},'Bullion Booking',{seq}) ON CONFLICT DO NOTHING;",
            literal(field(data, "platform")?), literal(field(data, "event_key")?)
        ));
    } else if group.try_exists()? {
        let group = config(&group)?;
        if src.starts_with(&format!("wa-{}-", group.as_str().context("invalid group")?)) {
            let book = if trial.is_empty() {
                "Bullion Trial"
            } else {
                "Native platform trial"
            };
            sql.push_str(&format!(
                "INSERT INTO ledger_membership(platform,event_key,book,seq)
                 VALUES({},{},{},{seq}) ON CONFLICT DO NOTHING;",
                literal(field(data, "platform")?),
                literal(field(data, "event_key")?),
                literal(book)
            ));
        }
    }
    sql.push_str("COMMIT;");
    let start = timestamp();
    pg(sql)?;
    if !trial.is_empty() {
        queue.execute_batch("create table if not exists purchase_pg_timing(platform text,source text,begin_ms integer,end_ms integer,primary key(platform,source))")?;
        queue.execute(
            "insert or ignore into purchase_pg_timing values(?,?,?,?)",
            params![field(data, "platform")?, src, start, timestamp()],
        )?;
    }
    Ok(())
}
fn export(root: &Path, p: &str) -> Result<()> {
    ensure!(
        ["OpenBot", "Orca", "Rakazo"].contains(&p),
        "unknown platform"
    );
    let queue = database(&root.join("delivery.sqlite"))?;
    let ids = if root.join("sheets.json").try_exists()? {
        Some(sheet_ids(root)?)
    } else {
        None
    };
    let creds = env::var_os("GOOGLE_APPLICATION_CREDENTIALS")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("sheets-account.json"));
    for sink in ["pg", "sheet"] {
        if sink == "sheet" && (ids.is_none() || !creds.is_file()) {
            continue;
        }
        let mut seq = 0;
        loop {
            use rusqlite::OptionalExtension;
            let query = format!(
                "select rowid,payload,outcome,started,finished from delivery
                 where platform=? and rowid>? and outcome is not null and {sink}=0
                    and json_extract(payload,'$.id') not in (select source_id from stopped_delivery_trials)
                 order by rowid limit 1");
            let next = queue
                .query_row(&query, params![p, seq], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })
                .optional()?;
            let Some((row, payload, outcome, started, finished)) = next else {
                break;
            };
            seq = row;
            let mut msg: Value = serde_json::from_str(&payload)?;
            msg.as_object_mut()
                .context("delivery must be an object")?
                .remove("evidence");
            let data = json!({
                "platform": p, "event_key": key(&payload), "source_id": field(&msg,"id")?,
                "message": msg, "outcome": serde_json::from_str::<Value>(&outcome)?,
                "engine_started_at": started, "engine_finished_at": finished
            });
            let res = if sink == "pg" {
                pg_receipt(&queue, root, seq, &data)
            } else {
                let n:i64=queue.query_row("select count(*)+1 from delivery where platform=? and outcome is not null and rowid<=?",params![p,seq],|r|r.get(0))?;
                google::write(&creds, field(ids.as_ref().unwrap(), p)?, n, &data)
            };
            if let Err(e) = res {
                eprintln!("{p} {sink} pending: {e:#}");
                break;
            }
            queue.execute(
                &format!("update delivery set {sink}=1 where rowid=?"),
                [seq],
            )?;
        }
    }
    Ok(())
}
fn main() -> Result<()> {
    let exe = env::current_exe()?;
    let root = env::var_os("BULLION_ROOT")
        .or_else(|| env::var_os("BULLION_RUNTIME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| exe.parent().unwrap().into());
    match env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [verb, p] if verb == "export" => export(&root, p),
        [verb] if verb == "worker" => projection::worker(&root),
        [verb] if verb == "initialize-sheets" => projection::initialize(&root, false),
        [verb] if verb == "initialize-trial-sheets" => projection::initialize(&root, true),
        [verb] if verb == "configure-production-sheets" => projection::configure_production(&root),
        [verb] if verb == "verify-sheets" => projection::verify(&root),
        [verb, sequence] if verb == "sync-guha-event" => guha_sheet::sync(&root, sequence.parse()?),
        [verb] if verb == "verify-guha" => guha_sheet::verify(&root),
        [verb, run] if verb == "reconcile-trial-trades" => {
            projection::reconcile_trial_trades(&root, run)
        }
        _ => bail!("usage: bullion-sinks export PLATFORM | worker | verify-sheets"),
    }
}
