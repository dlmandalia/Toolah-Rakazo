#[path = "measure/sales.rs"]
mod sales;
#[path = "measure/usage.rs"]
mod usage;
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value as V, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};
const HEADER: [&str; 14] = [
    "Message #",
    "Platform",
    "User message",
    "Action",
    "WhatsApp reply body",
    "Native receipt",
    "Submissions",
    "Tokens including retries",
    "Intake to native result (s)",
    "Intake to WhatsApp acknowledgement (s)",
    "Customer send to WhatsApp acknowledgement (s)",
    "PostgreSQL stored",
    "Sheet verified",
    "Expected outcome check",
];
const STAGES: [&str; 10] = [
    "Ingress ms",
    "Native plus validation ms",
    "Report lookup ms (included in native stage)",
    "Before PG ms",
    "PG write and commit ms",
    "Before Sheet write ms",
    "Sheet write ms",
    "Sheet readback ms",
    "WhatsApp dispatch and acknowledgement ms",
    "Overall ms",
];
fn read_db(path: &Path) -> Result<Connection> {
    let d = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    d.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(d)
}
fn hash(t: &str) -> String {
    format!("{:x}", Sha256::digest(t.as_bytes()))
}
fn ms(t: &str) -> Result<i64> {
    Ok(chrono::DateTime::parse_from_rfc3339(t)?.timestamp_millis())
}
fn seconds(n: Option<i64>) -> String {
    n.map(|ms| format!("{}", ms as f64 / 1000.))
        .unwrap_or_default()
}
fn yes(b: bool) -> String {
    if b { "True" } else { "False" }.into()
}
struct Stored {
    begin: i64,
    end: i64,
    pg: bool,
    outcome: V,
}
fn stored(d: &Connection, p: &str, id: &str, run: &str) -> Result<Option<Stored>> {
    let row=d.query_row("select started,finished,pg,outcome from delivery where platform=? and json_extract(payload,'$.id')=? and json_extract(payload,'$.native_trial')=?",params![p,id,run],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?,r.get::<_,String>(3)?))).optional()?;
    row.map(|(b, e, pg, o)| {
        Ok(Stored {
            begin: ms(&b)?,
            end: ms(&e)?,
            pg,
            outcome: serde_json::from_str(&o)?,
        })
    })
    .transpose()
}
fn proposal_matches(proposal: &V, outcome: &V) -> bool {
    if proposal["reply"] != outcome["customer_reply"] {
        return false;
    }
    if let Some(change) = proposal.get("committed_change") {
        return change == outcome;
    }
    match proposal["action"].as_str() {
        Some("ask") => outcome["status"] == "clarification",
        Some("hold") => outcome["status"] == "held",
        Some("rejected") => outcome["status"] == "validation_failed",
        Some("report") => {
            outcome["status"] == "book_report"
                && outcome["report"] == proposal["snapshot"]
                && outcome["metric"] == proposal["metric"]
                && outcome["period"] == proposal["period"]
        }
        Some("balance") => {
            outcome["status"] == "balance"
                && outcome["party"] == proposal["party"]
                && outcome["pending_peti"] == proposal["pending"]
        }
        Some("fix") => {
            outcome["status"] == "demo_fixed"
                && outcome["original_event_id"].is_string()
                && outcome["party"] == proposal["party"]
                && outcome["rates_per_peti"].as_array().is_some_and(|a| {
                    a.last() == Some(&proposal["mcx"])
                        && Some(a.len() as i64) == outcome["fixed_peti"].as_i64()
                })
        }
        Some("book") if !proposal["pricing"].is_null() => {
            matches!(
                outcome["status"].as_str(),
                Some("demo_booked" | "purchase_booked")
            ) && outcome["pricing"] == proposal["pricing"]
                && outcome["party"] == proposal["party"]
        }
        Some("book") => {
            outcome["status"] == "demo_booked"
                && outcome["party"].as_str().map(str::to_uppercase)
                    == proposal["party"].as_str().map(str::to_uppercase)
                && outcome["peti"] == *proposal.get("qty").unwrap_or(&proposal["peti"])
                && outcome["mcx"] == proposal["mcx"]
                && outcome["signed_premium"]
                    == *proposal
                        .get("premium")
                        .unwrap_or(&proposal["signed_premium"])
                && outcome["gst_inclusive_price"] == proposal["full_price"]
                && outcome["fixed_peti"].as_i64()
                    == proposal
                        .get("fixed")
                        .or(proposal.get("peti"))
                        .map_or(Some(0), V::as_i64)
        }
        _ => false,
    }
}
#[derive(Default, serde::Serialize)]
struct Count {
    queued: usize,
    proposals: usize,
    linked_outcomes: usize,
    pg_stored: usize,
    sheet_verified: usize,
    whatsapp_acks: usize,
    expected_pass: Option<usize>,
}
fn confirmation_tokens(
    db: &Connection,
    run: &str,
    platform: &str,
    source: &str,
) -> Result<Option<i64>> {
    let (receipt, prior, attempt): (String, Option<String>, usize) = db.query_row(
        "select receipt,prior,attempt from native_comparison where run=? and platform=? and source=?",
        params![run, platform, source],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if receipt.starts_with("rust:") {
        return Ok(Some(0));
    }
    let mut receipts = vec![(attempt, receipt)];
    if let Some(prior) = prior {
        let prior: V = serde_json::from_str(&prior)?;
        if let Some(receipt) = prior["receipt"].as_str() {
            receipts.push((attempt.saturating_sub(1), receipt.to_owned()));
        }
    }
    let failures: Option<String> = db
        .query_row(
            "select failed_runs from platform_recovery where run=? and platform=? and source=?",
            params![run, platform, source],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(failures) = failures {
        for receipt in serde_json::from_str::<Vec<String>>(&failures)? {
            if !receipts.iter().any(|(_, known)| known == &receipt) {
                receipts.push((attempt, receipt));
            }
        }
    }
    let mut session = None;
    if platform == "Orca" {
        session = receipts
            .first()
            .and_then(|(_, r)| r.split_once('/').map(|(session, _)| session));
    }
    let configured = env::var("BULLION_ORCA_SESSION").ok();
    let usage = usage::Usage::load_for(Some(platform), session.or(configured.as_deref()));
    let mut total = 0i64;
    for (attempt, receipt) in receipts {
        let Some(n) = usage.tokens(platform, source, attempt, &receipt)? else {
            return Ok(None);
        };
        total = total.checked_add(n).context("token count out of range")?;
    }
    Ok(Some(total))
}
fn run() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    if let [mode, platform, turns @ ..] = args.as_slice()
        && mode == "role-tokens"
    {
        ensure!(
            matches!(platform.as_str(), "Orca" | "OpenBot" | "Rakazo"),
            "unknown platform"
        );
        ensure!(
            matches!(turns.len(), 2 | 4),
            "expected one or two tag and receipt pairs"
        );
        let mut total = Some(0i64);
        for pair in turns.chunks_exact(2) {
            let tokens = if platform == "Orca" {
                let (session, _) = pair[1]
                    .split_once('/')
                    .context("missing Orca specialist session")?;
                usage::Usage::load_for(Some(platform), Some(session)).orca_tokens(&pair[0])
            } else {
                usage::Usage::load_for(Some(platform), None).tokens(platform, "", 0, &pair[1])?
            };
            total = total.zip(tokens).and_then(|(a, b)| a.checked_add(b));
            if total.is_none() {
                break;
            }
        }
        println!("{}", json!(total));
        return Ok(());
    }
    if let [mode, root, run, platform, source] = args.as_slice() {
        if mode == "confirmation-tokens" {
            let db = read_db(&Path::new(root).join("delivery.sqlite"))?;
            println!(
                "{}",
                json!(confirmation_tokens(&db, run, platform, source)?)
            );
            return Ok(());
        }
    }

    ensure!(
        matches!(args.as_slice(),[cmd,_] if cmd=="replay")
            || matches!(args.as_slice(),[cmd,_,_] if cmd=="export"||cmd=="purchase"),
        "use bullion-measure replay RUN | export RUN CSV | purchase RUN CSV"
    );
    let mode = &args[0];
    let run = &args[1];
    ensure!(
        !run.is_empty()
            && run
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
        "invalid run name"
    );
    let root = env::var_os("BULLION_ROOT")
        .or_else(|| env::var_os("BULLION_RUNTIME"))
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("LOCALAPPDATA").map(|v| PathBuf::from(v).join("BullionOpenBot/whatsapp"))
        })
        .context("set BULLION_ROOT to the runtime directory")?;
    let d = read_db(&root.join("delivery.sqlite"))?;
    let mirror = read_db(&root.join("sheet-writer.db"))?;
    let starts_file = root.join(format!("{run}.starts.json"));
    let starts = if starts_file.try_exists()? {
        serde_json::from_str::<Vec<i64>>(
            fs::read_to_string(starts_file)?.trim_start_matches('\u{feff}'),
        )?
    } else {
        vec![]
    };
    let mut records = vec![];
    let mut indexes: HashMap<String, usize> = HashMap::new();
    let mut lots: HashMap<String, HashMap<usize, i64>> = HashMap::new();
    let mut totals: BTreeMap<String, Count> = BTreeMap::new();
    let mut mismatches = vec![];
    let usage = (mode != "replay").then(usage::Usage::load);
    let mut query=d.prepare("select platform,source,event,raw,receipt,prior,attempt from native_comparison where run=? order by rowid")?;
    let mut rows = query.query([run])?;
    while let Some(r) = rows.next()? {
        let p: String = r.get(0)?;
        ensure!(
            matches!(p.as_str(), "Orca" | "OpenBot" | "Rakazo"),
            "unexpected platform"
        );
        let id: String = r.get(1)?;
        let event: V = serde_json::from_str(&r.get::<_, String>(2)?)?;
        let proposal = r
            .get::<_, Option<String>>(3)?
            .as_deref()
            .map(serde_json::from_str::<V>)
            .transpose()?
            .unwrap_or(V::Null);
        let receipt = r.get::<_, Option<String>>(4)?;
        let prior = r
            .get::<_, Option<String>>(5)?
            .as_deref()
            .map(serde_json::from_str::<V>)
            .transpose()?;
        let next = indexes.len() + 1;
        let i = *indexes.entry(id.clone()).or_insert(next);
        let delivery = stored(&d, &p, &id, run)?;
        let sheet = mirror
            .query_row(
                "select write_ms,verified_ms,verified_at from synced where platform=? and source=?",
                params![p, id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        let ack = root
            .parent()
            .context("missing training directory")?
            .join("training/sequential")
            .join(hash(&id))
            .join(format!("{p}.sent"));
        let ack = if ack.try_exists()? {
            Some(fs::read_to_string(ack)?.trim().parse::<i64>()?)
        } else {
            None
        };
        let pg = delivery.as_ref().is_some_and(|d| d.pg);
        let verdict = if run == "native50-sales-A" && pg && sheet.is_some() {
            sales::sales(i, &proposal, lots.entry(p.clone()).or_default())?
        } else {
            String::new()
        };
        let linked = delivery
            .as_ref()
            .is_some_and(|d| proposal_matches(&proposal, &d.outcome));
        let tally = totals.entry(p.clone()).or_default();
        tally.queued += 1;
        tally.proposals += usize::from(!proposal.is_null());
        tally.linked_outcomes += usize::from(linked);
        tally.pg_stored += usize::from(pg);
        tally.sheet_verified += usize::from(sheet.is_some());
        tally.whatsapp_acks += usize::from(ack.is_some());
        if run == "native50-sales-A" {
            *tally.expected_pass.get_or_insert(0) += usize::from(verdict == "Pass");
        }
        if delivery.is_some() && !linked {
            mismatches.push(json!({"platform":p,"message":i}));
        }
        let Some(usage) = &usage else { continue };
        let mut receipts = Vec::new();
        if let Some(v) = &prior {
            receipts.push(v["receipt"].as_str());
        }
        if !receipt.as_deref().is_some_and(|r| r.starts_with("rust:")) {
            receipts.push(receipt.as_deref());
        }
        let mut counts = vec![];
        for (j, rc) in receipts.iter().enumerate() {
            if let Some(rc) = rc {
                let count = if p == "Orca" {
                    if let Some((session, _)) = rc.split_once('/') {
                        usage::Usage::load_for(Some("Orca"), Some(session))
                            .tokens(&p, &id, j, rc)?
                    } else {
                        usage.tokens(&p, &id, j, rc)?
                    }
                } else {
                    usage.tokens(&p, &id, j, rc)?
                };
                if let Some(count) = count {
                    counts.push(count);
                }
            }
        }
        let sum = if counts.len() == receipts.len() {
            counts.iter().sum::<i64>().to_string()
        } else {
            String::new()
        };
        let start = starts.get(i - 1).copied();
        let mut row = vec![
            i.to_string(),
            p.clone(),
            event["text"].as_str().unwrap_or("").into(),
            proposal["action"].as_str().unwrap_or("").into(),
            proposal["reply"].as_str().unwrap_or("").into(),
            receipt.clone().unwrap_or_default(),
            receipts.iter().flatten().count().to_string(),
            sum,
            seconds(delivery.as_ref().map(|d| d.end - d.begin)),
            seconds(ack.zip(delivery.as_ref()).map(|(a, d)| a - d.begin)),
            seconds(ack.zip(start).map(|(a, t)| a - t)),
            yes(pg),
            yes(sheet.is_some()),
            verdict,
        ];
        if mode == "purchase" {
            let pg_times = if d.table_exists(None, "purchase_pg_timing")? {
                d.query_row(
                    "select begin_ms,end_ms from purchase_pg_timing where platform=? and source=?",
                    params![p, id],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()?
            } else {
                None
            };
            if let (Some(d), Some((a, b)), Some((write, verify, at)), Some(stop), Some(start)) =
                (delivery, pg_times, sheet, ack, start)
            {
                row.extend(
                    [
                        d.begin - start,
                        d.end - d.begin,
                        d.outcome["report"]["lookup_ms"].as_i64().unwrap_or(0),
                        a - d.end,
                        b - a,
                        at - verify - b,
                        write,
                        verify - write,
                        stop - at,
                        stop - start,
                    ]
                    .map(|n| n.to_string()),
                );
            } else {
                row.resize(HEADER.len() + STAGES.len(), String::new());
            }
        }
        records.push(row);
    }
    ensure!(
        !totals.is_empty(),
        "run contains no native comparison records"
    );
    if mode == "replay" {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({"run":run,"platforms":totals,"proposal_outcome_mismatches":mismatches})
            )?
        );
        if !mismatches.is_empty() {
            bail!("stored proposal and outcome differ")
        }
        return Ok(());
    }
    let out = PathBuf::from(&args[2]);
    let tmp = out.with_file_name(format!(".bullion-measure-{}.tmp", std::process::id()));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let write = || -> Result<()> {
        f.write_all(&[0xef, 0xbb, 0xbf])?;
        let mut w = csv::WriterBuilder::new()
            .terminator(csv::Terminator::CRLF)
            .from_writer(f);
        let mut header = HEADER.to_vec();
        if mode == "purchase" {
            header.extend(STAGES);
        }
        w.write_record(header)?;
        for row in records {
            w.write_record(row)?
        }
        w.flush()?;
        drop(w);
        fs::rename(&tmp, &out)?;
        Ok(())
    };
    let result = write();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
fn main() {
    if let Err(e) = run() {
        eprintln!("Native measurements: {e}");
        std::process::exit(2)
    }
}
