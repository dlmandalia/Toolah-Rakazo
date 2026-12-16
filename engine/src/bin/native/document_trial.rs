use super::*;

pub fn matching<'a>(job: &'a V, route: &str) -> Option<&'a V> {
    if !matches!(route, "booking" | "delivery") {
        return None;
    }
    let trial = &job["document_trial"][route];
    let expected = trial["evidence"].as_str()?;
    let pages = job["document"]["pages"].as_array()?;
    let actual = pages
        .iter()
        .map(|p| s(&p["text"]))
        .collect::<Vec<_>>()
        .join(" ");
    actual
        .split_whitespace()
        .eq(expected.split_whitespace())
        .then_some(trial)
}

pub fn verify_and_project(root: &Path, job: &V, name: &str, progress: &V) -> R<Option<String>> {
    let route = s(&progress["handoff_answer"]["route"]);
    let Some(trial) = matching(job, route) else {
        return Ok(None);
    };
    let reference = nonempty(&job["document_trial"]["booking"]["terms"]["reference"])?;
    let d = db(root)?;
    d.execute_batch("create table if not exists role_document_claims(reference text primary key,source text not null)")?;
    if route == "delivery" {
        let original: Option<String> = d.query_row(
            "select c.source from role_document_claims c join delivery d on json_extract(d.payload,'$.id')=c.source where c.reference=? and d.platform=? and d.pg=1 and json_extract(d.outcome,'$.status')='demo_booked'",
            params![reference,name],
            |row| row.get(0),
        ).optional()?;
        return Ok(Some(match original {
            Some(_) => format!(
                "Linked to test booking {reference} in PostgreSQL. Delivery review only. No dispatch was made."
            ),
            None => format!(
                "I could not verify test booking {reference} in PostgreSQL. Delivery is on hold."
            ),
        }));
    }
    let expected = &trial["terms"];
    let interpreted = &progress["handoff_answer"]["terms"];
    if !["reference", "party", "peti", "gst_inclusive_price"]
        .iter()
        .all(|key| expected[*key] == interpreted[*key] && !expected[*key].is_null())
    {
        return Ok(Some("The Booking agent's structured terms did not match the authorized test document. No entry was made.".into()));
    }
    let party = nonempty(&expected["party"])?;
    let peti = expected["peti"]
        .as_i64()
        .filter(|n| (1..=100).contains(n))
        .ok_or("invalid approved test quantity")?;
    let price = expected["gst_inclusive_price"]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or("invalid approved test price")?;
    let id = nonempty(&job["id"])?;
    d.execute(
        "insert or ignore into role_document_claims(reference,source) values(?,?)",
        params![reference, id],
    )?;
    let original: String = d.query_row(
        "select source from role_document_claims where reference=?",
        [reference],
        |r| r.get(0),
    )?;
    let text =
        format!("{reference}: {party}, {peti} peti silver sale at {price} INR/kg, GST included.");
    let event = json!({"id":original,"chat":"demo-booking","text":text,"booking_date":job["booking_date"],"document_reference":reference});
    let result = json!({
        "status":"demo_booked","customer_reply":text,"kind":"GST_DIRECT","party":party,
        "peti":peti,"fixed_peti":0,"pending_peti":0,"gst_inclusive_price":price,"document_reference":reference
    });
    let started = progress["started_ms"]
        .as_i64()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(now);
    let finished = now();
    if !project(
        root,
        &d,
        Delivery {
            run: "authorized-captionless-pdf",
            name,
            event: &event,
            result: &result,
            started: &started,
            finished: &finished,
            receipt: nonempty(&progress["handoff_receipt"])?,
        },
    )? {
        return Ok(None);
    }
    Ok(Some(format!(
        "{text}\nVerified in PostgreSQL and the trial Sheet."
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn attachment_requires_exact_locally_authorized_evidence() {
        let mut job = json!({"document_trial":{"booking":{"evidence":"Ref: TEST Party: SAMPLE"}},
            "document":{"pages":[{"text":"Ref: TEST\nParty: SAMPLE"}]}});
        assert!(matching(&job, "booking").is_some());
        assert!(matching(&job, "delivery").is_none());
        job["document"]["pages"][0]["text"] = json!("Ref: TEST\nParty: OTHER");
        assert!(matching(&job, "booking").is_none());
    }
}
