use super::{Config, Event, State, evaluate, postgres};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, env, fs, process::{Command, Stdio}};

fn sql_text(value: &str) -> String {
    format!("convert_from(decode('{}','base64'),'UTF8')", STANDARD.encode(value))
}

fn allocations(state: &State) -> Result<BTreeMap<String, Value>> {
    let mut rows = BTreeMap::new();
    for batch in std::iter::once(state).chain(state.gold.values()) {
        for plan in batch.platforms.values() {
            for allocation in &plan.requests {
                rows.insert(allocation.allocation_id.clone(), json!({
                    "metal": plan.gold_purity.as_ref().map_or_else(|| "Silver".to_owned(), |p| format!("Gold {p}")),
                    "allocation": serde_json::to_value(allocation)?,
                }));
            }
        }
    }
    Ok(rows)
}

fn changes(before: &BTreeMap<String, Value>, after: &BTreeMap<String, Value>) -> Vec<Value> {
    let mut out = Vec::new();
    for (id, allocation) in before {
        if !after.contains_key(id) {
            out.push(json!({"change":"released","record":allocation}));
        }
    }
    for (id, allocation) in after {
        match before.get(id) {
            Some(prior) if prior == allocation => {}
            Some(_) => out.push(json!({"change":"updated","record":allocation})),
            None => out.push(json!({"change":"allocated","record":allocation})),
        }
    }
    out
}

fn confirm_sheet(sequence: i64) -> Result<()> {
    let sink = env::current_exe()?.with_file_name(format!("bullion-sinks{}", env::consts::EXE_SUFFIX));
    let status = Command::new(sink)
        .args(["sync-guha-event", &sequence.to_string()])
        .stdout(Stdio::null())
        .status()?;
    ensure!(status.success(), "Guha saved the event in PostgreSQL and is waiting to verify its Sheet row");
    Ok(())
}

pub(super) fn handle(c: &Config, event: Event) -> Result<BTreeMap<String, String>> {
    // Serialize local delivery mutations. PostgreSQL also compares the
    // revision, so two runtimes cannot commit decisions from stale stock.
    let lock = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(c.storage.join("production-allocation.lock"))?;
    lock.lock()?;
    let installation = sql_text(&c.run);
    let owner: bool = postgres(&format!(
        "select to_json(exists (select 1 from public.toolaah_installation where installation={installation} and edition='Rakazo'));"
    ), &[])?;
    ensure!(owner, "Guha database does not belong to this Rakazo installation");
    let source = format!("wa-{}-{}", event.chat, event.id);
    let id = sql_text(&source);
    let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&event)?));
    let saved: Value = postgres(&format!(
        "select coalesce((select json_build_object('sequence',sequence,'fingerprint',fingerprint,'reply',reply)
            from public.guha_events where installation={installation} and source_id={id}),'null'::json);"
    ), &[])?;
    if !saved.is_null() {
        ensure!(saved["fingerprint"] == fingerprint, "WhatsApp delivery event content changed");
        confirm_sheet(saved["sequence"].as_i64().context("missing delivery sequence")?)?;
        return Ok(serde_json::from_value(saved["reply"].clone())?);
    }
    // A process can stop after generating a workbook but before recording the
    // event. Rebuild such an artifact from the current verified ledger.
    let leftover = c.storage.join("files").join(&event.id);
    if leftover.is_dir() {
        let archive = c.storage.join("uncommitted-exports");
        fs::create_dir_all(&archive)?;
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        fs::rename(leftover, archive.join(format!("{}-{suffix}", event.id)))?;
    }

    let stored: Value = postgres(&format!(
        "select coalesce((select json_build_object('revision',revision,'state',state)
            from public.guha_state where installation={installation}),'null'::json);"
    ), &[])?;
    let revision = stored["revision"].as_i64().unwrap_or(0);
    let state: State = if stored.is_null() { State::default() } else {
        serde_json::from_value(stored["state"].clone())?
    };
    let before = allocations(&state)?;
    let (reply, changed) = evaluate(c, &event, state)?;
    let (snapshot, facts) = if let Some(state) = changed {
        let after = allocations(&state)?;
        let facts = json!({"changes":changes(&before,&after),
            "packing_list":event.pdf.is_some(), "reply_status":reply.get("_status")});
        (serde_json::to_value(state)?, facts)
    } else {
        (stored.get("state").cloned().unwrap_or(serde_json::to_value(State::default())?),
         json!({"changes":[],"packing_list":event.pdf.is_some(),"reply_status":reply.get("_status")}))
    };
    let snapshot = sql_text(&serde_json::to_string(&snapshot)?);
    let facts = sql_text(&serde_json::to_string(&facts)?);
    let stored_reply = sql_text(&serde_json::to_string(&reply)?);
    let fingerprint = sql_text(&fingerprint);
    let sequence: i64 = postgres(&format!(
        "WITH state_write AS (
            INSERT INTO public.guha_state(installation, revision, state)
            SELECT {installation}, {revision}+1, ({snapshot})::jsonb
             WHERE {revision}=0 OR EXISTS(SELECT 1 FROM public.guha_state WHERE installation={installation})
            ON CONFLICT(installation) DO UPDATE SET revision=excluded.revision, state=excluded.state
             WHERE guha_state.revision={revision}
            RETURNING installation
         ), event_write AS (
            INSERT INTO public.guha_events(installation,source_id,fingerprint,reply,facts)
            SELECT installation,{id},{fingerprint},({stored_reply})::jsonb,({facts})::jsonb FROM state_write
            RETURNING sequence
         ) SELECT coalesce((SELECT sequence FROM event_write),0);"
    ), &[])?;
    ensure!(sequence > 0, "Guha state advanced during this request. The delivery queue will retry.");
    confirm_sheet(sequence)?;
    Ok(reply)
}
