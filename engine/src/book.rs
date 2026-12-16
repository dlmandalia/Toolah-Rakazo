#[path = "postgres.rs"]
mod postgres;
use crate::dictionary::FORMS;
use anyhow::{Context, Result, anyhow, bail};
use chrono::{Days, NaiveDate};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    process::{Command, Stdio},
    sync::LazyLock,
    time::Instant,
};

fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().ok_or_else(|| anyhow!("Missing {k}"))
}
fn query(sql: &str, params: &[(&str, &str)]) -> Result<Value> {
    let mut c = postgres::command();
    for (k, v) in params {
        c.arg("-v").arg(format!("{k}={v}"));
    }
    let mut process = c
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    {
        let mut stdin = process.stdin.take().context("psql input unavailable")?;
        writeln!(stdin, "SET statement_timeout='12s';\n{sql}")?;
    }
    let res = process.wait_with_output()?;
    if !res.status.success() {
        bail!(
            "Ledger lookup failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );
    }
    Ok(serde_json::from_slice(&res.stdout)?)
}

static WORDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w+").unwrap());
static MONEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[+-]?\d+(?:\.\d+)?").unwrap());
fn words(s: &str) -> String {
    WORDS
        .find_iter(s)
        .map(|m| m.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}
fn has(s: &str, needle: &str) -> bool {
    format!(" {s} ").contains(&format!(" {needle} "))
}
fn parties(s: &str) -> BTreeSet<&'static str> {
    FORMS
        .iter()
        .filter(|(alias, _)| has(s, alias))
        .map(|(_, name)| name.as_str())
        .collect()
}
fn any(s: &str, items: &[&str]) -> bool {
    items.iter().any(|v| has(s, v))
}

pub fn purchase_change(v: &Value) -> Result<Value> {
    let e = &v["event"];
    let Some(book) = v["book"].as_str() else {
        return Ok(Value::Null);
    };
    let text = field(e, "text")?.to_lowercase().replace(',', "");
    let s = words(&text);
    if book.is_empty()
        || e["edited"] == true
        || e["forwarded"] == true
        || e["quoted"] == true && e["quoted_id"].as_str().is_none_or(str::is_empty)
        || e["media"] == true
        || text.contains('?')
        || !any(&s, &["purchase", "kharid", "supplier"])
        || any(
            &s,
            &[
                "quote",
                "indicative",
                "duplicate",
                "forward",
                "cancel",
                "correction",
                "shayad",
                "agar",
                "mat kar",
                "mat likh",
                "nahi kar",
                "pakki nahi",
                "final nahi",
            ],
        )
    {
        return Ok(Value::Null);
    }
    static WEIGHT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|[^.\d+-])(\d+(?:\.\d+)?)\s*kg\b").unwrap());
    static MCX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bmcx\s*(\d+(?:\.\d+)?)\b").unwrap());
    static PREMIUM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\bpremium\s*([+-]\d+(?:\.\d+)?)|(?:^|[^\w])([+-]\d+(?:\.\d+)?)\s+premium\b")
            .unwrap()
    });
    fn captures(re: &Regex, t: &str) -> BTreeSet<String> {
        re.captures_iter(t)
            .filter_map(|c| {
                c.iter()
                    .skip(1)
                    .flatten()
                    .next()
                    .map(|m| m.as_str().to_owned())
            })
            .collect()
    }
    let names = parties(&s);
    let weights = captures(&WEIGHT, &text);
    let mcx = captures(&MCX, &text);
    let premiums = captures(&PREMIUM, &text);
    if names.len() != 1 || weights.len() != 1 || mcx.len() > 1 || premiums.len() > 1 {
        return Ok(Value::Null);
    }
    let party = *names.first().unwrap();
    let kg = weights.first().unwrap().parse::<f64>()?;
    if !kg.is_finite() || kg <= 0.0 {
        return Ok(Value::Null);
    }
    let metal = match (has(&s, "silver"), has(&s, "gold")) {
        (true, false) => "silver",
        (false, true) => return Ok(json!({"status":"clarification","customer_reply":"Please send the Gold purchase with the party, 999 or 995 purity, weight, and the agreed pricing terms."})),
        _ => return Ok(Value::Null),
    };
    let mut terms = json!({});
    for (key, values) in [("mcx", mcx), ("premium", premiums)] {
        if let Some(term) = values.first() {
            let n = term.parse::<f64>()?;
            if !n.is_finite() || (key == "mcx" && n <= 0.0) {
                return Ok(Value::Null);
            }
            terms[key] = json!(n);
        }
    }
    let fixing =
        any(&s, &["wahi", "usi", "isi", "pehle wali", "existing"]) && any(&s, &["fix", "final"]);
    let mut parent = Value::Null;
    let mut amounts = json!({"net_rate":"","inclusive_rate":"","bill":""});
    let reply;
    if fixing {
        let candidates = query(
            include_str!("open_purchases.sql"),
            &[
                ("book", book),
                ("platform", field(v, "platform")?),
                ("run", v["run"].as_str().unwrap_or("")),
                ("party", party),
            ],
        )?;
        let matching: Vec<_> = candidates
            .as_array()
            .context("Invalid open lots")?
            .iter()
            .filter(|r| {
                r[1]["metal"] == metal
                    && r[1]["kg"].as_f64() == Some(kg)
                    && r[1]["terms"].as_object().is_some_and(|old| {
                        old.iter()
                            .all(|(k, v)| terms[k].is_null() || terms[k].as_f64() == v.as_f64())
                    })
            })
            .collect();
        if matching.len() != 1 {
            return Ok(
                json!({"status":"clarification","customer_reply":format!("{party} ki {kg} kg purchase ki original booking slip bhej dijiye, taaki sahi entry fix ho.")}),
            );
        }
        let row = matching[0];
        parent = row[0].clone();
        for (k, v) in row[1]["terms"].as_object().unwrap() {
            terms[k] = v.clone();
        }
        if terms["mcx"].is_null() || terms["premium"].is_null() {
            return Ok(
                json!({"status":"clarification","customer_reply":"Baaki price component ka confirmed rate bata dijiye."}),
            );
        }
        amounts=crate::purchase::price(&json!({"method":"mcx","metal":metal,"kg":kg,"mcx":terms["mcx"],"premium":terms["premium"]})).map_err(|e|anyhow!(e))?;
        reply = format!(
            "{party} ki wahi {kg} kg purchase fix ho gayi. MCX {}, premium {:+}.",
            terms["mcx"].as_f64().unwrap(),
            terms["premium"].as_f64().unwrap()
        );
    } else {
        if !any(&s, &["purchase pakki", "pakki purchase", "purchase final"])
            || terms.as_object().unwrap().len() != 1
        {
            return Ok(Value::Null);
        }
        let missing = if terms["mcx"].is_null() {
            "mcx"
        } else {
            "premium"
        };
        if !["ka call", "baad", "pending", "khula", "khuli", "open"]
            .iter()
            .any(|t| has(&s, &format!("{missing} {t}")))
        {
            return Ok(Value::Null);
        }
        reply = format!(
            "{party} ki {kg} kg {metal} purchase book ho gayi. {} pending hai.",
            missing.to_uppercase()
        );
    }
    let mut price =
        json!({"side":"purchase","party":party,"method":"mcx","metal":metal,"kg":kg,"terms":terms});
    for (k, val) in amounts.as_object().unwrap() {
        price[k] = val.clone()
    }
    let mut result = json!({"status":if fixing{"purchase_fixed"}else{"purchase_booked"},"party":party,"pricing":price,"customer_reply":reply});
    if fixing {
        result["original_event_id"] = parent
    }
    Ok(result)
}

static RANGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:last|past|pichle|pichhle)\s+(\d+|two|three|five|seven)\s+(?:days?|din)\b")
        .unwrap()
});
static SINCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:since|from)\s+(\d{1,2})(?:st|nd|rd|th)?\s+(jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:tember)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)(?:\s+(\d{4}))?\b").unwrap()
});
static ISO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d{4}-\d{2}-\d{2}\b").unwrap());
static RECENT_PETI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:last|past)\s+(\d+|two|three|five|seven)\s+peti\b").unwrap());
fn report_count(text: &str) -> u64 {
    match text {
        "two" => 2,
        "three" => 3,
        "five" => 5,
        "seven" => 7,
        other => other.parse().unwrap_or(0),
    }
}

pub fn report_request(text: &str) -> Value {
    let t = text.to_lowercase().replace(['’', '\''], "");
    let s = words(&t);
    let sale = any(
        &s,
        &["sales", "sale", "sell", "sold", "becha", "बिक्री", "વેચાણ"],
    );
    let purchase = any(
        &s,
        &[
            "purchases",
            "purchase",
            "buy",
            "bought",
            "kharid",
            "खरीद",
            "ખરીદી",
        ],
    );
    let mcx = any(&s, &["mcx", "m6", "एमसीएक्स", "એમસીએક્સ"]);
    let premium = any(&s, &["premium", "प्रीमियम", "પ્રીમિયમ"]);
    let pending = any(
        &s,
        &[
            "pending",
            "unfixed",
            "baaki",
            "baki",
            "left",
            "बाकी",
            "પેન્ડિંગ",
            "બાકી",
        ],
    );
    let fixing_question = any(&s, &["rate fixing", "price cutting", "cut mcx"]);
    let premium_fixed = premium && !pending && any(&s, &["fixed", "added", "appended"]);
    let money_report = any(&s, &["spending", "amount", "value", "rupee", "rupees"]);
    let trade = any(
        &s,
        &[
            "trade",
            "trades",
            "booking detail",
            "bookings",
            "daily",
            "closing",
            "poori book",
        ],
    );
    let day_only = s.split_whitespace().count() <= 3
        && any(
            &s,
            &[
                "today",
                "todays",
                "yesterday",
                "yesterdays",
                "aaj",
                "आज",
                "આજ",
            ],
        );
    let question = t.contains('?')
        || day_only
        || any(
            &s,
            &[
                "how",
                "which",
                "whose",
                "give",
                "show",
                "tell",
                "total",
                "report",
                "detail",
                "details",
                "kitna",
                "kitni",
                "kitne",
                "batao",
                "kaun",
                "kaiska",
                "daily",
                "closing",
                "कितना",
                "कुल",
                "કેટલું",
                "કુલ",
            ],
        );
    let recent = mcx.then(|| RECENT_PETI.captures(&s)).flatten();
    if !(sale
        || purchase
        || trade
        || fixing_question
        || (mcx || premium) && pending
        || premium_fixed
        || mcx && money_report
        || recent.is_some())
        || !question
        || any(
            &s,
            &[
                "pakka",
                "pakki",
                "fix kar",
                "book kar",
                "final kar",
                "book karo",
                "please book",
                "nayi booking",
            ],
        )
        || t.contains('₹')
        || MONEY
            .find_iter(&t)
            .any(|m| t[m.end()..].trim_start().starts_with("kg"))
    {
        return Value::Null;
    }
    let clarify = |text: &str| json!({"clarify":text});
    if any(
        &s,
        &[
            "not yet delivered",
            "pending sell data",
            "pending delivery",
            "needs to be delivered",
            "book dlv pend",
        ],
    ) || pending && sale && !mcx && !premium && !purchase
    {
        return clarify(
            "Delivery pending ke liye delivery ledger chahiye. Is sales book se booking aur rate fixing report de sakta hoon.",
        );
    }
    if money_report {
        return clarify(
            "Quantity chahiye ya rupee amount? Fixed booking value aur actual payment alag reports hain.",
        );
    }
    if sale && purchase && any(&s, &["minus", "net weight", "stock"]) {
        return clarify(
            "Purchase minus sale kis date se? Available stock ke liye opening stock aur delivery records bhi chahiye.",
        );
    }

    let names = parties(&s);
    if names.len() > 1 {
        return clarify("Kaunsi party ki report chahiye? Ek party ka naam batayenge?");
    }
    let party = names.first().copied().unwrap_or("");
    if let Some(recent) = recent {
        let count = report_count(&recent[1]);
        return if party.is_empty() || !(1..=25).contains(&count) {
            clarify("Kaunsi party ki last 1 se 25 peti ki fixed MCX rates chahiye?")
        } else {
            json!({"period":"all","metric":"recent_mcx","party":party,"metal":"silver","side":"sale","count":count})
        };
    }
    if party.is_empty() {
        let named = Regex::new(r"\b(?:for|of)\s+([\p{L}][\p{L}\s]*)$").unwrap();
        if let Some(value) = named.captures(&s) {
            let tail = value[1].trim();
            if !any(
                tail,
                &[
                    "silver",
                    "gold",
                    "today",
                    "yesterday",
                    "tomorrow",
                    "all",
                    "current",
                    "mcx",
                    "rate",
                    "sell",
                    "sales",
                    "purchase",
                    "last",
                    "past",
                ],
            ) {
                return clarify("Kis party ka report chahiye? Naam ek baar confirm karenge?");
            }
        }
    }
    if any(&s, &["kal", "कल", "કાલ"]) && !any(&s, &["yesterday", "tomorrow"]) {
        return clarify("Kal se aapka matlab yesterday hai ya tomorrow?");
    }
    let metric = if premium_fixed {
        "premium_fixed"
    } else if pending || fixing_question {
        match (mcx || fixing_question, premium) {
            (true, false) => "mcx",
            (false, true) => "premium",
            _ => "pending",
        }
    } else if sale && !purchase {
        "sales"
    } else if purchase && !sale {
        "purchases"
    } else {
        "daily"
    };
    let side = match (sale, purchase) {
        (true, false) => "sale",
        (false, true) => "purchase",
        _ => "",
    };
    let metal = match (has(&s, "silver"), has(&s, "gold")) {
        (true, false) => "silver",
        (false, true) => "gold",
        _ => "",
    };
    let mut req = json!({"period":"today","metric":metric,"side":side,"metal":metal,"party":party,
        "box":any(&s,&["in a box","box","table","party wise","by party"]),
        "summary":has(&s,"total") && !any(&s,&["detail","details","party wise","by party"]),
        "daywise":any(&s,&["daywise","day wise","by date","date wise"])});
    if let Some(cap) = RANGE.captures(&s) {
        let n = report_count(&cap[1]);
        if !(1..=31).contains(&n) {
            return clarify(
                "Ek report mein last 1 se 31 days dekh sakte hain. Kaunsi dates chahiye?",
            );
        }
        req["period"] = json!("last_days");
        req["days"] = json!(n);
    } else if let [first, last] = ISO.find_iter(&t).map(|m|m.as_str()).collect::<Vec<_>>().as_slice() {
        req["period"] = json!("date_range");
        req["date"] = json!(first);
        req["end"] = json!(last);
    } else if let Some(d) = ISO.find(&t) {
        req["period"] = json!(if has(&s, "since") {
            "since_date"
        } else {
            "date"
        });
        req["date"] = json!(d.as_str());
    } else if let Some(date) = SINCE.captures(&s) {
        req["period"] = json!("since_day_month");
        req["day"] = json!(date[1].parse::<u32>().ok());
        req["month"] = json!(
            [
                "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"
            ]
            .iter()
            .position(|v| date[2].starts_with(v))
            .map(|m| m + 1)
        );
        req["year"] = json!(date.get(3).and_then(|v| v.as_str().parse::<i32>().ok()));
    } else if any(
        &s,
        &["yesterday", "yesterdays", "बीते कल", "ગઈકાલ", "ગઈકાલનું"],
    ) {
        req["period"] = json!(if has(&s, "since") {
            "since_yesterday"
        } else {
            "yesterday"
        });
    } else if has(&s, "tomorrow") {
        req["period"] = json!("tomorrow");
    } else if any(&s, &["today", "todays", "aaj", "आज", "આજ", "આજનું"]) {
        req["period"] = json!("today");
    } else if any(&s, &["last", "since", "from date", "between"]) {
        return clarify(
            "Kaunsi booking date ya period chahiye? Jaise yesterday, last 7 days, ya since 28 Nov.",
        );
    } else if pending
        || fixing_question
        || any(&s, &["all dates", "all time", "overall", "poori book"])
    {
        req["period"] = json!("all");
    }
    req
}

pub fn read_book(v: &Value) -> Result<Value> {
    let day = field(v, "day")?;
    let end = v["end"].as_str().unwrap_or(day);
    for date in [day, end].into_iter().filter(|x| !x.is_empty()) {
        NaiveDate::parse_from_str(date, "%Y-%m-%d")?;
    }
    let through = v["through"]
        .as_i64()
        .map(|n| n.to_string())
        .unwrap_or_default();
    let start = Instant::now();
    let rows = query(
        include_str!("report.sql"),
        &[
            ("platform", field(v, "platform")?),
            ("book", field(v, "book")?),
            ("day", day),
            ("end", end),
            ("party", v["party"].as_str().unwrap_or("")),
            ("metal", v["metal"].as_str().unwrap_or("")),
            ("run", v["run"].as_str().unwrap_or("")),
            ("through", &through),
        ],
    )?;
    Ok(
        json!({"booking_date":day,"through_date":end,"parties":rows,"source":"PostgreSQL","lookup_ms":start.elapsed().as_millis() as u64}),
    )
}

fn report_dates(req: &Value, today: NaiveDate) -> Result<(Option<NaiveDate>, NaiveDate)> {
    use chrono::Datelike;
    let before = |n| today.checked_sub_days(Days::new(n)).context("Invalid date");
    let day =
        |key| -> Result<NaiveDate> { Ok(NaiveDate::parse_from_str(field(req, key)?, "%Y-%m-%d")?) };
    let dates = match field(req, "period")? {
        "today" => (Some(today), today),
        "yesterday" => (Some(before(1)?), before(1)?),
        "since_yesterday" => (Some(before(1)?), today),
        "tomorrow" => {
            let next = today
                .checked_add_days(Days::new(1))
                .context("Invalid date")?;
            (Some(next), next)
        }
        "last_days" => (
            Some(before(
                req["days"]
                    .as_u64()
                    .filter(|n| (1..=31).contains(n))
                    .context("Invalid days")?
                    - 1,
            )?),
            today,
        ),
        "date" => (Some(day("date")?), day("date")?),
        "date_range" => (Some(day("date")?), day("end")?),
        "since_date" => (Some(day("date")?), today),
        "since_day_month" => {
            let month = req["month"].as_u64().context("Invalid month")? as u32;
            let day = req["day"].as_u64().context("Invalid day")? as u32;
            let year = req["year"].as_i64().map(|v| v as i32);
            let mut first = NaiveDate::from_ymd_opt(year.unwrap_or(today.year()), month, day)
                .context("Invalid date")?;
            if year.is_none() && first > today {
                first = NaiveDate::from_ymd_opt(today.year() - 1, month, day)
                    .context("Invalid date")?;
            }
            (Some(first), today)
        }
        "all" => (None, today),
        _ => bail!("Unsupported report period"),
    };
    if dates.0.is_some_and(|start| start > dates.1) {
        bail!("Report start is after end");
    }
    Ok(dates)
}

pub fn reply_report(v: &Value) -> Result<Value> {
    let req = &v["request"];
    let today = NaiveDate::parse_from_str(field(v, "event_day")?, "%Y-%m-%d")?;
    let Ok((from, to)) = report_dates(req, today) else {
        return Ok(
            json!(["Date clear nahi hai. Exact booking date ya valid start date batayenge?",{"source":"PostgreSQL","clarification":true}]),
        );
    };
    let metric = field(req, "metric")?;
    if ![
        "daily",
        "sales",
        "purchases",
        "pending",
        "mcx",
        "premium",
        "premium_fixed",
        "recent_mcx",
    ]
    .contains(&metric)
    {
        bail!("Unsupported report metric")
    }
    let snapshot = read_book(&json!({
        "platform":v["platform"],"book":v["book"].as_str().unwrap_or("Native platform trial"),
        "run":v["run"],"day":from.filter(|_| metric != "premium_fixed").map(|date|date.to_string()).unwrap_or_default(),"end":to.to_string(),
        "party":req["party"],"metal":req["metal"]
    }))?;
    Ok(json!([
        render_report(
            req,
            from,
            to,
            &snapshot,
            v["platform"].as_str().unwrap_or("")
        )?,
        snapshot
    ]))
}

fn quantity(peti: i64, kg: f64) -> String {
    let kg = (kg * 1_000_000.).round() / 1_000_000.;
    if peti != 0 {
        format!("{peti} peti / {kg} kg")
    } else {
        format!("{kg} kg")
    }
}

fn metal_quantity(metal: &str, peti: i64, kg: f64) -> String {
    if metal == "gold" && kg > 0. && kg < 1. {
        format!("{} g", (kg * 10_000.).round() / 10.)
    } else {
        quantity(peti, kg)
    }
}

fn render_report(
    req: &Value,
    from: Option<NaiveDate>,
    to: NaiveDate,
    snapshot: &Value,
    platform: &str,
) -> Result<String> {
    let metric = field(req, "metric")?;
    let period = match from {
        Some(day) if day == to => day.format("%d %b %Y").to_string(),
        Some(day) => format!("{} to {}", day.format("%d %b %Y"), to.format("%d %b %Y")),
        None if matches!(metric, "mcx" | "premium" | "pending") =>
            format!("All open trades through {}", to.format("%d %b %Y")),
        None => format!("All dates through {}", to.format("%d %b %Y")),
    };
    let title = match metric {
        "sales" => "📤 *SALES BOOKED",
        "purchases" => "📥 *PURCHASES BOOKED",
        "mcx" => "❓ *MCX PENDING",
        "recent_mcx" => "📊 *RECENT MCX FIXINGS",
        "premium" => "❓ *PREMIUM PENDING",
        "pending" => "❓ *RATE FIXING PENDING",
        "premium_fixed" => "🏷️ *PREMIUM FIXED",
        _ if req["summary"] == true => "📈 *TRADE TOTALS",
        _ => "📊 *DAILY TRADES",
    };
    let party = req["party"]
        .as_str()
        .filter(|p| !p.is_empty())
        .map(|p| format!(" · {p}"))
        .unwrap_or_default();
    let date_basis = if metric == "premium_fixed" { " · Fixing date" } else if from.is_some() { " · Booking dates" } else { "" };
    let mut text = format!("{title} · {platform}{party}*\n_{period}{date_basis}_");
    let mut entries: Vec<&Value> = snapshot["parties"]
        .as_array()
        .context("Invalid report rows")?
        .iter()
        .filter(|row| {
            req["side"]
                .as_str()
                .is_none_or(|side| side.is_empty() || row["side"] == side)
        })
        .flat_map(|row| row["bookings"].as_array().into_iter().flatten())
        .collect();
    entries.sort_by_key(|r| {
        (
            r["booked_on"].as_str(),
            r["seq"].as_i64(),
            r["line"].as_i64(),
        )
    });
    if metric == "premium_fixed" {
        entries.retain(|r| {
            let date = r["premium_fixed_on"].as_str().and_then(|v| NaiveDate::parse_from_str(v, "%Y-%m-%d").ok());
            date.is_some_and(|d| d <= to && from.is_none_or(|first| d >= first))
        });
    }
    if metric == "recent_mcx" {
        let count = req["count"]
            .as_u64()
            .filter(|n| (1..=25).contains(n))
            .context("Invalid peti count")? as usize;
        let mut fixed = 0;
        for row in entries.into_iter().rev() {
            if row["metal"] != "silver" {
                continue;
            }
            let Some(rates) = row["rates"].as_array() else {
                continue;
            };
            let source = field(row, "source_id")?;
            let reference = row["reference"]
                .as_str()
                .unwrap_or_else(|| source.rsplit('-').next().unwrap_or(source));
            for rate in rates
                .iter()
                .rev()
                .filter_map(Value::as_f64)
                .take(count - fixed)
            {
                let date = NaiveDate::parse_from_str(field(row, "booked_on")?, "%Y-%m-%d")?;
                text.push_str(&format!(
                    "\n• {} · {reference} — 1 peti · MCX ₹{rate}/kg",
                    date.format("%d-%m-%Y")
                ));
                if let Some(premium) = row["premium"].as_f64() {
                    text.push_str(&format!(" · Premium {premium:+}/kg"));
                }
                fixed += 1;
            }
            if fixed == count {
                break;
            }
        }
        text.push_str(&format!(
            "\n\n📊 Fixed rates shown for *{fixed} of {count} peti* requested."
        ));
        return Ok(text);
    }
    let pending_only = matches!(metric, "mcx" | "premium" | "pending");
    let mcx = |r: &Value| {
        let peti = r["mcx_left"].as_i64().unwrap_or(0);
        (peti, r["mcx_kg"].as_f64().unwrap_or(0.) + peti as f64 * 30.)
    };
    let premium = |r: &Value| {
        let peti = r["premium_left"].as_i64().unwrap_or(0);
        (
            peti,
            r["premium_kg"].as_f64().unwrap_or(0.) + peti as f64 * 30.,
        )
    };
    if pending_only {
        entries.retain(|r| {
            metric != "premium" && mcx(r).1 > 0. || metric != "mcx" && premium(r).1 > 0.
        });
    }
    let purity = |r: &Value| match r["purity"].as_str() {
        Some("999") => " 999",
        Some("995") => " 995",
        _ => "",
    };
    let metal_label = |metal: &str| if metal == "gold" { "Gold" } else { "Silver" };
    let side_label = |side: &str| if side == "sale" { "📤 *Sales" } else { "📥 *Purchases" };
    let mut totals = BTreeMap::<(&str, &str, &str), (i64, f64, i64, f64, i64, f64)>::new();
    for row in &entries {
        let total = totals
            .entry((field(row, "side")?, field(row, "metal")?, purity(row)))
            .or_default();
        total.0 += row["peti"].as_i64().unwrap_or(0);
        total.1 += row["kg"].as_f64().unwrap_or(0.);
        let pending = mcx(row);
        total.2 += pending.0;
        total.3 += pending.1;
        let pending = premium(row);
        total.4 += pending.0;
        total.5 += pending.1;
    }
    if totals.is_empty() {
        text.push_str(match metric {
            "mcx" => "\n\n✅ No MCX pending.",
            "premium" => "\n\n✅ No premium pending.",
            "pending" => "\n\n✅ No rate fixing pending.",
            "premium_fixed" => "\n\nNo premium fixings in this period.",
            _ => "\n\nNo matching bookings in this period.",
        });
        return Ok(text);
    }
    if metric == "daily" && from == Some(to) && req["summary"] != true
        && req["box"] != true && req["daywise"] != true
    {
        let mut shown = 0;
        for side in ["sale", "purchase"] {
            let trades: Vec<_> = entries.iter().filter(|r| r["side"] == side).collect();
            if trades.is_empty() { continue; }
            let n = trades.len();
            let unit = if n == 1 { "trade" } else { "trades" };
            text.push_str(&format!("\n\n{} · {n} {unit}*", side_label(side)));
            for row in trades.into_iter().take(10) {
                shown += 1;
                let metal = field(row, "metal")?;
                let peti = row["peti"].as_i64().unwrap_or(0);
                let kg = row["kg"].as_f64().unwrap_or(0.);
                let (mp,mk) = mcx(row);
                let (pp,pk) = premium(row);
                text.push_str(&format!("\n• {} · {}{} · {}", field(row,"party")?, metal_label(metal), purity(row), metal_quantity(metal,peti,kg)));
                if mk > 0. && mk < kg && pk == 0. {
                    text.push_str(&format!("\n  ✅ {} priced", metal_quantity(metal,peti-mp,kg-mk)));
                }
                if mk > 0. { text.push_str(&format!("\n  ❓ MCX pending · {}", metal_quantity(metal,mp,mk))); }
                if pk > 0. { text.push_str(&format!("\n  ❓ Premium pending · {}", metal_quantity(metal,pp,pk))); }
                if mk == 0. && pk == 0. && (row["inclusive_rate"].is_number()
                    || row["rates"].as_array().is_some_and(|rates| !rates.is_empty()) && row["premium"].is_number())
                { text.push_str(" · ✅ Priced"); }
            }
        }
        if shown < entries.len() {
            text.push_str(&format!("\n\nShowing {shown} of {} trades. Ask for a party to see more.", entries.len()));
        }
        return Ok(text);
    }
    if metric != "premium_fixed" {
        for side in ["sale", "purchase"] {
            let count = entries.iter().filter(|r| r["side"] == side).count();
            if count == 0 { continue; }
            let unit = if count == 1 { "trade" } else { "trades" };
            text.push_str(&format!("\n\n{} · {count} {unit}*", side_label(side)));
            for ((_, metal, purity), (peti, kg, mp, mk, pp, pk)) in totals.iter().filter(|((s,_,_),_)| *s == side) {
                let label = metal_label(metal);
                if !pending_only {
                    text.push_str(&format!("\n• {label}{purity} · *{}*", metal_quantity(metal, *peti, *kg)));
                }
                if metric != "premium" && *mk > 0. {
                    text.push_str(&format!("\n• {label}{purity} · MCX pending · *{}*", metal_quantity(metal, *mp, *mk)));
                }
                if metric != "mcx" && *pk > 0. {
                    text.push_str(&format!("\n• {label}{purity} · Premium pending · *{}*", metal_quantity(metal, *pp, *pk)));
                }
            }
        }
    }
    if req["box"] == true {
        let mut parties = BTreeMap::<(&str, &str, &str, &str), (i64, f64, f64, f64)>::new();
        for row in entries {
            let key = (
                field(row, "side")?,
                field(row, "metal")?,
                field(row, "party")?,
                purity(row),
            );
            let line = parties.entry(key).or_default();
            line.0 += row["peti"].as_i64().unwrap_or(0);
            line.1 += row["kg"].as_f64().unwrap_or(0.);
            line.2 += mcx(row).1;
            line.3 += premium(row).1;
        }
        text.push_str("\n\n*Party-wise*");
        let count = parties.len();
        for ((side, metal, party, purity), (peti, kg, mcx, premium)) in parties.into_iter().take(12)
        {
            text.push_str(&format!(
                "\n\n*{party}* · {side} · {metal}{purity}\n```Booked   {}\nMCX      {} pending\nPremium  {} pending```",
                metal_quantity(metal,peti,kg), metal_quantity(metal,0,mcx), metal_quantity(metal,0,premium)
            ));
        }
        if count > 12 {
            text.push_str(&format!(
                "\n\nShowing 12 of {count} party rows. Ask for a party or shorter period."
            ));
        }
        return Ok(text);
    }
    if req["daywise"] == true {
        let mut by_day = BTreeMap::<(&str, &str, &str, &str), (i64, f64)>::new();
        for row in &entries {
            let key = (
                field(row, "booked_on")?,
                field(row, "side")?,
                field(row, "metal")?,
                purity(row),
            );
            let total = by_day.entry(key).or_default();
            let (peti, kg) = match metric {
                "mcx" => mcx(row),
                "premium" => premium(row),
                _ => (
                    row["peti"].as_i64().unwrap_or(0),
                    row["kg"].as_f64().unwrap_or(0.),
                ),
            };
            total.0 += peti;
            total.1 += kg;
        }
        text.push_str("\n\n*By date*");
        for ((date, side, metal, purity), (peti, kg)) in by_day {
            let day = NaiveDate::parse_from_str(date, "%Y-%m-%d")?;
            text.push_str(&format!(
                "\n• {} · {side} · {metal}{purity} — {}",
                day.format("%d-%m-%Y"),
                metal_quantity(metal, peti, kg)
            ));
        }
    }
    if !pending_only && metric != "premium_fixed" && req["summary"] == true {
        return Ok(text);
    }
    let count = entries.len();
    let position_db = std::env::var_os("BULLION_ROOT")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
        })
        .and_then(|root| {
            rusqlite::Connection::open_with_flags(
                root.join("sheet-writer.db"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .ok()
        });
    let mut prior = "";
    for row in entries.into_iter().take(20) {
        let date = field(row, if metric == "premium_fixed" { "premium_fixed_on" } else { "booked_on" })?;
        if date != prior && from != Some(to) {
            let display = NaiveDate::parse_from_str(date, "%Y-%m-%d")?;
            text.push_str(&format!("\n\n*{}*", display.format("%d-%m-%Y")));
            prior = date;
        }
        let source = field(row, "source_id")?;
        let metal = field(row, "metal")?;
        let gold = metal == "gold";
        let purchase = row["side"] == "purchase";
        let rate_unit = if gold { "10 g" } else { "kg" };
        let reference = position_db
            .as_ref()
            .and_then(|db| {
                db.query_row(
                    if gold || purchase { "SELECT row_no+1 FROM purchase_rows WHERE platform=?1 AND source=?2 AND ?3=0" }
                    else { "SELECT row_no+1 FROM positions WHERE platform=?1 AND source=?2 AND line=?3" },
                    rusqlite::params![platform, source, row["line"].as_i64().unwrap_or(0)],
                    |r| r.get::<_, i64>(0),
                )
                .ok()
            })
            .map(|n| if purchase {format!("P-{n}")} else if gold { format!("G-{n}") } else {n.to_string()})
            .or_else(|| row["reference"].as_str().map(str::to_owned))
            .unwrap_or_else(|| source.rsplit('-').next().unwrap_or(source).to_owned());
        let (mut peti, mut kg) = (
            row["peti"].as_i64().unwrap_or(0),
            row["kg"].as_f64().unwrap_or(0.),
        );
        if metric == "mcx" {
            (peti, kg) = mcx(row);
        }
        if metric == "premium" {
            (peti, kg) = premium(row);
        }
        text.push_str(&format!(
            "\n\n• *{}* · {}\n  #{reference} · {} · {}",
            field(row, "party")?,
            field(row, "side")?,
            format_args!("{}{}", metal_label(metal), purity(row)),
            metal_quantity(metal, peti, kg)
        ));
        let p = row["premium"].as_f64();
        if let Some(p) = p {
            text.push_str(&format!("\n  Premium *{p:+}/{rate_unit}*"));
        }
        if metric == "premium_fixed" { continue; }
        if let Some(price) = row["inclusive_rate"].as_f64() {
            text.push_str(&format!("\n  ✅ ₹{price}/{rate_unit} GST incl."));
        }
        if let Some(rates) = row["rates"].as_array() {
            let mut combined = BTreeMap::<String, usize>::new();
            for rate in rates.iter().filter_map(Value::as_f64) {
                *combined.entry(format!("{rate}")).or_default() += 1;
            }
            for (rate, n) in combined {
                text.push_str(&format!("\n  MCX ₹{rate}/{rate_unit}"));
                if let Some(p) = p
                    && let Ok(value) = rate.parse::<f64>()
                {
                    text.push_str(&format!(", net ₹{}/{rate_unit} before GST", value + p));
                }
                if n > 1 {
                    text.push_str(&format!(" ({n} peti)"));
                }
            }
        }
        let (p, k) = mcx(row);
        if k > 0. && metric != "premium" {
            text.push_str(&format!(
                "\n  ❓ MCX pending · {}",
                metal_quantity(metal, p, k)
            ));
        }
        let (p, k) = premium(row);
        if k > 0. && metric != "mcx" {
            text.push_str(&format!(
                "\n  ❓ Premium pending · {}",
                metal_quantity(metal, p, k)
            ));
        }
    }
    if count > 20 {
        text.push_str(&format!(
            "\n\nShowing 20 of {count} bookings. Ask for a party or shorter period."
        ));
    }
    Ok(text)
}

pub fn ledger_subject(text: &str) -> Value {
    let mut s = text.to_lowercase();
    for (a, b) in [
        ("एमसीएक्स", "mcx"),
        ("कितना", "kitna"),
        ("कितनी", "kitni"),
        ("कितने", "kitne"),
        ("बाकी", "baki"),
        ("बकाया", "pending"),
        ("पेंडिंग", "pending"),
        ("है", "hai"),
        ("पेटी", "peti"),
        ("का", "ka"),
        ("कुल", "total"),
    ] {
        s = s.replace(a, b);
    }
    let s = words(&s);
    if !has(&s, "mcx") {
        return Value::Null;
    }
    let alias = FORMS.keys().filter(|k| has(&s, k)).max_by_key(|k| k.len());
    let rest = alias.map_or_else(
        || s.clone(),
        |a| format!(" {s} ").replacen(&format!(" {a} "), " ", 1),
    );
    let pending = [
        "pending",
        "baaki",
        "baki",
        "remaining",
        "open",
        "unfixed",
        "balance",
    ];
    let question = [
        "how", "what", "kitna", "kitni", "kitne", "batao", "dikhao", "show", "total", "balance",
    ];
    let subset = |allowed: &str| {
        rest.split_whitespace()
            .all(|w| allowed.split_whitespace().any(|a| a == w))
    };
    if !any(&rest, &pending)
        || (!any(&rest, &question) && !subset("mcx pending balance open baaki baki ka ki"))
    {
        return Value::Null;
    }
    if !subset(
        "pending baaki baki remaining open unfixed balance how what kitna kitni kitne batao dikhao show total is there much many the in book my all for mcx ka ki ke aur abhi hai hain peti price please customer customers across hamara hamari kul overall currently do we have tell me balance whats what s",
    ) {
        return json!(["clarify", null]);
    }
    json!(["query", alias.map(|a| &FORMS[a])])
}

pub fn ledger_answer(v: &Value) -> Result<Value> {
    let e = &v["event"];
    if e["edited"] == true || e["media"] == true {
        return Ok(Value::Null);
    }
    let subject = ledger_subject(field(e, "text")?);
    if subject.is_null() {
        return Ok(Value::Null);
    }
    let clarify = |msg: &str| json!({"status":"clarification","customer_reply":msg});
    let Some(book) = v["book"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(clarify(
            "Is conversation se kaunsi booking book ka balance dekhna hai?",
        ));
    };
    if subject[0] == "clarify" {
        return Ok(clarify(
            "Kis customer ka MCX pending dekhna hai, ya poori book ka total?",
        ));
    }
    let party = subject[1].as_str();
    if party.is_none() && v["total_balance"] == "off" {
        return Ok(clarify("Kis customer ka MCX pending dekhna hai?"));
    }
    let row = query(
        include_str!("balance.sql").trim_start_matches('\u{feff}'),
        &[
            ("book", book),
            ("platform", field(v, "platform")?),
            ("party", party.unwrap_or("")),
            ("run", v["run"].as_str().unwrap_or("")),
        ],
    )?;
    if row["valid"] != true {
        bail!("Ledger quantities need reconciliation");
    }
    let who = party.unwrap_or("Total");
    let reply = if row["lots"] == 0 {
        format!("{who}: is booking book mein koi booking darj nahi hai.")
    } else {
        format!(
            "{who}: {} peti ka MCX pending hai ({} peti booked).",
            row["pending"], row["qty"]
        )
    };
    Ok(
        json!({"status":"balance","party":party,"pending_peti":row["pending"],"booked_peti":row["qty"],"booking_lines":row["lots"],"book":book,"source":"PostgreSQL","customer_reply":reply}),
    )
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    #[test]
    fn reports_filter_premium_by_fixing_date_and_keep_summary_compact() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let ledger = json!({"parties":[{"side":"sale","bookings":[
            {"party":"Northstar","booked_on":"2026-12-14","premium_fixed_on":"2026-12-15","source_id":"one","side":"sale","metal":"gold","purity":"999","premium":150,"kg":0.1},
            {"party":"Other","booked_on":"2026-12-15","source_id":"two","side":"sale","metal":"silver","kg":30,"peti":1}
        ]}]});
        let fixed = report_request("Which trades had their premium added today?");
        assert_eq!(fixed["metric"], "premium_fixed");
        let rendered = render_report(&fixed, Some(date), date, &ledger, "Orca").unwrap();
        assert!(rendered.contains("Northstar") && rendered.contains("Fixing date"));
        assert!(!rendered.contains("Other"));
        let total = report_request("Total sales and purchases from 2026-12-14 to 2026-12-15");
        let (from, to) = report_dates(&total, date).unwrap();
        assert_eq!(from.unwrap().to_string(), "2026-12-14");
        let rendered = render_report(&total, from, to, &ledger, "Orca").unwrap();
        assert!(rendered.contains("Gold 999 · *100 g*") && rendered.contains("Silver · *1 peti / 30 kg*"));
        assert!(!rendered.contains("Northstar"));
    }
    #[test]
    fn chat_report_requests_keep_booking_intent_separate() {
        assert!(report_request("Total MCX spending")["clarify"].is_string());
        assert_eq!(
            report_request("Give me last 3 peti MCX price of DEMO ALLOY")["count"],
            3
        );
        assert!(report_request("Aaj 4 peti silver sale demo metals").is_null());
        let sale = report_request("Give me today's total sell");
        assert_eq!(
            (sale["metric"].as_str(), sale["period"].as_str()),
            (Some("sales"), Some("today"))
        );
        let history = report_request("Give me sell purchase detail of last 7 days daywise");
        assert_eq!(history["days"], 7);
        assert_eq!(history["metric"], "daily");
        let buy = report_request("Give me total buy since yesterday");
        assert_eq!(buy["metric"], "purchases");
        assert_eq!(buy["period"], "since_yesterday");
        assert_eq!(
            report_request("Give me yesterday’s total sales")["period"],
            "yesterday"
        );
        let pending = report_request("Now give me total pending rate of MCX in sell side");
        assert_eq!(pending["period"], "all");
        assert_eq!(pending["side"], "sale");
        assert_eq!(
            report_request("Give me todays trade for DEMO ALLOY")["party"],
            "DEMO ALLOY"
        );
        assert!(report_request("5 peti MCX price 152249 demo alloy so total 10 peti done").is_null());
        assert!(report_request("Give me total pending sell data")["clarify"].is_string());
        assert!(
            report_request("How much weight is pending for sell, purchase minus sell?")["clarify"]
                .is_string()
        );
        let today = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let (first, _) =
            report_dates(&report_request("Give me total sell since 28th Nov"), today).unwrap();
        assert_eq!(first.unwrap().to_string(), "2026-11-28");
    }
    #[test]
    fn firm_open_purchase_and_forwarded_duplicate() {
        let mut v = json!({"event":{"text":"Sunrise Jewellers silver 60 kg purchase pakki premium +150 MCX pending"},"book":"test","platform":"orca"});
        let result = purchase_change(&v).unwrap();
        assert_eq!(result["status"], "purchase_booked");
        assert!(result["pricing"]["terms"]["mcx"].is_null());
        v["event"]["text"] =
            json!("duplicate Sunrise Jewellers silver 60 kg purchase pakki premium +150 MCX pending");
        assert!(purchase_change(&v).unwrap().is_null());
    }
    #[test]
    fn unknown_customer_does_not_leak_into_total() {
        assert_eq!(
            ledger_subject("Unknown customer ka MCX pending kitna hai?")[0],
            "clarify"
        );
        assert_eq!(
            ledger_subject("कितना एमसीएक्स पेंडिंग है"),
            json!(["query", null])
        );
    }
}
