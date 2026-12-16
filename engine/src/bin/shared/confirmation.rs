use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

fn money(n: i64) -> String {
    decimal_money(Decimal::from(n))
}

fn decimal_money(value: Decimal) -> String {
    let value = value.round_dp(2);
    let absolute = value.abs().normalize().to_string();
    let (digits, fraction) = absolute.split_once('.').unwrap_or((&absolute, ""));
    let mut s = String::new();
    for (i, c) in digits.chars().enumerate() {
        let remaining = digits.len() - i;
        if i > 0 && remaining >= 3 && (remaining - 3) % 2 == 0 {
            s.push(',')
        }
        s.push(c);
    }
    if !fraction.is_empty() {
        s.push('.');
        s.push_str(fraction);
        if fraction.len() == 1 {
            s.push('0');
        }
    }
    format!("{}₹{s}", if value.is_sign_negative() { "−" } else { "" })
}

fn decimal(value: &Value) -> Option<Decimal> {
    value
        .as_str()
        .map_or_else(|| value.to_string().parse().ok(), |s| s.parse().ok())
}

fn signed_money(value: Decimal) -> String {
    format!(
        "{}{}",
        if value.is_sign_negative() { "" } else { "+" },
        decimal_money(value)
    )
}

fn purchase(platform: &str, reference: i64, outcome: &Value) -> Option<String> {
    let party = outcome["party"].as_str()?;
    let price = &outcome["pricing"];
    let terms = &price["terms"];
    let qty = decimal(&price["kg"])?.normalize();
    let (metal, unit) = match price["metal"].as_str()? {
        "silver" => ("Silver", "kg"),
        "gold" => ("Gold", "10 g"),
        _ => return None,
    };
    let method = price["method"].as_str()?;
    let purity = price["purity"]
        .as_str()
        .filter(|p| matches!(*p, "999" | "995"));
    let metal = purity.map_or_else(|| metal.to_owned(), |p| format!("{metal} {p}"));
    let is_sale = price["side"] == "sale";
    let (reference_label, heading) = if is_sale {
        (format!("Trade #G-{reference}"), "BOOKING CONFIRMED")
    } else {
        (format!("Purchase #P-{reference}"), "PURCHASE CONFIRMED")
    };
    let weight = if purity.is_some() && qty < Decimal::ONE {
        format!("{} g", (qty * Decimal::from(1000)).normalize())
    } else {
        format!("{qty} kg")
    };
    let title = format!("*{party} · {metal} · {reference_label}*");
    let (premium, mcx) = (decimal(&terms["premium"]), decimal(&terms["mcx"]));
    if method == "mcx" && (premium.is_none() || mcx.is_none()) {
        let (heading, premium, mcx) = match (premium, mcx) {
            (Some(premium), None) => (
                "PURCHASE PREMIUM BOOKED",
                format!("{}/{unit}", signed_money(premium)),
                "❓ Pending".to_owned(),
            ),
            (None, Some(mcx)) => (
                "PURCHASE MCX BOOKED",
                "❓ Pending".to_owned(),
                format!("{}/{unit}", decimal_money(mcx)),
            ),
            _ => return None,
        };
        let heading = if is_sale {
            heading.trim_start_matches("PURCHASE ")
        } else {
            heading
        };
        return Some(format!(
            "⏳ *{heading} · {platform}*\n{title}\n{weight}\nPremium *{premium}*\nMCX *{mcx}*\nNet rate *Pending*\nTap *Reply* with the remaining rate."
        ));
    }
    let rate = decimal_money(decimal(&price["inclusive_rate"])?);
    let total = decimal_money(decimal(&price["bill"])?);
    let detail = match method {
        "direct" => format!("Direct price\nRate incl. GST *{rate}/{unit}*"),
        "mcx" => format!(
            "Premium + MCX\nPremium *{}/{unit}*\nMCX *{}/{unit}*\nNet rate *{}/{unit}*\nRate incl. GST *{rate}/{unit}*",
            signed_money(premium?),
            decimal_money(mcx?),
            decimal_money(decimal(&price["net_rate"])?)
        ),
        "spot" => {
            let adjustment = decimal(&terms["adjustment"])?;
            let spot_label = if is_sale { "Spot sale" } else { "Spot purchase" };
            format!(
                "{spot_label}\nSpot *${}* · Adjustment *{:+}* · USD/INR *{}*\nDuty *{}/{unit}*\nNet rate *{}/{unit}*\nRate incl. GST *{rate}/{unit}*",
                decimal(&terms["spot"])?.normalize(),
                adjustment.normalize(),
                decimal(&terms["fx"])?.normalize(),
                decimal_money(decimal(&terms["duty"])?),
                decimal_money(decimal(&price["net_rate"])?)
            )
        }
        _ => return None,
    };
    Some(format!(
        "✅ *{heading} · {platform}*\n{title}\n{weight} · {detail}\nTotal incl. GST *{total}*"
    ))
}

pub fn trade_change(
    root: &Path,
    platform: &str,
    outcome: &Value,
) -> anyhow::Result<Option<String>> {
    let cancelled = match outcome["status"].as_str() {
        Some("trial_void") => true,
        Some("trial_modify") => false,
        _ => return Ok(None),
    };
    let Some(parent) = outcome["original_event_id"].as_str() else {
        return Ok(None);
    };
    let db = Connection::open_with_flags(
        root.join("sheet-writer.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let row: Option<i64> = db
        .query_row(
            "select row_no+1 from positions where platform=? and source=? and line=?",
            params![platform, parent, outcome["line"].as_i64().unwrap_or(0)],
            |r| r.get(0),
        )
        .optional()?;
    let reference = row
        .map(|row| row.to_string())
        .unwrap_or_else(|| parent.to_owned());
    let (Some(party), Some(old), Some(new), Some(rate)) = (
        outcome["party"].as_str(),
        outcome["previous_peti"].as_i64(),
        outcome["peti"].as_i64(),
        outcome["gst_inclusive_price"].as_i64(),
    ) else {
        return Ok(None);
    };
    let (heading, detail) = if cancelled {
        (
            "🛑 *BOOKING CANCELLED",
            format!("Cancelled {old} peti ({} kg)", old * 30),
        )
    } else {
        (
            "✏️ *BOOKING MODIFIED",
            format!(
                "Quantity changed from {old} to {new} peti ({} → {} kg)",
                old * 30,
                new * 30
            ),
        )
    };
    Ok(Some(format!(
        "{heading} · {platform}*\n*{party} · Silver · Trade #{reference}*\n{detail}\nRate {}/kg incl. GST",
        money(rate)
    )))
}

fn render(platform: &str, reference: &str, pos: &Value, day: Option<&str>) -> Option<String> {
    let party = pos[2].as_str()?;
    let qty = pos[3].as_i64()?;
    let pending = pos[6].as_i64()?;
    if qty < 1 || pending < 0 || pending > qty || pos[7] == "Yes" {
        return None;
    }
    let trade = format!("*{party} · Silver · Trade #{reference}*");
    let delivery = day
        .filter(|d| !d.trim().is_empty())
        .map(|d| format!("\nPromised delivery {d}"))
        .unwrap_or_default();
    let details = format!("{trade}\n{qty} peti · {} kg", qty * 30);
    if let Some(rate) = decimal(&pos[10]) {
        return (pending == 0 && rate > Decimal::ZERO).then(|| {
            format!(
                "✅ *BOOKING CONFIRMED · {platform}*\n{details}\nRate *{}/kg* incl. GST{delivery}",
                decimal_money(rate)
            )
        });
    }
    let premium = pos[4].as_i64()?;
    let differential = signed_money(Decimal::from(premium));
    let raw = pos[5].as_str()?;
    if raw.is_empty() && qty == pending {
        return Some(format!(
            "⏳ *PREMIUM BOOKED · {platform}*\n{details}\nPremium *{differential}/kg*\nMCX *❓ Pending*\nNet rate *Pending*{delivery}"
        ));
    }
    let mut rates = BTreeMap::new();
    for rate in raw.split(',') {
        *rates
            .entry(rate.trim().parse::<i64>().ok()?)
            .or_insert(0i64) += 1;
    }
    if rates.values().sum::<i64>() != qty - pending {
        return None;
    }
    let heading = if pending == 0 {
        "✅ *BOOKING CONFIRMED"
    } else {
        "⏳ *BOOKING PARTIALLY FIXED"
    };
    let mut body = format!("{heading} · {platform}*\n{details}\nPremium *{differential}/kg*");
    let show_quantity = rates.len() > 1 || pending > 0;
    for (mcx, count) in rates {
        if show_quantity {
            body.push_str(&format!("\n\n*{count} peti · {} kg fixed*", count * 30));
        }
        let net = money(mcx.checked_add(premium)?);
        let mcx = money(mcx);
        body.push_str(&format!("\nMCX *{mcx}/kg*\nNet rate *{net}/kg*"));
    }
    if pending > 0 {
        body.push_str(&format!(
            "\n\nMCX *❓ Pending* for {pending} peti\nNet rate *Pending* for {pending} peti"
        ));
    }
    body.push_str(&delivery);
    Some(body)
}

pub fn verified(
    root: &Path,
    platform: &str,
    id: &str,
    outcome: &Value,
) -> anyhow::Result<Option<String>> {
    let status = outcome["status"].as_str().unwrap_or("");
    if !matches!(
        status,
        "demo_booked"
            | "demo_fixed"
            | "premium_completed"
            | "purchase_booked"
            | "purchase_fixed"
            | "gold_booked"
            | "gold_fixed"
    ) {
        return Ok(None);
    }
    let db = Connection::open_with_flags(
        root.join("sheet-writer.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let parent = outcome["original_event_id"].as_str().unwrap_or(id);
    if matches!(
        status,
        "purchase_booked" | "purchase_fixed" | "gold_booked" | "gold_fixed"
    ) {
        let reference: Option<i64> = db.query_row(
            "select p.row_no+1 from purchase_rows p join synced s on s.platform=p.platform and s.source=? where p.platform=? and p.source=?",
            params![id,platform,parent], |r| r.get(0),
        ).optional()?;
        return Ok(reference.and_then(|reference| purchase(platform, reference, outcome)));
    }
    let mut replies = vec![];
    for (i, b) in outcome["bookings"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(outcome))
        .iter()
        .enumerate()
    {
        if b["status"] == "demo_booked"
            && !matches!(
                b["kind"].as_str(),
                Some("PREMIUM" | "PREMIUM_MCX" | "PARTIAL_MCX" | "GST_DIRECT" | "SPOT")
            )
        {
            return Ok(None);
        }
        let line = outcome["line"].as_i64().unwrap_or(i as i64);
        let saved:Option<(i64,String)>=db.query_row("select p.row_no+1,p.body from positions p join synced s on s.platform=p.platform and s.source=? where p.platform=? and p.source=? and p.line=?",params![id,platform,parent,line],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((row, raw)) = saved else {
            return Ok(None);
        };
        let pos: Value = serde_json::from_str(&raw)?;
        if pos[8] != id {
            return Ok(None);
        }
        let reference = row.to_string();
        let Some(text) = render(platform, &reference, &pos, b["delivery_day"].as_str()) else {
            return Ok(None);
        };
        replies.push(text);
    }
    Ok(Some(replies.join("\n\n")))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn exact_examples() {
        let mut pos = json!([
            "id",
            0,
            "C B PARTNERS HARBOR",
            3,
            -2700,
            "",
            3,
            "No",
            "id",
            "Orca",
            ""
        ]);
        assert_eq!(
            render("Orca", "157", &pos, Some("Thursday")).unwrap(),
            "⏳ *PREMIUM BOOKED · Orca*\n*C B PARTNERS HARBOR · Silver · Trade #157*\n3 peti · 90 kg\nPremium *−₹2,700/kg*\nMCX *❓ Pending*\nNet rate *Pending*\nPromised delivery Thursday"
        );
        pos = json!([
            "id", 0, "NORTHSTAR", 1, -2900, "151650", 0, "No", "id", "Orca", ""
        ]);
        assert_eq!(
            render("Orca", "153", &pos, None).unwrap(),
            "✅ *BOOKING CONFIRMED · Orca*\n*NORTHSTAR · Silver · Trade #153*\n1 peti · 30 kg\nPremium *−₹2,900/kg*\nMCX *₹1,51,650/kg*\nNet rate *₹1,48,750/kg*"
        );
        pos[4] = json!("");
        pos[5] = json!("");
        pos[10] = json!(161207.25);
        assert!(
            render("Orca", "153", &pos, None)
                .unwrap()
                .contains("Rate *₹1,61,207.25/kg* incl. GST")
        );
    }

    #[test]
    fn purchase_receipt_displays_only_verified_price_components() {
        let mut outcome = json!({"party":"SUNRISE","pricing":{
            "metal":"silver","kg":30,"method":"mcx","terms":{"premium":-2700},
            "net_rate":"","inclusive_rate":"","bill":""
        }});
        let pending = purchase("Rakazo", 8, &outcome).unwrap();
        assert!(
            pending.contains("PURCHASE PREMIUM BOOKED") && pending.contains("MCX *❓ Pending*")
        );
        assert!(!pending.contains("Total incl. GST"));
        outcome["pricing"]["terms"]["mcx"] = json!(160000);
        outcome["pricing"]["net_rate"] = json!("157300");
        outcome["pricing"]["inclusive_rate"] = json!("162019");
        outcome["pricing"]["bill"] = json!("4860570");
        let fixed = purchase("Rakazo", 8, &outcome).unwrap();
        assert!(
            fixed.contains("PURCHASE CONFIRMED") && fixed.contains("Total incl. GST *₹48,60,570*")
        );
        assert!(!fixed.contains("Pending"));
    }
}
