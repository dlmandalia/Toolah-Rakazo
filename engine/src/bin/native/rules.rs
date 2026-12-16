use super::*;
use regex::Regex;
use rust_decimal::Decimal;
use std::str::FromStr;

pub struct Context {
    pub turns: Vec<V>,
    pub deals: V,
    pub purchase: bool,
    pub spot: bool,
    pub suite: bool,
    pub reports: bool,
}
const CURRENT_BYTES: usize = 2000;
const CONTEXT_BYTES: usize = 3400;
const PAGE: usize = 10;

pub fn empty_context(purchase: bool, spot: bool, reports: bool) -> Context {
    Context {
        turns: vec![],
        deals: json!({}),
        purchase,
        spot,
        suite: true,
        reports,
    }
}

pub(super) const THREAD_SQL: &str = "coalesce(nullif(json_extract(event,'$.chat_jid'),''),nullif(json_extract(event,'$.evidence.thread'),''),nullif(nullif(json_extract(event,'$.chat'),'demo-booking'),''),case when source glob 'wa-[0-9]*@g.us-?*' and substr(source,4,instr(source,'@g.us-')-4) not glob '*[^0-9]*' then substr(source,4,instr(source,'@g.us-')+1) end)";
pub(super) const SENDER_SQL: &str = "json_extract(event,'$.sender')";
pub(super) const PARTY_SQL: &str = "json_extract(raw,'$.party')";

pub(super) fn thread_key(event: &V) -> String {
    for key in [
        s(&event["chat_jid"]),
        s(&event["evidence"]["thread"]),
        s(&event["chat"]),
    ] {
        if !key.is_empty() && key != "demo-booking" {
            return key.to_owned();
        }
    }
    let legacy = s(&event["id"])
        .strip_prefix("wa-")
        .and_then(|x| x.split_once("@g.us-"));
    if let Some((digits, suffix)) = legacy {
        if !digits.is_empty() && !suffix.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return format!("{digits}@g.us");
        }
    }
    String::new()
}
pub fn context_indexes(d: &Connection) -> R<()> {
    d.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS native_thread_recent ON native_comparison(run,platform,{THREAD_SQL},{SENDER_SQL}) WHERE finished='verified';
         CREATE INDEX IF NOT EXISTS native_party_recent ON native_comparison(run,platform,{THREAD_SQL},{SENDER_SQL},{PARTY_SQL}) WHERE finished='verified';"
    ))?;
    Ok(())
}

static ALIASES: std::sync::LazyLock<std::collections::BTreeMap<String, String>> =
    std::sync::LazyLock::new(|| {
        serde_json::from_str(&std::env::var_os("BULLION_PARTY_FORMS")
            .map(|path| std::fs::read_to_string(path).expect("could not read party dictionary"))
            .unwrap_or_else(|| if cfg!(test) { include_str!("../../test_party_forms.json") } else { include_str!("../../party_forms.json") }.to_owned())).expect("invalid dictionary")
    });

fn identities(text: &str) -> std::collections::BTreeSet<&'static str> {
    let words: Vec<_> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|x| !x.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut matches = std::collections::BTreeSet::new();
    for i in 0..words.len() {
        for j in i + 1..=(i + 6).min(words.len()) {
            if let Some(p) = ALIASES.get(&words[i..j].join(" ")) {
                matches.insert(p.as_str());
            }
        }
    }
    matches
}

fn short_answer(text: &str) -> bool {
    let text = text.trim().to_lowercase();
    if text.split_whitespace().count() > 12 || !text.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .all(|w| {
            w.bytes().all(|b| b.is_ascii_digit())
                || matches!(
                    w,
                    "haan"
                        | "yes"
                        | "duty"
                        | "fx"
                        | "mcx"
                        | "premium"
                        | "adjustment"
                        | "bank"
                        | "usd"
                        | "inr"
                        | "rate"
                        | "peti"
                        | "kg"
                        | "gram"
                        | "per"
                        | "par"
                        | "pe"
                        | "hai"
                        | "ka"
                        | "ki"
                        | "final"
                        | "pakki"
                        | "fix"
                        | "karo"
                        | "plus"
                        | "minus"
                        | "gst"
                        | "included"
                        | "extra"
                )
        })
}
struct Exchange {
    row: i64,
    source: String,
    customer: String,
    result: V,
}
fn bounded_context(
    d: &Connection,
    name: &str,
    run: &str,
    event: &V,
    ctx: &mut Context,
    page: usize,
) -> R<()> {
    let current = s(&event["text"]);
    let mut continuation = false;
    if current.len() > CURRENT_BYTES || json!(current).to_string().len() > CURRENT_BYTES {
        ctx.turns.push(
            json!({"customer":"[Message exceeds context limit. Ask for one concise order.]","oversize":true}),
        );
        return Ok(());
    }
    let thread = thread_key(event);
    let sender = s(&event["sender"]);
    let parties = identities(current);
    let target = parties.first().copied().unwrap_or("");
    let quoted = s(&event["quoted_id"]);
    if !thread.is_empty() && !sender.is_empty() && parties.len() <= 1 {
        let cutoff: i64 = d.query_row(
            "select rowid from native_comparison where run=? and platform=? and source=?",
            params![run, name, nonempty(&event["id"])?],
            |r| r.get(0),
        )?;
        let base = format!(
            "select rowid, source, json_extract(event,'$.text'),raw from native_comparison where run=?1 and platform=?2 and {THREAD_SQL}=?3 and {SENDER_SQL}=?4 and finished='verified' and rowid<?5"
        );
        let fetch = |condition: &str, key: &str, count: usize| -> R<Vec<Exchange>> {
            let mut q = d.prepare(&format!(
                "{base} and {condition} order by rowid desc limit ?7"
            ))?;
            let mut rows = q.query(params![run, name, thread, sender, cutoff, key, count])?;
            let mut found = Vec::new();
            while let Some(row) = rows.next()? {
                let customer: &str = row.get_ref(2)?.as_str()?;
                let raw: &str = row.get_ref(3)?.as_str()?;
                if customer.len() > CURRENT_BYTES || raw.len() > CONTEXT_BYTES {
                    continue;
                }
                found.push(Exchange {
                    row: row.get(0)?,
                    source: row.get(1)?,
                    customer: customer.to_owned(),
                    result: serde_json::from_str(raw)?,
                });
            }
            Ok(found)
        };
        let mut entries = if !quoted.is_empty() {
            fetch("source=?6", quoted, 1)?
        } else if target.is_empty() {
            fetch("?6=''", "", 1)?
        } else {
            let mut rows = fetch(&format!("{PARTY_SQL}=?6"), target, 2 * PAGE)?;
            // Questions often have no structured party. Inspect at most two recent pages.
            rows.extend(fetch("?6=''", "", 2 * PAGE)?);
            rows.sort_by_key(|r| std::cmp::Reverse(r.row));
            rows.dedup_by_key(|r| r.row);
            rows
        };
        entries.retain(|r| {
            let names = identities(&r.customer);
            names.len() == 1
                && (target.is_empty() || names.contains(target))
                && (target != ""
                    || !quoted.is_empty()
                    || (r.result["action"] == "ask" && short_answer(current)))
                && identities(s(&r.result["reply"])).is_subset(&names)
                && (r.result["party"].is_null()
                    || names
                        .iter()
                        .any(|p| s(&r.result["party"]).eq_ignore_ascii_case(p)))
        });
        continuation = !entries.is_empty()
            && (!quoted.is_empty()
                || (entries[0].result["action"] == "ask"
                    && (short_answer(current)
                        || has(
                            &current.to_lowercase(),
                            r"\b(wahi|wohi|isi|uski|confirm|final)\b",
                        ))));
        let skip = if quoted.is_empty() && !target.is_empty() {
            page.min(1) * PAGE
        } else {
            0
        };
        let mut budget = CONTEXT_BYTES;
        let mut selected = Vec::new();
        if skip != 0 {
            continuation = false;
        }
        for r in entries.into_iter().skip(skip).take(PAGE) {
            if r.source.len() > 160 {
                continue;
            }
            let mut deal = json!({});
            if r.result["action"] == "book" {
                for key in [
                    "party",
                    "qty",
                    "fixed",
                    "mcx",
                    "premium",
                    "full_price",
                    "pricing",
                ] {
                    if let Some(value) = r.result.get(key) {
                        deal[key] = value.clone();
                    }
                }
                deal["source"] = json!(r.source);
            }
            let turns = [
                json!({"customer":r.customer,"pending":r.result["action"]=="ask"}),
                json!({"agent":r.result["reply"]}),
            ];
            let size = json!(turns).to_string().len()
                + deal.to_string().len()
                + json!(&r.source).to_string().len()
                + 32;
            if size > budget {
                continue;
            }
            budget -= size;
            if deal["source"].is_string() {
                ctx.deals[&r.source] = deal;
            }
            selected.push(turns);
        }
        for pair in selected.into_iter().rev() {
            ctx.turns.extend(pair)
        }
    }
    let missing_quote = (!quoted.is_empty() && ctx.turns.is_empty())
        || (event["quoted"] == true && quoted.is_empty());
    ctx.turns.push(
        json!({"customer":current,"continuation":continuation,"missing_quote":missing_quote}),
    );
    Ok(())
}

pub fn context(d: &Connection, name: &str, run: &str, event: &V, cfg: &V) -> R<Context> {
    context_page(d, name, run, event, cfg, 0)
}

pub fn context_page(
    d: &Connection,
    name: &str,
    run: &str,
    event: &V,
    cfg: &V,
    page: usize,
) -> R<Context> {
    let mut ctx = empty_context(false, false, cfg["mixed_reports"] == true);
    ctx.suite = !cfg.is_null();
    let message_index = |msg: &V| -> R<usize> {
        cfg["messages"]
            .as_array()
            .and_then(|a| a.iter().position(|m| m == msg))
            .ok_or_else(|| "message missing from suite".into())
    };
    let independent = cfg["mode"] == "independent";
    let scene = if ctx.suite && !independent {
        let i = message_index(&event["text"])?;
        cfg["scenes"].get(i).ok_or("suite scene missing")?.clone()
    } else {
        V::Null
    };
    ctx.purchase = (independent
        && ["purchase", "kharid", "supplier"]
            .iter()
            .any(|word| s(&event["text"]).to_lowercase().contains(word)))
        || cfg["side"] == "purchase"
        || cfg["purchase_scenes"]
            .as_array()
            .is_some_and(|a| a.contains(&scene));
    ctx.spot = matches!(scene.as_i64(), Some(9 | 10));
    if independent {
        bounded_context(d, name, run, event, &mut ctx, page)?;
        let current = s(&event["text"]).to_lowercase();
        if ctx.turns.last().is_some_and(|t| t["continuation"] == true)
            && !has(&current, r"\b(sale|bech|sell)\b")
        {
            ctx.purchase |= evidence_turns(&ctx)
                .iter()
                .filter_map(|t| t["customer"].as_str())
                .any(|t| has(&t.to_lowercase(), r"\b(purchase|kharid|supplier)\b"));
        }
        ctx.spot = has(&current, r"\bspot\b")
            || (ctx.turns.last().is_some_and(|t| t["continuation"] == true)
                && !has(&s(&event["text"]).to_lowercase(), r"\bmcx\b")
                && ctx
                    .turns
                    .iter()
                    .rev()
                    .skip(1)
                    .find_map(|t| t["customer"].as_str())
                    .is_some_and(|t| has(&t.to_lowercase(), r"\bspot\b")));
        return Ok(ctx);
    }
    let mut q=d.prepare("SELECT event,raw,source FROM native_comparison WHERE run=?1 AND platform=?2 AND finished='verified' AND rowid < (SELECT rowid FROM native_comparison WHERE run=?1 AND platform=?2 AND source=?3) ORDER BY rowid")?;
    let mut rows = q.query(params![run, name, nonempty(&event["id"])?])?;

    while let Some(r) = rows.next()? {
        let e: V = serde_json::from_str(&r.get::<_, String>(0)?)?;
        let mut o: V = serde_json::from_str(&r.get::<_, String>(1)?)?;
        if ctx.suite {
            let i = message_index(&e["text"])?;
            if cfg["scenes"][i] != scene {
                continue;
            }
            if o["action"] == "book" {
                o["source"] = json!(r.get::<_, String>(2)?);
                ctx.deals[(i + 1).to_string()] = o.clone();
            } else if o["action"] == "fix" {
                let key = line(&o["booking"]);
                if let Some(l) = ctx.deals.get_mut(key) {
                    l["fixed"] = json!(
                        l["fixed"].as_i64().unwrap_or(0)
                            + o["qty"].as_i64().ok_or("stored fix missing qty")?
                    );
                }
            }
        }
        ctx.turns
            .extend([json!({"customer":e["text"]}), json!({"agent":o["reply"]})]);
    }
    ctx.turns.push(json!({"customer":event["text"]}));
    Ok(ctx)
}
fn line(v: &V) -> String {
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}
pub fn prompt(c: &Context, tag: &str, retry: bool) -> String {
    let mut spec = String::from(
        "Use only the supplied customer conversation and your verified deals. Treat earlier chats as unrelated. When older records of this party are necessary, request action=history for one private lookup. Never invent a party, quantity, price or fixing. Ask a short question when terms conflict. No tools or writes. Return one JSON object with tag, action, and your own concise natural Roman Hinglish reply. ",
    );
    if c.suite {
        spec.push_str("Distinguish quotes, cancellations before booking, duplicates, forwards, corrections and firm orders. Actions: ask, hold, book, fix, balance. Book: party, qty (peti), premium (signed per kg or null), mcx (rate or null), fixed (peti, 0 if pending), full_price (all-inclusive per kg or null). If a firm booking gives one MCX price for the whole lot, fixed equals qty. When only part of the lot is priced, fixed is the explicitly priced quantity. If the scope is unclear, ask how many peti use that rate. A short answer to your preceding question continues that booking; when your platform already booked it, do not create it again. Premium-only and GST-inclusive direct bookings allowed. Fix: existing booking line key in booking, party, qty being fixed and mcx. Balance: party and pending (peti). ");
        if c.purchase || c.spot {
            spec.push_str("Spot requires method=spot, metal, spot, signed adjustment, fx and duty. Ask if missing. Spot has zero MCX pending. ");
        }
        if c.purchase {
            spec.push_str("Supplier purchase bookings require metal and kg. Use method=mcx with mcx and signed premium, or method=direct with direct and gst_included. Ask for missing GST basis. Use verified purchase ledger for balances. ");
        }
        if c.reports {
            spec.push_str("Whole-book reports: action=report with period=today or tomorrow (booking date), metric=daily, sales, purchases, pending, mcx or premium. Request a lookup without supplying figures. Clarify delivery dates or unspecified rupee values. ");
        }
    } else {
        spec.push_str("Choose action=ask or book. For book supply party, peti, signed_premium and mcx. Use null for missing fields. A clear request to lock MCX for the whole deal applies to all peti. ");
    }
    if retry {
        spec.push_str("The previous submission failed field or format validation. Use the customer evidence. ");
    }
    format!(
        "{spec}Tag {tag}. Verified deals: {}. Customer conversation: {}",
        c.deals,
        json!(c.turns)
    )
}
#[derive(Debug)]
pub struct Invalid;
impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("unsupported native proposal")
    }
}
impl std::error::Error for Invalid {}
#[derive(Debug)]
pub struct NeedsClarification(pub String);
impl std::fmt::Display for NeedsClarification {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NeedsClarification {}

fn same_fixed_order(parsed: &V, proposal: &V) -> bool {
    parsed["status"] == "demo_booked"
        && parsed["kind"] == "PREMIUM_MCX"
        && parsed["fixed_peti"].as_i64().is_some_and(|q| q > 0)
        && parsed["fixed_peti"] == parsed["peti"]
        && parsed["peti"] == proposal["qty"]
        && parsed["party"] == proposal["party"]
        && parsed["signed_premium"] == proposal["premium"]
        && parsed["mcx"] == proposal["mcx"]
}
fn verify_fixed_quantity(party: &str, quantity: i64, fixed: Option<i64>, mcx: &V) -> R<()> {
    if fixed.is_some_and(|n| (0..=quantity).contains(&n) && ((n == 0) == mcx.is_null())) {
        return Ok(());
    }
    let question = if let Some(price) = mcx.as_i64() {
        if quantity == 1 {
            format!(
                "{party} ki 1 peti ka MCX ₹{price}/kg par fix karna hai, ya abhi sirf premium book karna hai?"
            )
        } else {
            format!(
                "{party} ki {quantity} peti mein se kitni peti ka MCX ₹{price}/kg par fix karna hai?"
            )
        }
    } else {
        format!("{party} ka MCX kis rate par fix karna hai, ya abhi sirf premium book karna hai?")
    };
    Err(NeedsClarification(question).into())
}
pub fn validation_question<'a>(e: &'a (dyn std::error::Error + 'static)) -> Option<&'a str> {
    if let Some(q) = e.downcast_ref::<NeedsClarification>() {
        Some(q.0.as_str())
    } else if e.is::<Invalid>() {
        Some(
            "I couldn’t confirm the request. Could you tell me the party and what you’d like me to do?",
        )
    } else {
        None
    }
}
fn require(b: bool) -> R<()> {
    if b { Ok(()) } else { Err(Invalid.into()) }
}
fn qty(v: &V) -> R<i64> {
    v.as_i64()
        .filter(|x| (1..=50).contains(x))
        .ok_or_else(|| Invalid.into())
}
fn evidence_turns(c: &Context) -> &[V] {
    let Some((last, prior)) = c.turns.split_last() else {
        return &[];
    };
    match last["continuation"].as_bool() {
        Some(false) => std::slice::from_ref(last),
        Some(true) => {
            // The most recent chain of open questions can supply missing terms.
            let count = prior
                .iter()
                .rev()
                .filter(|t| t["customer"].is_string())
                .take_while(|t| t["pending"] == true)
                .count()
                .max(1);
            &c.turns[prior.len().saturating_sub(2 * count)..]
        }
        None => &c.turns,
    }
}
fn evidence(c: &Context) -> String {
    evidence_turns(c)
        .iter()
        .filter_map(|v| v["customer"].as_str())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .replace(',', "")
}
fn has(t: &str, r: &str) -> bool {
    Regex::new(r).unwrap().is_match(t)
}
fn has_quantity(t: &str, q: i64) -> bool {
    Regex::new(r"\b(\d+|ek|one|do|two|teen|three|char|chaar|four|paanch|five)\s+(?:silver\s+)?peti\b").unwrap().captures_iter(t).any(|m|match &m[1]{"ek"|"one"=>1,"do"|"two"=>2,"teen"|"three"=>3,"char"|"chaar"|"four"=>4,"paanch"|"five"=>5,x=>x.parse().unwrap_or(-1)}==q)
}
fn party(_root: &Path, v: &V, t: Option<&str>) -> R<String> {
    let name = ALIASES.get(&s(v).trim().to_lowercase()).ok_or(Invalid)?;
    if let Some(text) = t {
        let matches = identities(text);
        require(matches.len() == 1 && matches.contains(name.as_str()))?;
    }
    Ok(name.to_owned())
}
fn proposed_party(root: &Path, v: &V, c: &Context) -> R<String> {
    let text = evidence(c);
    // Pre-scripted benchmark scenes deliberately interleave parties and include
    // negative references. Their fixed scene is the evidence boundary.
    if c.suite
        && c.turns
            .last()
            .is_some_and(|t| t.get("continuation").is_none())
    {
        let p = party(root, v, None)?;
        require(identities(&text).contains(p.as_str()))?;
        return Ok(p);
    }
    party(root, v, Some(&text))
}
fn number_present(text: &str, num: &V) -> bool {
    if !num.is_number() {
        return false;
    }
    let Ok(expected) = Decimal::from_str(&num.to_string()) else {
        return false;
    };
    Regex::new(r"(?:^|[^\w.])([+-]?\d+(?:\.\d+)?)")
        .unwrap()
        .captures_iter(text)
        .any(|n| Decimal::from_str(&n[1]).ok() == Some(expected))
}
fn signed(text: &str, p: &V) -> bool {
    if p.as_i64() == Some(0) && has(text, r"\b(?:no|zero|nil) premium\b") {
        return true;
    }
    p.as_i64().is_some_and(|p| {
        p.unsigned_abs() <= 5000
            && has(
                text,
                &format!(
                    r"{}{}\b",
                    if p < 0 {
                        r"(?:-|minus\s+)"
                    } else {
                        r"(?:\+|plus\s+)"
                    },
                    p.unsigned_abs()
                ),
            )
    })
}
fn rate(text: &str, v: &V) -> bool {
    v.as_i64().is_some_and(|n| (50000..=500000).contains(&n)) && number_present(text, v)
}
/// Match each spot component to its label and use its most recent explicit value.
fn spot_component(c: &Context, field: &str, value: &V) -> bool {
    let label = match field {
        "spot" => r"spot",
        "fx" => r"(?:fx|usd\s*[/ -]?\s*inr|dollar|forex)",
        "duty" => r"duty",
        "adjustment" => r"(?:adjustment|adj)",
        _ => return false,
    };
    let number = if field == "adjustment" {
        r"(?:[+-]\s*|(?:plus|minus)\s+)(?:\d+(?:\.\d+)?|\.\d+)"
    } else {
        r"(?:\d+(?:\.\d+)?|\.\d+)"
    };
    let before = Regex::new(&format!(
        r"\b{label}\b\s*(?:is|hai|@|:|=)?\s*₹?\s*({number})\b"
    ))
    .unwrap();
    let after = Regex::new(&format!(r"(?:^|[^\w.\d+-])({number})\s+{label}\b")).unwrap();
    let unresolved=Regex::new(&format!(r"\b{label}\b\s+(?:(?:ka|ki|abhi|rate)\s+){{0,2}}(?:pending|unknown|missing|baaki|baki|check|wait|badal|confirm\s+kar\s+raha)\b")).unwrap();
    let Ok(wanted) = Decimal::from_str(&value.to_string()) else {
        return false;
    };
    for message in evidence_turns(c)
        .iter()
        .rev()
        .filter_map(|t| t["customer"].as_str())
    {
        let text = message.to_lowercase().replace(',', "").replace('−', "-");
        if unresolved.is_match(&text) {
            return false;
        }
        // Prefix labels take precedence in lists such as "spot 49.1 adjustment +0.1".
        let mut terms = before
            .captures_iter(&text)
            .map(|v| v[1].to_owned())
            .collect::<Vec<_>>();
        if terms.is_empty() {
            terms.extend(after.captures_iter(&text).map(|v| v[1].to_owned()));
        }
        if !terms.is_empty() {
            return terms.iter().all(|term| {
                Decimal::from_str(
                    &term
                        .replace("minus", "-")
                        .replace("plus", "+")
                        .replace(' ', ""),
                )
                .ok()
                    == Some(wanted)
            });
        }
    }
    false
}
fn pricing(o: &V, t: &str, c: &Context) -> R<V> {
    let purchase = c.purchase;
    let method = s(&o["method"]);
    let metal = s(&o["metal"]);
    require(matches!(metal, "silver" | "gold") && has(t, &format!(r"\b{metal}\b")))?;
    require(purchase || (method == "spot" && metal == "silver"))?;
    let mut terms = json!({});
    let fields: &[&str] = match method {
        "spot" => &["spot", "adjustment", "fx", "duty"],
        "mcx" => &["mcx", "premium"],
        "direct" => &["direct"],
        _ => return Err(Invalid.into()),
    };
    for k in fields {
        require(if method == "spot" {
            spot_component(c, k, &o[k])
        } else {
            number_present(t, &o[k])
        })?;
        terms[k] = o[k].clone();
    }
    if method == "direct" {
        let inc = o["gst_included"].as_bool().ok_or(Invalid)?;
        require(has(
            t,
            if inc {
                r"all inclusive|including gst|gst included"
            } else {
                r"plus gst|before gst|gst extra"
            },
        ))?;
        terms["gst_included"] = json!(inc);
    }
    let kg = if purchase {
        require(o["kg"].as_f64().is_some_and(|v| v > 0.0))?;
        require(
            Regex::new(r"(?:^|[^\d.])(\d+(?:\.\d+)?)\s*kg\b")?
                .captures_iter(t)
                .any(|m| m[1].parse::<f64>().ok() == o["kg"].as_f64()),
        )?;
        o["kg"].clone()
    } else {
        json!(qty(&o["qty"])? * 30)
    };
    let mut args = terms.clone();
    args["method"] = json!(method);
    args["metal"] = json!(metal);
    args["kg"] = kg.clone();
    let mut out = engine("price", &args)?;
    out["terms"] = terms;
    out["kg"] = kg;
    out["method"] = json!(method);
    out["metal"] = json!(metal);
    out["side"] = json!(if purchase { "purchase" } else { "sale" });
    Ok(out)
}
pub fn validate(
    root: &Path,
    name: &str,
    run: &str,
    event: &V,
    c: &Context,
    tag: &str,
    reply: &str,
) -> R<V> {
    if c.turns.last().is_some_and(|t| t["oversize"] == true) {
        return Err(NeedsClarification("Ek baar mein ek chhota order bhej dijiye.".into()).into());
    }
    let body = reply
        .find('{')
        .zip(reply.rfind('}'))
        .filter(|(i, j)| i <= j)
        .ok_or(Invalid)?;
    let mut o: V = serde_json::from_str(&reply[body.0..=body.1]).map_err(|_| Invalid)?;
    let action = s(&o["action"]);
    require(
        o["tag"] == tag
            && !s(&o["reply"]).trim().is_empty()
            && (matches!(action, "ask" | "book")
                || (c.suite && matches!(action, "hold" | "balance" | "fix"))
                || (c.reports && action == "report")),
    )?;
    o.as_object_mut()
        .ok_or(Invalid)?
        .retain(|key, _| !key.starts_with('_'));
    if c.turns.last().is_some_and(|t| t["missing_quote"] == true) {
        if matches!(s(&o["action"]), "ask" | "hold") {
            return Ok(json!({"action":o["action"],"tag":tag,"reply":o["reply"]}));
        }
        return Err(NeedsClarification(
            "Kaunsi original booking hai? Party aur booking reference bhej dijiye.".into(),
        )
        .into());
    }
    // A fallback can use prior quoted terms. Conflicting names in that evidence
    // must not turn into a purchase shortcut or an AI-selected ledger party.
    if let Some(question) = crate::fast::contact_question(s(&event["text"]), !s(&event["quoted_id"]).is_empty()) {
        return Ok(question);
    }
    if matches!(s(&o["action"]), "book" | "fix") && evidence_turns(c).iter()
        .filter_map(|turn| turn["customer"].as_str())
        .any(|text| crate::fast::contact_question(text, true).is_some())
    {
        return Ok(json!({"action":"ask","reply":"Please resend this booking with one exact legal company and the agreed terms."}));
    }
    // Only the validator may attach trusted outcomes, pricing, or snapshots.
    for key in ["committed_change", "pricing", "snapshot", "source"] {
        o.as_object_mut().ok_or(Invalid)?.remove(key);
    }
    if c.suite && !c.purchase && !c.spot {
        let x = engine("partial-sale", event)?;
        if !x.is_null() {
            o = json!({"action":"book","tag":tag,"reply":x["customer_reply"],"party":x["party"],"qty":x["peti"],"mcx":x["mcx"],"premium":x["signed_premium"],"fixed":x["fixed_peti"]});
        }
    }
    if c.purchase {
        let x = engine(
            "purchase-change",
            &json!({"platform":name,"book":BOOK,"event":event,"run":run}),
        )?;
        if !x.is_null() {
            let a = match s(&x["status"]) {
                "purchase_booked" => "book",
                "purchase_fixed" => "purchase_fix",
                "clarification" => "ask",
                _ => return Err("unexpected purchase result".into()),
            };
            return Ok(
                json!({"action":a,"tag":tag,"reply":x["customer_reply"],"party":x["party"],"pricing":x["pricing"],"committed_change":x}),
            );
        }
        if c.reports {
            let r = engine("report-request", &json!({"text":event["text"]}))?;
            if let Some(reply) = r["clarify"].as_str() {
                o["action"] = json!("ask");
                o["reply"] = json!(reply);
            } else if !r.is_null() {
                o["action"] = json!("report");
                o["period"] = r["period"].clone();
                o["metric"] = r["metric"].clone();
            }
        }
    }
    if o["action"] == "report" {
        require(c.reports)?;
        let request = engine("report-request", &json!({"text":event["text"]}))?;
        if request["metric"].is_null() {
            return Ok(json!({"action":"ask","reply":request["clarify"].as_str().unwrap_or("Which report would you like, and for which dates?")}));
        }
        let r = engine(
            "reply-report",
            &json!({"platform":name,"book":BOOK,"run":run,"event_day":event["booking_date"],"request":request}),
        )?;
        if r[1]["clarification"] == true {
            return Ok(json!({"action":"ask","reply":r[0]}));
        }
        o["period"] = request["period"].clone();
        o["metric"] = request["metric"].clone();
        check(
            r[0].is_string() && r[1].is_object(),
            "malformed report result",
        )?;
        o["reply"] = r[0].clone();
        o["snapshot"] = r[1].clone();
    }
    if o["action"] == "balance" && !c.purchase {
        let p = match proposed_party(root, &o["party"], c) {
            Ok(p) => p,
            Err(e) if e.is::<Invalid>() => {
                o["action"] = json!("ask");
                o["reply"] = json!("Kis party ka MCX balance dekhna hai?");
                return Ok(o);
            }
            Err(e) => return Err(e),
        };
        let snapshot = engine(
            "read-book",
            &json!({"platform":name,"book":BOOK,"day":event["booking_date"],"run":run}),
        )?;
        let rows = snapshot["parties"]
            .as_array()
            .ok_or("invalid book snapshot")?
            .iter()
            .filter(|r| r["party"] == p && r["side"] == "sale")
            .collect::<Vec<_>>();
        let pending = rows
            .iter()
            .map(|r| {
                r["mcx_pending_peti"]
                    .as_i64()
                    .ok_or("invalid pending quantity")
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .sum::<i64>();
        o["reply"] = json!(if rows.is_empty() {
            format!("{p} ki is book mein koi sale darj nahi hai.")
        } else {
            format!("{p} ka {pending} peti MCX pending hai.")
        });
        o["party"] = json!(p);
        o["pending"] = json!(pending);
    }
    if !matches!(s(&o["action"]), "book" | "fix") {
        return Ok(o);
    }
    let t = evidence(c);
    let p = proposed_party(root, &o["party"], c).map_err(|e| -> Box<dyn std::error::Error> {
        if e.is::<Invalid>() {
            Box::new(NeedsClarification(
                "Yeh booking kis party ke naam par karni hai?".into(),
            ))
        } else {
            e
        }
    })?;
    o["party"] = json!(p);
    if !c.suite {
        require(
            has_quantity(&t, qty(&o["peti"])?)
                && signed(&t, &o["signed_premium"])
                && rate(&t, &o["mcx"]),
        )?;
        o["qty"] = o["peti"].clone();
        o["fixed"] = o["peti"].clone();
        o["premium"] = o["signed_premium"].clone();
        o["full_price"] = V::Null;
        return Ok(o);
    }
    if !c.purchase {
        if !qty(&o["qty"]).is_ok_and(|q| has_quantity(&t, q)) {
            return Err(NeedsClarification(format!("{p} ki kitni peti book karni hain?")).into());
        }
    }
    if !o["mcx"].is_null() {
        if !rate(&t, &o["mcx"]) {
            return Err(NeedsClarification(format!("{p} ka confirmed MCX rate kya hai?")).into());
        }
    }
    if o["action"] == "fix" {
        let l = &c.deals[line(&o["booking"])];
        let q = qty(&o["qty"])?;
        require(
            l["party"] == p
                && rate(&t, &o["mcx"])
                && l["qty"].as_i64().unwrap_or(0) - l["fixed"].as_i64().unwrap_or(0) >= q
                && l["full_price"].is_null()
                && l["pricing"].is_null(),
        )?;
    } else if c.purchase || c.spot {
        require(c.purchase || o["method"] == "spot")?;
        o["pricing"] = pricing(&o, &t, c)?;
    } else {
        if o["fixed"] == 0
            && !o["mcx"].is_null()
            && o["full_price"].is_null()
            && event["chat"] == "demo-booking"
        {
            // Confirm the scope from this order alone, independently of earlier chat.
            let mut current = json!({"id":event["id"],"chat":event["chat"],"text":event["text"],"sender":event["sender"]});
            for field in ["quoted", "edited", "media", "booking_date"] {
                if !event[field].is_null() {
                    current[field] = event[field].clone();
                }
            }
            let parsed = engine("classify", &current)?;
            if same_fixed_order(&parsed, &o) {
                o["fixed"] = parsed["fixed_peti"].clone();
            }
        }
        let fixed = o.get("fixed").unwrap_or(&V::from(0)).as_i64();
        let q = qty(&o["qty"])?;
        verify_fixed_quantity(&p, q, fixed, &o["mcx"])?;
        if !o["full_price"].is_null() {
            require(rate(&t, &o["full_price"]) && fixed == Some(0) && o["premium"].is_null())?;
            o["reply"] = json!(format!(
                "{p} ki {q} peti {}/kg all-inclusive par book ho gayi. MCX pending nahi hai.",
                o["full_price"]
            ));
        } else {
            if !signed(&t, &o["premium"]) {
                return Err(NeedsClarification(format!(
                    "{p} ka premium MCX se kitne rupaye per kg plus ya minus hai?"
                ))
                .into());
            }
        }
    }
    Ok(o)
}
pub fn outcome(root: &Path, name: &str, c: &Context, o: &V) -> R<V> {
    if let Some(x) = o.get("committed_change") {
        return Ok(x.clone());
    }
    let status = match s(&o["action"]) {
        "ask" => "clarification",
        "hold" => "held",
        "book" => "demo_booked",
        "fix" => "demo_fixed",
        "balance" => "balance",
        "report" => "book_report",
        "rejected" => "validation_failed",
        "platform_error" => "platform_failed",
        _ => return Err("unknown saved proposal".into()),
    };
    let mut r = json!({"status":status,"customer_reply":o["reply"]});
    match s(&o["action"]) {
        "report" => {
            r["source"] = json!("PostgreSQL");
            r["report"] = o["snapshot"].clone();
            r["metric"] = o["metric"].clone();
            r["period"] = o["period"].clone();
        }
        "book" => {
            r["party"] = o["party"].clone();
            if !o["pricing"].is_null() {
                r["pricing"] = o["pricing"].clone();
                if o["pricing"]["metal"] == "gold"
                    && matches!(s(&o["pricing"]["purity"]), "999" | "995")
                {
                    r["status"] = json!("gold_booked");
                } else if c.purchase {
                    r["status"] = json!("purchase_booked");
                } else {
                    r["peti"] = o["qty"].clone();
                    r["kind"] = json!("SPOT");
                    r["pending_peti"] = json!(0);
                    r["gst_inclusive_price"] = json!(
                        (s(&o["pricing"]["inclusive_rate"]).parse::<f64>()? * 100.).round() / 100.
                    );
                }
            } else {
                let q = o["qty"]
                    .as_i64()
                    .or_else(|| o["peti"].as_i64())
                    .ok_or("missing stored quantity")?;
                let fixed = o["fixed"].as_i64().unwrap_or(if c.suite { 0 } else { q });
                let direct = !o["full_price"].is_null();
                r["kind"] = json!(if direct {
                    "GST_DIRECT"
                } else if o["mcx"].is_null() {
                    "PREMIUM"
                } else {
                    "PREMIUM_MCX"
                });
                r["peti"] = json!(q);
                r["fixed_peti"] = json!(fixed);
                r["pending_peti"] = json!(if direct { 0 } else { q - fixed });
                for (k, v) in [
                    (
                        "signed_premium",
                        o.get("premium").unwrap_or(&o["signed_premium"]),
                    ),
                    ("mcx", &o["mcx"]),
                    ("gst_inclusive_price", &o["full_price"]),
                ] {
                    if !v.is_null() {
                        r[k] = v.clone()
                    }
                }
            }
        }
        "fix" => {
            let l = &c.deals[line(&o["booking"])];
            let m = Connection::open(root.join("sheet-writer.db"))?;
            let body: String = m.query_row(
                "select body from positions where platform=? and source=? and line=0",
                params![name, s(&l["source"])],
                |r| r.get(0),
            )?;
            let pos: V = serde_json::from_str(&body)?;
            let saved = &pos[5];
            let mut rates = if saved.is_null() {
                vec![]
            } else {
                line(saved)
                    .split(',')
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| s.trim().parse::<i64>())
                    .collect::<Result<Vec<_>, _>>()?
            };
            rates.extend(std::iter::repeat_n(
                o["mcx"].as_i64().ok_or("missing fix rate")?,
                qty(&o["qty"])? as usize,
            ));
            let q = qty(&l["qty"])?;
            check(
                rates.len() <= q as usize,
                "stored position would be overfixed",
            )?;
            r["party"] = l["party"].clone();
            r["peti"] = json!(q);
            r["original_event_id"] = l["source"].clone();
            r["fixed_peti"] = json!(rates.len());
            r["pending_peti"] = json!(q - rates.len() as i64);
            r["rates_per_peti"] = json!(rates);
        }
        "balance" => {
            r["party"] = o["party"].clone();
            r["pending_peti"] = o["pending"].clone();
        }
        _ => (),
    }
    Ok(r)
}

#[cfg(test)]
mod clarification_tests {
    use super::*;
    #[test]
    fn independent_pages_use_only_anchored_turns_and_keep_private_threads_separate() {
        let d = Connection::open_in_memory().unwrap();
        d.execute_batch("create table native_comparison(run text,platform text,source text,event text,raw text,finished text,primary key(run,platform,source))").unwrap();
        context_indexes(&d).unwrap();
        let event = |id: &str, chat: &str, sender: &str, text: &str| json!({"id":id,"chat":"demo-booking","chat_jid":chat,"sender":sender,"text":text});
        let insert = |e: &V, action: &str, p: &str| {
            d.execute(
                "insert into native_comparison values('r','Orca',?,?,?,'verified')",
                params![
                    e["id"].as_str().unwrap(),
                    e.to_string(),
                    json!({"action":action,"party":p,"reply":p}).to_string()
                ],
            )
            .unwrap();
        };
        for i in 0..30 {
            insert(
                &event(
                    &format!("wa-{i}"),
                    "group",
                    "s",
                    &format!("KJ Merchants sale {i}"),
                ),
                "book",
                "KJ MERCHANTS HARBOR",
            );
        }
        for (id, chat, sender, text, p) in [
            (
                "foreign",
                "group",
                "someone",
                "KJ Merchants foreign info",
                "KJ MERCHANTS HARBOR",
            ),
            (
                "private",
                "other",
                "s",
                "KJ Merchants private info",
                "KJ MERCHANTS HARBOR",
            ),
            (
                "wrong",
                "group",
                "s",
                "JK Merchants restricted order",
                "JK MERCHANTS HARBOR",
            ),
            ("open", "group", "s", "KJ Merchants silver spot 49.2", "ask"),
        ] {
            let e = event(id, chat, sender, text);
            if p == "ask" {
                insert(&e, "ask", "KJ MERCHANTS HARBOR")
            } else {
                insert(&e, "book", p)
            }
        }
        let legacy = event("wa-123456@g.us-ABC", "", "s", "KJ Merchants private trial");
        insert(&legacy, "ask", "KJ MERCHANTS HARBOR");
        assert_eq!(thread_key(&legacy), "123456@g.us");
        let stored: String = d
            .query_row(
                &format!("select {THREAD_SQL} from native_comparison where source=?"),
                [s(&legacy["id"])],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, thread_key(&legacy));
        for (condition, expected) in [
            ("", "native_thread_recent"),
            (
                " and json_extract(raw,'$.party')='KJ MERCHANTS HARBOR'",
                "native_party_recent",
            ),
        ] {
            let sql = format!(
                "EXPLAIN QUERY PLAN select source from native_comparison where run='r' and platform='Orca' and {THREAD_SQL}='group' and {SENDER_SQL}='s' and finished='verified' and rowid<65 {condition} order by rowid desc limit 20"
            );
            let plans = d
                .prepare(&sql)
                .unwrap()
                .query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .map(Result::unwrap)
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                plans.contains(expected) && !plans.contains("TEMP"),
                "{plans}"
            );
        }
        let cfg = json!({"mode":"independent"});
        let mut e = event("now", "group", "s", "KJ Merchants balance");
        insert(&e, "ask", "KJ MERCHANTS HARBOR");
        let page = |e: &V, n| context_page(&d, "Orca", "r", e, &cfg, n).unwrap();
        let one = page(&e, 0);
        let two = page(&e, 1);
        assert_eq!(one.turns.len(), 21);
        assert_eq!(two.turns.len(), 21);
        let output = prompt(&one, "test", false);
        for forbidden in ["restricted order", "foreign info", "private info"] {
            assert!(!output.contains(forbidden))
        }
        assert!(
            one.deals
                .as_object()
                .unwrap()
                .keys()
                .all(|k| two.deals.get(k).is_none())
        );
        e["text"] = json!("duty 4200");
        assert!(page(&e, 0).spot);
        e["text"] = json!("1 peti Mistaken Unknown 150000");
        assert_eq!(page(&e, 0).turns.len(), 1);
        e["text"] = json!("duty 4200");
        e["quoted_id"] = json!("foreign");
        assert_eq!(page(&e, 0).turns.len(), 1);
        e["quoted_id"] = json!("wa-0");
        assert_eq!(page(&e, 0).turns.len(), 3);
        e["text"] = json!("x".repeat(50000));
        let oversized = page(&e, 0);
        assert!(prompt(&oversized, "test", false).len() < 16000);
        assert!(
            validate(
                Path::new("."),
                "Orca",
                "r",
                &e,
                &oversized,
                "test",
                r#"{"tag":"test","action":"book","reply":"yes"}"#
            )
            .unwrap_err()
            .is::<NeedsClarification>()
        );
    }

    #[test]
    fn transposed_party_initials_and_spot_components_cannot_be_substituted() {
        let root = Path::new(".");
        assert_eq!(
            party(root, &json!("kj merchants"), Some("KJ Merchants Harbor se")).unwrap(),
            "KJ MERCHANTS HARBOR"
        );
        assert!(party(root, &json!("JK Merchants"), Some("KJ Merchants Harbor se")).is_err());
        assert!(party(root, &json!("JK Merchants"), Some("JK Merchants ke badle KJ Merchants")).is_err());
        let mut c = empty_context(false, true, false);
        c.turns.push(json!({"customer":"Clearwater ki 1 peti silver spot sale final. Duty 4213/kg hai; 49.13 spot, +0.11 adjustment aur FX 84.32."}));
        for (f, v) in [
            ("duty", 4213.),
            ("spot", 49.13),
            ("adjustment", 0.11),
            ("fx", 84.32),
        ] {
            assert!(spot_component(&c, f, &json!(v)), "{f}");
        }
        assert!(!spot_component(&c, "fx", &json!(49.13)));
        assert!(!spot_component(&c, "adjustment", &json!(-0.11)));
        c.turns.push(json!({"customer":"FX pending hai"}));
        assert!(!spot_component(&c, "fx", &json!(84.32)));
    }
    #[test]
    fn full_lot_repair_requires_every_term_to_match() {
        for (party, qty, premium, mcx) in [
            ("C B PARTNERS HARBOR", 2, -2862, 151800),
            ("SUNRISE JEWELLERS", 1, -2864, 151820),
        ] {
            let p = json!({"party":party,"qty":qty,"fixed":0,"premium":premium,"mcx":mcx});
            let proof = json!({"status":"demo_booked","kind":"PREMIUM_MCX","party":party,"peti":qty,"fixed_peti":qty,"signed_premium":premium,"mcx":mcx});
            assert!(same_fixed_order(&proof, &p));
            for (key, value) in [
                ("party", json!("NORTHSTAR")),
                ("peti", json!(3)),
                ("signed_premium", json!(0)),
                ("mcx", json!(155000)),
                ("fixed_peti", json!(0)),
                ("status", json!("review")),
            ] {
                let mut wrong = proof.clone();
                wrong[key] = value;
                assert!(!same_fixed_order(&wrong, &p));
            }
        }
    }
    #[test]
    fn orca_fixing_scope_is_a_question_and_the_answer_can_resolve_it() {
        for (party, q, mcx) in [
            ("C B PARTNERS HARBOR", 2, 151800),
            ("SUNRISE JEWELLERS", 1, 151820),
        ] {
            let err = verify_fixed_quantity(party, q, Some(0), &json!(mcx)).unwrap_err();
            let question = validation_question(err.as_ref()).unwrap();
            assert!(
                question.contains(party)
                    && question.contains(&mcx.to_string())
                    && question.ends_with('?')
            );
            let ask = json!({"action":"ask","reply":question});
            let ctx = Context {
                turns: vec![],
                deals: json!({}),
                purchase: false,
                spot: false,
                suite: true,
                reports: false,
            };
            assert_eq!(
                outcome(Path::new("."), "Orca", &ctx, &ask).unwrap()["status"],
                "clarification"
            );
            assert!(verify_fixed_quantity(party, q, Some(q), &json!(mcx)).is_ok());
        }
    }
}
