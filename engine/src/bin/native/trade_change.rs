use super::*;
use regex::Regex;
use std::sync::LazyLock;

static CANCEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:please )?cancel(?: ref ([a-f0-9]+)| (?:this |that )?(?:trade|booking)| (?:this|that))?[.! ]*$",
    )
    .unwrap()
});
static CHANGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:please )?change (?:this |that |trade |booking )?(?:ref ([a-f0-9]+) )?from ([0-9]+) to ([0-9]+) peti,? same rate[.! ]*$"
).unwrap()
});
static SPLIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^confirm ref ([a-f0-9]+): premium ([+-][0-9]+), ([0-9]+) peti at mcx ([0-9]+) and ([0-9]+) peti at mcx ([0-9]+)[.! ]*$"
).unwrap()
});
static ORIGINAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(.+?) ki ([0-9]+) peti silver premium ([+-][0-9]+) pakki[.! ]*$").unwrap()
});
static QUOTED_MCX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^mcx(?: rate)?[ :]+₹?([0-9]{5,6}|[0-9]{2,3},[0-9]{3}|[0-9],[0-9]{2},[0-9]{3})(?:/(kg|10\s*g))?(?: pe fix kar do| fix kar do| fixed)?[.! ]*$",
    ).unwrap()
});
static QUOTED_PREMIUM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^premium[ :]+([+-][0-9]{1,5}(?:\.[0-9]{1,4})?)(?:/(kg|10\s*g))?(?: pe fix kar do| fix kar do| fixed)?[.! ]*$").unwrap()
});
pub fn decide(d: &Connection, platform: &str, run: &str, event: &V) -> R<Option<V>> {
    let text = s(&event["text"]).trim();
    let quoted = s(&event["quoted_id"]);
    let quoted_mcx = if quoted.is_empty() {
        None
    } else {
        QUOTED_MCX.captures(text)
    };
    let quoted_premium = if quoted.is_empty() {
        None
    } else {
        QUOTED_PREMIUM.captures(text)
    };
    let quoted_rate = quoted_mcx.is_some() || quoted_premium.is_some();
    if !run.starts_with("guha-whatsapp-") && !quoted_rate {
        return Ok(None);
    }
    let cancellation = CANCEL.captures(text);
    let modification = CHANGE.captures(text);
    let split = SPLIT.captures(text);
    let Some(intent) = cancellation
        .as_ref()
        .or(modification.as_ref())
        .or(split.as_ref())
        .or(quoted_mcx.as_ref())
        .or(quoted_premium.as_ref())
    else {
        return Ok(None);
    };
    let ask = |text: &str| Some(json!({"action":"ask","reply":text}));
    let chat = rules::thread_key(event);
    let prefix = format!("wa-{chat}-");
    let reference = (!quoted_rate)
        .then(|| intent.get(1))
        .flatten()
        .map(|m| format!("{prefix}{}", m.as_str().to_ascii_uppercase()));
    if chat.is_empty() || (!quoted.is_empty() && reference.as_deref().is_some_and(|r| r != quoted))
    {
        return Ok(ask(
            "Please reply to the original booking or give its reference.",
        ));
    }
    let reference = reference.as_deref().unwrap_or(quoted);
    if !reference.starts_with(&prefix) || reference == s(&event["id"]) {
        return Ok(ask("Please reply to the original trade in this group."));
    }
    let record: Option<(String, String)> = d
        .query_row(
            "select n.event,d.outcome from native_comparison n join delivery d
         on d.platform=n.platform and json_extract(d.payload,'$.id')=n.source
         and json_extract(d.payload,'$.native_trial')=n.run
         where n.run=? and n.platform=? and n.source=? and n.finished='verified' and d.pg=1",
            params![run, platform, reference],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((original, outcome)) = record else {
        return Ok(ask("I couldn't verify that original trade in this trial."));
    };
    let original: V = serde_json::from_str(&original)?;
    let same_sender = |value: &V| {
        let (user, domain) = s(&value["sender"]).split_once('@').unwrap_or(("", ""));
        format!("{}@{domain}", user.split(':').next().unwrap_or(""))
    };
    if same_sender(&original) != same_sender(event) || s(&event["sender"]).is_empty() {
        return Ok(ask(
            "The original sender needs to confirm this trade change.",
        ));
    }
    let outcome: V = serde_json::from_str(&outcome)?;
    let changes = d.prepare("select outcome from delivery where platform=? and pg=1
        and json_extract(payload,'$.native_trial')=? and json_extract(outcome,'$.original_event_id')=?
        and json_extract(outcome,'$.status') in ('trial_void','trial_modify','demo_fixed','demo_booked','purchase_fixed','gold_fixed')
        order by rowid")?.query_map(params![platform,run,reference],|r|r.get::<_,String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?.into_iter()
        .map(|raw|serde_json::from_str::<V>(&raw)).collect::<Result<Vec<_>,_>>()?;
    let last = changes.last();
    if last.is_some_and(|v| v["status"] == "trial_void") {
        return Ok(Some(
            json!({"action":"hold","reply":"That original trade is already cancelled."}),
        ));
    }
    if quoted_rate && matches!(s(&outcome["status"]), "purchase_booked" | "gold_booked") {
        let mut pricing = outcome["pricing"].clone();
        let terms = &pricing["terms"];
        let field = if quoted_mcx.is_some() {
            "mcx"
        } else {
            "premium"
        };
        let other = if field == "mcx" { "premium" } else { "mcx" };
        if pricing["method"] != "mcx"
            || !terms[field].is_null()
            || terms[other].is_null()
            || last.is_some()
        {
            return Ok(ask(
                "Please quote the booking receipt with that rate still pending.",
            ));
        }
        let unit = match s(&pricing["metal"]) {
            "gold" => "10g",
            "silver" => "kg",
            _ => return Ok(ask("Which metal is this purchase for?")),
        };
        if intent.get(2).is_some_and(|m| {
            !m.as_str()
                .split_whitespace()
                .collect::<String>()
                .eq_ignore_ascii_case(unit)
        }) {
            return Ok(ask(&format!(
                "Please confirm the purchase rate per {unit}."
            )));
        }
        let raw = intent[1].replace(',', "");
        let rate: rust_decimal::Decimal = raw.parse()?;
        if field == "mcx"
            && !(rust_decimal::Decimal::from(50_000)..=rust_decimal::Decimal::from(500_000))
                .contains(&rate)
            || field == "premium" && rate.abs() > rust_decimal::Decimal::from(5000)
        {
            return Ok(ask(&format!(
                "Please confirm the purchase rate per {unit}."
            )));
        }
        pricing["terms"][field] = json!(raw);
        let amounts = engine(
            "price",
            &json!({
                "method":"mcx","metal":pricing["metal"],"kg":pricing["kg"],
                "mcx":pricing["terms"]["mcx"],"premium":pricing["terms"]["premium"]
            }),
        )?;
        let Some(amounts) = amounts.as_object() else {
            return Ok(ask("Please confirm the remaining purchase rate."));
        };
        pricing
            .as_object_mut()
            .ok_or("missing purchase pricing")?
            .extend(amounts.clone());
        let reply = format!(
            "{}: price fixed against the original booking.",
            s(&outcome["party"])
        );
        return Ok(Some(
            json!({"action":"purchase_fix","reply":reply,"committed_change":{
                "status":if outcome["status"]=="gold_booked" {"gold_fixed"} else {"purchase_fixed"},"original_event_id":reference,
                "party":outcome["party"],"pricing":pricing,"customer_reply":reply
            }}),
        ));
    }
    if quoted_premium.is_some() {
        return Ok(None);
    }
    if let Some(mcx) = quoted_mcx {
        if mcx
            .get(2)
            .is_some_and(|m| !m.as_str().eq_ignore_ascii_case("kg"))
        {
            return Ok(ask("Please confirm the silver MCX rate per kg."));
        }
        let rate = mcx[1].replace(',', "").parse::<i64>().ok();
        let Some(rate) = rate.filter(|n| (50_000..=500_000).contains(n)) else {
            return Ok(ask("Please confirm the MCX rate in rupees per kg."));
        };
        let (Some(peti), Some(premium), Some(party)) = (
            outcome["peti"].as_i64().filter(|q| (1..=50).contains(q)),
            outcome["signed_premium"].as_i64(),
            outcome["party"].as_str(),
        ) else {
            return Ok(ask(
                "Please reply to the original premium-only silver booking.",
            ));
        };
        if outcome["status"] != "demo_booked"
            || outcome["kind"] != "PREMIUM"
            || outcome["pending_peti"] != peti
            || !outcome["bookings"].is_null()
            || last.is_some()
        {
            return Ok(ask(
                "This quote does not point to a fully open premium-only booking. Which peti still need MCX fixing?",
            ));
        }
        let reply = format!("{party}: MCX ₹{rate}/kg fixed for all {peti} peti.");
        return Ok(Some(
            json!({"action":"fix","reply":reply,"committed_change":{
                "status":"demo_fixed","kind":"PREMIUM_MCX","original_event_id":reference,
                "line":0,"party":party,"peti":peti,"fixed_peti":peti,"pending_peti":0,
                "signed_premium":premium,"rates_per_peti":vec![rate;peti as usize],
                "customer_reply":reply
            }}),
        ));
    }
    let number = |key: usize| -> R<i64> { Ok(intent[key].parse()?) };
    if split.is_some() {
        let restored = outcome["status"] == "clarification";
        let original_terms = if restored {
            ORIGINAL.captures(s(&original["text"])).and_then(|base| {
                let party = fast::registered_party(&base[1])?;
                Some((party, base[2].parse::<i64>().ok()?, base[3].parse::<i64>().ok()?))
            })
        } else if outcome["status"] == "demo_booked" && outcome["bookings"].is_null()
            && outcome["gst_inclusive_price"].is_null() && outcome["pricing"].is_null()
        {
            outcome["party"].as_str().zip(outcome["peti"].as_i64())
                .zip(outcome["signed_premium"].as_i64()).map(|((party, quantity), premium)| (party, quantity, premium))
        } else {
            None
        };
        let Some((party, quantity, original_premium)) = original_terms else {
            return Ok(ask("Please reply to the original premium booking with the split rates."));
        };
        let (premium, first, rate1, second, rate2) =
            (number(2)?, number(3)?, number(4)?, number(5)?, number(6)?);
        if !(1..=50).contains(&first)
            || !(1..=50).contains(&second)
            || !(50_000..=500_000).contains(&rate1)
            || !(50_000..=500_000).contains(&rate2)
            || premium.abs_diff(0) > 5000
            || first + second != quantity
            || premium != original_premium
        {
            return Ok(ask(
                "The split quantity or premium does not match the original trade.",
            ));
        }
        let rates: Vec<_> = std::iter::repeat_n(rate1, first as usize)
            .chain(std::iter::repeat_n(rate2, second as usize))
            .collect();
        let initial_rates = outcome["rates_per_peti"].as_array();
        let already_fixed = outcome["fixed_peti"].as_u64().unwrap_or(0) as usize;
        if let Some(initial_rates) = initial_rates {
            if initial_rates.len() > rates.len() || initial_rates.iter().zip(&rates)
                .any(|(saved, proposed)| saved.as_i64() != Some(*proposed))
            {
                return Ok(ask("The split changes an already fixed MCX rate. Confirm the original trade first."));
            }
        } else if already_fixed > 0
            && (already_fixed > rates.len() || rates.iter().take(already_fixed)
                .any(|proposed| outcome["mcx"].as_i64() != Some(*proposed)))
        {
            return Ok(ask("The split changes an already fixed MCX rate. Confirm the original trade first."));
        }
        if restored
            && last.is_some_and(|x| {
                x["status"] == "demo_booked" && x["rates_per_peti"] != json!(rates)
            })
        {
            return Ok(ask(
                "The recovered trade already has different confirmed rates.",
            ));
        }
        if let Some(saved) = last.and_then(|v| v["rates_per_peti"].as_array()) {
            if saved
                .iter()
                .zip(&rates)
                .any(|(a, b)| a.as_i64() != Some(*b))
                || saved.len() > rates.len()
            {
                return Ok(ask(
                    "A previously fixed rate differs. Please check the split.",
                ));
            }
            if saved.len() == rates.len() {
                return Ok(Some(
                    json!({"action":"hold","reply":format!("All {} peti already have the specified rates.", rates.len())}),
                ));
            }
        }
        let reply = format!(
            "{party}: {first} peti at MCX ₹{rate1}, {second} at ₹{rate2}, premium {premium:+}/kg. Zero MCX pending."
        );
        return Ok(Some(
            json!({"action":"fix","reply":reply,"committed_change":{
                "status":if restored {"demo_booked"} else {"demo_fixed"}, "kind":"PREMIUM_MCX",
                "original_event_id":reference,"line":0,"party":party,"peti":first+second,
                "fixed_peti":first+second,"pending_peti":0,"signed_premium":premium,
                "rates_per_peti":rates,"customer_reply":reply
            }}),
        ));
    }
    if outcome["status"] != "demo_booked"
        || outcome["kind"] != "GST_DIRECT"
        || !outcome["bookings"].is_null()
    {
        return Ok(ask(
            "Please confirm which fully priced direct-price trade to change.",
        ));
    }
    let party = s(&outcome["party"]);
    let current = last
        .and_then(|v| v["peti"].as_i64())
        .or_else(|| outcome["peti"].as_i64())
        .ok_or("missing original quantity")?;
    let (status, next, reply) = if cancellation.is_some() {
        (
            "trial_void",
            0,
            format!(
                "{party}: cancelled the referenced {current}-peti trade. The original entry remains in the audit trail."
            ),
        )
    } else {
        let (old, new) = (number(2)?, number(3)?);
        if !(1..=50).contains(&new) || old == new || current != old {
            return Ok(ask(
                "The current quantity differs. Check the original trade before changing it.",
            ));
        }
        (
            "trial_modify",
            new,
            format!(
                "{party}: changed the referenced trade from {old} to {new} peti at its original rate."
            ),
        )
    };
    Ok(Some(
        json!({"action":"trade_change","reply":reply,"committed_change":{
            "status":status,"kind":"GST_DIRECT","original_event_id":reference,"line":0,
            "party":party,"previous_peti":current,"peti":next,"pending_peti":0,
            "gst_inclusive_price":outcome["gst_inclusive_price"],"customer_reply":reply
        }}),
    ))
}
