use super::*;
use crate::connector::{Connector, Sheet};
use std::collections::BTreeSet;

const TITLE: &str = "Delivery activity";
const GRID: i64 = 7223433;
const HEADERS: [&str; 12] = [
    "Sequence", "WhatsApp message ID", "Result", "Changes", "Party", "Metal",
    "Allocated kg", "Weight difference kg", "Original bookings", "Bar IDs", "Audit SHA-256", "PostgreSQL stored UTC",
];
const ACCESS: &str = "Delivery access";
const ACCESS_GRID: i64 = 7223434;
const ACCESS_HEADERS: [&str; 2] = ["WhatsApp group JID", "Authorized WhatsApp number"];

pub(super) fn configure(root: &Path, sheet: &mut impl Sheet, id: &str, operators: &BTreeSet<String>) -> Result<()> {
    let tabs = sheet.call("get_spreadsheet_metadata", json!({"spreadsheet_id":id}))?;
    let tabs = tabs["sheets"].as_array().context("missing Sheet metadata")?;
    let mut requests = Vec::new();
    for (title, gid, labels) in [(TITLE, GRID, HEADERS.as_slice()), (ACCESS, ACCESS_GRID, ACCESS_HEADERS.as_slice())] {
        if let Some(existing) = tabs.iter().find(|s| s["properties"]["title"] == title) {
            ensure!(existing["properties"]["sheetId"] == gid, "unexpected tab ID in {title}");
        } else {
            ensure!(!tabs.iter().any(|s| s["properties"]["sheetId"] == gid), "reserved delivery tab ID is in use");
            let row = labels.iter().map(|name| json!(name)).collect();
            requests.push(json!({"addSheet":{"properties":{"title":title,"sheetId":gid,"gridProperties":{"frozenRowCount":1}}}}));
            requests.push(super::projection::update(gid, 0, &row));
        }
    }
    if !requests.is_empty() {
        sheet.call("batch_update_spreadsheet", json!({"spreadsheet_id":id,"requests":requests}))?;
    }
    ensure!(super::projection::read(sheet,id,TITLE,"A1:L1")? == json!(HEADERS).as_array().unwrap().clone(),
        "unexpected Delivery activity headers");
    let data = sheet.call("get_spreadsheet_range", json!({
        "spreadsheet_id":id,"sheet_name":ACCESS,"range":"'Delivery access'!A1:B101",
        "value_render_option":"FORMATTED_VALUE"
    }))?;
    ensure!(data["range"].as_str().and_then(|r|r.rsplit_once('!')).is_some_and(|(r,_)|r.trim_matches('\'') == ACCESS),
            "Delivery access readback was for another tab");
    let rows = data["values"].as_array().context("missing Delivery access header")?;
    ensure!(rows.first() == Some(&json!(ACCESS_HEADERS)), "unexpected Delivery access headers");
    let mut chat = "";
    let mut senders = BTreeSet::new();
    for row in rows.iter().skip(1) {
        let group = row[0].as_str().unwrap_or("").trim();
        let number = row[1].as_str().unwrap_or("").trim();
        if group.is_empty() && number.is_empty() {
            continue;
        }
        ensure!(group.strip_suffix("@g.us").is_some_and(|digits|
            (8..=25).contains(&digits.len()) && digits.bytes().all(|b|b.is_ascii_digit())),
            "enter the authorized business WhatsApp group JID in Delivery access");
        ensure!(chat.is_empty() || chat == group, "this Rakazo installation uses one delivery stock group");
        chat = group;
        let phone = number.trim_start_matches('+').trim_end_matches("@s.whatsapp.net");
        let sender = format!("{phone}@s.whatsapp.net");
        ensure!(operators.contains(&sender), "Guha operators must also be registered in Booking parties");
        senders.insert(sender);
    }
    fs::write(root.join("delivery-access.json"), serde_json::to_vec(&json!({"chat":chat,"senders":senders}))?)?;
    Ok(())
}

fn row(event: &Value) -> Result<Vec<Value>> {
    let facts = &event["facts"];
    let changes = facts["changes"].as_array().context("invalid delivery facts")?;
    let mut kind = BTreeSet::new();
    let mut parties = BTreeSet::new();
    let mut metals = BTreeSet::new();
    let mut weight = Vec::new();
    let mut difference = Vec::new();
    let mut refs = BTreeSet::new();
    let mut bars = BTreeSet::new();
    for entry in changes {
        let record = &entry["record"];
        let allocation = &record["allocation"];
        kind.insert(field(entry,"change")?);
        parties.insert(field(allocation,"party")?);
        metals.insert(field(record,"metal")?);
        weight.push(field(allocation,"allocated_kg")?);
        difference.push(field(allocation,"variation_kg")?);
        for booking in allocation["bookings"].as_array().context("missing delivery bookings")? {
            refs.insert(field(booking,"reference")?);
            for bar in booking["bars"].as_array().context("missing delivery bars")? {
                bars.insert(field(bar,"id")?);
            }
        }
    }
    let joined = |values: BTreeSet<&str>| values.into_iter().collect::<Vec<_>>().join(", ");
    let changes_label = if facts["packing_list"] == true && kind.is_empty() {
        "packing list".to_owned()
    } else { joined(kind) };
    let digest = key(&serde_json::to_string(&json!({"facts":facts,"reply":event["reply"]}))?);
    Ok(vec![event["sequence"].clone(), event["source_id"].clone(),
        facts["reply_status"].clone(), json!(changes_label), json!(joined(parties)), json!(joined(metals)),
        json!(weight.join(", ")), json!(difference.join(", ")), json!(joined(refs)), json!(joined(bars)),
        json!(digest), event["stored_at"].clone()])
}

fn load_event(sequence: i64) -> Result<Value> {
    ensure!(sequence > 0, "invalid delivery event sequence");
    let result = pg(format!(
        "SELECT row_to_json(e) FROM (SELECT g.sequence,g.source_id,g.reply,g.facts,
          to_char(g.stored_at AT TIME ZONE 'UTC','YYYY-MM-DD HH24:MI:SS.US') AS stored_at
          FROM public.guha_events g JOIN public.toolaah_installation i USING(installation)
          WHERE i.edition='Rakazo' AND g.sequence={sequence}) e;"
    ))?;
    serde_json::from_str(&result).context("unknown Rakazo delivery event")
}

fn address(root: &Path) -> Result<(Value, String)> {
    let settings = config(&root.join("sheet-writer-settings.json"))?;
    ensure!(settings["production"] == true, "Guha production projection requires a live-mode Sheet configuration");
    let ids = sheet_ids(root)?;
    Ok((settings, field(&ids,"Rakazo")?.to_owned()))
}

fn matches_row(mut actual: Vec<Value>, expected: &[Value]) -> bool {
    for value in &mut actual {
        if value.is_null() {
            *value = json!("");
        }
    }
    same_cells(&actual, expected)
}

pub(super) fn sync(root: &Path, sequence: i64) -> Result<()> {
    let event = load_event(sequence)?;
    let expected = row(&event)?;
    let (settings, id) = address(root)?;
    let mut sheet = Connector::open(&settings)?;
    let metadata = sheet.call("get_spreadsheet_metadata", json!({"spreadsheet_id":id}))?;
    let tab = metadata["sheets"].as_array().and_then(|tabs|
        tabs.iter().find(|t|t["properties"]["title"] == TITLE && t["properties"]["sheetId"] == GRID))
        .context("Delivery activity tab is missing or has moved")?;
    let current_rows = tab["properties"]["gridProperties"]["rowCount"].as_i64().context("missing delivery grid size")?;
    let n = sequence + 1; // the first grid row is the header
    let range = format!("A{n}:L{n}");
    let current = if n <= current_rows { super::projection::read(&mut sheet,&id,TITLE,&range)? } else { Vec::new() };
    if !matches_row(current.clone(), &expected) {
        ensure!(current.is_empty(), "Delivery activity row {n} differs from PostgreSQL. Restore the managed row before retrying.");
        let mut requests = Vec::new();
        if n > current_rows {
            requests.push(json!({"appendDimension":{"sheetId":GRID,"dimension":"ROWS","length":n-current_rows}}));
        }
        requests.push(super::projection::update(GRID, n - 1, &expected));
        sheet.call("batch_update_spreadsheet", json!({"spreadsheet_id":id,"requests":requests}))?;
        let verified = super::projection::read(&mut sheet,&id,TITLE,&range)?;
        ensure!(matches_row(verified,&expected), "Delivery activity row {n} has not verified");
    }
    pg(format!("UPDATE public.guha_events SET sheet_verified_at=coalesce(sheet_verified_at,clock_timestamp()) WHERE sequence={sequence};"))?;
    println!("Guha delivery event {sequence} matches PostgreSQL and Delivery activity row {n}.");
    Ok(())
}

pub(super) fn verify(root: &Path) -> Result<()> {
    let status: Value = serde_json::from_str(&pg(
        "SELECT json_build_object('count',count(*), 'unverified',count(*) FILTER (WHERE sheet_verified_at IS NULL),
             'latest',max(sequence)) FROM public.guha_events g
             JOIN public.toolaah_installation i USING(installation) WHERE i.edition='Rakazo';".into()
    )?)?;
    ensure!(status["unverified"] == 0, "Guha has delivery events awaiting Sheet verification");
    if let Some(sequence) = status["latest"].as_i64() {
        let expected = row(&load_event(sequence)?)?;
        let (settings,id) = address(root)?;
        let mut sheet = Connector::open(&settings)?;
        let n = sequence + 1;
        let actual = super::projection::read(&mut sheet, &id, TITLE, &format!("A{n}:L{n}"))?;
        ensure!(matches_row(actual, &expected), "latest Guha row differs from PostgreSQL");
        println!("{} Guha delivery events verified. Latest Sheet row {n} matches PostgreSQL.",status["count"]);
    } else {
        println!("Guha database is ready. There are no production delivery events yet.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_readback_accepts_empty_cells_but_rejects_changed_facts() {
        let expected = vec![json!(1), json!(""), json!("verified")];
        assert!(matches_row(vec![json!(1), Value::Null, json!("verified")], &expected));
        assert!(!matches_row(vec![json!(1), json!("changed"), json!("verified")], &expected));
    }
}
