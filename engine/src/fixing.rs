use crate::{Event, Result, dictionary, silver};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};

/// Resolve only an explicit customer and order size in the same WhatsApp thread.
pub fn resolve(tx: &Transaction<'_>, e: &Event) -> Result<Option<Value>> {
    let text = e.text.to_ascii_lowercase();
    let Some((party, tail)) = dictionary::customer_prefix(&text) else {
        return Ok(None);
    };
    let words: Vec<_> = tail.split_whitespace().collect();
    let (total, premium, rates, snapshot) = match words.as_slice() {
        [
            "wali",
            total,
            "peti",
            "mein",
            qty,
            "peti",
            "ka",
            "mcx",
            rate,
            "fix",
            "kar",
            "do",
        ] => {
            let (Ok(total), Ok(qty), Some(rate)) = (
                total.parse::<u64>(),
                qty.parse::<u64>(),
                silver::price(rate),
            ) else {
                return Ok(None);
            };
            if total > 50 || qty == 0 || qty > total {
                return Ok(None);
            }
            (total, None, vec![rate; qty as usize], false)
        }
        [
            "ki",
            "2",
            "peti",
            premium,
            "wali",
            "booking:",
            "pehli",
            "peti",
            "mcx",
            first,
            "doosri",
            "peti",
            second,
            "dono",
            "isi",
            "booking",
            "mein",
            "fix",
            "karo.",
        ] => {
            let (Some(a), Some(b), Ok(p)) = (
                silver::price(first.trim_end_matches(',')),
                silver::price(second.trim_end_matches('.')),
                premium.parse::<i32>(),
            ) else {
                return Ok(None);
            };
            (2, Some(p), vec![a, b], true)
        }
        _ => return Ok(None),
    };
    let Some((thread, _)) = e.id.rsplit_once('-') else {
        return Ok(None);
    };
    if !thread.starts_with("wa-") {
        return Ok(None);
    }
    let mut stmt=tx.prepare("SELECT id,outcome FROM events WHERE chat=? AND json_extract(payload,'$.sender')=? AND substr(id,1,length(?))=? ORDER BY rowid")?;
    let prefix = format!("{thread}-");
    let mut candidates = Vec::new();
    let mut updates = std::collections::HashMap::<String, Vec<u32>>::new();
    for row in stmt.query_map(params![e.chat, e.sender, prefix, prefix], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (id, raw) = row?;
        let o: Value = serde_json::from_str(&raw)?;
        if let Some(source) = o["original_event_id"].as_str() {
            if o["status"] == "demo_fixed" {
                updates.insert(
                    source.to_owned(),
                    serde_json::from_value(o["rates_per_peti"].clone())?,
                );
            }
            continue;
        }
        for b in o["bookings"]
            .as_array()
            .cloned()
            .unwrap_or_else(|| vec![o.clone()])
        {
            if b["party"] == party
                && b["peti"] == total
                && b["status"] == "demo_booked"
                && premium.is_none_or(|p| b["signed_premium"] == p)
            {
                // Split and partially fixed originals need explicit line identifiers.
                candidates.push((
                    id.clone(),
                    b["kind"] == "PREMIUM" && o.get("bookings").is_none(),
                ));
            }
        }
    }
    let [(id, true)] = candidates.as_slice() else {
        return Ok(None);
    };
    let mut fixed = updates.remove(id).unwrap_or_default();
    if snapshot {
        if !rates.starts_with(&fixed) || fixed.len() == rates.len() {
            return Ok(None);
        }
        fixed = rates;
    } else {
        // Repeated quantity/rate instructions require clarification.
        if fixed.iter().any(|v| rates.contains(v)) || fixed.len() + rates.len() > total as usize {
            return Ok(None);
        }
        fixed.extend(rates);
    }
    Ok(Some(
        json!({"status":"demo_fixed","kind":"MCX_FIX","original_event_id":id,"party":party,
        "peti":total,"fixed_peti":fixed.len(),"pending_peti":total-fixed.len() as u64,"rates_per_peti":fixed}),
    ))
}
