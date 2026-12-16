use chrono::{Datelike, NaiveDate, Weekday};
use serde_json::{Value, json};

pub(super) fn price(token: &str) -> Option<u32> {
    if !token.bytes().all(|c| c.is_ascii_digit() || c == b',') {
        return None;
    }
    let groups: Vec<_> = token.split(',').map(str::len).collect();
    match groups.as_slice() {
        [_] | [1..=3, 3] | [1..=2, 2, 3] => (),
        _ => return None,
    }
    token
        .replace(',', "")
        .parse()
        .ok()
        .filter(|p| (50000..=500000).contains(p))
}

fn premium(token: &str) -> Option<i32> {
    token.strip_prefix(['+', '-'])?;
    token.parse::<i32>().ok().filter(|p| p.abs_diff(0) <= 5000)
}

pub(super) fn weekday(token: &str) -> Option<&'static str> {
    [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ]
    .into_iter()
    .find(|day| day.eq_ignore_ascii_case(token))
}

// Match a complete sale. Consume every token, including a single known demo alias.
pub fn parse(text: &str, booking_date: Option<&str>) -> Option<Value> {
    let spaced = ["metals", "test"].iter().fold(text.to_owned(), |s, end| {
        s.replace(&format!("{end}+"), &format!("{end} +"))
            .replace(&format!("{end}-"), &format!("{end} -"))
    });
    let tokens: Vec<_> = spaced.split_whitespace().collect();
    let mut it = tokens.as_slice();
    let mut words = Vec::new();
    while let Some((&first, tail)) = it.split_first() {
        if it.starts_with(&["demo", "metals"]) || it.starts_with(&["dm", "test"]) {
            words.push("@party");
            it = &it[2..];
        } else {
            if first == "@party" {
                return None;
            }
            words.push(first);
            it = tail;
        }
    }
    let date = match booking_date {
        Some(raw) => Some(NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()?),
        None => None,
    };
    let (body, delivery) = match words.as_slice() {
        [body @ .., "next", "week"] => (body, Some("next week")),
        [body @ .., day, "delivery"] => (body, Some(weekday(day)?)),
        other => (other, None),
    };
    let (qty, party_first, fields) = match body {
        ["@party", qty, "peti", fields @ ..] => (*qty, true, fields),
        [qty, "peti", fields @ ..] => (*qty, false, fields),
        _ => return None,
    };
    let qty = qty.parse::<u16>().ok().filter(|q| (1..=50).contains(q))?;
    let mut result = json!({"status":"demo_booked","party":"DEMO-METALS","peti":qty,
                            "metal":"silver","rule_version":2,"kind":"PREMIUM"});
    if let Some(day) = delivery {
        result["delivery_day"] = json!(day);
    }
    if let Some(date) = date {
        result["booking_date"] = json!(date.to_string());
    }
    let (p, mcx) = match (party_first, fields) {
        (true, [day, "delivery", p]) if delivery.is_none() => {
            result["delivery_day"] = json!(weekday(day)?);
            (*p, None)
        }
        (true, ["full", "price", value, "per", "kg", "all", "inclusive"]) => {
            if date?.weekday() != Weekday::Sat {
                return None;
            }
            result["kind"] = json!("GST_DIRECT");
            result["gst_inclusive_price"] = json!(price(value)?);
            return Some(result);
        }
        (true, [p]) | (false, [p, "@party"] | ["@party", p]) => (*p, None),
        (false, [p, "@party", m] | ["@party", p, "and", "mcx", "price", "is", m]) => {
            (*p, Some(price(m)?))
        }
        (
            false,
            ["with", "gst", "price", value, "@party"] | ["gst-inclusive", "price", value, "@party"],
        ) => {
            if date?.weekday() != Weekday::Sat {
                return None;
            }
            result["kind"] = json!("GST_DIRECT");
            result["gst_inclusive_price"] = json!(price(value)?);
            return Some(result);
        }
        _ => return None,
    };
    result["signed_premium"] = json!(premium(p)?);
    if let Some(mcx) = mcx {
        result["kind"] = json!("PREMIUM_MCX");
        result["mcx"] = json!(mcx);
    }
    Some(result)
}
