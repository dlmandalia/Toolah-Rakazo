use anyhow::{Context, Result, ensure};
use regex::Regex;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::LazyLock};

pub const SCALE: i64 = 10_000;
pub const KG_PER_PETI: i64 = 30 * SCALE;

pub fn units(value: &str) -> Result<i64> {
    let kg: Decimal = value.parse().context("expected a decimal kg value")?;
    let scaled = kg
        .checked_mul(Decimal::from(SCALE))
        .context("weight out of range")?;
    ensure!(
        scaled.fract().is_zero() && kg >= Decimal::ZERO,
        "use nonnegative kg with at most four decimals"
    );
    scaled.to_i64().context("weight out of range")
}

pub fn kg(value: i64) -> String {
    Decimal::new(value, 4).to_string()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Bar {
    pub id: String,
    pub kg: String,
    pub page: usize,
    pub row: usize,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub source: String,
    pub printed_count: Option<usize>,
    pub printed_kg: Option<String>,
    pub bars: Vec<Bar>,
    #[serde(default)]
    pub uncertainties: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gold_purity: Option<String>,
}

#[derive(Deserialize)]
pub struct Pages {
    pub source: String,
    pub pages: Vec<Page>,
}

#[derive(Deserialize)]
pub struct Page {
    pub page: usize,
    pub text: String,
}

static ROW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*[0-9]+[.)]?\s+(?P<id>[A-Za-z0-9][A-Za-z0-9_-]{2,39})\s+(?:[A-Za-z0-9-]+\s+)?(?P<weight>[0-9]{1,5}(?:\.[0-9]{1,4})?)(?:\s*(?P<unit>kg|g|grams?))?\s*$").unwrap()
});
static ROW_START: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[0-9]+[.)]?\s+\S+\s+\S+").unwrap());
static COUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:total(?:\s+number\s+of)?\s+(?:(?:silver|gold)\s+)?bars\s*:?\s*([0-9]+)|([0-9]+)\s+(?:(?:silver|gold)\s+)?bars\b)").unwrap()
});
static TOTAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:total\s*weight\s*:?\s*|total\s*:?\s*|[|/]\s*|bars\s+)([0-9][0-9,]*(?:\.[0-9]{1,4})?)\s*(kg|g|grams?)\b",
    )
    .unwrap()
});
static GOLD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bgold\b").unwrap());
pub static GOLD_PURITY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bgold\s+(?:purity\s+)?(999|995)\b|\b(999|995)\s+(?:purity\s+)?gold\b")
        .unwrap()
});

pub fn gold_purities(text: &str) -> HashSet<&str> {
    GOLD_PURITY
        .captures_iter(text)
        .filter_map(|m| m.get(1).or_else(|| m.get(2)).map(|v| v.as_str()))
        .collect()
}

fn kilograms(value: &str, unit: &str) -> Result<String> {
    if unit.eq_ignore_ascii_case("kg") || unit.is_empty() {
        return Ok(value.to_owned());
    }
    let digits = value.split_once('.').map_or(0, |(_, f)| f.len());
    let weight = value.parse::<Decimal>()? / Decimal::from(1000);
    Ok(format!("{weight:.precision$}", precision = digits + 3))
}

pub fn from_pages(input: Pages) -> Result<Manifest> {
    ensure!(
        !input.source.trim().is_empty() && !input.pages.is_empty(),
        "packing list source and pages are required"
    );
    let mut manifest = Manifest {
        source: input.source,
        printed_count: None,
        printed_kg: None,
        bars: vec![],
        uncertainties: vec![],
        gold_purity: None,
    };
    let gold = input.pages.iter().any(|page| GOLD.is_match(&page.text));
    if gold {
        let purities: HashSet<_> = input
            .pages
            .iter()
            .flat_map(|page| gold_purities(&page.text))
            .collect();
        if purities.len() == 1 {
            manifest.gold_purity = purities.into_iter().next().map(str::to_owned);
        } else {
            manifest.uncertainties.push(
                "Use one clearly labelled Gold 999 or Gold 995 packing list per purity.".into(),
            );
        }
    }
    let mut page_ids = HashSet::new();
    for page in input.pages {
        ensure!(
            page.page > 0 && page_ids.insert(page.page),
            "invalid or duplicate page number"
        );
        for (i, text) in page.text.lines().enumerate() {
            let mut summary = false;
            if let Some(m) = COUNT.captures(text) {
                summary = true;
                let count: usize = m.get(1).or_else(|| m.get(2)).unwrap().as_str().parse()?;
                if manifest
                    .printed_count
                    .replace(count)
                    .is_some_and(|old| old != count)
                {
                    manifest.uncertainties.push(format!(
                        "Page {} has a conflicting printed bar count.",
                        page.page
                    ));
                }
            }
            if let Some(m) = TOTAL.captures(text) {
                summary = true;
                let amount = kilograms(&m[1].replace(',', ""), &m[2])?;
                if manifest
                    .printed_kg
                    .replace(amount.clone())
                    .is_some_and(|old| units(&old).ok() != units(&amount).ok())
                {
                    manifest.uncertainties.push(format!(
                        "Page {} has a conflicting printed weight total.",
                        page.page
                    ));
                }
            }
            if let Some(m) = ROW.captures(text) {
                let unit = m.name("unit").map_or("", |unit| unit.as_str());
                if gold && unit.is_empty() {
                    manifest
                        .uncertainties
                        .push(format!("Confirm grams or kilograms for bar {}.", &m["id"]));
                    continue;
                }
                if unit.is_empty() && !m["weight"].contains('.') {
                    manifest
                        .uncertainties
                        .push(format!("Confirm weight for bar {}.", &m["id"]));
                    continue;
                }
                manifest.bars.push(Bar {
                    id: m["id"].into(),
                    kg: kilograms(&m["weight"], unit)?,
                    page: page.page,
                    row: i + 1,
                });
            } else if !summary && ROW_START.is_match(text) {
                manifest.uncertainties.push(format!(
                    "Page {}, line {}: confirm the bar ID and weight.",
                    page.page,
                    i + 1
                ));
            }
        }
    }
    if let Err(error) = check_values(&manifest) {
        manifest.uncertainties.push(error.to_string());
    }
    Ok(manifest)
}

fn check_values(manifest: &Manifest) -> Result<Vec<i64>> {
    ensure!(
        !manifest.source.trim().is_empty(),
        "which packing list is this?"
    );
    ensure!(
        manifest.printed_count.is_some() && manifest.printed_kg.is_some(),
        "confirm the packing list's complete bar count and total kg"
    );
    ensure!(
        !manifest.bars.is_empty() && manifest.bars.len() <= 5_000,
        "packing list has no supported bar rows"
    );
    let mut ids = HashSet::new();
    let mut positions = HashSet::new();
    let mut total = 0i64;
    let mut weights = Vec::with_capacity(manifest.bars.len());
    for bar in &manifest.bars {
        ensure!(
            !bar.id.is_empty()
                && bar.id.len() <= 40
                && bar.id.bytes().any(|b| b.is_ascii_digit())
                && bar
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                && bar.page > 0
                && bar.row > 0
                && positions.insert((bar.page, bar.row)),
            "confirm the bar identifier and source row on page {}, line {}",
            bar.page,
            bar.row
        );
        ensure!(
            ids.insert(bar.id.to_ascii_uppercase()),
            "bar {} appears more than once on the packing list",
            bar.id
        );
        let w = units(&bar.kg).with_context(|| format!("confirm weight for bar {}", bar.id))?;
        ensure!(w > 0, "bar {} must have a positive weight", bar.id);
        total = total.checked_add(w).context("packing weight overflow")?;
        weights.push(w);
    }
    ensure!(
        manifest.printed_count == Some(weights.len()),
        "packing-list count says {}, but {} bars were read",
        manifest.printed_count.unwrap(),
        weights.len()
    );
    let printed = manifest.printed_kg.as_deref().unwrap();
    let precision = printed
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len());
    let spacing = 10_i64.pow(4 - precision.min(4) as u32);
    let rounded = (total / spacing + i64::from((total % spacing) * 2 >= spacing)) * spacing;
    ensure!(
        units(printed)?
            == if manifest.gold_purity.is_some() {
                total
            } else {
                rounded
            },
        "packing list says {printed} kg, but bars add to {} kg",
        kg(total)
    );
    Ok(weights)
}

pub fn validate(manifest: &Manifest) -> Result<Vec<i64>> {
    ensure!(
        manifest.uncertainties.is_empty(),
        "{}",
        manifest
            .uncertainties
            .first()
            .map(String::as_str)
            .unwrap_or("")
    );
    check_values(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_leading_zeroes_and_holds_an_unreadable_id() {
        let extract = |id| {
            from_pages(Pages {
                source: "packing.pdf".into(),
                pages: vec![Page {
                    page: 1,
                    text: format!("2 bars | 60.1000 kg\n1 {id} 30.0000\n2 08263780 30.1000"),
                }],
            })
            .unwrap()
        };
        let good = extract("08263779");
        assert_eq!(good.bars[0].id, "08263779");
        assert!(validate(&good).is_ok());
        assert!(validate(&extract("ats")).is_err());
    }
}
