#[path = "../../postgres.rs"]
mod postgres;
#[path = "live_store.rs"]
mod live_store;
use super::{packing, pdf, planner, workbook};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::LazyLock,
    time::Instant,
};

const PLATFORMS: [&str; 1] = ["Rakazo"];
const BOOK: &str = "Native platform trial";
static REDO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^redo delivery for (.+?), ([0-9]+) peti[.! ]*$").unwrap());
static VARIATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(.+?)\s+(?:(?:ka|ke|ki)\s+|(?:for|weight)\s+)?(?:difference|extra weight|short weight|shortfall)\s+(?:ko\s+)?(.+?)(?:\s+(?:pe|par)\s+(?:kar do|fix karo))?[.!]?$"
).unwrap()
});
static RELEASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:please )?(?:cancel|release|deallocate) (?:this |the )?allocation[.! ]*$")
        .unwrap()
});
static CARRY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:please )?carry (?:forward (?:the |this )?shortfall|(?:the |this )?shortfall forward)[.! ]*$").unwrap()
});
static COMBINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:please )?(?:add|combine) (?:the )?(?:previous |carried )?shortfall(?: with (?:this|today's) (?:one|shortfall|difference))?(?: and fix (.+?))[.! ]*$").unwrap()
});
static GOLD_WEIGHT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(\d+(?:\.\d+)?)\s*(g|grams?|kg|kilos?|bars?|pieces?)\b").unwrap()
});
static GOLD_REDO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^redo delivery for (.+?),\s*(.+?)[.! ]*$").unwrap());

static GOLD_PROFORMA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:please )?(?:send|create) (?:the )?proforma(?: invoice)? (?:for )?(.+?)[.! ]*$",
    )
    .unwrap()
});
static DELIVERY_BALANCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:please )?(?:(?:show (?:me )?)?(?:delivery balance|pending delivery)|how much delivery is (?:left|pending))(?: for (.+?))?[.!? ]*$").unwrap()
});
static OTHER_DELIVERY_ACTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:receiv(?:e|ed|ing)|receipt|purchase|inward|dispatch(?:ed|ing)?)\b").unwrap()
});

fn master(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.trim_end_matches(['.', '!', '?']) == "master allocation"
        || ((lower.contains("allocation excel") || lower.contains("allocation file"))
            && ["send", "share", "bhej", "bana"]
                .iter()
                .any(|verb| lower.contains(verb)))
}

#[derive(Deserialize)]
struct Config {
    run: String,
    chat: String,
    senders: Vec<String>,
    storage: PathBuf,
    template: PathBuf,
    #[serde(default)]
    production: bool,
}
impl Config {
    fn book(&self) -> &'static str {
        if self.production { "Bullion Booking" } else { BOOK }
    }
}
#[derive(Deserialize, Serialize)]
pub struct Event {
    chat: String,
    sender: String,
    id: String,
    text: String,
    pdf: Option<PathBuf>,
    quoted_id: Option<String>,
    #[serde(default)]
    edited: bool,
    #[serde(default)]
    forwarded: bool,
    #[serde(default)]
    quoted: bool,
}
#[derive(Default, Serialize, Deserialize)]
struct State {
    manifest: Option<Value>,
    platforms: BTreeMap<String, planner::Plan>,
    finalized: bool,
    #[serde(default)]
    references: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    questions: BTreeMap<String, String>,
    #[serde(default)]
    exported: HashSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    gold: BTreeMap<String, State>,
}

fn send(replies: &mut BTreeMap<String, String>, platform: &str, heading: &str, body: String) {
    replies.insert(
        platform.to_owned(),
        format!("{heading} · Guha · {platform}*\n{body}"),
    );
}

fn label(a: &planner::Allocation, purity: Option<&str>) -> String {
    let metal = purity.map_or_else(|| "Silver".to_owned(), |p| format!("Gold {p}"));
    format!(
        "*{} · {metal} · Allocation #{}*",
        a.party,
        &a.allocation_id[..8]
    )
}

fn gold_command(text: &str, purity: &str) -> Result<String> {
    let text = packing::GOLD_PURITY.replace_all(text, " ");
    let mut weights = GOLD_WEIGHT.captures_iter(&text);
    let m = weights
        .next()
        .context("give the Gold weight in grams, kg, or bars")?;
    ensure!(weights.next().is_none(), "give one unambiguous Gold weight");
    let weight: Decimal = m[1].parse()?;
    let unit = m[2].to_ascii_lowercase();
    let kg = if matches!(unit.as_str(), "kg" | "kilo" | "kilos") {
        weight
    } else if unit.starts_with('g') {
        weight / Decimal::from(1000)
    } else {
        ensure!(
            weight.fract().is_zero(),
            "give fractional Gold bars by exact weight"
        );
        weight
            * if purity == "999" {
                Decimal::new(1, 1)
            } else {
                Decimal::ONE
            }
    };
    packing::units(&kg.to_string())?;
    let span = m.get(0).unwrap().range();
    let mut command = text.into_owned();
    command.replace_range(span, &format!("{kg} kg"));
    Ok(command.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn display_weight(kg: &str, purity: Option<&str>) -> String {
    if purity.is_some()
        && let Ok(weight) = kg.parse::<Decimal>()
        && weight < Decimal::ONE
    {
        return format!("{} g", (weight * Decimal::from(1000)).normalize());
    }
    format!("{kg} kg")
}

fn bar_count(a: &planner::Allocation) -> usize {
    a.bookings.iter().map(|b| b.bars.len()).sum()
}

fn close_question(
    s: &mut State,
    replies: &mut BTreeMap<String, String>,
    platform: &str,
    allocation: &str,
    chat: &str,
) {
    if let Some(id) = s.questions.remove(allocation) {
        replies.insert(format!("_resolved_{platform}"), format!("wa-{chat}-{id}"));
    }
}

fn stock(manifest: &Value, plans: &[planner::Allocation]) -> Result<Vec<packing::Bar>> {
    let all: packing::Manifest = serde_json::from_value(manifest.clone())?;
    let used: HashSet<_> = plans
        .iter()
        .flat_map(|a| &a.bookings)
        .flat_map(|b| &b.bars)
        .map(|b| b.id.to_ascii_uppercase())
        .collect();
    Ok(all
        .bars
        .into_iter()
        .filter(|b| !used.contains(&b.id.to_ascii_uppercase()))
        .collect())
}

fn open_bookings(mut lots: Value, allocations: &[planner::Allocation]) -> Result<Value> {
    let mut consumed = HashMap::<_, i64>::new();
    for b in allocations.iter().flat_map(|a| &a.bookings) {
        *consumed.entry(b.reference.as_str()).or_default() += packing::units(&b.requested_kg)?;
    }
    for lot in lots.as_array_mut().context("missing booking lots")? {
        let reference = lot["reference"]
            .as_str()
            .context("missing booking reference")?;
        let remaining = packing::units(
            lot["remaining_kg"]
                .as_str()
                .context("missing booking weight")?,
        )?;
        let used = consumed.remove(reference).unwrap_or(0);
        ensure!(
            used <= remaining,
            "an allocated booking changed; review its reservation before continuing"
        );
        lot["remaining_kg"] = json!(packing::kg(remaining - used));
    }
    ensure!(
        consumed.is_empty(),
        "an allocated booking was cancelled or its pricing changed. Review the reservation before continuing"
    );
    Ok(lots)
}
fn bookings(config: &Config, purity: Option<&str>) -> Result<BTreeMap<String, Value>> {
    let book = config.book();
    let run = &config.run;
    let scoped = |alias: &str| {
        if config.production {
            format!("starts_with({alias}.message->>'native_trial', 'production-{run}-')")
        } else {
            format!("{alias}.message->>'native_trial'='{run}'")
        }
    };
    let b_scope = scoped("b");
    let v_scope = scoped("v");
    let sql = if let Some(purity) = purity {
        ensure!(matches!(purity, "999" | "995"), "invalid Gold purity");
        format!(
            r#"
          WITH lots AS (
            SELECT b.platform,b.source_id,m.seq,b.message->>'booking_date' AS day,
                   b.outcome->>'party' AS party,
                   coalesce(f.outcome->'pricing',b.outcome->'pricing') AS price
            FROM booking_results b JOIN ledger_membership m USING(platform,event_key)
            LEFT JOIN LATERAL (
              SELECT v.outcome FROM booking_results v JOIN ledger_membership x USING(platform,event_key)
              WHERE v.platform=b.platform AND x.book=m.book AND {v_scope}
                AND v.outcome->>'original_event_id'=b.source_id AND v.outcome->>'status'='gold_fixed'
              ORDER BY x.seq DESC LIMIT 1
            ) f ON true
            WHERE b.platform IN ('Orca','OpenBot','Rakazo') AND m.book='{book}' AND {b_scope}
              AND b.outcome->>'status'='gold_booked' AND b.outcome#>>'{{pricing,purity}}'='{purity}'
          ), priced AS (
            SELECT platform,json_agg(json_build_object(
              'reference',source_id,'party',party,'booked_on',day,'sequence',seq,
              'remaining_kg',price->>'kg','side','sale',
              'pricing',json_build_object('gross',((price->>'inclusive_rate')::numeric*100)::text)
            ) ORDER BY seq) AS entries FROM lots
            WHERE price->>'side'='sale' AND nullif(price->>'inclusive_rate','') IS NOT NULL
            GROUP BY platform
          )
          SELECT json_object_agg(p.name,coalesce(priced.entries,'[]'::json))
          FROM (VALUES ('Orca'),('OpenBot'),('Rakazo')) p(name) LEFT JOIN priced ON platform=p.name;
        "#
        )
    } else {
        format!(
            r#"
        WITH full_lots AS (
          SELECT b.platform, b.source_id, coalesce(b.outcome->>'original_event_id',b.source_id) AS original,
            b.outcome, b.message->>'booking_date' AS booked_on, m.seq,
            coalesce(ch.outcome->>'peti',b.outcome->>'peti')::int AS peti,
            coalesce(ch.outcome->'rates_per_peti',b.outcome->'rates_per_peti') AS rates,
            coalesce(ch.outcome->>'pending_peti',b.outcome->>'pending_peti','0')::int AS pending
          FROM booking_results b JOIN ledger_membership m USING(platform,event_key)
          LEFT JOIN LATERAL (
            SELECT v.outcome FROM booking_results v JOIN ledger_membership x USING(platform,event_key)
            WHERE v.platform=b.platform AND {v_scope}
              AND v.outcome->>'original_event_id'=b.source_id
              AND v.outcome->>'status' IN ('trial_void','trial_modify','demo_fixed')
            ORDER BY x.seq DESC LIMIT 1
          ) ch ON true
          WHERE b.platform IN ('Orca','OpenBot','Rakazo') AND m.book='{book}' AND {b_scope}
            AND b.outcome->>'status'='demo_booked' AND ch.outcome->>'status' IS DISTINCT FROM 'trial_void'
        ), rate_lots AS (
          SELECT l.*, part.start, part.qty, part.rate
          FROM full_lots l CROSS JOIN LATERAL (
            SELECT min(ord)::bigint AS start, count(*)::int AS qty, rate
            FROM (
              SELECT rate, ord, ord - row_number() OVER (PARTITION BY rate ORDER BY ord) AS tranche
              FROM jsonb_array_elements_text(coalesce(l.rates,'[]'::jsonb)) WITH ORDINALITY a(rate,ord)
            ) contiguous
            GROUP BY rate,tranche
            UNION ALL
            SELECT 0, l.peti, l.outcome->>'mcx' WHERE l.rates IS NULL
          ) part
          WHERE l.peti>0 AND l.pending=0
            AND (l.rates IS NULL OR jsonb_array_length(l.rates)=l.peti)
        )
        SELECT json_object_agg(p.name,coalesce(l.lots,'[]'::json)) FROM
        (VALUES ('Orca'),('OpenBot'),('Rakazo')) p(name)
        LEFT JOIN (
        SELECT platform,json_agg(json_build_object(
          'reference',original || CASE WHEN start>0 THEN '#rate-' || start ELSE '' END,
          'party',outcome->>'party','booked_on',booked_on,'sequence',
          coalesce((SELECT min(m.seq) FROM booking_results b JOIN ledger_membership m USING(platform,event_key)
            WHERE b.platform=rate_lots.platform AND b.source_id=original),seq)*100+start,
          'remaining_kg',(qty*30)::text,'side','sale',
          'pricing',json_build_object('gross',outcome->>'gst_inclusive_price','mcx',rate,'premium',outcome->>'signed_premium')
        ) ORDER BY seq,start) AS lots FROM rate_lots GROUP BY platform
        ) l ON l.platform=p.name;
    "#
        )
    };
    postgres(&sql, &[])
}

fn postgres<T: serde::de::DeserializeOwned>(sql: &str, vars: &[(&str, &str)]) -> Result<T> {
    let mut command = postgres::command();
    for (name, value) in vars {
        command.args(["-v", &format!("{name}={value}")]);
    }
    let mut p = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    p.stdin.take().unwrap().write_all(sql.as_bytes())?;
    let out = p.wait_with_output()?;
    ensure!(
        out.status.success(),
        "could not verify this trial's bookings in PostgreSQL"
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn delivery_balance(s: &State, c: &Config, party: Option<&str>) -> Result<BTreeMap<String, String>> {
    use chrono::{DateTime, FixedOffset, Utc};
    use std::fmt::Write as _;
    let now = DateTime::<Utc>::from(std::time::SystemTime::now());
    let today = now.with_timezone(&FixedOffset::east_opt(19_800).unwrap()).date_naive();
    let date = today.to_string();
    let wanted = party.map(planner::party);
    let weight = |kg: Decimal, gold: bool| {
        if gold && kg > Decimal::ZERO && kg < Decimal::ONE {
            format!("{} g", (kg * Decimal::from(1000)).normalize())
        } else {
            format!("{} kg", kg.normalize())
        }
    };
    let mut replies = BTreeMap::new();
    for platform in PLATFORMS {
        let rows: Vec<Value> = postgres(include_str!("../../report.sql"), &[
            ("book",c.book()), ("platform",platform), ("run",if c.production { "" } else { &c.run }), ("day",""), ("end",&date),
            ("through",""), ("metal",""), ("party",""),
        ])?;
        let mut totals = BTreeMap::<(String, &str), (&str, Decimal)>::new();
        for row in &rows {
            if row["side"] != "sale" { continue; }
            for lot in row["bookings"].as_array().context("invalid delivery balance lots")? {
                let name = lot["party"].as_str().context("missing booking party")?;
                if wanted.as_ref().is_some_and(|key| *key != planner::party(name)) { continue; }
                let metal = match (lot["metal"].as_str(), lot["purity"].as_str()) {
                    (Some("gold"), Some("999")) => "Gold 999",
                    (Some("gold"), Some("995")) => "Gold 995",
                    (Some("silver"), _) => "Silver",
                    _ => continue,
                };
                totals.entry((planner::party(name),metal)).or_insert((name,Decimal::ZERO)).1 += lot["kg"].to_string().parse::<Decimal>()?;
            }
        }
        let mut body = format!("_As of {}_", today.format("%d %b %Y"));
        let mut displayed = 0;
        for ((key, metal),(name,booked)) in totals {
            let batch = match metal { "Gold 999" => s.gold.get("999"), "Gold 995" => s.gold.get("995"), _ => Some(s) };
            let allocated = batch.and_then(|b| b.platforms.get(platform)).into_iter()
                .flat_map(|plan| &plan.requests).filter(|a| planner::party(&a.party) == key)
                .try_fold(Decimal::ZERO, |sum, a| Ok::<_, anyhow::Error>(sum + a.requested_kg.parse::<Decimal>()?))?;
            let gold = metal != "Silver";
            if displayed == 12 {
                write!(body,"\n\nShowing 12 party and metal balances. Ask for a specific party.")?;
                break;
            }
            displayed += 1;
            write!(body,"\n\n*{name} · {metal}*\n• Booked · {}\n• Allocated against bookings · {}", weight(booked,gold), weight(allocated,gold))?;
            if allocated > booked {
                write!(body,"\n⚠️ Allocations exceed the current booking balance. Review the booking changes.")?;
            } else {
                write!(body,"\n• *Awaiting allocation · {}*", weight(booked-allocated,gold))?;
            }
        }
        if displayed == 0 {
            write!(body,"\n\nNo matching sales bookings.")?;
        } else {
            write!(body,"\n\n_Dispatch status is unavailable in this trial._")?;
        }
        send(&mut replies, platform, "🚚 *DELIVERY BALANCE", body);
    }
    replies.insert("_status".into(),"delivery_verified".into());
    Ok(replies)
}
fn process(
    s: &mut State,
    c: &Config,
    e: &Event,
    purity: Option<&str>,
    packing_list: Option<packing::Manifest>,
) -> Result<BTreeMap<String, String>> {
    let mut replies = BTreeMap::new();
    let mut needs_fixing = false;
    let mut links = BTreeMap::new();
    let quoted = e
        .quoted_id
        .as_ref()
        .and_then(|id| s.references.get(id))
        .cloned();
    let redo = REDO.captures(&e.text);
    let gold_redo = purity.and_then(|_| GOLD_REDO.captures(&e.text));
    let modifying = redo.is_some() || gold_redo.is_some();
    let metal = purity.map_or_else(|| "Silver".to_owned(), |p| format!("Gold {p}"));
    let document_request = packing::GOLD_PURITY.replace_all(&e.text, " ");
    let proforma = purity.and_then(|_| GOLD_PROFORMA.captures(document_request.trim()));
    let release = RELEASE.is_match(&e.text);
    let combined = COMBINE.captures(e.text.trim());
    let carry = CARRY.is_match(e.text.trim());
    let natural = if carry || combined.is_some() {
        None
    } else {
        VARIATION.captures(e.text.trim())
    };
    let named_fix = e
        .text
        .strip_prefix("Fixing:")
        .and_then(|v| v.split_once('|'))
        .or_else(|| {
            natural
                .as_ref()
                .map(|m| (m.get(1).unwrap().as_str(), m.get(2).unwrap().as_str()))
        });
    let quoted_fix = e.quoted_id.is_some()
        && ["mcx ", "direct ", "outright ", "fix at ", "fix it at "]
            .iter()
            .any(|prefix| e.text.trim().to_ascii_lowercase().starts_with(prefix));

    if let Some(incoming) = packing_list {
        packing::validate(&incoming)?;
        let count = incoming.bars.len();
        let kg = incoming
            .printed_kg
            .as_deref()
            .context("missing packing list weight")?;
        let note = format!(
            "*Packing list #{} · {metal}*\n{count} {} · {kg} kg verified\nReady for allocation.",
            &e.id[e.id.len().saturating_sub(8)..],
            if count == 1 { "bar" } else { "bars" }
        );
        if let Some(previous) = &mut s.manifest {
            let mut current: packing::Manifest = serde_json::from_value(previous.clone())?;
            let ids: HashSet<_> = current
                .bars
                .iter()
                .map(|b| b.id.to_ascii_uppercase())
                .collect();
            let repeats = incoming
                .bars
                .iter()
                .filter(|b| ids.contains(&b.id.to_ascii_uppercase()))
                .count();
            if repeats == count
                && incoming.bars.iter().all(|b| {
                    current
                        .bars
                        .iter()
                        .any(|old| old.id.eq_ignore_ascii_case(&b.id) && old.kg == b.kg)
                })
            {
                for p in PLATFORMS {
                    send(
                        &mut replies,
                        p,
                        "↩️ *ALREADY RECORDED",
                        "This packing list is already available for allocation.".into(),
                    );
                }
            } else {
                ensure!(
                    repeats == 0,
                    "some bars already exist in the stock pool. Send the new list with unique bar IDs."
                );
                let page_offset = current.bars.iter().map(|b| b.page).max().unwrap_or(0);
                current.source.push_str(" + ");
                current.source.push_str(&incoming.source);
                current
                    .bars
                    .extend(incoming.bars.into_iter().map(|mut bar| {
                        bar.page += page_offset;
                        bar
                    }));
                let total = current.bars.iter().try_fold(0i64, |sum, b| {
                    Ok::<_, anyhow::Error>(sum + packing::units(&b.kg)?)
                })?;
                current.printed_count = Some(current.bars.len());
                current.printed_kg = Some(packing::kg(total));
                packing::validate(&current)?;
                *previous = serde_json::to_value(current)?;
            }
        } else {
            s.manifest = Some(serde_json::to_value(incoming)?);
        }
        if replies.is_empty() {
            for p in PLATFORMS {
                send(&mut replies, p, "📄 *PACKING LIST VERIFIED", note.clone());
            }
        }
        if let Some(manifest) = &s.manifest {
            for plan in s.platforms.values_mut() {
                plan.unallocated = stock(manifest, &plan.requests)?;
            }
        }
    } else if let Some(request) = proforma {
        let party = request.get(1).unwrap().as_str().trim();
        let party_key = planner::party(party);
        let folder = c.storage.join("files").join(&e.id);
        fs::create_dir_all(&folder)?;
        let ledger = bookings(c, purity)?;
        let mut exported = Vec::new();
        for p in PLATFORMS {
            let plan = s
                .platforms
                .get(p)
                .context("allocate this Gold booking before requesting a proforma")?;
            open_bookings(ledger[p].clone(), &plan.requests)?;
            let target = folder.join(format!("{p}.pdf"));
            if !target.exists() {
                let staging = target.with_extension("pending.pdf");
                workbook::write_gold_proforma(&staging, plan, party)?;
                fs::rename(staging, &target)?;
            }
            exported.extend(
                plan.requests
                    .iter()
                    .filter(|a| planner::party(&a.party) == party_key)
                    .map(|a| a.allocation_id.clone()),
            );
            replies.insert(p.into(),format!("guha-proforma:{p}\n*{party} · {metal}*\nProforma draft PDF attached.\nPayment confirmation is required before issuing a delivery order."));
        }
        s.exported.extend(exported);
    } else if master(&e.text) {
        ensure!(
            PLATFORMS
                .iter()
                .all(|p| s.platforms.get(*p).is_some_and(|plan| {
                    !plan.requests.is_empty()
                        && plan.requests.iter().all(|a| a.fixing_question.is_none())
                })),
            "finish the open weight fixings before requesting the master Excel"
        );
        let folder = c.storage.join("files").join(&e.id);
        fs::create_dir_all(&folder)?;
        let started = Instant::now();
        if PLATFORMS
            .iter()
            .any(|p| !folder.join(format!("{p}.xlsx")).exists())
        {
            let ledger = bookings(c, purity)?;
            for p in PLATFORMS {
                open_bookings(ledger[p].clone(), &s.platforms[p].requests)?;
            }
        }
        std::thread::scope(|scope| -> Result<()> {
            let workers: Vec<_> = PLATFORMS
                .iter()
                .map(|p| {
                    let target = folder.join(format!("{p}.xlsx"));
                    let plan = &s.platforms[*p];
                    scope.spawn(move || {
                        if !target.exists() {
                            let staged = target.with_extension("pending.xlsx");
                            workbook::write_invoice_ready(&c.template, &staged, plan)?;
                            fs::rename(staged, target)?;
                        }
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .collect();
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("Excel worker stopped"))??;
            }
            Ok(())
        })?;
        for p in PLATFORMS {
            replies.insert(p.into(), format!("guha-xlsx:{p}\n*Batch #{} · {metal}*\nMaster workbook attached · {} allocations\nExcel ready in {:.2} s",
                &e.id[e.id.len().saturating_sub(8)..], s.platforms[p].requests.len(), started.elapsed().as_secs_f64()));
        }
        s.exported.extend(
            s.platforms
                .values()
                .flat_map(|plan| &plan.requests)
                .map(|a| a.allocation_id.clone()),
        );
        s.finalized = true;
    } else if carry || combined.is_some() || named_fix.is_some() || quoted_fix {
        ensure!(
            purity.is_none(),
            "Gold allocation requires the exact booking weight. There is no Gold weight difference to price."
        );
        for p in PLATFORMS {
            let allocations = &mut s
                .platforms
                .get_mut(p)
                .context("send a delivery allocation first")?
                .requests;
            let index = if e.quoted_id.is_some() {
                let target = quoted
                    .as_ref()
                    .and_then(|q| q.get(p))
                    .context("reply to Guha's current weight question for that allocation")?;
                allocations
                    .iter()
                    .position(|a| &a.allocation_id == target)
                    .context("that allocation changed. Reply to the current weight question")?
            } else {
                let (party, _) = named_fix
                    .context("tap Reply on Guha's weight question to identify the allocation")?;
                let mut matches = allocations.iter().enumerate().filter(|(_, a)| {
                    a.fixing_question.is_some()
                        && planner::party(&a.party) == planner::party(party.trim())
                });
                let index = matches
                    .next()
                    .context("there is no matching open weight question")?
                    .0;
                ensure!(
                    matches.next().is_none(),
                    "there is more than one open weight question. Reply to the one you want to fix."
                );
                index
            };
            let target = &allocations[index];
            if let Some((party, _)) = named_fix {
                ensure!(
                    planner::party(&target.party) == planner::party(party.trim()),
                    "the named party differs from the quoted allocation"
                );
            }
            ensure!(
                target.fixing_question.is_some()
                    || combined.is_some() && target.settlement.is_none(),
                "there is no unresolved weight difference for this delivery"
            );
            let id = target.allocation_id.clone();
            let party = target.party.clone();
            let current: Decimal = target.variation_kg.parse()?;
            let mut total = current;
            let mut carried_from = Vec::new();
            if combined.is_some() {
                let already_used: HashSet<_> =
                    allocations.iter().flat_map(|a| &a.carried_from).collect();
                for a in &allocations[..index] {
                    if planner::party(&a.party) == planner::party(&party)
                        && a.settlement
                            .as_ref()
                            .is_some_and(|x| matches!(x.pricing, planner::Pricing::CarryForward))
                        && !already_used.contains(&a.allocation_id)
                    {
                        total += a.variation_kg.parse::<Decimal>()?;
                        carried_from.push(a.allocation_id.clone());
                    }
                }
                ensure!(
                    !carried_from.is_empty(),
                    "there is no open carried shortfall for this party"
                );
                ensure!(
                    !total.is_zero(),
                    "the carried and current weights offset exactly. Confirm a metal settlement before closing them."
                );
            }
            let rewritten;
            let rate = if carry {
                "carry forward the shortfall"
            } else if let Some(combo) = &combined {
                let rate = combo.get(1).unwrap().as_str();
                if rate.to_ascii_lowercase().starts_with("at ") {
                    rewritten = format!("fix {rate}");
                    &rewritten
                } else {
                    rate
                }
            } else {
                named_fix.map_or(e.text.as_str(), |(_, rate)| rate)
            };
            let fix = planner::interpret_fixing(serde_json::from_value(json!({
                "allocation_id":id, "party":party, "variation_kg":total.to_string(), "text":rate.trim()
            }))?)?;
            fix.validate(&id, &total.to_string())?;
            let a = &mut allocations[index];
            let title = label(a, purity);
            if matches!(fix.pricing, planner::Pricing::CarryForward) {
                ensure!(
                    carried_from.is_empty(),
                    "give a rate to close the combined shortfall"
                );
                send(
                    &mut replies,
                    p,
                    "📝 *SHORTFALL CARRIED FORWARD",
                    format!("{title}\n{} kg recorded as metal owed.", total.abs()),
                );
            } else {
                let breakdown = if carried_from.is_empty() {
                    String::new()
                } else {
                    format!(
                        "Prior shortfall {} kg · Current difference {current:+} kg\n",
                        (total - current).abs()
                    )
                };
                let kind = if total.is_sign_negative() {
                    "Shortfall"
                } else {
                    "Excess"
                };
                send(
                    &mut replies,
                    p,
                    "👍 *WEIGHT PRICE CONFIRMED",
                    format!(
                        "{title}\n{breakdown}{kind} {} kg · {}\nAllocation ready for proforma.",
                        total.abs(),
                        fix.pricing.description()
                    ),
                );
            }
            a.carried_from = carried_from;
            a.settlement = Some(fix);
            a.fixing_question = None;
            close_question(s, &mut replies, p, &id, &e.chat);
        }
    } else {
        ensure!(
            !OTHER_DELIVERY_ACTION.is_match(&e.text),
            "this trial can allocate sales stock. Purchase receiving and dispatch confirmation require their own workflows"
        );
        ensure!(
            e.quoted_id.is_none() || release || modifying,
            "send a new allocation as a new message, or explicitly say which quoted allocation to change"
        );
        let manifest = s
            .manifest
            .as_ref()
            .context("send the packing list PDF to start allocation")?
            .clone();
        let requests = if release {
            Vec::new()
        } else {
            let replacement = redo
                .as_ref()
                .map(|m| format!("{} ko {} peti delivery", &m[1], &m[2]));
            let replacement = gold_redo
                .as_ref()
                .map(|m| format!("{} ko {} delivery", &m[1], &m[2]))
                .or(replacement);
            let command = replacement
                .as_deref()
                .unwrap_or_else(|| e.text.strip_prefix("Delivery:").unwrap_or(&e.text));
            let gold;
            let command = if let Some(purity) = purity {
                gold = gold_command(command, purity)?;
                gold.as_str()
            } else {
                command
            };
            let requests = planner::command_requests(command.trim())?;
            ensure!(
                requests.len() == 1,
                "send one delivery party and quantity at a time"
            );
            requests
        };
        let request = requests.first().map(serde_json::to_value).transpose()?;
        let mut ledger = if release {
            BTreeMap::new()
        } else {
            bookings(c, purity)?
        };
        for p in PLATFORMS {
            let mut removed = None;
            if release || modifying {
                let previous = s
                    .platforms
                    .get_mut(p)
                    .context("which existing allocation should I change?")?;
                let target = if let Some(q) = &quoted {
                    let id = q.get(p).context("reply to the original allocation")?;
                    previous
                        .requests
                        .iter()
                        .position(|a| &a.allocation_id == id)
                } else if !release && e.quoted_id.is_none() {
                    let party = request
                        .as_ref()
                        .and_then(|r| r["party"].as_str())
                        .unwrap_or("");
                    let mut matches = previous
                        .requests
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| planner::party(&a.party) == planner::party(party));
                    let target = matches.next().map(|(i, _)| i);
                    ensure!(
                        matches.next().is_none(),
                        "reply to the specific allocation to change"
                    );
                    target
                } else {
                    None
                }
                .context("reply to the current allocation to identify what to release or change")?;
                let a = &previous.requests[target];
                ensure!(
                    a.settlement.is_none() && !s.exported.contains(&a.allocation_id),
                    "this allocation has a recorded settlement or was exported. It needs review before changing it"
                );
                if let Some(r) = &request {
                    ensure!(
                        planner::party(r["party"].as_str().unwrap_or(""))
                            == planner::party(&a.party),
                        "the named party differs from the quoted allocation"
                    );
                }
                let a = previous.requests.remove(target);
                previous.unallocated = stock(&manifest, &previous.requests)?;
                close_question(s, &mut replies, p, &a.allocation_id, &e.chat);
                if release {
                    let count = bar_count(&a);
                    let stock_unit = if count == 1 { "bar" } else { "bars" };
                    send(
                        &mut replies,
                        p,
                        "🛑 *ALLOCATION CANCELLED",
                        format!(
                            "{}\n{count} {stock_unit} released. The booking remains open.",
                            label(&a, purity)
                        ),
                    );
                    continue;
                }
                removed = Some(a.requested_kg);
            }
            let old = s.platforms.get(p);
            let prior = old.map(|plan| plan.requests.as_slice()).unwrap_or_default();
            let request = request.as_ref().context("missing delivery request")?;
            let party = request["party"].as_str().unwrap_or("");
            if removed.is_none() {
                ensure!(
                    !prior
                        .iter()
                        .any(|a| planner::party(&a.party) == planner::party(party)
                            && a.fixing_question.is_some()),
                    "this party already has an allocation awaiting a weight reply. Quote it to finish or change it."
                );
            }
            let used: Vec<_> = prior
                .iter()
                .flat_map(|a| &a.bookings)
                .flat_map(|b| &b.bars)
                .map(|b| &b.id)
                .collect();
            ensure!(
                !stock(&manifest, prior)?.is_empty(),
                "there are no unreserved bars. Send the next packing list"
            );
            let mut plan = planner::plan(serde_json::from_value(json!({
                "platform":p,"book":c.book(),"side":"sale","manifest":manifest,
                "bookings":open_bookings(ledger.remove(p).context("missing verified platform booking rows")?,prior)?,"unavailable_bars":used,"requests":requests
            }))?)?;
            let a = &mut plan.requests[0];
            a.allocation_id = format!(
                "{:x}",
                Sha256::digest(format!("{}:{}", e.id, a.allocation_id))
            );
            let variation: Decimal = a.variation_kg.parse()?;
            let requested = packing::units(&a.requested_kg)?;
            ensure!(
                !variation.is_sign_negative()
                    || bar_count(a) >= ((requested - 1) / packing::KG_PER_PETI + 1) as usize,
                "not enough eligible bars. Send the next packing list"
            );
            let count = bar_count(a);
            let mut detail = format!(
                "{}\nBooked *{}*\nAllocated *{count} {} · {}*",
                label(a, purity),
                display_weight(&a.requested_kg, purity),
                if count == 1 { "bar" } else { "bars" },
                display_weight(&a.allocated_kg, purity)
            );
            if let Some(old) = &removed {
                detail.push_str(&format!("\nChanged from {old} kg. Previous bars released."));
            }
            let heading = if a.fixing_question.is_some() {
                needs_fixing = true;
                s.questions.insert(a.allocation_id.clone(), e.id.clone());
                let kind = if variation.is_sign_negative() {
                    "Shortfall"
                } else {
                    "Excess"
                };
                detail.push_str(&format!(
                    "\n{kind} *{} kg*\nTap *Reply* with the MCX-based or outright rate.",
                    variation.abs()
                ));
                if removed.is_some() {
                    "✏️ *ALLOCATION MODIFIED · WEIGHT PRICE NEEDED"
                } else {
                    "❓ *WEIGHT PRICE NEEDED"
                }
            } else {
                detail.push_str("\nWeight difference *0.000 kg*");
                if removed.is_some() {
                    "✏️ *ALLOCATION MODIFIED"
                } else {
                    "✅ *ALLOCATION CONFIRMED"
                }
            };
            links.insert(p.to_owned(), a.allocation_id.clone());
            send(&mut replies, p, heading, detail);
            if let Some(old) = s.platforms.get_mut(p) {
                old.requests.append(&mut plan.requests);
                old.unallocated = plan.unallocated;
            } else {
                s.platforms.insert(p.into(), plan);
            }
        }
    }
    if !links.is_empty() {
        s.references.insert(e.id.clone(), links);
    }
    replies.insert(
        "_status".into(),
        if needs_fixing {
            "clarification"
        } else {
            "delivery_verified"
        }
        .into(),
    );
    Ok(replies)
}

pub fn handle(path: &Path, e: Event) -> Result<BTreeMap<String, String>> {
    let c: Config = serde_json::from_str(fs::read_to_string(path)?.trim_start_matches('\u{feff}'))?;
    ensure!(
        e.chat == c.chat && c.senders.contains(&e.sender),
        "allocation trial is restricted to the verified owner in the test group"
    );
    let valid_id = |id: &str| {
        !id.is_empty()
            && id.len() <= 100
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    ensure!(
        valid_id(&e.id) && e.quoted_id.as_deref().is_none_or(valid_id),
        "invalid trial event ID"
    );
    fs::create_dir_all(&c.storage)?;
    if c.production {
        ensure!(c.run.len() == 12 && c.run.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid production installation identity");
        return live_store::handle(&c, e);
    }
    ensure!(c.run.starts_with("guha-whatsapp-")
        && c.run.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'), "invalid trial ID");
    let mut db = Connection::open(c.storage.join("trial.db"))?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS state(run TEXT PRIMARY KEY,state TEXT NOT NULL); CREATE TABLE IF NOT EXISTS replies(run TEXT,id TEXT,reply TEXT NOT NULL,PRIMARY KEY(run,id));")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(previous) = tx
        .query_row(
            "SELECT reply FROM replies WHERE run=? AND id=?",
            params![c.run, e.id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok(serde_json::from_str(&previous)?);
    }
    let old = tx
        .query_row("SELECT state FROM state WHERE run=?", [&c.run], |r| {
            r.get::<_, String>(0)
        })
        .optional()?;
    let state: State = old
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default();
    let (replies, changed) = evaluate(&c, &e, state)?;
    if let Some(changed) = changed {
        tx.execute(
            "INSERT INTO state VALUES(?,?) ON CONFLICT(run) DO UPDATE SET state=excluded.state",
            params![c.run, serde_json::to_string(&changed)?],
        )?;
    }
    tx.execute(
        "INSERT INTO replies VALUES(?,?,?)",
        params![c.run, e.id, serde_json::to_string(&replies)?],
    )?;
    tx.commit()?;
    Ok(replies)
}

fn evaluate(c: &Config, e: &Event, mut state: State) -> Result<(BTreeMap<String,String>, Option<State>)> {
    let report = e.pdf.is_none().then(|| DELIVERY_BALANCE.captures(e.text.trim())).flatten();
    let result = (|| -> Result<_> {
        ensure!(
            !e.edited && (e.pdf.is_some() || (!e.forwarded && (!e.quoted || e.quoted_id.is_some()))),
            "send a fresh delivery instruction, or reply to the original allocation in this group"
        );
        if let Some(request) = &report {
            return delivery_balance(&state, &c, request.get(1).map(|m| m.as_str().trim()));
        }
        let manifest = e.pdf.as_deref().map(pdf::read).transpose()?;
        if let Some(list) = &manifest {
            packing::validate(list)?;
        }
        let purities = packing::gold_purities(&e.text);
        ensure!(
            purities.len() <= 1,
            "send a separate delivery request for each Gold purity"
        );
        let named = purities.into_iter().next().map(str::to_owned);
        let quoted = e.quoted_id.as_ref().and_then(|id| {
            state
                .gold
                .iter()
                .find(|(_, batch)| batch.references.contains_key(id))
                .map(|(purity, _)| purity.clone())
        });
        let file_purity = manifest.as_ref().and_then(|m| m.gold_purity.clone());
        let purity = file_purity.clone().or(quoted.clone()).or(named.clone());
        ensure!(
            [file_purity, quoted, named]
                .iter()
                .flatten()
                .all(|x| Some(x) == purity.as_ref()),
            "the quoted allocation or packing-list purity differs from the request"
        );
        if let Some(purity) = &purity {
            ensure!(
                manifest
                    .as_ref()
                    .is_none_or(|m| m.gold_purity.as_ref() == Some(purity)),
                "the PDF itself must clearly identify its Gold purity for verified stock"
            );
            if let Some(incoming) = &manifest {
                let ids: HashSet<_> = incoming
                    .bars
                    .iter()
                    .map(|b| b.id.to_ascii_uppercase())
                    .collect();
                for (other, batch) in &state.gold {
                    if other != purity
                        && let Some(previous) = &batch.manifest
                    {
                        let previous: packing::Manifest = serde_json::from_value(previous.clone())?;
                        ensure!(
                            !previous
                                .bars
                                .iter()
                                .any(|bar| ids.contains(&bar.id.to_ascii_uppercase())),
                            "a bar ID is already recorded under a different Gold purity"
                        );
                    }
                }
            }
            process(
                state.gold.entry(purity.clone()).or_default(),
                &c,
                &e,
                Some(purity),
                manifest,
            )
        } else {
            ensure!(
                !e.text
                    .split(|ch: char| !ch.is_alphabetic())
                    .any(|w| w.eq_ignore_ascii_case("gold")),
                "confirm Gold 999 or Gold 995 for this delivery"
            );
            process(&mut state, &c, &e, None, manifest)
        }
    })();
    let replies = match result {
        Ok(replies) => return Ok((replies, report.is_none().then_some(state))),
        Err(error) => {
            let detail = error.to_string();
            let (heading, status, guidance) = if e.pdf.is_some() {
                (
                    "❓ *PACKING LIST NEEDS REVIEW",
                    "clarification",
                    "Check the bar IDs and total weight, then send a corrected PDF.",
                )
            } else if detail.starts_with("send the packing list") {
                (
                    "⏳ *PACKING LIST NEEDED",
                    "clarification",
                    "Send the packing list PDF to start allocation.",
                )
            } else if detail.contains("unreserved bars") || detail.contains("not enough eligible") {
                (
                    "⏳ *MORE STOCK NEEDED",
                    "clarification",
                    "Send the next packing list to continue.",
                )
            } else if detail.contains("no exact whole-bar match")
                || detail.contains("gold bars cannot match")
            {
                (
                    "⏳ *ALLOCATION ON HOLD",
                    "clarification",
                    "Send exact-weight bars of the same Gold purity.",
                )
            } else if detail.contains("which open booking")
                || detail.contains("kg open in this ledger")
            {
                (
                    "⏳ *ALLOCATION ON HOLD",
                    "clarification",
                    "Confirm the booking reference and that its MCX rate is fixed.",
                )
            } else if detail.contains("could not verify")
                || detail.contains("Excel worker")
                || master(&e.text) && !detail.starts_with("finish the open")
            {
                (
                    "⚠️ *ALLOCATION NEEDS REVIEW",
                    "delivery_unverified",
                    "Please quote this message when following up.",
                )
            } else {
                (
                    "❓ *REPLY NEEDED",
                    "clarification",
                    "Tap *Reply* or quote the specific allocation to clarify.",
                )
            };
            let mut result = BTreeMap::new();
            for p in PLATFORMS {
                send(
                    &mut result,
                    p,
                    heading,
                    if detail == guidance {
                        guidance.to_owned()
                    } else {
                        format!("{detail}.\n{guidance}")
                    },
                );
            }
            result.insert("_status".into(), status.into());
            result
        }
    };
    Ok((replies, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quoted_combined_fix_prices_an_open_carry_once() -> Result<()> {
        let mut s = State::default();
        for p in PLATFORMS {
            let plan: planner::Plan = serde_json::from_value(json!({
                "platform":p,"book":BOOK,"side":"sale","source":"fixture",
                "requests":[
                    {"allocation_id":format!("old-{p}"),"party":"NORTHSTAR","requested_kg":"30","allocated_kg":"29.8","variation_kg":"-0.2","bookings":[],"fixing_question":"Weight rate?","settlement":null},
                    {"allocation_id":format!("new-{p}"),"party":"NORTHSTAR","requested_kg":"30","allocated_kg":"29.7","variation_kg":"-0.3","bookings":[],"fixing_question":"Weight rate?","settlement":null}
                ],
                "unallocated":[]
            }))?;
            for (key, source) in [("old", "question1"), ("new", "question2")] {
                let id = format!("{key}-{p}");
                s.references
                    .entry(source.into())
                    .or_default()
                    .insert(p.into(), id.clone());
                s.questions.insert(id, source.into());
            }
            s.platforms.insert(p.into(), plan);
        }
        let c = Config {
            production: false,
            run: "guha-whatsapp-test".into(),
            chat: "group".into(),
            senders: vec!["owner".into()],
            storage: PathBuf::new(),
            template: PathBuf::new(),
        };
        let event = |id: &str, quoted: &str, text: &str| Event {
            chat: c.chat.clone(),
            sender: "owner".into(),
            id: id.into(),
            text: text.into(),
            pdf: None,
            quoted_id: Some(quoted.into()),
            edited: false,
            forwarded: false,
            quoted: true,
        };
        let before = serde_json::to_value(&s).unwrap();
        for (quote, text) in [
            (None, "Receive 1 peti from Northstar"),
            (None, "Dispatch 1 peti to Northstar"),
            (Some("q1"), "Northstar ko 1 peti delivery"),
        ] {
            let mut unsafe_request = event("scope", "q1", text);
            unsafe_request.quoted_id = quote.map(str::to_owned);
            assert!(process(&mut s,&c,&unsafe_request,None,None).is_err(),"{text}");
            assert_eq!(serde_json::to_value(&s).unwrap(),before);
        }
        let carried = process(
            &mut s,
            &c,
            &event("carry", "question1", "Carry the shortfall forward."),
            None,
            None,
        )?;
        for platform in PLATFORMS {
            assert_eq!(carried[&format!("_resolved_{platform}")], "wa-group-question1");
        }
        let combined = event(
            "fix",
            "question2",
            "Combine previous shortfall with today's shortfall and fix at 160000/kg.",
        );
        let fixed = process(&mut s, &c, &combined, None, None)?;
        for platform in PLATFORMS {
            assert_eq!(fixed[&format!("_resolved_{platform}")], "wa-group-question2");
        }
        for plan in s.platforms.values() {
            let [first, second] = plan.requests.as_slice() else {
                panic!("expected two separate deliveries")
            };
            assert!(matches!(
                first.settlement.as_ref().unwrap().pricing,
                planner::Pricing::CarryForward
            ));
            assert_eq!(second.carried_from, [first.allocation_id.as_str()]);
            assert_eq!(second.variation_kg, "-0.3");
            assert_eq!(
                second
                    .settlement
                    .as_ref()
                    .unwrap()
                    .variation_kg
                    .parse::<Decimal>()?,
                Decimal::new(-5, 1)
            );
        }
        assert!(process(&mut s, &c, &combined, None, None).is_err());
        Ok(())
    }
}
