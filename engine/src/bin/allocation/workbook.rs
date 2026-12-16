use super::{
    packing,
    planner::{Allocation, AssignedBooking, Plan, Pricing},
};
use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use roxmltree::Document;
use rust_decimal::{Decimal, RoundingStrategy};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::Path,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

enum Cell {
    Empty,
    Text(String),
    Number(String),
    Formula(String, String),
}

type Cells = BTreeMap<(usize, usize), Cell>;

fn text(value: impl Into<String>) -> Cell {
    Cell::Text(value.into())
}
fn number(value: impl ToString) -> Cell {
    Cell::Number(value.to_string())
}
fn formula(value: impl Into<String>, cached: impl ToString) -> Cell {
    Cell::Formula(value.into(), cached.to_string())
}
fn put(table: &mut Cells, row: usize, values: impl IntoIterator<Item = Cell>) {
    for (i, value) in values.into_iter().enumerate() {
        table.insert((row, i + 1), value);
    }
}
fn clear(table: &mut Cells, rows: std::ops::RangeInclusive<usize>, cols: usize) {
    for r in rows {
        for c in 1..=cols {
            table.insert((r, c), Cell::Empty);
        }
    }
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn address(row: usize, mut col: usize) -> String {
    let mut letters = Vec::new();
    while col > 0 {
        col -= 1;
        letters.push((b'A' + (col % 26) as u8) as char);
        col /= 26;
    }
    format!("{}{row}", letters.into_iter().rev().collect::<String>())
}

fn column(cell: &str) -> usize {
    cell.bytes()
        .take_while(u8::is_ascii_uppercase)
        .fold(0, |n, b| n * 26 + usize::from(b - b'A' + 1))
}

fn cell_xml(prefix: &str, addr: &str, style: &str, cell: &Cell) -> String {
    let identity = format!(r#"<{prefix}c r="{addr}"{style}"#);
    match cell {
        Cell::Empty => format!("{identity}/>"),
        Cell::Text(s) => format!(
            r#"{identity} t="inlineStr"><{prefix}is><{prefix}t xml:space="preserve">{}</{prefix}t></{prefix}is></{prefix}c>"#,
            escape(s)
        ),
        Cell::Number(n) => format!("{identity}><{prefix}v>{n}</{prefix}v></{prefix}c>"),
        Cell::Formula(f, cached) => format!(
            "{identity}><{prefix}f>{}</{prefix}f><{prefix}v>{cached}</{prefix}v></{prefix}c>",
            escape(f)
        ),
    }
}

fn patch_sheet(xml: &str, patches: &Cells) -> Result<String> {
    let doc = Document::parse(xml)?;
    let data = doc
        .descendants()
        .find(|n| n.has_tag_name("sheetData"))
        .context("missing sheet grid")?;
    let range = data.range();
    let name = xml[range.start + 1..]
        .split(|c: char| c.is_whitespace() || c == '>')
        .next()
        .unwrap();
    let prefix = name
        .split_once(':')
        .map_or(String::new(), |(p, _)| format!("{p}:"));
    let last_tag = format!("</{name}>");
    let end = xml[range.clone()]
        .rfind(&last_tag)
        .context("empty template grid")?
        + range.start;
    let mut result = String::with_capacity(xml.len());
    let start = xml[range.clone()].find('>').unwrap() + range.start + 1;
    result.push_str(&xml[..start]);
    let existing: BTreeMap<_, _> = data
        .children()
        .filter(|n| n.has_tag_name("row"))
        .map(|row| {
            Ok((
                row.attribute("r")
                    .context("row has no number")?
                    .parse::<usize>()?,
                row,
            ))
        })
        .collect::<Result<_>>()?;
    let mut rows: BTreeMap<usize, BTreeMap<usize, &Cell>> = BTreeMap::new();
    for (&(r, c), v) in patches {
        rows.entry(r).or_default().insert(c, v);
    }
    for r in existing.keys() {
        rows.entry(*r).or_default();
    }
    for (r, changes) in rows {
        let mut cells = BTreeMap::new();
        let row = existing.get(&r);
        let opener = if let Some(row) = row {
            let raw = &xml[row.range()];
            let header = raw.split_once('>').context("invalid template row")?.0;
            format!("{}>", header.trim_end_matches('/'))
        } else {
            format!(r#"<{prefix}row r="{r}">"#)
        };
        if let Some(row) = row {
            for c in row.children().filter(|n| n.has_tag_name("c")) {
                let addr = c.attribute("r").context("missing cell address")?;
                cells.insert(column(addr), (c.attribute("s"), &xml[c.range()]));
            }
        }
        let mut output = BTreeMap::new();
        for (&c, (_, raw)) in &cells {
            output.insert(c, (*raw).to_owned());
        }
        for (c, value) in changes {
            if let Some((style, _)) = cells.get(&c) {
                output.insert(
                    c,
                    cell_xml(
                        &prefix,
                        &address(r, c),
                        &style.map_or(String::new(), |s| format!(r#" s="{s}""#)),
                        value,
                    ),
                );
            } else if !matches!(value, Cell::Empty) {
                output.insert(c, cell_xml(&prefix, &address(r, c), "", value));
            }
        }
        if row.is_some() || !output.is_empty() {
            result.push_str(&opener);
            for raw in output.values() {
                result.push_str(raw);
            }
            result.push_str(&format!("</{prefix}row>"));
        }
    }
    result.push_str(&xml[end..]);
    Ok(result)
}

pub fn write(template: &Path, output: &Path, plan: &Plan) -> Result<()> {
    let nominal_kg = match plan.gold_purity.as_deref() {
        Some("999") => Decimal::new(1, 1),
        Some("995") => Decimal::ONE,
        _ => Decimal::from(30),
    };
    ensure!(
        plan.requests.iter().all(|a| a.fixing_question.is_none()),
        "resolve each weight fixing before generating the allocation Excel"
    );
    let mut zip = ZipArchive::new(fs::File::open(template)?)?;
    let read_xml = |archive: &mut ZipArchive<fs::File>, name: &str| -> Result<String> {
        let mut f = archive.by_name(name)?;
        ensure!(f.size() <= 24 * 1024 * 1024, "template XML is too large");
        let mut xml = String::new();
        f.read_to_string(&mut xml)?;
        Ok(xml)
    };
    let mut workbook = read_xml(&mut zip, "xl/workbook.xml")?;
    let rels = read_xml(&mut zip, "xl/_rels/workbook.xml.rels")?;
    let rel_doc = Document::parse(&rels)?;
    let routes: BTreeMap<_, _> = rel_doc
        .descendants()
        .filter(|n| n.has_tag_name("Relationship"))
        .filter_map(|n| Some((n.attribute("Id")?, n.attribute("Target")?)))
        .collect();
    let doc = Document::parse(&workbook)?;
    let sheets: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("sheet"))
        .collect();
    ensure!(
        sheets.len() == 16
            && sheets[0].attribute("name") == Some("Summary")
            && sheets[1].attribute("name") == Some("New Bookings")
            && sheets[2].attribute("name") == Some("Bar Stock and FIFO")
            && sheets[3].attribute("name") == Some("Invoice Register")
            && sheets[4].attribute("name") == Some("Rounded Bills")
            && sheets[14].attribute("name") == Some("Actual Weight Billing"),
        "use the approved Allocation template"
    );
    let sheet_paths = sheets
        .iter()
        .map(|n| {
            let id = n
                .attributes()
                .find(|a| a.name() == "id")
                .context("missing worksheet relationship")?
                .value();
            let target = routes.get(id).context("missing worksheet target")?;
            Ok(if target.starts_with('/') {
                target.trim_start_matches('/').to_owned()
            } else {
                format!("xl/{target}")
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let slots = [5, 6, 7, 8, 9, 10, 11, 12, 13, 15];
    let bookings = plan
        .requests
        .iter()
        .map(|a| a.bookings.len())
        .sum::<usize>();
    let stock_count = plan
        .requests
        .iter()
        .flat_map(|a| &a.bookings)
        .map(|b| b.bars.len())
        .sum::<usize>()
        + plan.unallocated.len();
    ensure!(
        plan.requests.len() <= slots.len() && bookings <= 35 && stock_count <= 200,
        "this allocation workbook supports 10 parties, 35 booking lines and 200 bars"
    );
    let mut tab_edits = Vec::new();
    let mut tabs = std::collections::HashSet::new();
    for (i, slot) in slots.into_iter().enumerate() {
        let mut name: String = plan.requests.get(i).map_or_else(
            || format!("Client {:02}", i + 1),
            |p| {
                p.party
                    .chars()
                    .filter(|c| !":\\/?*[]'".contains(*c) && !c.is_control())
                    .take(31)
                    .collect()
            },
        );
        if tabs.contains(&name.to_lowercase()) && plan.requests.get(i).is_some() {
            let suffix = format!(" {}", i + 1);
            name = name.chars().take(31 - suffix.len()).collect::<String>() + &suffix;
        }
        ensure!(
            !name.is_empty() && tabs.insert(name.to_lowercase()),
            "party names produce duplicate or empty Excel tab names"
        );
        let range = sheets[slot].range();
        let old = sheets[slot]
            .attribute("name")
            .context("missing worksheet name")?;
        let raw = &workbook[range.clone()];
        let updated = raw.replace(
            &format!(r#"name="{}""#, escape(old)),
            &format!(r#"name="{}""#, escape(&name)),
        );
        ensure!(
            updated != raw || name == old,
            "could not update client tab name"
        );
        tab_edits.push((range, updated));
    }
    drop(doc);
    tab_edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
    for (range, value) in tab_edits {
        workbook.replace_range(range, &value);
    }

    let mut grids: Vec<Cells> = (0..16).map(|_| Cells::new()).collect();
    clear(&mut grids[0], 8..=20, 19);
    clear(&mut grids[0], 22..=24, 19);
    clear(&mut grids[0], 28..=38, 19);
    clear(&mut grids[1], 8..=42, 24);
    clear(&mut grids[2], 8..=207, 19);
    clear(&mut grids[3], 8..=67, 4);
    clear(&mut grids[14], 8..=42, 15);
    let gst = Decimal::new(3, 2);
    for (col, title) in [
        (12, "Settled kg"),
        (13, "Fixing net rate / kg"),
        (14, "Variation taxable"),
        (15, "Draft incl. GST"),
    ] {
        grids[14].insert((7, col), text(title));
    }
    grids[14].insert((7, 6), text("Draft taxable (incl. variation)"));
    for (i, title) in [
        (
            0,
            match &plan.gold_purity {
                Some(purity) => {
                    format!("{} Gold {purity} allocation · {}", plan.platform, plan.book)
                }
                None => format!("{} allocation · {}", plan.platform, plan.book),
            },
        ),
        (
            1,
            if plan.gold_purity.is_some() {
                format!("Gold booking references · nominal {nominal_kg} kg per bar · rates in ₹/kg")
            } else {
                "Booking references from the selected ledger".into()
            },
        ),
        (2, format!("Packing list: {}", plan.source)),
        (
            14,
            "Allocation preview. Invoice and payment are separate.".into(),
        ),
    ] {
        for row in 3..=6 {
            grids[i].insert((row, 1), Cell::Empty);
        }
        grids[i].insert((3, 1), text(title));
    }
    let mut booking_row = 8;
    let mut bar_row = 8;
    let mut total_promised = 0i64;
    let mut total_allocated = 0i64;
    let mut total_short = 0i64;
    let mut total_bars = 0;
    let mut total_draft = Decimal::ZERO;
    let mut total_base = Decimal::ZERO;
    let mut total_estimate = Decimal::ZERO;
    let mut total_pending_rate = Decimal::ZERO;
    let mut total_count_gap = Decimal::ZERO;
    for (index, slot) in slots.into_iter().enumerate() {
        let xml = read_xml(&mut zip, &sheet_paths[slot])?;
        let grid = Document::parse(&xml)?;
        let last = grid
            .descendants()
            .filter(|n| n.has_tag_name("row"))
            .filter_map(|n| n.attribute("r")?.parse::<usize>().ok())
            .max()
            .unwrap_or(8);
        clear(&mut grids[slot], 8..=last, 21);
        for row in 2..=4 {
            grids[slot].insert((row, 1), Cell::Empty);
        }
        let Some(allocation) = plan.requests.get(index) else {
            grids[slot].insert((2, 1), text("No allocation for this client tab"));
            continue;
        };
        grids[slot].insert((2, 1), text(&allocation.party));
        if let Some(settlement) = &allocation.settlement {
            grids[slot].insert(
                (3, 1),
                text(format!(
                    "{} kg variation: {}",
                    settlement.variation_kg,
                    settlement.pricing.description()
                )),
            );
        }
        let first_booking = booking_row;
        let first_bar = bar_row;
        let variation = settlement_value(allocation, gst)?;
        let mut party_estimate = Decimal::ZERO;
        let mut party_base = Decimal::ZERO;
        let mut party_taxable = Decimal::ZERO;
        for (j, entry) in allocation.bookings.iter().enumerate() {
            let first = bar_row;
            let assigned = entry.bars.iter().try_fold(0i64, |sum, b| {
                Ok::<_, anyhow::Error>(sum + packing::units(&b.kg)?)
            })?;
            let promised = packing::units(&entry.requested_kg)?;
            let weight = Decimal::new(promised, 4);
            let row = booking_row;
            let date = NaiveDate::parse_from_str(&entry.booked_on, "%Y-%m-%d")?
                .signed_duration_since(NaiveDate::from_ymd_opt(1899, 12, 30).unwrap())
                .num_days();
            for bar in &entry.bars {
                put(
                    &mut grids[2],
                    bar_row,
                    [
                        number(bar_row - 7),
                        text(&bar.id),
                        number(&bar.kg),
                        text(&entry.reference),
                    ],
                );
                grids[2].insert((bar_row, 9), text(&allocation.party));
                for (col, val) in [
                    (7, number(bar_row - 7)),
                    (8, text(&entry.reference)),
                    (10, text("OK")),
                    (11, number(1)),
                    (12, number(&bar.kg)),
                    (13, number(0)),
                    (14, number(0)),
                    (16, number(0)),
                    (18, text("Allocated / ready")),
                    (
                        19,
                        text(format!("{}|{}", allocation.party, bar_row - first_bar + 1)),
                    ),
                ] {
                    grids[2].insert((bar_row, col), val);
                }
                if let Some(net) = booking_rate(entry, gst)? {
                    grids[2].insert(
                        (bar_row, 15),
                        formula(format!("'New Bookings'!H{row}"), net),
                    );
                }
                bar_row += 1;
            }
            put(
                &mut grids[1],
                booking_row,
                [
                    text(&entry.reference),
                    number(date),
                    text(&allocation.party),
                    formula(
                        format!("E{booking_row}/{nominal_kg}"),
                        Decimal::new(promised, 4) / nominal_kg,
                    ),
                    number(&entry.requested_kg),
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Empty,
                    formula(
                        format!("COUNTA('Bar Stock and FIFO'!B{first}:B{})", bar_row - 1),
                        entry.bars.len(),
                    ),
                    formula(
                        format!(
                            "ROUND(SUM('Bar Stock and FIFO'!C{first}:C{}),4)",
                            bar_row - 1
                        ),
                        packing::kg(assigned),
                    ),
                    Cell::Empty,
                    formula(
                        format!("ROUND(MAX(0,E{booking_row}-K{booking_row}),4)"),
                        packing::kg((promised - assigned).max(0)),
                    ),
                ],
            );
            put(
                &mut grids[slot],
                8 + j,
                [
                    text(&entry.reference),
                    number(date),
                    formula(
                        format!("'New Bookings'!D{booking_row}"),
                        Decimal::new(promised, 4) / nominal_kg,
                    ),
                    formula(
                        format!("'New Bookings'!E{booking_row}"),
                        &entry.requested_kg,
                    ),
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Empty,
                    Cell::Empty,
                    formula(format!("'New Bookings'!J{booking_row}"), entry.bars.len()),
                    formula(
                        format!("'New Bookings'!K{booking_row}"),
                        packing::kg(assigned),
                    ),
                    Cell::Empty,
                    formula(
                        format!("'New Bookings'!M{booking_row}"),
                        packing::kg((promised - assigned).max(0)),
                    ),
                ],
            );
            let bar_count = entry.bars.len();
            let count_gap = (weight / nominal_kg - Decimal::from(bar_count)).max(Decimal::ZERO);
            for (col, val) in [
                (12, number(count_gap)),
                (14, number(0)),
                (15, number(0)),
                (16, formula(format!("J{row}-N{row}"), bar_count)),
                (17, formula(format!("K{row}-O{row}"), packing::kg(assigned))),
                (
                    18,
                    formula(format!("MAX(0,D{row}-N{row})"), weight / nominal_kg),
                ),
                (19, formula(format!("MAX(0,E{row}-O{row})"), weight)),
                (23, number(first - 7)),
                (24, text("Verified trial ledger / allocated")),
            ] {
                grids[1].insert((row, col), val);
            }
            for (col, from, val) in [
                (11, "L", count_gap.to_string()),
                (13, "N", "0".into()),
                (14, "O", "0".into()),
                (15, "P", bar_count.to_string()),
                (16, "Q", packing::kg(assigned)),
                (17, "R", (weight / nominal_kg).to_string()),
                (18, "S", weight.to_string()),
            ] {
                grids[slot].insert(
                    (8 + j, col),
                    formula(format!("'New Bookings'!{from}{row}"), val),
                );
            }
            if let Some(net) = booking_rate(entry, gst)? {
                let price = entry.pricing.as_ref().context("missing booking price")?;
                for (col, client, value) in [(6, 5, &price.premium), (7, 6, &price.mcx)] {
                    if let Some(value) = value {
                        grids[1].insert((row, col), number(value.parse::<Decimal>()?));
                        grids[slot].insert(
                            (8 + j, client),
                            formula(
                                format!("'New Bookings'!{}{row}", if col == 6 { "F" } else { "G" }),
                                value,
                            ),
                        );
                    }
                }
                let inclusive = price
                    .gross
                    .as_deref()
                    .map(str::parse::<Decimal>)
                    .transpose()?;
                let rate = if let Some(gross) = inclusive {
                    formula(format!("{gross}/(1+Summary!$D$5)"), net)
                } else {
                    formula(format!("F{row}+G{row}"), net)
                };
                let base = money(weight * net, 2);
                let booked_tax = money(base * gst, 2);
                let nominal = money(base + booked_tax, 0);
                party_base += base;
                let (kg, fixing) = if j == 0 {
                    variation
                } else {
                    (Decimal::ZERO, Decimal::ZERO)
                };
                let adjustment = money(kg * fixing, 2);
                let taxable = base + adjustment;
                let tax = money(taxable * gst, 2);
                let draft = money(taxable + tax, 0);
                party_taxable += taxable;
                party_estimate += nominal;
                let status = if inclusive.is_some() {
                    "Rate fixed / GST included"
                } else {
                    "Rate fixed / MCX + premium"
                };
                for (col, val) in [
                    (8, rate),
                    (9, text(status)),
                    (20, formula(format!("ROUND(E{row}*H{row},2)"), base)),
                    (
                        21,
                        formula(format!("ROUND(T{row}*Summary!$D$5,2)"), booked_tax),
                    ),
                    (22, formula(format!("ROUND(T{row}+U{row},0)"), nominal)),
                ] {
                    grids[1].insert((row, col), val);
                }
                for (col, from, value) in [
                    (7, "H", net),
                    (19, "T", base),
                    (20, "U", booked_tax),
                    (21, "V", nominal),
                ] {
                    grids[slot].insert(
                        (8 + j, col),
                        formula(format!("'New Bookings'!{from}{row}"), value),
                    );
                }
                grids[slot].insert((8 + j, 8), text(status));
                put(
                    &mut grids[14],
                    row,
                    [
                        text(&allocation.party),
                        text(&entry.reference),
                        formula(format!("'New Bookings'!J{row}"), bar_count),
                        formula(format!("'New Bookings'!K{row}"), packing::kg(assigned)),
                        formula(format!("'New Bookings'!H{row}"), net),
                        formula(format!("J{row}+N{row}"), taxable),
                        formula(format!("ROUND(F{row}*Summary!$D$5,2)"), tax),
                        formula(format!("ROUND(O{row},0)"), draft),
                        formula(format!("'New Bookings'!E{row}"), weight),
                        formula(format!("'New Bookings'!T{row}"), base),
                        formula(format!("F{row}-J{row}"), adjustment),
                        number(kg),
                        number(fixing),
                        formula(format!("ROUND(L{row}*M{row},2)"), adjustment),
                        formula(format!("F{row}+G{row}"), taxable + tax),
                    ],
                );
            } else {
                grids[1].insert((row, 9), text("Rate pending"));
            }
            booking_row += 1;
        }
        let party_bars = bar_row - first_bar;
        let detail = 10 + allocation.bookings.len();
        put(
            &mut grids[slot],
            detail,
            [
                text("Stock Seq"),
                text("Bar No."),
                text("Actual kg"),
                text("Booking Ref"),
            ],
        );
        for (j, entry) in allocation
            .bookings
            .iter()
            .flat_map(|e| e.bars.iter().map(move |b| (e, b)))
            .enumerate()
        {
            put(
                &mut grids[slot],
                detail + j + 1,
                [
                    number(first_bar + j - 7),
                    text(&entry.1.id),
                    number(&entry.1.kg),
                    text(&entry.0.reference),
                ],
            );
        }
        let row = 8 + index;
        let promised = packing::units(&allocation.requested_kg)?;
        let actual = packing::units(&allocation.allocated_kg)?;
        let short = (promised - actual).max(0);
        put(
            &mut grids[0],
            row,
            [
                text(&allocation.party),
                number(booking_row - first_booking),
                formula(
                    format!("D{row}/{nominal_kg}"),
                    Decimal::new(promised, 4) / nominal_kg,
                ),
                formula(
                    format!("SUM('New Bookings'!E{first_booking}:E{})", booking_row - 1),
                    &allocation.requested_kg,
                ),
                number(party_bars),
                formula(
                    format!(
                        "ROUND(SUM('Bar Stock and FIFO'!C{first_bar}:C{}),4)",
                        bar_row - 1
                    ),
                    &allocation.allocated_kg,
                ),
                Cell::Empty,
                formula(format!("ROUND(MAX(0,D{row}-F{row}),4)"), packing::kg(short)),
            ],
        );
        let party_tax = money(party_taxable * gst, 2);
        let draft_total = money(party_taxable + party_tax, 0);
        total_draft += draft_total;
        let kilograms = Decimal::new(promised, 4);
        let actual_kg = Decimal::new(actual, 4);
        let open = allocation
            .bookings
            .iter()
            .filter(|b| booking_rate(b, gst).ok().flatten().is_none())
            .try_fold(Decimal::ZERO, |sum, b| -> Result<Decimal> {
                Ok(sum + b.requested_kg.parse::<Decimal>()?)
            })?;
        let count_gap = (kilograms / nominal_kg - Decimal::from(party_bars)).max(Decimal::ZERO);
        total_count_gap += count_gap;
        total_base += party_base;
        total_estimate += party_estimate;
        total_pending_rate += open;
        for (col, val) in [
            (7, number(count_gap)),
            (9, number(0)),
            (10, number(0)),
            (11, number(party_bars)),
            (12, number(actual_kg)),
            (13, number(kilograms / nominal_kg)),
            (14, number(kilograms)),
            (15, number(open)),
            (16, number(party_base / kilograms)),
            (17, number(party_estimate)),
            (18, number(0)),
            (19, number(0)),
        ] {
            grids[0].insert((row, col), val);
        }
        if open.is_zero() && party_base > Decimal::ZERO {
            let first = first_booking;
            let last = booking_row - 1;
            let register = &mut grids[3];
            for (col, val) in [
                (2, text(&allocation.party)),
                (5, number(party_bars)),
                (6, number(actual_kg)),
                (7, number(0)),
                (8, number(0)),
                (9, number(party_bars)),
                (10, number(actual_kg)),
                (11, number(0)),
                (
                    12,
                    formula(
                        format!("SUM('Actual Weight Billing'!F{first}:F{last})"),
                        party_taxable,
                    ),
                ),
                (
                    13,
                    formula(format!("ROUND(L{row}*Summary!$D$5,2)"), party_tax),
                ),
                (
                    14,
                    formula(format!("L{row}+M{row}"), party_taxable + party_tax),
                ),
                (15, formula(format!("ROUND(N{row},0)"), draft_total)),
                (
                    16,
                    formula(
                        format!("O{row}-N{row}"),
                        draft_total - party_taxable - party_tax,
                    ),
                ),
                (17, text("Proforma draft / unissued")),
            ] {
                register.insert((row, col), val);
            }
            for (col, from, value) in [
                (3, "E", Decimal::from(party_bars)),
                (4, "F", actual_kg),
                (5, "L", party_taxable),
                (6, "M", party_tax),
                (7, "P", draft_total - party_taxable - party_tax),
                (8, "O", draft_total),
            ] {
                grids[4].insert(
                    (row, col),
                    formula(format!("'Invoice Register'!{from}{row}"), value),
                );
            }
            grids[4].insert((row, 2), text(&allocation.party));
            grids[4].insert((row, 11), text("Proforma draft / unissued"));
        }
        let balance_row = 28 + index;
        put(
            &mut grids[0],
            balance_row,
            [
                text(&allocation.party),
                formula(format!("E{row}"), party_bars),
                formula(format!("F{row}"), &allocation.allocated_kg),
                formula(
                    format!("IFERROR(C{balance_row}/B{balance_row},0)"),
                    rust_decimal::Decimal::new(actual, 4) / rust_decimal::Decimal::from(party_bars),
                ),
                formula(format!("D{row}"), &allocation.requested_kg),
                formula(
                    format!("ROUND(C{balance_row}-E{balance_row},4)"),
                    &allocation.variation_kg,
                ),
            ],
        );
        total_promised += promised;
        total_allocated += actual;
        total_short += short;
        total_bars += party_bars;
    }
    for bar in &plan.unallocated {
        put(
            &mut grids[2],
            bar_row,
            [number(bar_row - 7), text(&bar.id), number(&bar.kg)],
        );
        grids[2].insert((bar_row, 18), text("Unallocated stock"));
        bar_row += 1;
    }
    grids[0].insert((20, 1), text("TOTAL"));
    let total_kg = Decimal::new(total_promised, 4);
    let total_peti = total_kg / nominal_kg;
    for (col, value) in [
        (2, bookings.to_string()),
        (3, total_peti.to_string()),
        (4, packing::kg(total_promised)),
        (5, total_bars.to_string()),
        (6, packing::kg(total_allocated)),
        (7, total_count_gap.to_string()),
        (8, packing::kg(total_short)),
        (9, "0".into()),
        (10, "0".into()),
        (11, total_bars.to_string()),
        (12, packing::kg(total_allocated)),
        (13, total_peti.to_string()),
        (14, total_kg.to_string()),
        (15, total_pending_rate.to_string()),
        (17, total_estimate.to_string()),
        (18, "0".into()),
        (19, "0".into()),
    ] {
        let letter = address(8, col).trim_end_matches('8').to_owned();
        grids[0].insert(
            (20, col),
            formula(format!("ROUND(SUM({letter}8:{letter}17),4)"), value),
        );
    }
    if total_kg > total_pending_rate {
        grids[0].insert(
            (20, 16),
            formula(
                "SUM('New Bookings'!T8:T42)/(D20-O20)",
                total_base / (total_kg - total_pending_rate),
            ),
        );
    }
    grids[0].insert((22, 1), text("Unallocated stock bars"));
    grids[0].insert((22, 3), number(plan.unallocated.len()));
    grids[0].insert((23, 1), text("Unallocated stock kg"));
    let unallocated_weight = plan.unallocated.iter().try_fold(0i64, |sum, bar| {
        Ok::<_, anyhow::Error>(sum + packing::units(&bar.kg)?)
    })?;
    grids[0].insert((23, 3), number(packing::kg(unallocated_weight)));
    grids[0].insert((24, 1), text("Proforma draft total incl. GST"));
    grids[0].insert(
        (24, 3),
        formula("SUM('Invoice Register'!O8:O17)", total_draft),
    );
    grids[0].insert((38, 1), text("TOTAL"));
    for (c, letter, value) in [
        (2, "B", total_bars.to_string()),
        (3, "C", packing::kg(total_allocated)),
        (5, "E", packing::kg(total_promised)),
        (6, "F", packing::kg(total_allocated - total_promised)),
    ] {
        grids[0].insert(
            (38, c),
            formula(format!("ROUND(SUM({letter}28:{letter}37),4)"), value),
        );
    }
    let mut patches = BTreeMap::from([("xl/workbook.xml".to_owned(), workbook)]);
    for (file, changes) in sheet_paths.iter().zip(&grids) {
        if !changes.is_empty() {
            patches.insert(
                file.clone(),
                patch_sheet(&read_xml(&mut zip, file)?, changes)?,
            );
        }
    }
    if let Some(purity) = &plan.gold_purity {
        let gold_labels = |xml: &str| {
            xml.replace(
                "Silver allocation, invoices and delivery",
                &format!("Gold {purity} allocation, proforma and delivery"),
            )
            .replace(
                "New silver bookings and allocation status",
                &format!("New Gold {purity} bookings and allocation status"),
            )
            .replace("Order Peti", "Order Bars (nominal)")
            .replace("Due Peti", "Due Bars (nominal)")
            .replace("Peti", "Bars")
        };
        for file in &sheet_paths {
            if let Some(xml) = patches.get_mut(file) {
                *xml = gold_labels(xml);
            }
        }
        if let Ok(strings) = read_xml(&mut zip, "xl/sharedStrings.xml") {
            patches.insert("xl/sharedStrings.xml".into(), gold_labels(&strings));
        }
    }
    let file = fs::File::options()
        .write(true)
        .create_new(true)
        .open(output)?;
    let result = (|| -> Result<()> {
        let mut out = ZipWriter::new(file);
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(1));
        for i in 0..zip.len() {
            let source = zip.by_index(i)?;
            if let Some(xml) = patches.get(source.name()) {
                out.start_file(source.name(), options)?;
                out.write_all(xml.as_bytes())?;
            } else {
                out.raw_copy_file(source)?;
            }
        }
        out.finish()?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(output);
    }
    result
}

fn money(value: Decimal, digits: u32) -> Decimal {
    value.round_dp_with_strategy(digits, RoundingStrategy::MidpointAwayFromZero)
}

fn booking_rate(entry: &AssignedBooking, gst: Decimal) -> Result<Option<Decimal>> {
    let Some(terms) = &entry.pricing else {
        return Ok(None);
    };
    let rate = match (&terms.gross, &terms.mcx, &terms.premium) {
        (Some(gross), None, None) => gross.parse::<Decimal>()? / (Decimal::ONE + gst),
        (None, Some(mcx), Some(premium)) => mcx.parse::<Decimal>()? + premium.parse::<Decimal>()?,
        _ => return Ok(None),
    };
    ensure!(
        rate > Decimal::ZERO,
        "invalid booking rate for {}",
        entry.reference
    );
    Ok(Some(rate))
}

fn settlement_value(allocation: &Allocation, gst: Decimal) -> Result<(Decimal, Decimal)> {
    let Some(settlement) = &allocation.settlement else {
        return Ok((Decimal::ZERO, Decimal::ZERO));
    };
    let kg = settlement.variation_kg.parse::<Decimal>()?;
    let rate = match &settlement.pricing {
        Pricing::Direct {
            rate_per_kg,
            gst_included,
        } => {
            let rate = rate_per_kg.parse::<Decimal>()?;
            if *gst_included {
                rate / (Decimal::ONE + gst)
            } else {
                rate
            }
        }
        Pricing::Mcx { mcx, premium } => mcx.parse::<Decimal>()? + premium.parse::<Decimal>()?,
        Pricing::CarryForward => return Ok((Decimal::ZERO, Decimal::ZERO)),
    };
    Ok((kg, rate))
}

pub fn write_invoice_ready(template: &Path, output: &Path, plan: &Plan) -> Result<()> {
    for party in &plan.requests {
        for entry in &party.bookings {
            ensure!(
                booking_rate(entry, Decimal::new(3, 2))?.is_some(),
                "confirm the booking rate and GST basis for {} before preparing its proforma",
                party.party
            );
        }
    }
    write(template, output, plan)
}

pub fn write_gold_proforma(output: &Path, plan: &Plan, party: &str) -> Result<()> {
    let purity = plan
        .gold_purity
        .as_deref()
        .context("a Gold purity is required for the draft")?;
    let gst = Decimal::new(3, 2);
    let mut lines = vec![
        "PROFORMA INVOICE DRAFT".to_owned(),
        format!("{} | Gold {purity} | {}", party, plan.platform),
        "Original booking | Weight | Net INR / 10 g | Taxable INR".to_owned(),
    ];
    let mut base = Decimal::ZERO;
    let mut kg_total = Decimal::ZERO;
    for allocation in plan
        .requests
        .iter()
        .filter(|a| super::planner::party(&a.party) == super::planner::party(party))
    {
        ensure!(
            allocation.variation_kg.parse::<Decimal>()?.is_zero(),
            "Gold proforma requires exact allocated weight"
        );
        for entry in &allocation.bookings {
            let kg: Decimal = entry.requested_kg.parse()?;
            let rate = booking_rate(entry, gst)?
                .context("the Gold booking must be fully priced before proforma")?;
            let taxable = money(kg * rate, 2);
            kg_total += kg;
            base += taxable;
            let reference = entry
                .reference
                .rsplit('-')
                .next()
                .unwrap_or(&entry.reference);
            lines.push(format!(
                "{reference} | {} g | {:.2} | {taxable:.2}",
                (kg * Decimal::from(1000)).normalize(),
                rate / Decimal::from(100)
            ));
        }
    }
    ensure!(
        kg_total > Decimal::ZERO && lines.len() <= 38,
        "no matching Gold allocation or too many Gold lines for the draft"
    );
    let tax = money(base * gst, 2);
    let total = money(base + tax, 0);
    lines.extend([
        format!(
            "Allocated weight: {} g",
            (kg_total * Decimal::from(1000)).normalize()
        ),
        format!("Taxable total: INR {base:.2}"),
        format!("GST: INR {tax:.2}"),
        format!("Rounded proforma total: INR {total:.2}"),
        "Draft for review. Payment confirmation precedes the Delivery Order.".into(),
    ]);
    // The draft uses the same rounded totals as the allocation workbook.
    let mut content = String::from("BT /F1 11 Tf 45 790 Td 16 TL\n");
    for line in lines {
        let line: String = line
            .chars()
            .map(|ch| {
                if ch.is_ascii_graphic() || ch == ' ' {
                    ch
                } else {
                    '?'
                }
            })
            .collect();
        content.push_str(&format!(
            "({}) Tj T*\n",
            line.replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)")
        ));
    }
    content.push_str("ET\n");
    let pages = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{content}endstream",content.len()),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in pages.iter().enumerate() {
        offsets.push(pdf.len());
        write!(pdf, "{} 0 obj\n{object}\nendobj\n", i + 1)?;
    }
    let xref = pdf.len();
    write!(pdf, "xref\n0 6\n0000000000 65535 f \n")?;
    for offset in offsets {
        writeln!(pdf, "{offset:010} 00000 n ")?;
    }
    write!(
        pdf,
        "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    )?;
    fs::File::options()
        .write(true)
        .create_new(true)
        .open(output)?
        .write_all(&pdf)?;
    Ok(())
}
