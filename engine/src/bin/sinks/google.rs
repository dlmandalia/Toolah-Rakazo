use super::*;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::blocking::{Client, Response};
use serde::Serialize;

pub fn sheet_id(value: &str) -> Result<&str> {
    let id = value
        .strip_prefix("https://docs.google.com/spreadsheets/d/")
        .map(|s| s.split(['/', '?', '#']).next().unwrap_or(""))
        .unwrap_or(value);
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
        "invalid spreadsheet ID"
    );
    Ok(id)
}
fn response(r: Response) -> Result<Value> {
    ensure!(
        r.status().is_success(),
        "Google returned HTTP {}",
        r.status()
    );
    Ok(r.json()?)
}
#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: i64,
    exp: i64,
}
pub fn write(creds: &Path, id: &str, row: i64, data: &Value) -> Result<()> {
    let client = Client::builder().timeout(Duration::from_secs(30)).build()?;
    let account = config(creds)?;
    let url = "https://oauth2.googleapis.com/token";
    let iat = timestamp() / 1000;
    let claims = Claims {
        iss: field(&account, "client_email")?,
        scope: "https://www.googleapis.com/auth/spreadsheets",
        aud: url,
        iat,
        exp: iat + 3600,
    };
    let assertion = encode(
        &Header::new(Algorithm::RS256),
        &claims,
        &EncodingKey::from_rsa_pem(field(&account, "private_key")?.as_bytes())?,
    )?;
    let auth = response(
        client
            .post(url)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", &assertion),
            ])
            .send()?,
    )?;
    let token = field(&auth, "access_token")?;
    let base = format!(
        "https://sheets.googleapis.com/v4/spreadsheets/{}",
        sheet_id(id)?
    );
    let get = |url: String| response(client.get(url).bearer_auth(token).send()?);
    let post = |url: String, body: Value| {
        response(client.post(url).bearer_auth(token).json(&body).send()?)
    };
    let book = get(format!("{base}?fields=sheets(properties)"))?;
    let title = "Bullion Trial";
    let props = match book["sheets"]
        .as_array()
        .and_then(|a| a.iter().find(|s| s["properties"]["title"] == title))
    {
        Some(s) => s["properties"].clone(),
        None => post(
            format!("{base}:batchUpdate"),
            json!({"requests":[{"addSheet":{"properties":{"title":title}}}]}),
        )?["replies"][0]["addSheet"]["properties"]
            .clone(),
    };
    let rows = props["gridProperties"]["rowCount"]
        .as_i64()
        .context("missing worksheet size")?;
    if row > rows {
        post(
            format!("{base}:batchUpdate"),
            json!({"requests":[{"appendDimension":{"sheetId":props["sheetId"],"dimension":"ROWS","length":row-rows}}]}),
        )?;
    }
    let read = |range: &str| -> Result<Vec<Value>> {
        let v = get(format!(
            "{base}/values/%27Bullion%20Trial%27!{range}?valueRenderOption=UNFORMATTED_VALUE"
        ))?;
        Ok(v["values"][0].as_array().cloned().unwrap_or_default())
    };
    let header = json!([
        "Event key",
        "Message ID",
        "Platform",
        "Message",
        "Status",
        "Party",
        "Metal",
        "Peti",
        "Signed premium",
        "Reason",
        "Engine start UTC",
        "Engine finish UTC",
        "Full result"
    ]);
    let existing = read("A1:M1")?;
    ensure!(
        existing.is_empty() || json!(existing) == header,
        "trial tab already has different headers"
    );
    let range = format!("A{row}:M{row}");
    let current = read(&range)?;
    ensure!(
        current.is_empty() || current[0] == data["event_key"],
        "trial row already occupied"
    );
    let o = &data["outcome"];
    let values = [
        &data["event_key"],
        &data["source_id"],
        &data["platform"],
        &data["message"]["text"],
        &o["status"],
        &o["party"],
        &o["metal"],
        &o["peti"],
        &o["signed_premium"],
        &o["reason"],
        &data["engine_started_at"],
        &data["engine_finished_at"],
    ]
    .into_iter()
    .map(|v| if v.is_null() { json!("") } else { v.clone() })
    .chain([json!(o.to_string())])
    .collect::<Vec<_>>();
    let mut records = vec![json!({"range":format!("'Bullion Trial'!A{row}"),"values":[values]})];
    if existing.is_empty() {
        records.push(json!({"range":"'Bullion Trial'!A1","values":[header]}));
    }
    post(
        format!("{base}/values:batchUpdate"),
        json!({"valueInputOption":"RAW","data":records}),
    )?;
    ensure!(
        same_cells(&read(&range)?, &values) && json!(read("A1:M1")?) == header,
        "trial receipt readback mismatch"
    );
    Ok(())
}
