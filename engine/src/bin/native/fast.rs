use super::*;
use regex::Regex;
use std::{collections::BTreeMap, sync::LazyLock};

macro_rules! re {
    ($pattern:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

static FORMS: LazyLock<BTreeMap<String, String>> =
    LazyLock::new(|| serde_json::from_str(&std::env::var_os("BULLION_PARTY_FORMS")
            .map(|path| std::fs::read_to_string(path).expect("could not read party dictionary"))
            .unwrap_or_else(|| if cfg!(test) { include_str!("../../test_party_forms.json") } else { include_str!("../../party_forms.json") }.to_owned())).unwrap());

pub(super) fn registered_party(label: &str) -> Option<&'static str> {
    FORMS.get(&norm(label)).map(String::as_str)
}

fn norm(t: &str) -> String {
    let t = t.to_lowercase().replace('−', "-").replace('₹', "");
    let t = re!(r"\b(?:aadha|half) (?:kg|kilo)\b").replace_all(&t, "0.5 kg");
    let t = re!(r"\b(?:teeno|teen|three) peti\b").replace_all(&t, "3 peti");
    let t = re!(r"\b(?:ek|one) peti\b").replace_all(&t, "1 peti");
    let t = re!(r"\b(?:do|two) peti\b").replace_all(&t, "2 peti");
    let t = re!(r"\bminus\s+(\d)").replace_all(&t, "-$1");
    let t = re!(r"\bplus\s+(\d)").replace_all(&t, "+$1");
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn question(party: &str, reply: &str) -> V {
    json!({"party":party,"action":"ask","reply":format!("{party} {reply}")})
}

pub fn delivery_extra_rate(text: &str) -> Option<V> {
    let text = norm(text);
    let extra = re!(r"\b(?:extra|excess)\s+(?:weight|kg|kilo)\b");
    let pricing = re!(r"\b(?:mcx|rate|price|pricing)\b");
    let scope =
        re!(r"\b(?:only|sirf|fakt)\b|\bnot\s+(?:for|in|the)\b|\b(?:peti|booking)\b.{0,30}\bnahi\b");
    (extra.is_match(&text) && pricing.is_match(&text) && scope.is_match(&text)).then(|| {
        json!({"action":"ask","reply":"Yeh rate Delivery ke extra weight ke liye hai. Booking MCX unchanged hai. Extra weight kis delivery ya invoice ka hai?"})
    })
}

#[cfg(test)]
#[test]
fn extra_weight_rate_cannot_become_a_booking_fix() {
    for text in [
        "QA METALS mcx price 151426 this is extra weight price not in new booking peti price",
        "Sirf extra kg ka MCX 151426",
    ] {
        let result = delivery_extra_rate(text).unwrap();
        assert_eq!(result["action"], "ask");
        assert!(result.get("committed_change").is_none());
    }
    assert!(delivery_extra_rate("QA METALS both booking peti rate cut 150510").is_none());
    assert!(delivery_extra_rate("QA METALS new booking 2 peti -2500").is_none());
}

// Consume each value once. Any unconsumed number or qualifier prevents a write.
fn take(t: &mut String, re: &Regex) -> Option<String> {
    let m = re.captures(t)?;
    let v = m.get(1)?.as_str().to_string();
    let range = m.get(0)?.range();
    t.replace_range(range, " ");
    Some(v)
}
fn decimal(t: &mut String, pat: &Regex) -> Option<f64> {
    take(t, pat)?.parse().ok()
}
fn clean(t: &str, allowed: &[&str]) -> bool {
    t.split(|c: char| c.is_whitespace() || ",;:.".contains(c))
        .filter(|w| !w.is_empty())
        .all(|w| allowed.contains(&w))
}

fn locate(t: &str) -> Option<(String, String)> {
    let tokens: Vec<_> = re!(r"\b[\pL\d]+\b").find_iter(t).collect();
    let mut found = None;
    let mut i = 0;
    while i < tokens.len() {
        let m = (1..=(tokens.len() - i).min(6)).rev().find_map(|n| {
            let span = tokens[i].start()..tokens[i + n - 1].end();
            FORMS.get(&t[span.clone()]).map(|p| (p, span, n))
        });
        if let Some((party, span, n)) = m {
            if found.is_some() {
                return None;
            }
            let mut body = t.to_string();
            body.replace_range(span, " ");
            found = Some((party.clone(), body));
            i += n;
        } else {
            i += 1;
        }
    }
    found
}

fn premium_shorthand(text: &str) -> Option<(&str, String)> {
    let order = re!(r"^([\pL][\pL\pM .&'-]{0,59}?) ([0-9]{1,2}) peti (?:premium )?([+-](?:[0-9]{1,4}|[0-9],[0-9]{3}))(?:/kg)?[.!]?$").captures(text)?;
    let label = order.get(1)?.as_str().trim();
    let label = [" ko", " ki", " ka"].iter().find_map(|suffix| label.strip_suffix(suffix)).unwrap_or(label);
    if !FORMS.contains_key(label)
        && re!(r"\b(?:cancel|change|modify|edit|update|replace|reduce|increase|check|hold|wait|quote|report|total|pending|delivery|allocation|purchase|gold|mat|nahi|badlo|ghatao|badhao|rok|ruko)\b").is_match(label)
    {
        return None;
    }
    let quantity: u32 = order[2].parse().ok()?;
    let premium: i32 = order[3].replace(',', "").parse().ok()?;
    if !(1..=50).contains(&quantity) || premium == 0 || premium.unsigned_abs() > 5000 {
        return None;
    }
    Some((label, format!("{quantity} peti premium {premium:+} mcx khula rakho pakki")))
}

fn uncertain(t: &str) -> bool {
    re!(r"\?|\b(ya|hold|rukna|check|wait|pooch|poochh|pending|mat|cancel|quote)\b|clear nahi|confirm kar(?: raha|na)|aa rah").is_match(t)
}

fn clarification(party: &str, t: &str) -> V {
    let (slot, msg) = if t.contains("weight")
        || t.contains(" ya ") && t.contains("peti") && !t.contains("premium")
    {
        ("quantity", "ki final quantity kitni hai?")
    } else if t.contains("kitni peti") {
        ("fixed", "ki kitni peti par MCX fix karna hai?")
    } else if t.contains("gst") {
        ("gst", "ka direct rate GST included hai ya GST extra?")
    } else if t.contains("adjustment check") {
        ("adjustment", "ka signed dollar adjustment kitna hai?")
    } else if t.contains("duty") {
        (
            "duty",
            "ki duty kitni hai? Silver ke liye per kg aur gold ke liye per 10 gram batayein.",
        )
    } else if t.contains("sign") || t.contains("plus ya minus") {
        ("premium", "ka premium kitna plus ya minus hai?")
    } else {
        ("", "ki booking hold par hai. Final terms confirm karenge?")
    };
    let mut o = question(party, msg);
    o["_slot"] = json!(slot);
    o
}

fn parse(party: &str, body: &str) -> R<Option<V>> {
    if uncertain(body) {
        return Ok(Some(clarification(party, body)));
    }
    let purchase = re!(r"\b(purchase|kharid)\b").is_match(body);
    let spot = re!(r"\bspot\b").is_match(body);
    let gold = re!(r"\bgold\b").is_match(body);
    if purchase && re!(r"\b(sale|bechni|ko)\b").is_match(body)
        || !purchase && re!(r"\bse\b").is_match(body)
        || gold && body.contains("silver")
    {
        return Ok(None);
    }
    let mut t = body.to_string();
    let metal = if gold { "gold" } else { "silver" };
    if purchase && !re!(r"\b(silver|gold)\b").is_match(body) {
        return Ok(None);
    }
    let purity = if gold {
        let Some(value) = take(
            &mut t,
            re!(r"(?:^|[\s,])(999|995)(?:\s+purity)?(?:$|[\s,]|[.!](?:$|\s))"),
        ) else {
            let mut ask = question(party, "ki gold purity 999 hai ya 995?");
            ask["_slot"] = json!("gold_purity");
            return Ok(Some(ask));
        };
        Some(value)
    } else {
        None
    };
    let quantity = if let Some(purity) = &purity {
        if let Some(g) = decimal(&mut t, re!(r"(?:^|[\s,])(\d+(?:\.\d+)?)\s*(?:g|grams?)\b")) {
            Some(g / 1000.)
        } else if let Some(kg) =
            decimal(&mut t, re!(r"(?:^|[\s,])(\d+(?:\.\d+)?)\s*(?:kg|kilos?)\b"))
        {
            Some(kg)
        } else {
            decimal(&mut t, re!(r"\b(\d+)\s*(?:bars?|pieces?)\b"))
                .map(|n| n * if purity == "999" { 0.1 } else { 1. })
        }
        .filter(|kg| {
            let units = kg * 10_000.;
            units >= 1. && (units - units.round()).abs() < 1e-7
        })
        .map(|kg| (kg * 10_000.).round() / 10_000.)
    } else if purchase {
        decimal(&mut t, re!(r"\b(\d+(?:\.\d+)?)\s*(?:kg|kilo)\b"))
    } else {
        decimal(&mut t, re!(r"\b(\d+)\s+peti\b")).filter(|q| *q <= 50.)
    };
    let Some(q) = quantity.filter(|q| *q > 0.) else {
        return Ok(None);
    };
    let kg = if purchase || gold { q } else { q * 30. };
    let mut o = json!({"party":party,"action":"book","_purchase":purchase,"_spot":spot});
    if !purchase && !gold {
        o["qty"] = json!(q as i64);
    }
    let mut args = json!({"kg":kg,"metal":metal});
    let mut terms = json!({});
    let day = take(
        &mut t,
        re!(r"\b(monday|tuesday|wednesday|thursday|friday|saturday|sunday)(?:\s+delivery)?\b"),
    );
    if let Some(day) = day {
        o["delivery_day"] = json!(format!("{}{}", &day[..1].to_uppercase(), &day[1..]));
    }
    let zero_premium = re!(r"\b(?:no|zero|nil) premium\b");
    let has_zero_premium = !purchase && zero_premium.is_match(body);
    let mentions_mcx = re!(r"\bmcx\b").is_match(body);
    let gold_premium_only = gold && !mentions_mcx && re!(r"\bpremium\b").is_match(body);
    let method;
    let detail;
    if spot {
        method = "spot";
        let spot = decimal(&mut t, re!(r"\bspot\s+(\d+(?:\.\d+)?)\b"))
            .or_else(|| decimal(&mut t, re!(r"\b(\d+(?:\.\d+)?)\s+spot\b")));
        let adj = decimal(&mut t, re!(r"\badjustment\s+([+-]\d+(?:\.\d+)?)\b"))
            .or_else(|| decimal(&mut t, re!(r"([+-]\d+(?:\.\d+)?)\s+adjustment\b")));
        let fx = decimal(&mut t, re!(r"\b(?:fx|usd inr)\s+(\d+(?:\.\d+)?)\b"));
        let duty = if gold {
            decimal(
                &mut t,
                re!(r"\bduty\s+(\d+(?:\.\d+)?)\s*(?:/|per\s+)10\s*g(?:ram)?\b"),
            )
        } else {
            decimal(
                &mut t,
                re!(r"\bduty\s+(\d+(?:\.\d+)?)(?:\s*(?:/|per\s+)kg\b)?"),
            )
        };
        let (Some(spot), Some(adj), Some(fx), Some(duty)) = (spot, adj, fx, duty) else {
            return Ok(None);
        };
        if spot <= 0. || spot + adj <= 0. || fx <= 0. || duty < 0. {
            return Ok(None);
        }
        terms = json!({"spot":spot,"adjustment":adj,"fx":fx,"duty":duty});
        detail = format!("spot {spot}, adjustment {adj:+}, FX {fx}, duty {duty}");
        t = t
            .replace("mcx nahi hai", " ")
            .replace("mcx premium nahi hai", " ");
    } else if has_zero_premium || mentions_mcx || gold_premium_only {
        method = "mcx";
        let fixed = take(&mut t, re!(r"\bsirf\s+(\d+)\s+peti\s+(?:ka\s+)?mcx\b"))
            .and_then(|n| n.parse::<i64>().ok());
        let rate = if gold {
            take(
                &mut t,
                re!(r"\bmcx\s+(?:(?:price|rate)\s+)?(\d{5,6})(?:\s*(?:/|per\s+)10\s*g(?:ram)?)?\b"),
            )
        } else if fixed.is_some() {
            take(&mut t, re!(r"\b(\d{5,6})\s+pe fixed\b"))
        } else {
            take(&mut t, re!(r"\bmcx\s+(?:(?:price|rate)\s+)?(\d{5,6})\b"))
        }
        .and_then(|n| n.parse::<i64>().ok())
        .filter(|n| (50000..=500000).contains(n));
        let premium_pattern = if gold {
            re!(r"(?:^|[\s,])([+-]\d+)(?:\s*(?:/|per\s+)10\s*g(?:ram)?)?\b")
        } else {
            re!(r"(?:^|[\s,])([+-]\d+)(?:/kg)?\b")
        };
        let premium = take(&mut t, premium_pattern)
            .and_then(|n| n.parse::<i64>().ok())
            .filter(|n| n.unsigned_abs() <= 5000);
        let premium = if has_zero_premium {
            if premium.is_some() {
                return Ok(None);
            }
            t = zero_premium.replace(&t, " ").into_owned();
            Some(0)
        } else {
            premium
        };
        let Some(premium) = premium else {
            return Ok(None);
        };
        let open = t.contains("mcx khula rakho");
        if rate.is_none() && !(open || has_zero_premium || gold_premium_only)
            || open && rate.is_some()
        {
            return Ok(None);
        }
        if let Some(n) = fixed {
            let pending =
                take(&mut t, re!(r"\b(\d+) peti khuli\b")).and_then(|s| s.parse::<i64>().ok());
            if purchase || gold || n < 1 || n >= q as i64 || pending != Some(q as i64 - n) {
                return Ok(None);
            }
        }
        t = t
            .replace("mcx khula rakho", " ")
            .replace("premium hi book karo", " ");
        terms = json!({"mcx":rate,"premium":premium});
        detail = format!(
            "premium {premium:+}/{}, MCX {}",
            if gold { "10g" } else { "kg" },
            rate.map_or_else(|| "open".into(), |r| r.to_string())
        );
        o["fixed"] = json!(fixed.unwrap_or(if rate.is_some() { q as i64 } else { 0 }));
        o["mcx"] = json!(rate);
        o["premium"] = json!(premium);
    } else {
        method = "direct";
        let inc = re!(r"\b(all inclusive|gst included|gst samet)\b");
        let extra = re!(r"\b(plus gst|before gst|gst extra)\b");
        let included = inc.is_match(&t);
        if included == extra.is_match(&t) {
            return Ok(None);
        }
        t = inc.replace_all(&t, " ").into_owned();
        t = extra.replace_all(&t, " ").into_owned();
        let rate = if gold {
            decimal(
                &mut t,
                re!(r"\b(\d{5,6}(?:\.\d+)?)\s*(?:/|per\s+)10\s*g(?:ram)?\b"),
            )
        } else {
            decimal(&mut t, re!(r"\b(\d{5,6}(?:\.\d+)?)\s*(?:/|per\s+)kg\b"))
        };
        let Some(rate) = rate.filter(|n| (50000.0..=500000.0).contains(n)) else {
            return Ok(None);
        };
        detail = format!(
            "₹{rate}/{}, GST {}",
            if gold { "10g" } else { "kg" },
            if included { "included" } else { "extra" }
        );
        terms["direct"] = json!(rate);
        terms["gst_included"] = json!(included);
        if !purchase && !gold {
            if !included {
                return Ok(None);
            }
            o["fixed"] = json!(0);
            o["full_price"] = if rate.fract() == 0. {
                json!(rate as i64)
            } else {
                json!(rate)
            };
        }
    }
    // Require firm intent, apart from the established quantity + signed premium + MCX shorthand.
    let shorthand = !purchase
        && method == "mcx"
        && body.trim_start().starts_with(|c: char| c.is_ascii_digit())
        && (!o["mcx"].is_null() || has_zero_premium);
    if !shorthand && !re!(r"\b(pakk[ai]|final|fix|fixed|book karo|haan)\b").is_match(body) {
        return Ok(None);
    }
    if !clean(
        &t,
        &[
            "ko", "ki", "ka", "se", "hi", "hain", "hai", "par", "aur", "ab", "silver", "gold",
            "spot", "sale", "bechni", "purchase", "kharid", "direct", "price", "rate", "pakka",
            "pakki", "final", "poora", "fixed", "fix", "premium", "haan", "wahi", "karo",
        ],
    ) {
        return Ok(None);
    }
    if purchase || spot || gold {
        args["method"] = json!(method);
        args.as_object_mut()
            .unwrap()
            .extend(terms.as_object().unwrap().clone());
        let mut pricing = if (purchase || gold) && method == "mcx" && terms["mcx"].is_null() {
            json!({"net_rate":"","inclusive_rate":"","bill":""})
        } else {
            engine("price", &args)?
        };
        pricing["terms"] = terms;
        pricing["method"] = json!(method);
        pricing["metal"] = json!(metal);
        pricing["kg"] = json!(kg);
        pricing["side"] = json!(if purchase { "purchase" } else { "sale" });
        if let Some(purity) = purity {
            pricing["purity"] = json!(purity);
        }
        o["pricing"] = pricing;
    }
    o["reply"] = json!(format!(
        "{party} ki {q} {} {metal} {} {detail} par book ho gayi.",
        if purchase || gold { "kg" } else { "peti" },
        if purchase { "purchase" } else { "sale" }
    ));
    Ok(Some(o))
}

fn prepared_followup(party: &str, previous: &V, answer: &str) -> Option<String> {
    let draft = previous["_draft"].as_str()?;
    let slot = previous["_slot"].as_str()?;
    let mut answer = answer.trim().trim_end_matches(['.', '!']).to_string();
    if slot == "gold_purity" {
        return (previous["party"] == party && matches!(answer.as_str(), "999" | "995"))
            .then(|| format!("{draft} {answer}"));
    }
    if slot == "gst" && matches!(answer.as_str(), "included" | "extra" | "samet") {
        answer = format!("gst {answer}");
    }
    if slot == "duty" {
        let unit = if draft.contains("gold") {
            "per 10 gram"
        } else {
            "per kg"
        };
        if re!(r"^\d+(?:\.\d+)?$").is_match(&answer) {
            answer = format!("duty {answer} {unit}");
        } else if answer.starts_with(|c: char| c.is_ascii_digit()) {
            answer = format!("duty {answer}")
        }
    }
    if slot == "quantity" && re!(r"^\d+(?:\.\d+)?$").is_match(&answer) {
        answer = format!(
            "{answer} {}",
            if draft.contains("purchase") {
                "kg"
            } else {
                "peti"
            }
        );
    }
    if slot == "premium" {
        if matches!(answer.as_str(), "plus" | "+" | "minus" | "-") {
            let m = re!(r"\bpremium (\d+)\b").captures(draft)?;
            answer = format!(
                "{}{}",
                if matches!(answer.as_str(), "plus" | "+") {
                    "+"
                } else {
                    "-"
                },
                &m[1]
            );
        }
        let v = answer.strip_prefix("premium ").unwrap_or(&answer);
        if re!(r"^[+-]\d+(?:/kg)?$").is_match(v) {
            answer = format!("premium {v}");
        }
    }
    let (tail, reply) = match slot {
        "gst" => (
            re!(
                r"(?i)[,.]?\s*(?:gst ka basis (?:abhi confirm karna hai|pooch lena)|gst extra hai ya included,? abhi clear nahi)\.?$"
            ),
            re!(
                r"^(?:haan[, ]+)?(?:gst included|gst extra|plus gst|before gst|all inclusive|gst samet)[.!]?$"
            ),
        ),
        "duty" => (
            re!(
                r"[,.]?\s*duty (?:abhi check kar raha hoon|confirm kar raha hoon|aa rahi hai|pending|ka wait hai)\.?$"
            ),
            re!(r"^duty \d+(?:\.\d+)?\s*(?:/|per\s+)(?:kg|10\s*g(?:ram)?)[.!]?$"),
        ),
        "quantity" => (
            re!(
                r"[, .]*(?:ek ya 2 peti hai,? abhi rukna|weight \d+ ya \d+ hai,? hold|half ya full kilo ka weight poochh raha hoon)\.?$"
            ),
            re!(r"^\d+(?:\.\d+)?\s*(?:kg|peti)$"),
        ),
        "premium" => (
            re!(
                r"[, .]*premium \d+(?: ka sign check karna hai,? abhi post mat karna| plus ya minus confirm karta hoon)\.?$"
            ),
            re!(r"^premium [+-]\d+(?:/kg)?$"),
        ),
        _ => return None,
    };
    if !tail.is_match(draft) || !reply.is_match(&answer) || previous["party"] != party {
        return None;
    }
    Some(format!("{} {answer} final", tail.replace(draft, " ")))
}

fn same_booking(a: &V, b: &V) -> bool {
    if a["party"] != b["party"]
        || (b["pricing"]["side"] != "purchase" && a["qty"].as_f64() != b["qty"].as_f64())
        || (!b["delivery_day"].is_null() && a["delivery_day"] != b["delivery_day"])
    {
        return false;
    }
    if !a["pricing"].is_null() || !b["pricing"].is_null() {
        let (a, b) = (&a["pricing"], &b["pricing"]);
        return ["side", "method", "metal", "purity"]
            .iter()
            .all(|k| a[k] == b[k])
            && a["kg"].as_f64() == b["kg"].as_f64()
            && [
                "direct",
                "gst_included",
                "mcx",
                "premium",
                "spot",
                "adjustment",
                "fx",
                "duty",
            ]
            .iter()
            .all(|k| {
                let (x, y) = (&a["terms"][k], &b["terms"][k]);
                if x.is_number() {
                    x.as_f64() == y.as_f64()
                } else {
                    x == y
                }
            });
    }
    ["full_price", "premium", "mcx", "fixed"]
        .iter()
        .all(|k| a[k].as_f64() == b[k].as_f64())
}

fn spot_restatement(party: &str, body: &str, prior: &[V]) -> Option<V> {
    if !body.contains("spot") || !body.contains("final") {
        return None;
    }
    let mut text = body.to_string();
    let kg_rate = decimal(&mut text, re!(r"\b(\d{5,6}(?:\.\d{1,2})?)/kg\b"))?;
    let quantity = take(&mut text, re!(r"\b(\d+) peti\b"))?
        .parse::<i64>()
        .ok()?;
    let adjustment = decimal(&mut text, re!(r"\badjustment ([+-]\d+(?:\.\d+)?)\b"))?;
    let gst = re!(r"\b(gst samet|gst included|all inclusive)\b");
    if !gst.is_match(&text) {
        return None;
    }
    text = gst.replace(&text, " ").into_owned();
    if !clean(
        &text,
        &[
            "ka", "ki", "final", "hai", "silver", "spot", "sale", "aur", "dollar", "haan",
        ],
    ) {
        return None;
    }
    let mut candidates = prior.iter().filter(|b| {
        b["action"] == "book"
            && b["party"] == party
            && b["pricing"]["side"] == "sale"
            && b["pricing"]["method"] == "spot"
            && b["qty"].as_i64() == Some(quantity)
    });
    let b = candidates.next()?;
    let price = b["pricing"]["inclusive_rate"]
        .as_str()?
        .parse::<f64>()
        .ok()?;
    if candidates.next().is_some()
        || (100. * kg_rate).round() != (100. * price).round()
        || b["pricing"]["terms"]["adjustment"].as_f64() != Some(adjustment)
    {
        return Some(question(
            party,
            "ki existing spot sale se yeh terms alag hain. Kaunsi entry update karni hai?",
        ));
    }
    Some(
        json!({"action":"hold","party":party,"reply":format!("{party} ki {quantity} peti spot sale ₹{kg_rate}/kg GST samet pehle se darj hai. Ek hi entry hai.")}),
    )
}

// Index the terms actually written to the booking. Numeric JSON representations (1 and
// 1.0) compare equally, and purchases use their verified weight instead of a proposed peti count.
fn booking_terms_sql(input: &str) -> String {
    let field = |path: &str| format!("json_extract({input},'$.{path}')");
    let number = |path: &str| format!("cast({} as real)", field(path));
    let mut fields = vec![
        field("party"),
        field("pricing.side"),
        field("pricing.method"),
        field("pricing.metal"),
        field("pricing.purity"),
        number("pricing.kg"),
        format!(
            "case when {} is not 'purchase' then {} end",
            field("pricing.side"),
            number("qty")
        ),
    ];
    for key in ["full_price", "premium", "mcx", "fixed"] {
        fields.push(format!(
            "case when {} is null then {} end",
            field("pricing"),
            number(key)
        ));
    }
    for key in [
        "direct",
        "gst_included",
        "premium",
        "mcx",
        "spot",
        "adjustment",
        "fx",
        "duty",
    ] {
        fields.push(number(&format!("pricing.terms.{key}")));
    }
    format!("json_array({})", fields.join(","))
}

fn prior_booking(d: &Connection, name: &str, run: &str, event: &V, o: &V) -> R<bool> {
    use rules::{SENDER_SQL, THREAD_SQL};
    let thread = rules::thread_key(event);
    if thread.is_empty() {
        return Ok(false);
    }
    let lookup = booking_terms_sql("raw");
    let proposed = booking_terms_sql("?6");
    let day = if o["delivery_day"].is_null() {
        ""
    } else {
        " AND json_extract(raw,'$.delivery_day')=json_extract(?6,'$.delivery_day')"
    };
    let sql=format!("SELECT raw FROM native_comparison
        WHERE run=?1 AND platform=?2 AND {THREAD_SQL}=?3 AND {SENDER_SQL}=?4
          AND finished='verified' AND json_extract(raw,'$.action')='book'
          AND {lookup}={proposed} {day}
          AND rowid<(SELECT rowid FROM native_comparison WHERE run=?1 AND platform=?2 AND source=?5) LIMIT 1");
    let raw: Option<String> = d
        .query_row(
            &sql,
            params![
                run,
                name,
                thread,
                nonempty(&event["sender"])?,
                nonempty(&event["id"])?,
                o.to_string()
            ],
            |r| r.get(0),
        )
        .optional()?;
    match raw {
        Some(raw) => Ok(same_booking(&serde_json::from_str(&raw)?, o)),
        None => Ok(false),
    }
}

fn explicitly_new(text: &str) -> bool {
    re!(r"^(?:nayi booking|new order|alag nayi booking)(?:$|[,:. !]|\s)").is_match(text)
        && !re!(r"\?|\b(nahi|mat|cancel|unless|if|whether|maybe|shayad)\b").is_match(text)
}

pub fn guard_model_booking(d: &Connection, name: &str, run: &str, event: &V, mut o: V) -> R<V> {
    use rules::{SENDER_SQL, THREAD_SQL};
    if let Some(fields) = o.as_object_mut() {
        fields.retain(|k, _| !k.starts_with('_'));
    }
    if o["action"] != "book" {
        return Ok(o);
    }
    let text = norm(nonempty(&event["text"])?);
    let thread = rules::thread_key(event);
    if thread.is_empty() {
        return Ok(question(
            s(&o["party"]),
            "ki booking ka chat reference confirm karenge?",
        ));
    }
    if re!(r"\?|\b(?:cancel|change|modify|edit|indicative|hold|do not|dont|don't|not final|not confirmed|quote only|mat|nahi|shayad)\b").is_match(&text) {
        return Ok(json!({"action":"ask","reply":"Should I book this as a new trade? If you want to change an existing trade, reply to that trade."}));
    }
    let new = explicitly_new(&text);
    let quote = s(&event["quoted_id"]);
    if !quote.is_empty() && !new {
        let open: bool = d.query_row(&format!("SELECT EXISTS(SELECT 1 FROM native_comparison
            WHERE run=?1 AND platform=?2 AND {THREAD_SQL}=?3 AND {SENDER_SQL}=?4 AND source=?5
              AND finished='verified' AND json_extract(raw,'$.action')='ask')
            AND NOT EXISTS(SELECT 1 FROM native_comparison WHERE run=?1 AND platform=?2
              AND finished='verified' AND json_extract(raw,'$._resolves')=?5)"),
            params![run,name,thread,s(&event["sender"]),quote], |r|r.get(0))?;
        if !open {
            return Ok(json!({"action":"ask","reply":"Is this a new order? If so, send its terms as a new message. To change a trade, reply with the specific change."}));
        }
        o["_resolves"] = json!(quote);
    }
    if o["committed_change"]["original_event_id"].is_string() || new || !prior_booking(d, name, run, event, &o)? {
        return Ok(o);
    }
    let p = s(&o["party"]);
    if re!(r"\b(wahi|isi deal|same deal|ek hi entry|already booked)\b").is_match(&text) {
        Ok(
            json!({"action":"hold","party":p,"reply":format!("{p} ki inhi terms ki booking pehle se darj hai. Ek hi entry rakhi hai.")}),
        )
    } else {
        Ok(question(
            p,
            "ki inhi terms ki booking pehle darj hai. Kya yeh alag nayi booking hai?",
        ))
    }
}

pub fn indexes(d: &Connection) -> R<()> {
    use rules::{SENDER_SQL, THREAD_SQL};
    let lookup = booking_terms_sql("raw");
    d.execute_batch(&format!("CREATE TABLE IF NOT EXISTS native_open_question (
        run TEXT,platform TEXT,thread TEXT,sender TEXT,source TEXT,party TEXT,draft TEXT,
        PRIMARY KEY(run,platform,thread,sender,source));
        CREATE INDEX IF NOT EXISTS native_open_party ON native_open_question(run,platform,thread,sender,party);
        CREATE INDEX IF NOT EXISTS native_booked_terms ON native_comparison(
          run,platform,{THREAD_SQL},{SENDER_SQL},{lookup},json_extract(raw,'$.delivery_day'))
          WHERE finished='verified' AND json_extract(raw,'$.action')='book';"))?;
    Ok(())
}

// The caller commits this change together with the verified outcome.
pub fn verified(d: &Connection, name: &str, run: &str, event: &V, o: &V) -> R<()> {
    let thread = rules::thread_key(event);
    if thread.is_empty() {
        return Ok(());
    }
    let sender = nonempty(&event["sender"])?;
    if let Some(original) = o["_resolves"].as_str() {
        d.execute("DELETE FROM native_open_question WHERE run=? AND platform=? AND thread=? AND sender=? AND source=?",params![run,name,thread,sender,original])?;
    }
    if o["action"] == "ask" && o["_draft"].is_string() {
        d.execute(
            "INSERT OR IGNORE INTO native_open_question VALUES(?,?,?,?,?,?,?)",
            params![
                run,
                name,
                thread,
                sender,
                nonempty(&event["id"])?,
                s(&o["party"]),
                o.to_string()
            ],
        )?;
    }
    Ok(())
}

fn question_candidates(
    d: &Connection,
    scope: [&str; 4],
    party: Option<&str>,
    quote: &str,
) -> R<Vec<(String, V)>> {
    let mut sql="select source,draft from native_open_question where run=?1 and platform=?2 and thread=?3 and sender=?4".to_string();
    sql.push_str(if !quote.is_empty() {
        " and source=?5"
    } else if party.is_some() {
        " and party=?5"
    } else {
        " and ?5=''"
    });
    sql.push_str(" limit 2");
    let key = if quote.is_empty() {
        party.unwrap_or("")
    } else {
        quote
    };
    let mut q = d.prepare(&sql)?;
    let mut rows = q.query(params![scope[0], scope[1], scope[2], scope[3], key])?;
    let mut out = vec![];
    while let Some(row) = rows.next()? {
        out.push((
            row.get(0)?,
            serde_json::from_str(&row.get::<_, String>(1)?)?,
        ));
    }
    Ok(out)
}

fn compatible(draft: &V, proposal: &V) -> bool {
    let t = s(&draft["_draft"]);
    let method = if t.contains("spot") {
        "spot"
    } else if t.contains("mcx") {
        "mcx"
    } else {
        "direct"
    };
    let parsed = if proposal["_spot"] == true {
        "spot"
    } else if !proposal["premium"].is_null() {
        "mcx"
    } else {
        "direct"
    };
    if method != parsed || t.contains("gold") != (proposal["pricing"]["metal"] == "gold") {
        return false;
    }
    if (t.contains("purchase") || t.contains("kharid")) != (proposal["_purchase"] == true) {
        return false;
    }
    let mut copy = t.to_string();
    let q = if proposal["_purchase"] == true {
        decimal(&mut copy, re!(r"\b(\d+(?:\.\d+)?)\s*(?:kg|kilo)\b"))
    } else {
        decimal(&mut copy, re!(r"\b(\d+) peti\b"))
    };
    if draft["_slot"] != "quantity"
        && q.is_some()
        && q != proposal["qty"]
            .as_f64()
            .or(proposal["pricing"]["kg"].as_f64())
    {
        return false;
    }
    let price = decimal(&mut copy, re!(r"\b(\d{5,6})\b"));
    price.is_none()
        || price
            == proposal["full_price"]
                .as_f64()
                .or(proposal["mcx"].as_f64())
                .or(proposal["pricing"]["terms"]["direct"].as_f64())
}

pub(super) fn contact_question(text: &str, quoted: bool) -> Option<V> {
    if crate::contact_directory::unavailable() {
        return Some(json!({"action":"ask","reply":"The contact directory is unavailable. Please ask the owner to check the last sync before booking."}));
    }
    let normalized = norm(text);
    let conflict = crate::contact_directory::conflict(&normalized, &FORMS)?;
    let mut answer = json!({"action":"ask","reply":conflict.question()});
    if !quoted && !conflict.body.is_empty() {
        let body = premium_shorthand(&normalized).map(|(_, body)| body).unwrap_or(conflict.body);
        answer["_slot"] = json!("booking_party");
        answer["_draft"] = json!(body);
        answer["_contact_choices"] = json!(conflict.choices);
    }
    Some(answer)
}

pub fn propose(d: &Connection, name: &str, run: &str, event: &V) -> R<Option<V>> {
    use rules::{PARTY_SQL, SENDER_SQL, THREAD_SQL};
    let quote = s(&event["quoted_id"]);
    if ["media", "forwarded", "edited"]
        .iter()
        .any(|k| event[k].as_bool() == Some(true))
        || event["quoted"] == true && quote.is_empty()
    {
        return Ok(Some(question(
            "",
            "Yeh nayi booking hai ya pehle ki booking ka reference?",
        )));
    }
    let id = nonempty(&event["id"])?;
    let sender = nonempty(&event["sender"])?;
    let thread = rules::thread_key(event);
    if thread.is_empty() {
        return Ok(None);
    }
    let mut text = norm(nonempty(&event["text"])?);
    if text.len() > 600 {
        return Ok(None);
    }
    let refer = re!(
        r"^(?:(?:openbot|orca|rakazo)(?: aur (?:openbot|orca|rakazo))?,\s*)?haan, isi deal ki baat hai\.\s*"
    );
    let single = re!(r"\.?\s*ek hi entry (?:karna|chahiye)\.?$");
    let new = re!(r"^(?:nayi booking|new order|alag nayi booking)[,:. ]+");
    let separate = explicitly_new(&text);
    let continuation = refer.is_match(&text)
        || single.is_match(&text)
        || text.starts_with("haan")
        || text.contains(" wahi ");
    text = single.replace(&text, "").into_owned();
    text = refer.replace(&text, "").into_owned();
    text = new.replace(&text, "").into_owned();
    if let Some(question) = contact_question(&text, !quote.is_empty()) {
        return Ok(Some(question));
    }
    let shorthand = premium_shorthand(&text);
    let mut alternatives = Vec::new();
    let party = match &shorthand {
        Some((label, body)) => match crate::contact_directory::lookup(label) {
            crate::contact_directory::Match::Unique(party) => {
                if let Some(static_name) = FORMS.get(*label).filter(|name| !name.eq_ignore_ascii_case(&party)) {
                    alternatives.extend([static_name.clone(), party]);
                    None
                } else {
                    Some((party, body.clone()))
                }
            }
            crate::contact_directory::Match::Ambiguous(names) => {
                alternatives = names;
                None
            }
            crate::contact_directory::Match::Missing => FORMS.get(*label).map(|p| (p.clone(), body.clone())),
        },
        None => locate(&text),
    };
    let scope = [run, name, &thread, sender];
    let open = question_candidates(d, scope, party.as_ref().map(|(p, _)| p.as_str()), quote)?;
    let mut resolves = None;
    let party_answer = if let [(source, draft)] = open.as_slice()
        && !quote.is_empty() && draft["_slot"] == "booking_party" && !separate && shorthand.is_none()
    {
        let answer = text.trim_end_matches(['.', '!']);
        let answer = re!(r"^(?:please use |use |party\s*[:=]\s*|party is )").replace(answer, "");
        let answer = answer.trim().trim_end_matches(" ki");
        let party = match crate::contact_directory::lookup(answer) {
            crate::contact_directory::Match::Unique(name) if name.eq_ignore_ascii_case(answer) => Some(name),
            crate::contact_directory::Match::Missing => FORMS.get(answer).cloned(),
            _ => None,
        };
        let Some(party) = party else {
            return Ok(Some(json!({"action":"ask","reply":"Please reply to the original question with the party’s exact ledger name."})));
        };
        if let Some(choices) = draft["_contact_choices"].as_array()
            && !choices.iter().any(|choice| s(choice).eq_ignore_ascii_case(&party))
        {
            return Ok(Some(json!({"action":"ask","reply":"Please reply to the original question with one of the listed legal company names."})));
        }
        resolves = Some(source.clone());
        Some((party, nonempty(&draft["_draft"])?.to_owned()))
    } else {
        None
    };
    if party_answer.is_none() && let Some((label, body)) = &shorthand {
        if !quote.is_empty() && !separate {
            return Ok(Some(json!({"action":"ask","reply":"Is this a new booking? Send the order as a new message so I can record it separately."})));
        }
        if party.is_none() {
            let choices = if alternatives.is_empty() { String::new() } else {
                format!(" Matching companies: {}.", alternatives.join(", "))
            };
            return Ok(Some(json!({"action":"ask","reply":format!("Which ledger party should I use for *{}*?{choices}",label.to_uppercase()),"_slot":"booking_party","_draft":body})));
        }
    }
    if !quote.is_empty() && open.len() != 1 && !(separate && shorthand.is_some()) {
        // A verified quoted message can exist without a Rust draft, for example
        // when the earlier clarification came from the model. Give the
        // scoped context resolver a chance to load that exact WhatsApp message.
        return Ok(None);
    }
    let current: i64 = d.query_row(
        "select rowid from native_comparison where run=? and platform=? and source=?",
        params![run, name, id],
        |r| r.get(0),
    )?;
    let base = format!(
        "SELECT raw FROM native_comparison WHERE run=?1 AND platform=?2 AND {THREAD_SQL}=?3 AND {SENDER_SQL}=?4 AND finished='verified' AND rowid<?5"
    );
    let fetch = |filter: &str, key: &str, n: usize| -> R<Vec<V>> {
        let mut stmt = d.prepare(&format!("{base} AND {filter} ORDER BY rowid DESC LIMIT ?7"))?;
        let mut rows = stmt.query(params![run, name, thread, sender, current, key, n])?;
        let mut out = vec![];
        while let Some(row) = rows.next()? {
            if let Some(raw) = row.get::<_, Option<String>>(0)? {
                out.push(serde_json::from_str(&raw)?)
            }
        }
        Ok(out)
    };
    let last = fetch("?6=''", "", 1)?.pop().unwrap_or(V::Null);
    let resolved = party_answer.or_else(|| party
        .map(|(p, body)| {
            if let [(src, draft)] = open.as_slice() {
                if let Some(merged) =
                    prepared_followup(&p, draft, body.trim().trim_start_matches([',', ':', ' ']))
                {
                    resolves = Some(src.clone());
                    return (p, merged);
                }
            }
            (p, body)
        })
        .or_else(|| {
            if let [(source, draft)] = open.as_slice() {
                let p = draft["party"].as_str()?;
                if let Some(body) = prepared_followup(p, draft, &text) {
                    resolves = Some(source.clone());
                    return Some((p.to_string(), body));
                }
            }
            let p = last["party"].as_str()?;
            let first = p.split_whitespace().next()?.to_lowercase();
            let suffix = text.strip_prefix(&format!("{first} ki "))?;
            if !FORMS
                .values()
                .filter(|n| n.split_whitespace().next() == p.split_whitespace().next())
                .all(|n| n == p)
            {
                return None;
            }
            Some((p.to_string(), format!("ki {suffix}")))
        }));
    let Some((p, body)) = resolved else {
        if open.len() > 1 && text.split_whitespace().count() < 8 {
            return Ok(Some(question(
                "",
                "Kaunsi booking ke liye? Party batayein ya us order ko reply karein.",
            )));
        }
        return Ok(None);
    };
    let Some(mut o) = parse(&p, &body)? else {
        if !separate && body.contains("spot") && body.contains("final") {
            let nearby = fetch(&format!("{PARTY_SQL}=?6"), &p, 12)?;
            if let Some(o) = spot_restatement(&p, &body, &nearby) {
                return Ok(Some(o));
            }
        }
        if continuation || !quote.is_empty() {
            return Ok(Some(question(
                &p,
                "ki pehle wali booking mein kya badalna hai? Original terms confirm karein.",
            )));
        }
        return Ok(None);
    };
    if o["action"] == "ask" {
        o["_draft"] = json!(body);
        return Ok(Some(o));
    }
    if !separate && resolves.is_none() {
        if let [(src, draft)] = open.as_slice() {
            if draft["party"] == p && compatible(draft, &o) {
                resolves = Some(src.clone())
            }
        }
    }
    let prior = prior_booking(d, name, run, event, &o)?;
    if !separate && prior {
        if continuation || same_booking(&last, &o) {
            return Ok(Some(
                json!({"action":"hold","party":p,"reply":format!("{p} ki inhi terms ki booking pehle se darj hai. Ek hi entry rakhi hai."),"_resolves":resolves}),
            ));
        }
        return Ok(Some(question(
            &p,
            "ki inhi terms ki booking pehle darj hai. Kya yeh alag nayi booking hai?",
        )));
    }
    if !separate && (continuation || !quote.is_empty()) && resolves.is_none() {
        return Ok(Some(question(
            &p,
            "ki kaunsi booking ki baat hai? Nayi entry ya existing booking ka reference confirm karein.",
        )));
    }

    if let Some(src) = resolves {
        o["_resolves"] = json!(src)
    }
    Ok(Some(o))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn db_event() -> (Connection, V) {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE native_comparison(run,platform,source,event,raw,finished);")
            .unwrap();
        rules::context_indexes(&db).unwrap();
        indexes(&db).unwrap();
        (
            db,
            json!({"sender":"s","chat":"group","id":"m","text":"Northstar ki 2 peti silver direct sale 155000/kg GST included pakki."}),
        )
    }
    fn insert(d: &Connection, p: &str, id: &str, event: &V, raw: &V) {
        d.execute(
            "insert into native_comparison values('r',?1,?2,?3,?4,'verified')",
            params![p, id, event.to_string(), raw.to_string()],
        )
        .unwrap();
    }
    #[test]
    fn premium_shorthand_resolves_only_the_quoted_draft() {
        let (d, mut order) = db_event();
        order["text"] = json!("JB MARKET SQUARE 5 PETI -3000");
        insert(&d, "Orca", "m", &order, &V::Null);
        let question = propose(&d, "Orca", "r", &order).unwrap().unwrap();
        assert_eq!(question["action"], "ask");
        assert_eq!(question["_slot"], "booking_party");
        assert!(s(&question["reply"]).contains("JB MARKET SQUARE"));
        verified(&d, "Orca", "r", &order, &question).unwrap();

        let mut answer = json!({"id":"answer","sender":"s","chat":"group","text":"Use Northstar","quoted":true,"quoted_id":"m"});
        insert(&d, "Orca", "answer", &answer, &V::Null);
        answer["sender"] = json!("other");
        assert!(propose(&d, "Orca", "r", &answer).unwrap().is_none());
        answer["sender"] = json!("s");
        let saved = propose(&d, "Orca", "r", &answer).unwrap().unwrap();
        assert_eq!(saved["_resolves"], "m");
        let outcome = rules::outcome(Path::new("."), "Orca", &rules::empty_context(false,false,true), &saved).unwrap();
        assert_eq!(outcome["party"], "NORTHSTAR");
        assert_eq!(outcome["peti"], 5);
        assert_eq!(outcome["pending_peti"], 5);
        assert_eq!(outcome["signed_premium"], -3000);
        assert!(outcome["mcx"].is_null());
        verified(&d, "Orca", "r", &answer, &saved).unwrap();
        assert!(propose(&d, "Orca", "r", &answer).unwrap().is_none());
    }

    #[test]
    fn premium_shorthand_separates_new_orders_from_recent_trade_changes() {
        let (d, mut order) = db_event();
        let old = json!({"id":"old","sender":"s","chat":"group","text":"Cancel this trade"});
        insert(&d, "Orca", "old", &old, &json!({"action":"trade_change","party":"NORTHSTAR"}));
        order["text"] = json!("Northstar ko 2 peti -3,100");
        insert(&d, "Orca", "m", &order, &V::Null);
        let fresh = propose(&d, "Orca", "r", &order).unwrap().unwrap();
        assert_eq!(fresh["action"], "book");
        assert_eq!(fresh["premium"], -3100);
        assert_eq!(fresh["fixed"], 0);
        for text in ["change northstar 2 peti -3100", "check northstar 2 peti -3100", "northstar 2 peti -3100?", "northstar 2 peti -3100 mcx 151200"] {
            assert!(premium_shorthand(text).is_none(), "{text}");
        }
    }
    #[test]
    fn zero_premium_with_an_unquoted_mcx_books_all_quantity_pending() {
        let (d, mut event) = db_event();
        event["text"] = json!("4 peti northstar no premium");
        insert(&d, "Orca", "m", &event, &V::Null);
        let order = propose(&d, "Orca", "r", &event).unwrap().unwrap();
        let outcome = rules::outcome(
            Path::new("."),
            "Orca",
            &rules::empty_context(false, false, true),
            &order,
        )
        .unwrap();
        assert_eq!(outcome["party"], "NORTHSTAR");
        assert_eq!(outcome["signed_premium"], 0);
        assert_eq!(outcome["pending_peti"], 4);
        assert!(outcome["mcx"].is_null());
        assert!(parse("NORTHSTAR", "4 peti no premium -500").unwrap().is_none());
        assert!(parse("NORTHSTAR", "4 peti").unwrap().is_none());
    }
    #[test]
    fn english_quantity_and_quoted_model_question_keep_the_order_context() {
        let (d, mut event) = db_event();
        event["text"] = json!("One peti northstar -5000 mcx 154000 Monday delivery");
        insert(&d, "Orca", "m", &event, &V::Null);
        let order = propose(&d, "Orca", "r", &event).unwrap().unwrap();
        assert_eq!(order["action"], "book");
        assert_eq!(order["qty"], 1);
        assert_eq!(order["mcx"], 154000);
        assert_eq!(order["premium"], -5000);
        assert_eq!(order["delivery_day"], "Monday");

        let ask = json!({"action":"ask","reply":"NORTHSTAR ki kitni peti book karni hain?"});
        d.execute(
            "update native_comparison set raw=? where source='m'",
            [ask.to_string()],
        )
        .unwrap();
        for (id, text) in [("reply-one", "1"), ("reply-this", "This")] {
            let mut reply = event.clone();
            reply["id"] = json!(id);
            reply["text"] = json!(text);
            reply["quoted"] = json!(true);
            reply["quoted_id"] = json!("m");
            insert(&d, "Orca", id, &reply, &V::Null);
            assert!(propose(&d, "Orca", "r", &reply).unwrap().is_none());
            let context =
                rules::context(&d, "Orca", "r", &reply, &json!({"mode":"independent"})).unwrap();
            assert_eq!(context.turns[0]["customer"], event["text"]);
            assert_eq!(context.turns.last().unwrap()["continuation"], true);
        }
    }
    #[test]
    fn duplicate_is_scoped_to_sender_platform_and_chat() {
        let (d, e) = db_event();
        let o = parse(
            "NORTHSTAR",
            "ki 2 peti silver direct sale 155000/kg gst included pakki.",
        )
        .unwrap()
        .unwrap();
        for (scope, value) in [("chat", "other"), ("sender", "other")] {
            let mut other = e.clone();
            other[scope] = json!(value);
            insert(&d, "Orca", scope, &other, &o);
        }
        insert(&d, "Rakazo", "other", &e, &o);
        insert(&d, "Orca", "m", &e, &V::Null);
        assert_eq!(
            propose(&d, "Orca", "r", &e).unwrap().unwrap()["action"],
            "book"
        );
        insert(&d, "Orca", "book", &e, &o);
        let mut follow = e.clone();
        follow["id"] = json!("again");
        insert(&d, "Orca", "again", &follow, &V::Null);
        assert_eq!(
            propose(&d, "Orca", "r", &follow).unwrap().unwrap()["action"],
            "hold"
        );
    }
    #[test]
    fn followup_resolves_only_the_open_question() {
        let (d, mut e) = db_event();
        e["text"] = json!(
            "Northstar ko silver 2 peti direct final. Rate 155431/kg hai, GST ka basis abhi confirm karna hai."
        );
        insert(&d, "Orca", "m", &e, &V::Null);
        let ask = propose(&d, "Orca", "r", &e).unwrap().unwrap();
        assert_eq!(ask["_slot"], "gst");
        d.execute("update native_comparison set raw=?", [ask.to_string()])
            .unwrap();
        verified(&d, "Orca", "r", &e, &ask).unwrap();
        e["id"] = json!("reply");
        e["text"] = json!("GST included");
        insert(&d, "Orca", "reply", &e, &V::Null);
        assert_eq!(
            propose(&d, "Orca", "r", &e).unwrap().unwrap()["full_price"],
            155431
        );
        e["sender"] = json!("other");
        assert!(propose(&d, "Orca", "r", &e).unwrap().is_none());
    }
    #[test]
    fn partial_quantities_must_reconcile() {
        let good = "3 peti silver sale -2926. sirf 1 peti ka mcx 152926 pe fixed, 2 peti khuli.";
        let o = parse("VISTA METAL", good).unwrap().unwrap();
        assert_eq!((o["qty"].as_i64(), o["fixed"].as_i64()), (Some(3), Some(1)));
        assert!(
            parse("VISTA METAL", &good.replace("2 peti khuli", "3 peti khuli"))
                .unwrap()
                .is_none()
        );
        assert!(
            parse("VISTA METAL", &format!("{good} unless approved"))
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn indexed_question_survives_ten_thousand_intervening_turns() {
        let (d, mut e) = db_event();
        e["id"] = json!("question");
        let ask = json!({"action":"ask","party":"NORTHSTAR","_slot":"gst","_draft":"ko silver 2 peti direct final. Rate 155431/kg hai, GST ka basis abhi confirm karna hai.".to_lowercase()});
        insert(&d, "Orca", "question", &e, &ask);
        verified(&d, "Orca", "r", &e, &ask).unwrap();
        d.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000)
            INSERT INTO native_comparison SELECT 'r','Orca','other-'||x,?1,?2,'verified' FROM n",
            params![
                e.to_string(),
                json!({"action":"hold","party":"CEDAR BULLION"}).to_string()
            ],
        )
        .unwrap();
        e["id"] = json!("answer");
        e["quoted_id"] = json!("question");
        e["quoted"] = json!(true);
        e["text"] = json!("all inclusive");
        insert(&d, "Orca", "answer", &e, &V::Null);
        let o = propose(&d, "Orca", "r", &e).unwrap().unwrap();
        assert_eq!(o["full_price"], 155431);
        assert_eq!(o["_resolves"], "question");
        verified(&d, "Orca", "r", &e, &o).unwrap();
        assert_eq!(
            d.query_row("SELECT COUNT(*) FROM native_open_question", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let mut q=d.prepare(&format!("SELECT raw FROM native_comparison WHERE run='r' AND platform='Orca' AND {}='group' AND {}='s' AND {}='NORTHSTAR' AND finished='verified' ORDER BY rowid DESC LIMIT 12",rules::THREAD_SQL,rules::SENDER_SQL,rules::PARTY_SQL)).unwrap();
        assert_eq!(
            q.query_map([], |r| r.get::<_, String>(0)).unwrap().count(),
            1
        );
        assert_eq!(q.get_status(rusqlite::StatementStatus::FullscanStep), 0);
        assert!(q.get_status(rusqlite::StatementStatus::VmStep) < 150);
    }
    #[test]
    fn explicit_new_order_is_separate_even_with_identical_terms() {
        let (d, mut e) = db_event();
        insert(&d, "Orca", "m", &e, &V::Null);
        let first = propose(&d, "Orca", "r", &e).unwrap().unwrap();
        d.execute("UPDATE native_comparison SET raw=?", [first.to_string()])
            .unwrap();
        e["id"] = json!("another");
        e["text"] = json!(format!("Nayi booking: {}", e["text"].as_str().unwrap()));
        insert(&d, "Orca", "another", &e, &V::Null);
        assert_eq!(
            propose(&d, "Orca", "r", &e).unwrap().unwrap()["action"],
            "book"
        );
    }
    #[test]
    fn signed_spot_restatement_checks_rounded_posted_price() {
        let previous = json!({"action":"book","party":"P","qty":2,"pricing":{"method":"spot","side":"sale","inclusive_rate":"141831.2174096","terms":{"adjustment":0.11}}});
        let text = "ka final 141831.22/kg gst samet hai. 2 peti silver spot sale, adjustment +0.11 dollar hai.";
        assert_eq!(
            spot_restatement("P", text, std::slice::from_ref(&previous)).unwrap()["action"],
            "hold"
        );
        assert_eq!(
            spot_restatement("P", &text.replace("141831.22", "141831.23"), &[previous]).unwrap()["action"],
            "ask"
        );
    }
    #[test]
    fn model_book_guard_finds_prior_rust_and_legacy_model_bookings() {
        let (d, mut event) = db_event();
        let sale = parse(
            "NORTHSTAR",
            "ki 2 peti silver direct sale 155000/kg gst included pakki.",
        )
        .unwrap()
        .unwrap();
        insert(&d, "Orca", "rust", &event, &sale);
        let purchase = json!({"action":"book","reply":"verified","party":"DEMO ALLOY","qty":17,"pricing":{
            "method":"direct","side":"purchase","metal":"silver","kg":30,
            "terms":{"direct":155000,"gst_included":false}}});
        insert(&d, "Orca", "legacy", &event, &purchase);
        // Put both original records outside the recent-party page.
        for i in 0..20 {
            for p in ["NORTHSTAR", "DEMO ALLOY"] {
                insert(
                    &d,
                    "Orca",
                    &format!("{p}-{i}"),
                    &event,
                    &json!({"action":"ask","party":p}),
                );
            }
        }
        event["id"] = json!("current");
        event["text"] = json!("wahi deal hai");
        insert(&d, "Orca", "current", &event, &V::Null);
        let mut model_sale = sale.clone();
        model_sale["full_price"] = json!(155000.0);
        let held = guard_model_booking(&d, "Orca", "r", &event, model_sale.clone()).unwrap();
        assert_eq!(held["action"], "hold");
        let mut model_purchase = purchase.clone();
        model_purchase.as_object_mut().unwrap().remove("qty");
        model_purchase["pricing"]["kg"] = json!(30.0);
        assert_eq!(
            guard_model_booking(&d, "Orca", "r", &event, model_purchase).unwrap()["action"],
            "hold"
        );
        event["text"] = json!("Northstar ki direct sale final.");
        assert_eq!(
            guard_model_booking(&d, "Orca", "r", &event, model_sale.clone()).unwrap()["action"],
            "ask"
        );
        event["text"] = json!("Nayi booking: Northstar ki direct sale final.");
        assert_eq!(
            guard_model_booking(&d, "Orca", "r", &event, model_sale).unwrap()["action"],
            "book"
        );
        let fix =
            json!({"action":"purchase_fix","committed_change":{"original_event_id":"legacy"}});
        assert_eq!(
            guard_model_booking(&d, "Orca", "r", &event, fix.clone()).unwrap(),
            fix
        );
    }
}
