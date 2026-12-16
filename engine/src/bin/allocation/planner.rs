use super::packing::{self, Bar, KG_PER_PETI, Manifest, kg, units};
use anyhow::{Context, Result, bail, ensure};
use chrono::NaiveDate;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    sync::LazyLock,
};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Sale,
    Purchase,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    platform: String,
    book: String,
    side: Side,
    manifest: Manifest,
    bookings: Vec<Booking>,
    #[serde(default)]
    unavailable_bars: Vec<String>,
    command: Option<String>,
    requests: Option<Vec<Request>>,
    #[serde(default)]
    settlements: Vec<Settlement>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Booking {
    reference: String,
    party: String,
    booked_on: String,
    sequence: u64,
    remaining_kg: String,
    side: Side,
    #[serde(default)]
    pricing: Option<BookingPrice>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct BookingPrice {
    pub gross: Option<String>,
    pub mcx: Option<String>,
    pub premium: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    party: String,
    kg: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settlement {
    allocation_id: String,
    party: String,
    pub variation_kg: String,
    pub pricing: Pricing,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum Pricing {
    Direct {
        rate_per_kg: String,
        #[serde(default)]
        gst_included: bool,
    },
    Mcx {
        mcx: String,
        premium: String,
    },
    CarryForward,
}

impl Pricing {
    pub fn description(&self) -> String {
        match self {
            Self::Direct {
                rate_per_kg,
                gst_included,
            } => format!(
                "Outright ₹{rate_per_kg}/kg{}",
                if *gst_included { " incl. GST" } else { "" }
            ),
            Self::Mcx { mcx, premium } => format!("MCX ₹{mcx}/kg with signed premium {premium}/kg"),
            Self::CarryForward => "Shortfall carried forward".into(),
        }
    }
}

impl Settlement {
    pub fn validate(&self, id: &str, variation: &str) -> Result<()> {
        use rust_decimal::Decimal;
        let kg: Decimal = variation.parse()?;
        ensure!(
            kg != Decimal::ZERO
                && self.allocation_id == id
                && self.variation_kg.parse::<Decimal>()? == kg,
            "the fixing does not match this allocation"
        );
        match &self.pricing {
            Pricing::Direct { rate_per_kg, .. } => {
                ensure!(units(rate_per_kg)? > 0, "invalid outright rate")
            }
            Pricing::Mcx { mcx, premium } => {
                let premium: Decimal = premium.parse()?;
                ensure!(
                    units(mcx)? > 0
                        && premium.scale() <= 4
                        && mcx
                            .parse::<Decimal>()?
                            .checked_add(premium)
                            .is_some_and(|v| v > Decimal::ZERO),
                    "invalid MCX rate or premium"
                );
            }
            Pricing::CarryForward => ensure!(kg < Decimal::ZERO, "excess weight must be priced"),
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub struct Plan {
    pub platform: String,
    pub book: String,
    pub side: Side,
    pub source: String,
    pub requests: Vec<Allocation>,
    pub unallocated: Vec<Bar>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gold_purity: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Allocation {
    pub allocation_id: String,
    pub party: String,
    pub requested_kg: String,
    pub allocated_kg: String,
    pub variation_kg: String,
    pub bookings: Vec<AssignedBooking>,
    pub fixing_question: Option<String>,
    pub settlement: Option<Settlement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_from: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct AssignedBooking {
    pub reference: String,
    pub booked_on: String,
    pub requested_kg: String,
    pub bars: Vec<Bar>,
    #[serde(default)]
    pub pricing: Option<BookingPrice>,
}

static FORMS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(&std::env::var_os("BULLION_PARTY_FORMS")
            .map(|path| std::fs::read_to_string(path).expect("could not read party dictionary"))
            .unwrap_or_else(|| if cfg!(test) { include_str!("../../test_party_forms.json") } else { include_str!("../../party_forms.json") }.to_owned())).expect("valid party dictionary")
});
static AFTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:allocate|deliver|dispatch|receive)\s+(\d+(?:\.\d+)?)\s*(petis?|ptd?|kg)\s+(?:to|for|from)\s+(.+)$"
).unwrap()
});
static BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(.+?)\s+(?:(?:is |will be )?taking(?: delivery of)?\s+|(?:is |will be )?(?:delivering|receiving)\s+|(?:ki|ko|ka|ne)\s+)?(?:aaj\s+)?(\d+(?:\.\d+)?)\s*(petis?|ptd?|kg)(?:\s+(?:delivery(?: today| de do)?|allocate karo|bhejo|chahiye))?$"
).unwrap()
});
static TAKING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(.+?)\s+(?:is going to|will|will be|is)\s+(?:take|taking)\s+(?:delivery of\s+)?(\d+(?:\.\d+)?)\s*(petis?|ptd?|kg)(?:\s+(?:as (?:a )?)?delivery)?(?:\s+today)?$"
).unwrap()
});

fn normalize(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub fn party(value: &str) -> String {
    let key = normalize(value);
    if let Some(name) = FORMS.get(&key) {
        return normalize(name);
    }
    let joined = key.replace(' ', "");
    let mut matches = FORMS
        .iter()
        .filter(|(alias, _)| alias.replace(' ', "") == joined)
        .map(|(_, name)| name);
    if let Some(name) = matches.next()
        && matches.all(|other| other == name)
    {
        return normalize(name);
    }
    key
}

pub fn command_requests(text: &str) -> Result<Vec<Request>> {
    ensure!(text.len() <= 4_000, "send a shorter allocation instruction");
    let normalized = text
        .replace(" की ", " ki ")
        .replace(" को ", " ko ")
        .replace(" ની ", " ki ")
        .replace(" ને ", " ne ")
        .replace("पेटी", "peti")
        .replace("પેટી", "peti")
        .replace("डिलीवरी", "delivery")
        .replace("ડિલિવરી", "delivery")
        .chars()
        .map(|c| match c {
            '०'..='९' => char::from_u32('0' as u32 + c as u32 - '०' as u32).unwrap(),
            '૦'..='૯' => char::from_u32('0' as u32 + c as u32 - '૦' as u32).unwrap(),
            _ => c,
        })
        .collect::<String>();
    normalized
        .split([';', '\n', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|part| {
            let part = part.trim_end_matches('.');
            let (name, qty, unit) = if let Some(m) = AFTER.captures(part) {
                (m[3].to_owned(), m[1].to_owned(), m[2].to_owned())
            } else if let Some(m) = TAKING.captures(part).or_else(|| BEFORE.captures(part)) {
                (m[1].to_owned(), m[2].to_owned(), m[3].to_owned())
            } else {
                bail!("confirm the party and quantity in kg or peti for '{part}'");
            };
            let mut amount = units(&qty)?;
            if !unit.eq_ignore_ascii_case("kg") {
                ensure!(
                    amount % packing::SCALE == 0,
                    "please give fractional peti as exact kg"
                );
                amount = amount
                    .checked_mul(KG_PER_PETI / packing::SCALE)
                    .context("quantity too large")?;
            }
            let key = normalize(&name);
            let party = match crate::contact_directory::lookup(&key) {
                crate::contact_directory::Match::Unique(legal) => {
                    if let Some(current) = FORMS.get(&key) {
                        ensure!(current.eq_ignore_ascii_case(&legal), "which exact delivery company should I use for {name}?");
                    }
                    legal
                }
                crate::contact_directory::Match::Ambiguous(names) =>
                    bail!("which exact delivery company should I use for {name}? Matches: {}", names.join(", ")),
                crate::contact_directory::Match::Missing => FORMS.get(&key).cloned().unwrap_or(name),
            };
            Ok(Request {
                party,
                kg: kg(amount),
            })
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixingReply {
    allocation_id: String,
    party: String,
    variation_kg: String,
    text: String,
}

static MCX_REPLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:fix\s+(?:it\s+)?at\s+)?mcx\s*[:=]?\s*([0-9][0-9,]*(?:\.[0-9]+)?)\s*(?:premium\s*)?([+-]|plus\b|minus\b)\s*([0-9][0-9,]*(?:\.[0-9]+)?)(?:\s*/\s*kg)?$"
).unwrap()
});
static DIRECT_REPLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:fix\s+(?:it\s+)?at\s+|booked at\s+|(?:direct|outright)\s+)(?:₹|rs\.?\s*)?([0-9][0-9,]*(?:\.[0-9]+)?)(?:\s*(?:/|per)\s*kg)?$"
).unwrap()
});

pub fn interpret_fixing(r: FixingReply) -> Result<Settlement> {
    let text = r.text.trim().trim_end_matches('.');
    let lower = text.to_ascii_lowercase();
    let included = lower.ends_with(" gst included");
    let text = if included {
        &text[..text.len() - " gst included".len()]
    } else if lower.ends_with(" plus gst") {
        &text[..text.len() - " plus gst".len()]
    } else {
        text
    };
    let pricing = if let Some(m) = MCX_REPLY.captures(text) {
        let sign = if &m[2] == "-" || m[2].eq_ignore_ascii_case("minus") {
            '-'
        } else {
            '+'
        };
        Pricing::Mcx {
            mcx: m[1].replace(',', ""),
            premium: format!("{sign}{}", m[3].replace(',', "")),
        }
    } else if let Some(m) = DIRECT_REPLY.captures(text) {
        Pricing::Direct {
            rate_per_kg: m[1].replace(',', ""),
            gst_included: included,
        }
    } else if matches!(
        text.to_ascii_lowercase().as_str(),
        "carry forward the shortfall" | "carry the shortfall forward"
    ) {
        Pricing::CarryForward
    } else {
        bail!("please give an outright rate per kg or the MCX rate and signed premium");
    };
    Ok(Settlement {
        allocation_id: r.allocation_id,
        party: r.party,
        variation_kg: r.variation_kg,
        pricing,
    })
}

// Equal-weight states keep the first subset encountered, so the packing-list order
// breaks ties. Cap resource use and ask for a smaller stock pool if needed.
fn closest(
    pool: &[usize],
    weights: &[i64],
    target: i64,
    minimum_bars: usize,
) -> Result<Vec<usize>> {
    ensure!(
        target > 0 && pool.len() >= minimum_bars && minimum_bars > 0,
        "not enough eligible whole bars"
    );
    let stock = pool
        .iter()
        .try_fold(0i64, |sum, &i| sum.checked_add(weights[i]))
        .context("stock weight overflow")?;
    if stock <= target {
        return Ok(pool.to_vec());
    }
    let mut paths: Vec<(Option<usize>, usize)> = vec![(None, 0)];
    let mut states = BTreeMap::from([((0i64, 0usize), 0usize)]);
    let limit = target.saturating_add(pool.iter().map(|&i| weights[i]).max().unwrap());
    for &index in pool {
        let previous = states
            .iter()
            .map(|(key, node)| (*key, *node))
            .collect::<Vec<_>>();
        for ((sum, used), node) in previous {
            let Some(next) = sum.checked_add(weights[index]) else {
                continue;
            };
            let count = (used + 1).min(minimum_bars);
            if next > limit || states.contains_key(&(next, count)) {
                continue;
            }
            ensure!(
                paths.len() < 400_000,
                "allocation needs a smaller eligible stock pool for an exact weight comparison"
            );
            states.insert((next, count), paths.len());
            paths.push((Some(node), index));
        }
        if let Some(exact) = states.get(&(target, minimum_bars)) {
            return Ok(rebuild(&paths, *exact));
        }
    }
    let node = states
        .iter()
        .filter(|((_, count), _)| *count == minimum_bars)
        .min_by_key(|((weight, _), node)| (weight.abs_diff(target), **node))
        .map(|(_, node)| *node)
        .context("no eligible set of whole bars")?;
    Ok(rebuild(&paths, node))
}

fn rebuild(paths: &[(Option<usize>, usize)], mut node: usize) -> Vec<usize> {
    let mut selected = Vec::new();
    while let (Some(parent), index) = paths[node] {
        selected.push(index);
        node = parent;
    }
    selected.reverse();
    selected
}

pub fn plan(input: Input) -> Result<Plan> {
    ensure!(
        matches!(input.platform.as_str(), "Orca" | "OpenBot" | "Rakazo"),
        "unknown platform"
    );
    ensure!(
        !input.book.trim().is_empty(),
        "select the platform's booking ledger"
    );
    let weights = packing::validate(&input.manifest)?;
    let requests = match (input.command, input.requests) {
        (Some(text), None) => command_requests(&text)?,
        (None, Some(requests)) => requests,
        _ => bail!("provide either an allocation command or structured requests"),
    };
    ensure!(
        !requests.is_empty() && requests.len() <= 100,
        "provide at least one party and quantity"
    );
    let mut seen = HashSet::new();
    let mut lots = BTreeMap::<String, Vec<_>>::new();
    for booking in input.bookings {
        ensure!(
            booking.side == input.side,
            "booking {} is from the wrong ledger side",
            booking.reference
        );
        ensure!(
            !booking.reference.trim().is_empty() && seen.insert(booking.reference.clone()),
            "missing or duplicate booking reference"
        );
        let date = NaiveDate::parse_from_str(&booking.booked_on, "%Y-%m-%d")
            .context("invalid booking date")?;
        let remaining = units(&booking.remaining_kg)?;
        if remaining > 0 {
            lots.entry(party(&booking.party)).or_default().push((
                date,
                booking.sequence,
                booking,
                remaining,
            ));
        }
    }
    for entries in lots.values_mut() {
        entries.sort_by(|a, b| (&a.0, &a.1, &a.2.reference).cmp(&(&b.0, &b.1, &b.2.reference)));
        ensure!(
            !entries
                .windows(2)
                .any(|w| (w[0].0, w[0].1) == (w[1].0, w[1].1)),
            "ambiguous booking FIFO order"
        );
    }
    let reserved: HashSet<_> = input
        .unavailable_bars
        .iter()
        .map(|b| b.to_ascii_uppercase())
        .collect();
    let mut available: Vec<_> = input
        .manifest
        .bars
        .iter()
        .enumerate()
        .filter_map(|(i, b)| (!reserved.contains(&b.id.to_ascii_uppercase())).then_some(i))
        .collect();
    let mut requested_parties = HashSet::new();
    let mut result = Vec::new();
    let mut settlements = BTreeMap::new();
    for fixing in input.settlements {
        let key = party(&fixing.party);
        ensure!(
            settlements.insert(key, fixing).is_none(),
            "more than one fixing reply for the same party"
        );
    }
    for r in requests {
        let key = party(&r.party);
        ensure!(
            requested_parties.insert(key.clone()),
            "combine the delivery quantities for {} in one request",
            r.party
        );
        let amount = units(&r.kg)?;
        ensure!(amount > 0, "give the delivery quantity for {}", r.party);
        let eligible = lots
            .get(&key)
            .with_context(|| format!("which open booking should I use for {}?", r.party))?;
        let mut left = amount;
        let mut claims = Vec::new();
        for (_, _, lot, open) in eligible {
            if left == 0 {
                break;
            }
            let take = left.min(*open);
            claims.push((lot, take));
            left -= take;
        }
        ensure!(
            left == 0,
            "{} has only {} kg open in this ledger",
            r.party,
            kg(amount - left)
        );
        let selected = closest(&available, &weights, amount, claims.len())?;
        let actual: i64 = selected.iter().map(|&i| weights[i]).sum();
        ensure!(
            input.manifest.gold_purity.is_none() || actual == amount,
            "no exact whole-bar match is available for this gold weight"
        );
        let chosen: HashSet<_> = selected.iter().copied().collect();
        available.retain(|i| !chosen.contains(i));
        let mut for_party = selected;
        let mut assignments = Vec::new();
        for (i, (lot, desired)) in claims.iter().enumerate() {
            let future = claims.len() - i - 1;
            let mut choice = if future == 0 {
                for_party.clone()
            } else {
                closest(&for_party, &weights, *desired, 1)?
            };
            // The rest of this party's FIFO bookings must each retain a whole bar.
            ensure!(
                choice.len() <= for_party.len() - future,
                "confirm how whole bars should be split across {}'s booking rates",
                r.party
            );
            ensure!(
                input.manifest.gold_purity.is_none()
                    || choice.iter().map(|&j| weights[j]).sum::<i64>() == *desired,
                "the gold bars cannot match each original FIFO booking at its exact weight"
            );
            let chosen: HashSet<_> = choice.iter().copied().collect();
            for_party.retain(|idx| !chosen.contains(idx));
            assignments.push(AssignedBooking {
                reference: lot.reference.clone(),
                booked_on: lot.booked_on.clone(),
                requested_kg: kg(*desired),
                pricing: lot.pricing.clone(),
                bars: choice
                    .drain(..)
                    .map(|j| input.manifest.bars[j].clone())
                    .collect(),
            });
        }
        let variance = actual - amount;
        let allocation_id = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(
                &input.platform,
                &input.book,
                input.side,
                &input.manifest.source,
                &key,
                amount,
                &assignments,
            ))?)
        );
        let settlement = settlements.remove(&key);
        if let Some(fix) = &settlement {
            use rust_decimal::Decimal;
            ensure!(
                variance != 0
                    && fix.allocation_id == allocation_id
                    && fix.variation_kg.parse::<Decimal>()? == Decimal::new(variance, 4),
                "{}'s fixing does not match this allocation's weight difference",
                r.party
            );
            match &fix.pricing {
                Pricing::Direct { rate_per_kg, .. } => {
                    ensure!(units(rate_per_kg)? > 0, "invalid outright fixing rate")
                }
                Pricing::Mcx { mcx, premium } => {
                    let signed = premium.parse::<Decimal>()?;
                    ensure!(
                        units(mcx)? > 0
                            && signed.scale() <= 4
                            && mcx
                                .parse::<Decimal>()?
                                .checked_add(signed)
                                .is_some_and(|price| price > Decimal::ZERO)
                            && (premium.starts_with(['+', '-']) || signed.is_zero()),
                        "give the MCX rate and a signed premium"
                    );
                }
                Pricing::CarryForward => ensure!(variance < 0, "excess weight must be priced"),
            }
        }
        let fixing_question = if variance != 0 && settlement.is_none() {
            let kind = if variance > 0 { "excess" } else { "short" };
            Some(format!(
                "{}: allocated {} bars, {} kg. What rate should I fix for the {kind} {} kg?",
                eligible[0].2.party,
                chosen.len(),
                kg(actual),
                kg(variance.abs())
            ))
        } else {
            None
        };
        result.push(Allocation {
            allocation_id,
            party: eligible[0].2.party.clone(),
            requested_kg: kg(amount),
            allocated_kg: kg(actual),
            variation_kg: kg(variance),
            bookings: assignments,
            fixing_question,
            settlement,
            carried_from: Vec::new(),
        });
    }
    ensure!(
        settlements.is_empty(),
        "a fixing reply does not belong to this allocation"
    );
    // Bars already reserved by another allocation are excluded from both stock and output.
    Ok(Plan {
        platform: input.platform,
        book: input.book,
        side: input.side,
        source: input.manifest.source,
        requests: result,
        unallocated: available
            .into_iter()
            .map(|i| input.manifest.bars[i].clone())
            .collect(),
        gold_purity: input.manifest.gold_purity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_delivery_intent_and_holds_an_unlabelled_number() {
        let requests = command_requests(
            "C V Partners is going to take delivery of 5 PT today; allocate 30 kg to Northstar",
        )
        .unwrap();
        assert_eq!(requests[0].party, "C B PARTNERS HARBOR");
        assert_eq!(requests[0].kg, "150.0000");
        assert_eq!(requests[1].kg, "30.0000");
        assert!(command_requests("Party A 580 today").is_err());
        assert_eq!(party("Royryan"), "roy ryan");
    }

    #[test]
    fn thirty_one_heavier_bars_can_fulfill_thirty_two_peti() {
        let mut weights = vec![31 * packing::SCALE; 30];
        weights.extend([30 * packing::SCALE, 31 * packing::SCALE]);
        let pool: Vec<_> = (0..weights.len()).collect();
        let selected = closest(&pool, &weights, 32 * KG_PER_PETI, 1).unwrap();
        assert_eq!(selected.len(), 31);
        assert_eq!(
            selected.iter().map(|&i| weights[i]).sum::<i64>(),
            32 * KG_PER_PETI
        );
    }

    #[test]
    fn chooses_minimum_absolute_variation() {
        let weights = [298_000, 300_500, 300_200, 306_000];
        assert_eq!(
            closest(&[0, 1, 2, 3], &weights, 600_000, 1).unwrap(),
            [1, 2]
        );
    }
}
