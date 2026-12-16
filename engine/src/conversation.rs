use crate::{Event, Result, dictionary, silver};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};

#[derive(Default)]
struct Lot {
    source: String,
    line: usize,
    party: String,
    qty: usize,
    rates: Vec<u32>,
    premium: Option<i32>,
    mcx_first: bool,
}
impl Lot {
    fn remaining(&self) -> usize {
        self.qty.saturating_sub(self.rates.len())
    }
    fn key(&self) -> Value {
        json!([self.source, self.line])
    }
}
fn ledger(tx: &Transaction<'_>, thread: &str, e: &Event) -> Result<Vec<Lot>> {
    let prefix = format!("{thread}-");
    let mut stmt=tx.prepare("SELECT id,outcome FROM events WHERE chat=? AND json_extract(payload,'$.sender')=? AND substr(id,1,length(?))=? ORDER BY rowid")?;
    let mut lots: Vec<Lot> = vec![];
    for row in stmt.query_map(params![e.chat, e.sender, prefix, prefix], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (id, raw) = row?;
        let o: Value = serde_json::from_str(&raw)?;
        if let Some(source) = o["original_event_id"].as_str() {
            if let Some(l) = lots
                .iter_mut()
                .find(|l| l.source == source && l.line == o["line"].as_u64().unwrap_or(0) as usize)
            {
                match o["status"].as_str() {
                    Some("demo_fixed") => {
                        l.rates = serde_json::from_value(o["rates_per_peti"].clone())?
                    }
                    Some("premium_completed") => {
                        l.premium = o["signed_premium"].as_i64().map(|p| p as i32)
                    }
                    _ => (),
                }
            }
            continue;
        }
        if !matches!(o["status"].as_str(), Some("demo_booked" | "mcx_open")) {
            continue;
        }
        for (line, b) in o["bookings"]
            .as_array()
            .cloned()
            .unwrap_or_else(|| vec![o.clone()])
            .into_iter()
            .enumerate()
        {
            let qty = b["peti"].as_u64().unwrap_or(0) as usize;
            let rates = match b["kind"].as_str() {
                Some("PREMIUM") => vec![],
                Some("MCX_FIRST" | "PREMIUM_MCX" | "PARTIAL_MCX") => {
                    vec![
                        b["mcx"].as_u64().unwrap_or(0) as u32;
                        b["fixed_peti"].as_u64().unwrap_or(qty as u64) as usize
                    ]
                }
                _ => continue,
            };
            lots.push(Lot {
                source: id.clone(),
                line,
                party: b["party"].as_str().unwrap_or("").into(),
                qty,
                rates,
                premium: b["signed_premium"].as_i64().map(|p| p as i32),
                mcx_first: b["kind"] == "MCX_FIRST",
            });
        }
    }
    Ok(lots)
}
fn quantity(s: &str) -> Option<usize> {
    s.parse().ok().filter(|q| (1..=50).contains(q))
}
fn premium(s: &str) -> Option<i32> {
    s.strip_prefix(['+', '-'])?;
    s.parse::<i32>().ok().filter(|p| p.abs_diff(0) <= 5000)
}
fn fix(l: &Lot, qty: usize, rate: u32, request: &str) -> Value {
    let mut rates = l.rates.clone();
    rates.extend(std::iter::repeat_n(rate, qty));
    let left = l.qty - rates.len();
    json!({"status":"demo_fixed","kind":"MCX_FIX","original_event_id":l.source,"line":l.line,"request_id":request,"party":l.party,"peti":l.qty,"fixed_peti":rates.len(),"pending_peti":left,"rates_per_peti":rates,"customer_reply":format!("{} ki {qty} peti ka MCX {rate} pe fix ho gaya. {left} peti pending.",l.party)})
}
pub fn respond(tx: &Transaction<'_>, e: &Event) -> Result<Option<Value>> {
    if e.chat != "demo-booking" || e.edited || e.quoted || e.media {
        return Ok(None);
    }
    let Some((thread, _)) = e.id.rsplit_once('-') else {
        return Ok(None);
    };
    if !thread.starts_with("wa-") {
        return Ok(None);
    }
    let norm = e.text.to_lowercase().replace([',', '?'], " ");
    let norm = norm.split_whitespace().collect::<Vec<_>>().join(" ");
    let words: Vec<_> = norm.split_whitespace().collect();
    if let [qty, "peti", "mcx", rate, rest @ ..] = words.as_slice() {
        if let Some(name) = rest.strip_suffix(&["premium", "baad", "mein"]) {
            let name = name.join(" ") + " end";
            if let (Some((party, "end")), Some(q), Some(r)) = (
                dictionary::customer_prefix(&name),
                quantity(qty),
                silver::price(rate),
            ) {
                return Ok(Some(
                    json!({"status":"mcx_open","kind":"MCX_FIRST","party":party,"peti":q,"mcx":r,"fixed_peti":q,"pending_peti":0,"premium_pending":true,"customer_reply":format!("{party} ki {q} peti ka MCX {r} pe book ho gaya. Premium pending hai.")}),
                ));
            }
        }
    }
    tx.execute_batch("CREATE TABLE IF NOT EXISTS pending_fixes(thread TEXT,sender TEXT,request TEXT,qty INTEGER,rate INTEGER,candidates TEXT, PRIMARY KEY(thread,sender,request))")?;
    let lots = ledger(tx, thread, e)?;
    let mut requested = None;
    let mut named = None;
    let mut latest = false;
    if let Some((party, tail)) = dictionary::customer_prefix(&norm) {
        let rest: Vec<_> = tail.split_whitespace().collect();
        match rest.as_slice() {
            ["ka", "abhi", "wala", "mcx", "premium", value, "final"] => {
                let Some(p) = premium(value) else {
                    return Ok(None);
                };
                let open: Vec<_> = lots
                    .iter()
                    .filter(|l| l.party == party && l.mcx_first && l.premium.is_none())
                    .collect();
                if let [l] = open.as_slice() {
                    return Ok(Some(
                        json!({"status":"premium_completed","original_event_id":l.source,"line":l.line,"party":party,"peti":l.qty,"mcx":l.rates[0],"signed_premium":p,"premium_pending":false,"pending_peti":0,"customer_reply":format!("{party} ki {} peti ka MCX {} aur premium {p:+} final hai.",l.qty,l.rates[0])}),
                    ));
                }
                return Ok(None);
            }
            ["ka", "kitna", "mcx", "abhi", "baaki", "hai"]
            | ["ka", "mcx", "pending", "kitna", "hai"] => {
                let pending: usize = lots
                    .iter()
                    .filter(|l| l.party == party)
                    .map(Lot::remaining)
                    .sum();
                return Ok(Some(
                    json!({"status":"balance","party":party,"pending_peti":pending,"customer_reply":format!("Is chat mein aapki {party} ki {pending} peti ka MCX baaki hai.")}),
                ));
            }
            ["ka", "bhi", "mcx", r, "lagao", q, "peti"] => {
                requested = quantity(q).zip(silver::price(r));
                named = Some(party)
            }
            ["ki", "last", q, "peti", r, "mcx", "confirm"] => {
                requested = quantity(q).zip(silver::price(r));
                named = Some(party);
                latest = true
            }
            _ => (),
        }
    }
    if let [q, "peti", "ka", "mcx", r, "laga", "do"] = words.as_slice() {
        requested = quantity(q).zip(silver::price(r))
    }
    if let Some((qty, rate)) = requested {
        let choices: Vec<_> = lots
            .iter()
            .filter(|l| named.is_none_or(|n| n == l.party) && l.remaining() >= qty)
            .collect();
        if choices.is_empty() {
            return Ok(None);
        }
        if latest {
            // "Last" refers to the latest booking, even if it is already fully fixed.
            let newest = lots
                .iter()
                .rev()
                .find(|l| Some(l.party.as_str()) == named)
                .unwrap();
            if newest.remaining() < qty
                || lots
                    .iter()
                    .filter(|l| l.source == newest.source && l.party == newest.party)
                    .count()
                    != 1
            {
                return Ok(None);
            }
            return Ok(Some(fix(newest, qty, rate, &e.id)));
        }
        if let [l] = choices.as_slice() {
            return Ok(Some(fix(l, qty, rate, &e.id)));
        }
        let ids: Vec<_> = choices.iter().map(|l| l.key()).collect();
        let names = choices
            .iter()
            .enumerate()
            .map(|(i, l)| format!("{} ({})", l.party, i + 1))
            .collect::<Vec<_>>()
            .join(" ya ");
        tx.execute(
            "INSERT INTO pending_fixes VALUES(?,?,?,?,?,?)",
            params![
                thread,
                e.sender,
                e.id,
                qty,
                rate,
                serde_json::to_string(&ids)?
            ],
        )?;
        return Ok(Some(
            json!({"status":"clarification","candidate_ids":ids,"qty":qty,"mcx":rate,"customer_reply":format!("{rate} par {qty} peti kis booking ki fix karni hai? {names}")}),
        ));
    }
    let alias = words
        .strip_suffix(&["ki"])
        .or_else(|| words.strip_suffix(&["ka"]))
        .unwrap_or(&words)
        .join(" ")
        .to_uppercase();
    if alias.is_empty() {
        return Ok(None);
    }
    let mut stmt=tx.prepare("SELECT request,qty,rate,candidates FROM pending_fixes WHERE thread=? AND sender=? ORDER BY rowid")?;
    let mut matches = vec![];
    for row in stmt.query_map(params![thread, e.sender], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, usize>(1)?,
            r.get::<_, u32>(2)?,
            r.get::<_, String>(3)?,
        ))
    })? {
        let (req, qty, rate, raw) = row?;
        let ids: Vec<Value> = serde_json::from_str(&raw)?;
        for l in &lots {
            let Some(pos) = ids
                .iter()
                .position(|v| *v == l.key() || (*v == l.source && l.line == 0))
            else {
                continue;
            };
            if l.party == alias
                || l.party.starts_with(&(alias.clone() + " "))
                || alias == format!("{}", pos + 1)
            {
                matches.push((req.clone(), qty, rate, l))
            }
        }
    }
    let [(req, q, r, l)] = matches.as_slice() else {
        return Ok(None);
    };
    if l.remaining() < *q {
        return Ok(None);
    }
    tx.execute(
        "DELETE FROM pending_fixes WHERE thread=? AND sender=? AND request=?",
        params![thread, e.sender, req],
    )?;
    Ok(Some(fix(l, *q, *r, req)))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::handle;
    use rusqlite::Connection;
    fn apply(db: &mut Connection, seq: u32, sender: &str, text: &str) -> Value {
        let e:Event=serde_json::from_value(json!({"id":format!("wa-group-{seq}"),"chat":"demo-booking","sender":sender,"text":text})).unwrap();
        handle(db, &e).unwrap()
    }
    #[test]
    fn clarification_preserves_both_balances_and_retries() {
        let mut db = Connection::open_in_memory().unwrap();
        apply(&mut db, 1, "u", "2 peti -2475 Northstar");
        apply(&mut db, 2, "u", "1 peti -2510 C B Partners");
        let question = apply(&mut db, 3, "u", "1 peti ka MCX 154900 laga do");
        assert_eq!(question["candidate_ids"].as_array().unwrap().len(), 2);
        assert_ne!(apply(&mut db, 4, "other", "C B ki")["status"], "demo_fixed");
        let fixed = apply(&mut db, 5, "u", "C B ki");
        assert_eq!(fixed["original_event_id"], "wa-group-2");
        assert_eq!(fixed["rates_per_peti"], json!([154900]));
        assert_eq!(apply(&mut db, 5, "u", "C B ki")["original"], fixed);
        assert_eq!(
            apply(&mut db, 6, "u", "Northstar ka kitna MCX abhi baaki hai?")["pending_peti"],
            2
        );
        assert_eq!(
            apply(&mut db, 7, "u", "C B Partners ka kitna MCX abhi baaki hai?")["pending_peti"],
            0
        );
    }
    #[test]
    fn unique_mcx_first_position_can_only_be_completed_once() {
        let mut db = Connection::open_in_memory().unwrap();
        apply(
            &mut db,
            1,
            "u",
            "1 peti MCX 154844 Northstar, premium baad mein",
        );
        let r = apply(
            &mut db,
            2,
            "u",
            "Northstar ka abhi wala MCX, premium -2487 final",
        );
        assert_eq!(r["original_event_id"], "wa-group-1");
        assert_eq!(r["mcx"], 154844);
        assert_eq!(r["signed_premium"], -2487);
        assert_eq!(r["premium_pending"], false);
        assert_ne!(
            apply(
                &mut db,
                3,
                "u",
                "Northstar ka abhi wala MCX, premium -2500 final"
            )["status"],
            "premium_completed"
        );
        apply(
            &mut db,
            4,
            "u",
            "1 peti MCX 154845 Northstar, premium baad mein",
        );
        apply(
            &mut db,
            5,
            "u",
            "1 peti MCX 154846 Northstar, premium baad mein",
        );
        assert_ne!(
            apply(
                &mut db,
                6,
                "u",
                "Northstar ka abhi wala MCX, premium -2500 final"
            )["status"],
            "premium_completed"
        );
    }
}
