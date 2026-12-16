use super::*;

const RECOMMEND_AT: i64 = 70_000;

pub fn init(d: &Connection) -> R<()> {
    d.execute_batch(
        "create table if not exists ai_sessions(
        platform text primary key, target text not null default '',
        usage integer, requested integer not null default 0,
        applied integer not null default 0, attempts integer not null default 0,
        reason text not null default '');
        create table if not exists ai_cleanup_commands(source text primary key);
        create table if not exists ai_cleanup_notices(platform text primary key,source text not null);",
    )?;
    for name in PLATFORMS {
        d.execute(
            "insert or ignore into ai_sessions(platform) values(?)",
            [name],
        )?;
    }
    Ok(())
}

pub fn command(d: &mut Connection, source: &str, requested: &str, names: &[&str]) -> R<V> {
    let tx = d.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if requested != "status"
        && tx.execute(
            "insert or ignore into ai_cleanup_commands values(?)",
            [source],
        )? == 1
    {
        for name in names {
            if *name != "Rakazo" {
                tx.execute(
                    "update ai_sessions set requested=requested+1,reason='' where platform=?",
                    [name],
                )?;
            }
        }
    }
    let mut result = json!({});
    for name in names {
        let (usage, wanted, applied, reason, attempts): (Option<i64>, i64, i64, String, i64) = tx
            .query_row(
            "select usage,requested,applied,reason,attempts from ai_sessions where platform=?",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        result[*name] = json!({"status":if *name=="Rakazo" {"no safe rotation"} else if wanted>applied {"scheduled"} else if recommended(usage,attempts) {"cleanup recommended"} else {"ready"},"last_tokens":usage,"error":!reason.is_empty()});
    }
    tx.commit()?;
    Ok(result)
}

fn recommended(tokens: Option<i64>, attempts: i64) -> bool {
    tokens.is_some_and(|n| n >= RECOMMEND_AT) || attempts >= 20
}

pub fn prepare(d: &Connection, name: &str, owner_request_only: bool) -> R<String> {
    let (session, request, applied, previous): (String, i64, i64, String) = d.query_row(
        "select target,requested,applied,reason from ai_sessions where platform=?",
        [name],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    // Rotate only when the platform worker has finished the current turn.
    // A failed refresh leaves the existing session available.
    if !owner_request_only || name == "Rakazo" || request <= applied || !previous.is_empty() {
        return Ok(session);
    }
    match platform::rotate(name) {
        Ok(target) => {
            d.execute("update ai_sessions set target=?,usage=null,attempts=0,applied=?,reason='' where platform=?",
                params![target,request,name])?;
            d.execute("delete from ai_cleanup_notices where platform=?", [name])?;
            Ok(target)
        }
        Err(err) => {
            eprintln!("{name}: AI chat rotation failed: {err}");
            d.execute(
                "update ai_sessions set reason='rotation failed' where platform=?",
                [name],
            )?;
            Ok(session)
        }
    }
}

pub fn record(d: &Connection, name: &str, tokens: Option<i64>) -> R<()> {
    d.execute(
        "update ai_sessions set usage=coalesce(?,usage),attempts=attempts+1 where platform=?",
        params![tokens, name],
    )?;
    Ok(())
}

pub fn notice(d: &Connection, name: &str, source: &str) -> R<bool> {
    let (usage, attempts) = d.query_row(
        "select usage,attempts from ai_sessions where platform=?",
        [name],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if !recommended(usage, attempts) {
        return Ok(false);
    }
    d.execute(
        "insert or ignore into ai_cleanup_notices values(?,?)",
        params![name, source],
    )?;
    Ok(d.query_row(
        "select source=? from ai_cleanup_notices where platform=?",
        params![source, name],
        |r| r.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manual_requests_are_idempotent_and_threshold_only_notifies() -> R<()> {
        let mut d = Connection::open_in_memory()?;
        init(&d)?;
        let names = ["Orca", "Rakazo"];
        let answer = command(&mut d, "event-1", "request", &names)?;
        assert_eq!(answer["Orca"]["status"], "scheduled");
        assert_eq!(answer["Rakazo"]["status"], "no safe rotation");
        command(&mut d, "event-1", "request", &names)?;
        let requested: i64 = d.query_row(
            "select requested from ai_sessions where platform='Orca'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(requested, 1);
        record(&d, "Rakazo", Some(70_000))?;
        assert!(notice(&d, "Rakazo", "first")?);
        assert!(!notice(&d, "Rakazo", "second")?);
        assert_eq!(prepare(&d, "Rakazo", false)?, "");
        record(&d, "Orca", Some(101_000))?;
        assert!(notice(&d, "Orca", "first")?);
        assert_eq!(prepare(&d, "Orca", false)?, "");
        Ok(())
    }
}
