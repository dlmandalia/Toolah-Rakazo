use crate::silver;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::LazyLock};

pub(crate) static FORMS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(&std::env::var_os("BULLION_PARTY_FORMS")
            .map(|path| std::fs::read_to_string(path).expect("could not read party dictionary"))
            .unwrap_or_else(|| if cfg!(test) { include_str!("test_party_forms.json") } else { include_str!("party_forms.json") }.to_owned())).expect("invalid bundled dictionary")
});

fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn sale(text: &str, date: Option<&str>) -> Option<Value> {
    let norm = normalize(text);
    let tokens: Vec<_> = norm.split_whitespace().collect();
    let mut words = Vec::new();
    let mut party = None;
    let mut pos = 0;
    while pos < tokens.len() {
        let found = (1..=(tokens.len() - pos).min(6)).rev().find_map(|n| {
            FORMS
                .get(&tokens[pos..pos + n].join(" "))
                .map(|name| (n, name))
        });
        if let Some((n, name)) = found {
            if party.replace(name).is_some() {
                return None;
            }
            words.extend(["demo", "metals"]);
            pos += n;
        } else {
            words.push(tokens[pos]);
            pos += 1;
        }
    }
    let party = party?;
    if words.get(1..3) == Some(&["peti", "silver"]) {
        words.remove(2);
    }
    let mut delivery = None;
    if let [rest @ .., a, b] = words.as_slice() {
        if let (Some(a), Some(b)) = (silver::weekday(a), silver::weekday(b)) {
            delivery = Some(format!("{a}/{b}"));
            words.truncate(rest.len());
        }
    }
    let mut fixing = None;
    let pending = words.ends_with(&["mcx", "pending"]);
    if pending {
        words.truncate(words.len() - 2);
    } else if let [rest @ .., "mcx", "price" | "rate", rate] = words.as_slice() {
        let rate = silver::price(rate)?;
        let (len, qty) = match rest {
            [base @ .., qty, "peti"] => (base.len(), Some(qty.parse::<u64>().ok()?)),
            _ => (rest.len(), None),
        };
        fixing = Some((qty, rate));
        words.truncate(len);
    }
    let mut text = words.join(" ");
    for sign in ["+", "-"] {
        text = text.replace(&format!(" {sign} "), &format!(" {sign}"));
    }
    let mut result = silver::parse(&text, date)?;
    if pending && result["kind"] != "PREMIUM" {
        return None;
    }
    result["party"] = json!(party);
    if let Some((qty, rate)) = fixing {
        let total = result["peti"].as_u64()?;
        let qty = qty.unwrap_or(total);
        if qty == 0 || qty > total || result["kind"] != "PREMIUM" {
            return None;
        }
        result["kind"] = json!(if qty == total {
            "PREMIUM_MCX"
        } else {
            "PARTIAL_MCX"
        });
        result["mcx"] = json!(rate);
        result["fixed_peti"] = json!(qty);
        result["pending_peti"] = json!(total - qty);
    }
    if let Some(days) = delivery {
        if result.get("delivery_day").is_some() {
            return None;
        }
        result["delivery_day"] = json!(days);
    }
    result["rule_version"] = json!(3);
    Some(result)
}

#[derive(Serialize, Deserialize)]
pub struct Turn {
    pub text: String,
    pub sender: String,
    pub thread: String,
    pub at: i64,
    #[serde(default)]
    pub trusted_reply: bool,
}

fn same_thread(turns: &[Turn], thread: &str, at: i64, seconds: i64) -> bool {
    !thread.is_empty()
        && turns
            .iter()
            .all(|t| t.thread == thread && (0..=seconds).contains(&at.saturating_sub(t.at)))
        && turns.windows(2).all(|w| w[0].at <= w[1].at)
}

fn continued_sale(
    text: &str,
    date: Option<&str>,
    sender: &str,
    thread: &str,
    at: i64,
    history: &[Turn],
) -> Option<Value> {
    let normalized = normalize(text);
    if let Some((order, total)) = normalized.rsplit_once(" so total ") {
        let [.., prev, receipt] = history else {
            return None;
        };
        if !same_thread(&history[history.len() - 2..], thread, at, 3600)
            || prev.trusted_reply
            || prev.sender != sender
            || !receipt.trusted_reply
            || normalize(&prev.text) != order
        {
            return None;
        }
        let total = total.strip_suffix(" peti")?.parse::<u64>().ok()?;
        let r = normalize(&receipt.text);
        let (serial, body) = r.split_once(" — ")?;
        serial.parse::<u64>().ok()?;
        let (name, details) = body.split_once(": ")?;
        let canonical = FORMS.get(name)?;
        // An exact repeated order and a trusted, field-matched receipt resolve this spelling for this exchange only.
        let mut fields: Vec<_> = order.split_whitespace().collect();
        if fields.len() < 4 || fields[1] != "peti" {
            return None;
        }
        let premium = fields.pop()?;
        let qty = fields[0].parse::<u64>().ok()?;
        let spelling = fields[2..].join(" ");
        if FORMS.get(&spelling) != Some(canonical)
            && !(spelling == "ananat bullion" && canonical == "CEDAR BULLION")
        {
            return None;
        }
        let result = sale(&format!("{qty} peti {name} {premium}"), date)?;
        let compact = details.replace([',', '₹'], "").replace('−', "-");
        if total != qty.checked_mul(2)?
            || !compact.starts_with(&format!("{qty} peti / {} kg booked ", qty * 30))
            || !compact.contains(&format!("premium: {premium}/kg "))
            || !compact.ends_with("verified in silver booking.")
        {
            return None;
        }
        return Some(result);
    }
    let qty = normalized.parse::<u64>().ok()?;
    let [.., opener, q1, p, q2] = history else {
        return None;
    };
    if !same_thread(&history[history.len() - 4..], thread, at, 600)
        || sender != opener.sender
        || sender != p.sender
        || opener.trusted_reply
        || p.trusted_reply
        || !q1.trusted_reply
        || !q2.trusted_reply
        || q1.sender != q2.sender
    {
        return None;
    }
    let start = normalize(&opener.text);
    let (rate, name) = start.strip_suffix(" mcx rate")?.split_once(' ')?;
    let canonical = FORMS.get(name)?.to_ascii_lowercase();
    let premium = p.text.trim();
    let expected1 = format!(
        "❓ {canonical} has no booking pending mcx in silver booking (all fixed). is mcx {rate} for a new booking? please send peti and premium."
    );
    let expected2 =
        format!("❓ noted premium {premium} for {canonical}, mcx {rate}. how many peti?");
    if normalize(&q1.text) != expected1 || normalize(&q2.text) != expected2 {
        return None;
    }
    sale(
        &format!("{qty} peti {name} {premium} mcx rate {rate}"),
        date,
    )
}

pub fn parse(
    text: &str,
    date: Option<&str>,
    sender: &str,
    thread: &str,
    at: i64,
    history: &[Turn],
) -> Option<Value> {
    let lines: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() > 1 {
        if let Some(bookings) = lines
            .iter()
            .map(|l| sale(l, date))
            .collect::<Option<Vec<_>>>()
        {
            return Some(json!({"status":"demo_booked","bookings":bookings,"rule_version":3}));
        }
    }
    sale(text, date).or_else(|| continued_sale(text, date, sender, thread, at, history))
}

pub(super) fn customer_prefix(text: &str) -> Option<(&str, &str)> {
    FORMS
        .iter()
        .filter_map(|(alias, party)| {
            Some((
                alias.len(),
                party.as_str(),
                text.strip_prefix(alias)?.strip_prefix(' ')?,
            ))
        })
        .max_by_key(|entry| entry.0)
        .map(|(_, party, tail)| (party, tail))
}

/// A numbered silver premium booking with a signed differential and an explicitly open MCX leg.
pub fn formatted_sale(text: &str, date: Option<&str>) -> Option<Value> {
    static HEADER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
        r"^(?<ticket>[1-9][0-9]{0,11})\s*[-–—]\s*(?<party>[^:]+):\s*added\s+(?<peti>[0-9]+)\s+peti\s*/\s*(?<kg>[0-9]+)\s*kg\s+at\s+mcx\s*(?<sign>[+−-])\s*₹?\s*(?<rate>[0-9]{1,3}(?:,[0-9]{3})+|[0-9]+)\s*/\s*kg\.?$"
    ).unwrap()
    });
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = normalize(lines.next()?);
    let fields = HEADER.captures(&first)?;
    let party = FORMS.get(fields["party"].trim())?;
    let qty = fields["peti"].parse::<u16>().ok()?;
    if !(1..=50).contains(&qty) || fields["kg"].parse::<u16>().ok()? != qty * 30 {
        return None;
    }
    let sign = if &fields["sign"] == "+" { "+" } else { "-" };
    let premium = fields["rate"].replace(',', "");
    let mut day = None;
    let mut pending = false;
    for line in lines {
        let norm = normalize(line.trim_start_matches(['-', '•', ' ', '✅', '⏳']));
        if let Some(d) = norm.strip_prefix("promised delivery:") {
            if day.is_some() {
                return None;
            }
            day = Some(silver::weekday(d.trim())?);
        } else if norm == "mcx fixing pending" || norm == "mcx pending" {
            pending = true;
        } else if norm != "silver booking verified" {
            return None;
        }
    }
    if !pending {
        return None;
    }
    let mut sale = silver::parse(&format!("demo metals {qty} peti {sign}{premium}"), date)?;
    sale["party"] = json!(party);
    sale["booking_reference"] = json!(&fields["ticket"]);
    sale["pending_peti"] = json!(qty);
    if let Some(d) = day {
        sale["delivery_day"] = json!(d);
    }
    Some(sale)
}
