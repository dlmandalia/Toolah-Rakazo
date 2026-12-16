use super::*;

fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch("pragma journal_mode=wal;
        create table if not exists replies(chat text,sender text,id text,body text,stage text default 'received',decision text default '',ack_id text,reaction_id text,reply_id text,due integer default 0,primary key(chat,sender,id));
        create table if not exists recent_turns(chat text,id text,sender text,at integer,text text,trusted integer,primary key(chat,id,sender));
        create table if not exists queue_reactions(chat text,sender text,id text,shown text not null default '',retry_at integer not null default 0,primary key(chat,sender,id));
        create index if not exists replies_by_chat on replies(chat);
        create table if not exists clarification_reactions(chat text,sender text,id text,platform text,resolved integer not null default 0,primary key(chat,sender,id,platform));
        create table if not exists reply_sources(chat text,sender text,outgoing text,source text, primary key(chat,sender,outgoing));")?;
    Ok(())
}
fn remember(db: &mut Connection, v: &Value) -> Result<Value> {
    let chat = string(v, "chat")?;
    let id = string(v, "id")?;
    let sender = string(v, "sender")?;
    let at = v["at"].as_i64().ok_or("Missing timestamp")?;
    let raw = string(v, "text")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "insert or ignore into recent_turns(chat,id,sender,at,text,trusted) values(?,?,?,?,?,?)",
        params![
            chat,
            id,
            sender,
            at,
            if raw.len() <= 8192 { raw } else { "" },
            v["trusted"] == true
        ],
    )?;
    let history=tx.prepare("select text,sender,chat,at,trusted from (select rowid as seq,* from recent_turns where chat=? and rowid<(select rowid from recent_turns where chat=? and id=? and sender=?) order by rowid desc limit 4) as ordered order by seq")?
        .query_map(params![chat,chat,id,sender],|r|Ok(json!({"text":r.get::<_,String>(0)?,"sender":r.get::<_,String>(1)?,"thread":r.get::<_,String>(2)?,"at":r.get::<_,i64>(3)?,"trusted_reply":r.get::<_,bool>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    tx.execute("delete from recent_turns where chat=? and rowid not in(select rowid from recent_turns where chat=? order by rowid desc limit 5)",params![chat,chat])?;
    tx.commit()?;
    let trimmed = raw.trim();
    let attach = (!trimmed.is_empty()
        && trimmed.bytes().all(|b| b.is_ascii_digit())
        && trimmed.parse::<u16>().is_ok())
        || raw.to_lowercase().contains("so total");
    Ok(json!({"thread":chat,"at":at,"history":history,"attach":attach}))
}
fn trial_folder(root: &Path, e: &Value) -> Result<PathBuf> {
    Ok(root
        .parent()
        .ok_or("Missing runtime parent")?
        .join("training/sequential")
        .join(hash(string(e, "id")?)))
}
const PLATFORMS: [&str; 3] = ["Orca", "OpenBot", "Rakazo"];
fn platform_reply_id(reply_id: &str, name: &str) -> String {
    hash(&format!("{reply_id}{name}"))[..24].to_uppercase()
}
fn resolve_quote(db: &Connection, chat: &str, sender: &str, id: &str) -> Result<String> {
    let source: Option<String> = db.query_row(
        "select source from reply_sources where chat=? and sender=? and outgoing=? union all select id from replies where chat=? and sender=? and reply_id=? limit 1",
        params![chat,sender,id,chat,sender,id], |r| r.get(0)).optional()?;
    if let Some(source) = source {
        return Ok(source);
    }
    // Trial replies issued before reply_sources existed still have their
    // deterministic platform IDs and original reply seeds in the outbox.
    if id.len() == 24
        && id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
    {
        let mut stmt = db.prepare(
            "select id,reply_id from replies where chat=? and sender=? and decision='trial'",
        )?;
        let mut rows = stmt.query(params![chat, sender])?;
        while let Some(row) = rows.next()? {
            let seed: String = row.get(1)?;
            if PLATFORMS.iter().any(|p| platform_reply_id(&seed, p) == id) {
                return Ok(row.get(0)?);
            }
        }
    }
    Ok(id.to_owned())
}
fn trial_action(root: &Path, job: &Value, action: &mut Value) -> Result<()> {
    let folder = trial_folder(root, &job["body"])?;
    let mut waiting = false;
    for name in PLATFORMS {
        if folder.join(format!("{name}.withdrawn")).try_exists()?
            || folder.join(format!("{name}.sent")).try_exists()?
        {
            continue;
        }
        let ready = folder.join(format!("{name}.ready"));
        if !ready.try_exists()? {
            waiting = true;
            continue;
        }
        let text: String = serde_json::from_str(&fs::read_to_string(ready)?)?;
        let reply_id = string(job, "reply_id")?;
        *action = json!({"kind":"reply","message_id":platform_reply_id(reply_id,name),"text":text,"platform":name});
        return Ok(());
    }
    *action = json!({"kind":if waiting{"waiting"}else{"finished"}});
    Ok(())
}
const COUNTDOWN: [&str; 11] = [
    "⚙️", "1️⃣", "2️⃣", "3️⃣", "4️⃣", "5️⃣", "6️⃣", "7️⃣", "8️⃣", "9️⃣", "🔟",
];

fn queue_mark(db: &Connection, chat: &str, sender: &str) -> Result<Option<Value>> {
    let sql = "select chat,sender,id,body,ack_id,wanted,shown from (
        select r.chat,r.sender,r.id,r.body,r.ack_id,q.shown,q.retry_at,
        row_number() over(partition by r.chat order by r.rowid)-1 as wanted,r.rowid as seq
        from replies r join queue_reactions q using(chat,sender,id)
        where r.stage!='done' and not (r.stage='reply' and r.decision='modifier')
        and (?1='' or r.chat=?1)
    ) where (?2='' or sender=?2) and retry_at<=?3 order by seq";
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query(params![chat, sender, millis() / 1000])?;
    while let Some(row) = rows.next()? {
        let ahead: usize = row.get(5)?;
        let emoji = COUNTDOWN.get(ahead).copied().unwrap_or("⏳");
        // Compare by the value actually acknowledged by WhatsApp.
        let (chat, sender, id, body, seed, shown): (
            String,
            String,
            String,
            String,
            String,
            String,
        ) = (
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(6)?,
        );
        if shown != emoji {
            return Ok(Some(json!({"chat":chat,"sender":sender,"id":id,
                "body":serde_json::from_str::<Value>(&body)?,
                "stage":"queue-mark","decision":emoji,
                "action":{"kind":"reaction","text":emoji,"message_id":platform_reply_id(&seed,emoji)}})));
        }
    }
    Ok(None)
}

fn final_reaction(root: &Path, job: &Value) -> Result<&'static str> {
    let folder = trial_folder(root, &job["body"])?;
    let mut states = Vec::new();
    for name in PLATFORMS {
        if folder.join(format!("{name}.withdrawn")).try_exists()? {
            continue;
        }
        let status = fs::read_to_string(folder.join(format!("{name}.status"))).unwrap_or_default();
        states.push(status);
    }
    Ok(if states.iter().any(|s| s == "clarification") {
        "❓"
    } else if !states.is_empty()
        && states.iter().all(|s| {
            matches!(
                s.as_str(),
                "demo_booked"
                    | "demo_fixed"
                    | "trial_void"
                    | "trial_modify"
                    | "delivery_verified"
                    | "purchase_booked"
                    | "purchase_fixed"
                    | "gold_booked"
                    | "gold_fixed"
                    | "premium_completed"
                    | "mcx_open"
                    | "balance"
                    | "book_report"
                    | "specialist_reply"
                    | "held"
            )
        })
    {
        "✅"
    } else {
        "⚠️"
    })
}

fn record_resolutions(
    root: &Path,
    db: &Connection,
    chat: &str,
    sender: &str,
    body: &Value,
) -> Result<()> {
    let folder = trial_folder(root, body)?;
    let prefix = format!("wa-{chat}-");
    for platform in PLATFORMS {
        let Ok(source) = fs::read_to_string(folder.join(format!("{platform}.resolved"))) else {
            continue;
        };
        let Some(id) = source.strip_prefix(&prefix) else {
            continue;
        };
        let original: Option<String> = db
            .query_row(
                "select r.body from replies r join queue_reactions q using(chat,sender,id)
             where r.chat=?1 and r.sender=?2 and r.id=?3 and r.stage='done' and q.shown='❓'",
                params![chat, sender, id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(original) = original else { continue };
        let question = trial_folder(root, &serde_json::from_str(&original)?)?;
        for participant in PLATFORMS {
            if fs::read_to_string(question.join(format!("{participant}.status")))
                .is_ok_and(|value| value == "clarification")
            {
                db.execute(
                    "insert into clarification_reactions values(?1,?2,?3,?4,?5)
                     on conflict(chat,sender,id,platform) do update set resolved=max(resolved,excluded.resolved)",
                    params![chat,sender,id,participant,participant == platform],
                )?;
            }
        }
    }
    Ok(())
}

fn resolved_mark(db: &Connection, chat: &str, sender: &str) -> Result<Option<Value>> {
    Ok(db.query_row(
        "select r.chat,r.sender,r.id,r.body,r.reaction_id from replies r
         join queue_reactions q using(chat,sender,id)
         join clarification_reactions c using(chat,sender,id)
         where q.shown='❓' and q.retry_at<=?3 and (?1='' or r.chat=?1) and (?2='' or r.sender=?2)
         group by r.chat,r.sender,r.id having min(c.resolved)=1 order by r.rowid limit 1",
        params![chat,sender,millis()/1000],
        |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?)),
    ).optional()?.map(|(chat,sender,id,body,seed)| -> Result<Value> {
        Ok(json!({"chat":chat,"sender":sender,"id":id,"body":serde_json::from_str::<Value>(&body)?,
            "stage":"queue-resolved","decision":"👍",
            "action":{"kind":"reaction","text":"👍","message_id":platform_reply_id(&seed,"👍")}}))
    }).transpose()?)
}

fn has_footer(text: &str) -> bool {
    text.lines()
        .zip(text.lines().skip(1))
        .any(|(time, tokens)| time.starts_with("⏱️ ") && tokens.starts_with("🧮 "))
}

fn next(root: &Path, db: &Connection, v: &Value) -> Result<Value> {
    let chat = string(v, "chat")?;
    let sender = string(v, "sender")?;
    let lane = v["delivery_lane"].as_str().unwrap_or("");
    if lane != "process" {
        if let Some(mark) = queue_mark(db, chat, sender)? {
            return Ok(mark);
        }
        if let Some(mark) = resolved_mark(db, chat, sender)? {
            return Ok(mark);
        }
    }
    let row:Option<Value>=db.query_row("select chat,sender,id,body,stage,decision,ack_id,reaction_id,reply_id,exists(select 1 from queue_reactions q where q.chat=r.chat and q.sender=r.sender and q.id=r.id)
      from replies r where (?1='' or chat=?1) and (?2='' or sender=?2) and stage!='done' and due<=?3
        and case ?4
            when 'process' then coalesce(json_extract(r.body,'$.guha_delivery'),0)=1 and r.stage in ('received','process')
            when 'send' then not (coalesce(json_extract(r.body,'$.guha_delivery'),0)=1 and r.stage in ('received','process'))
            else 1 end
        and (not exists(select 1 from queue_reactions q where q.chat=r.chat and q.sender=r.sender and q.id=r.id)
          or not exists(select 1 from replies older join queue_reactions q using(chat,sender,id)
            where older.chat=r.chat and older.stage!='done' and older.rowid<r.rowid
            and not (older.stage='reply' and older.decision='modifier')
            and (?4!='process' or older.stage in ('received','process'))))
      order by rowid limit 1",params![chat,sender,millis()/1000,lane],|r|Ok(json!({"chat":r.get::<_,String>(0)?,"sender":r.get::<_,String>(1)?,"id":r.get::<_,String>(2)?,"body":r.get::<_,String>(3)?,"stage":r.get::<_,String>(4)?,"decision":r.get::<_,String>(5)?,"ack_id":r.get::<_,String>(6)?,"reaction_id":r.get::<_,String>(7)?,"reply_id":r.get::<_,String>(8)?,"countdown":r.get::<_,bool>(9)?}))).optional()?;
    let Some(mut job) = row else {
        return Ok(Value::Null);
    };
    job["body"] = serde_json::from_str(string(&job, "body")?)?;
    let stage = string(&job, "stage")?;
    let decision = string(&job, "decision")?;
    let modifier = decision == "modifier";
    let mut action = match stage {
        "received" if job["countdown"] == true || lane == "process" => json!({"kind":"process"}),
        "received" => json!({"kind":"ack","text":"👀","message_id":job["ack_id"]}),
        "process" => json!({"kind":"process"}),
        "reaction" => {
            json!({"kind":"reaction","text":match decision{"booked"|"fixed"=>"✅","review"=>"❓",_=>""},"message_id":job["reaction_id"]})
        }
        "reply" => {
            json!({"kind":"reply","text":match decision{"fixed"=>"MCX fixing recorded against the original test booking. All three engines agree.","booked"=>"Test booking recorded. All three booking engines agree.",_=>decision.strip_prefix("say:").unwrap_or("Please review this test booking.")},"message_id":job["reply_id"]})
        }
        _ => return Err("Unknown reply stage".into()),
    };
    if stage == "reply" && matches!(decision, "trial" | "modifier") {
        trial_action(root, &job, &mut action)?;
        if action["kind"] == "finished" && job["countdown"] == true {
            let emoji = final_reaction(root, &job)?;
            job["stage"] = json!("queue-final");
            job["decision"] = json!(emoji);
            action = json!({"kind":"reaction","text":emoji,"message_id":platform_reply_id(string(&job,"reaction_id")?,emoji)});
        }
        if action["kind"] == "waiting" {
            db.execute(
                "update replies set due=? where chat=? and sender=? and id=?",
                params![
                    millis() / 1000 + 1,
                    string(&job, "chat")?,
                    string(&job, "sender")?,
                    string(&job, "id")?
                ],
            )?;
        }
    }
    if action["kind"] == "reply" {
        let body = string(&action, "text")?;
        if !has_footer(body) {
            let footer = telemetry::footer(
                job["body"]["_queued_at_ms"].as_i64(),
                None,
                Some(millis() as i64),
                (job["body"]["guha_delivery"] == true || modifier).then_some(0),
            );
            action["text"] = json!(format!("{body}{footer}"));
        }
        db.execute(
            "insert or ignore into reply_sources(chat,sender,outgoing,source) values(?,?,?,?)",
            params![
                string(&job, "chat")?,
                string(&job, "sender")?,
                string(&action, "message_id")?,
                string(&job, "id")?
            ],
        )?;
    }
    job["action"] = action;
    Ok(job)
}
fn complete(root: &Path, db: &Connection, v: &Value) -> Result<()> {
    let chat = string(v, "chat")?;
    let sender = string(v, "sender")?;
    let id = string(v, "id")?;
    let stage = string(v, "stage")?;
    let decision = string(v, "decision")?;
    let retry = || {
        db.execute(
            "update replies set due=? where chat=? and sender=? and id=? and stage=?",
            params![millis() / 1000 + 30, chat, sender, id, stage],
        )
    };
    if stage == "queue-mark" {
        if v["failed"] == true {
            db.execute(
                "update queue_reactions set retry_at=? where chat=? and sender=? and id=?",
                params![millis() / 1000 + 3, chat, sender, id],
            )?;
        } else {
            db.execute(
                "update queue_reactions set shown=?,retry_at=0 where chat=? and sender=? and id=?",
                params![decision, chat, sender, id],
            )?;
        }
        return Ok(());
    }
    if stage == "queue-resolved" {
        if v["failed"] == true {
            db.execute("update queue_reactions set retry_at=?4 where chat=?1 and sender=?2 and id=?3 and shown='❓'",params![chat,sender,id,millis()/1000+3])?;
        } else {
            db.execute("update queue_reactions set shown='👍',retry_at=0 where chat=?1 and sender=?2 and id=?3 and shown='❓'",params![chat,sender,id])?;
        }
        return Ok(());
    }
    if stage == "queue-final" {
        if v["failed"] == true {
            db.execute(
                "update replies set due=? where chat=? and sender=? and id=? and stage='reply'",
                params![millis() / 1000 + 3, chat, sender, id],
            )?;
        } else {
            let tx = db.unchecked_transaction()?;
            let finished = tx.execute("update replies set stage='done',due=0 where chat=? and sender=? and id=? and stage='reply'",params![chat,sender,id])?;
            if finished == 1 {
                tx.execute(
                    "update queue_reactions set shown=?,retry_at=0 where chat=? and sender=? and id=?",
                    params![decision,chat,sender,id],
                )?;
                let body: String = tx.query_row(
                    "select body from replies where chat=? and sender=? and id=?",
                    params![chat, sender, id],
                    |r| r.get(0),
                )?;
                record_resolutions(root, &tx, chat, sender, &serde_json::from_str(&body)?)?;
            }
            tx.commit()?;
        }
        return Ok(());
    }
    if v["failed"] == true {
        retry()?;
        return Ok(());
    }
    let next = match stage {
        "received" if decision.is_empty() => "process",
        "received" | "process" => match decision {
            "trial" | "modifier" => "reply",
            "booked" | "fixed" | "review" | "ignored" => "reaction",
            s if s.starts_with("say:") => "reply",
            _ => {
                retry()?;
                return Err("Awaiting platform receipts".into());
            }
        },
        "reaction" if decision != "ignored" => "reply",
        "reply" if matches!(decision, "trial" | "modifier") => {
            if let Some(platform) = v["platform"].as_str() {
                if !PLATFORMS.contains(&platform) {
                    return Err("Unknown trial platform".into());
                }
                let body: String = db.query_row(
                    "select body from replies where chat=? and sender=? and id=?",
                    params![chat, sender, id],
                    |r| r.get(0),
                )?;
                let folder = trial_folder(root, &serde_json::from_str(&body)?)?;
                fs::write(
                    folder.join(format!("{platform}.sent")),
                    millis().to_string(),
                )?;
                "reply"
            } else {
                "done"
            }
        }
        "reply" | "reaction" => "done",
        _ => return Err("Unknown reply stage".into()),
    };
    db.execute("update replies set stage=?,decision=?,due=0 where chat=? and sender=? and id=? and stage=?",params![next,decision,chat,sender,id,stage])?;
    Ok(())
}
pub fn run(root: &Path, path: &str, action: &str) -> Result<Value> {
    let mut db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    if action == "init" {
        initialize(&db)?;
        return Ok(Value::Null);
    }
    // An already-connected WhatsApp adapter can outlive a router upgrade.
    if !db.table_exists(None, "clarification_reactions")? {
        initialize(&db)?;
    }
    let v: Value = serde_json::from_reader(std::io::stdin())?;
    match action {
        "enqueue" => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let chat = string(&v, "chat")?;
            let mut body = v["body"].clone();
            body["_queued_at_ms"] = json!(millis());
            let added = tx.execute("insert or ignore into replies(chat,sender,id,body,ack_id,reaction_id,reply_id) values(?,?,?,?,?,?,?)",
                params![string(&v,"chat")?,string(&v,"sender")?,string(&v,"id")?,body.to_string(),string(&v,"ack_id")?,string(&v,"reaction_id")?,string(&v,"reply_id")?])?;
            if added == 1
                && (config(root, "native-broadcast.json").is_ok_and(|cfg| cfg["production"] == true)
                    || body["guha_delivery"] == true
                    || (config(root, "conversation-test-group.json")?.as_str() == Some(chat)
                        && config(root, "native-broadcast.json")
                            .is_ok_and(|cfg| cfg["mode"] == "independent")))
            {
                tx.execute(
                    "insert into queue_reactions(chat,sender,id) values(?,?,?)",
                    params![chat, string(&v, "sender")?, string(&v, "id")?],
                )?;
            }
            tx.commit()?;
            Ok(Value::Null)
        }
        "resolve-quote" => {
            let chat = string(&v, "chat")?;
            let sender = string(&v, "sender")?;
            let id = string(&v, "id")?;
            Ok(json!(resolve_quote(&db, chat, sender, id)?))
        }
        "remember" => remember(&mut db, &v),
        "next" => next(root, &db, &v),
        "complete" => {
            complete(root, &db, &v)?;
            Ok(Value::Null)
        }
        _ => Err("Unknown queue operation".into()),
    }
}

#[cfg(test)]
mod quote_tests {
    use super::*;
    #[test]
    fn pending_modifier_does_not_block_next_message() -> Result<()> {
        let db = Connection::open_in_memory()?;
        initialize(&db)?;
        db.execute(
            "insert into replies(chat,sender,id,body,stage,decision,ack_id,reaction_id,reply_id,due)
             values('group','owner','approval','{}','reply','modifier','a','m','r',?)",
            [millis() / 1000 + 60],
        )?;
        db.execute(
            "insert into replies(chat,sender,id,body,ack_id,reaction_id,reply_id)
             values('group','owner','next','{}','a2','m2','r2')",
            [],
        )?;
        db.execute(
            "insert into queue_reactions(chat,sender,id,shown)
             values('group','owner','approval','⚙️'),('group','owner','next','⚙️')",
            [],
        )?;
        let result = next(Path::new("runtime"), &db, &json!({"chat":"group","sender":"owner"}))?;
        assert_eq!(result["id"], "next");
        assert_eq!(result["action"]["kind"], "process");
        Ok(())
    }
    #[test]
    fn delivery_processing_runs_ahead_of_slow_sends_in_order() -> Result<()> {
        let db = Connection::open_in_memory()?;
        initialize(&db)?;
        let dir =
            std::env::temp_dir().join(format!("guha-lanes-{}-{}", std::process::id(), millis()));
        let root = dir.join("runtime");
        for (id, shown) in [("d1", "⚙️"), ("d2", "1️⃣")] {
            let body = json!({"id":id,"guha_delivery":true});
            db.execute(
                "insert into replies(chat,sender,id,body,ack_id,reaction_id,reply_id)
                values('delivery','owner',?1,?2,?1,?1,?1)",
                params![id, body.to_string()],
            )?;
            db.execute(
                "insert into queue_reactions values('delivery','owner',?,?,0)",
                params![id, shown],
            )?;
        }
        let processor = json!({"chat":"delivery","sender":"owner","delivery_lane":"process"});
        let sender = json!({"chat":"delivery","sender":"owner","delivery_lane":"send"});
        let result = (|| -> Result<()> {
            assert!(next(&root, &db, &sender)?.is_null());
            for id in ["d1", "d2"] {
                let mut job = next(&root, &db, &processor)?;
                assert_eq!(job["id"], id);
                assert_eq!(job["action"]["kind"], "process");
                job["decision"] = json!("trial");
                complete(&root, &db, &job)?;
                let folder = trial_folder(&root, &job["body"])?;
                fs::create_dir_all(&folder)?;
                fs::write(folder.join("Orca.ready"), json!(id).to_string())?;
            }
            assert!(next(&root, &db, &processor)?.is_null());
            let reply = next(&root, &db, &sender)?;
            assert_eq!(reply["id"], "d1");
            assert_eq!(reply["action"]["platform"], "Orca");
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }
    #[test]
    fn question_reaction_changes_only_after_all_asking_platforms_resolve_it() -> Result<()> {
        let db = Connection::open_in_memory()?;
        initialize(&db)?;
        let dir =
            std::env::temp_dir().join(format!("clarification-{}-{}", std::process::id(), millis()));
        let root = dir.join("runtime");
        let question = json!({"id":"wa-test-question"});
        let answer = json!({"id":"wa-test-answer"});
        let question_folder = trial_folder(&root, &question)?;
        let answer_folder = trial_folder(&root, &answer)?;
        fs::create_dir_all(&question_folder)?;
        fs::create_dir_all(&answer_folder)?;
        let result = (|| -> Result<()> {
            db.execute("insert into replies(chat,sender,id,body,stage,reaction_id) values('test','owner','question',?,'done','seed')",[question.to_string()])?;
            db.execute(
                "insert into queue_reactions values('test','owner','question','❓',0)",
                [],
            )?;
            for p in ["Orca", "OpenBot"] {
                fs::write(question_folder.join(format!("{p}.status")), "clarification")?;
            }
            fs::write(answer_folder.join("Orca.resolved"), "wa-test-question")?;
            record_resolutions(&root, &db, "test", "owner", &answer)?;
            assert!(resolved_mark(&db, "test", "owner")?.is_none());
            fs::write(answer_folder.join("OpenBot.resolved"), "wa-test-question")?;
            record_resolutions(&root, &db, "test", "other", &answer)?;
            assert!(resolved_mark(&db, "test", "owner")?.is_none());
            record_resolutions(&root, &db, "test", "owner", &answer)?;
            let mark = resolved_mark(&db, "test", "owner")?.unwrap();
            assert_eq!(mark["id"], "question");
            assert_eq!(mark["action"]["text"], "👍");
            complete(&root, &db, &mark)?;
            assert!(resolved_mark(&db, "test", "owner")?.is_none());
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn delivery_uses_per_chat_countdown_and_waits_for_all_attachments() -> Result<()> {
        let db = Connection::open_in_memory()?;
        initialize(&db)?;
        let dir =
            std::env::temp_dir().join(format!("guha-queue-{}-{}", std::process::id(), millis()));
        let root = dir.join("runtime");
        let booking = json!({"chat":"booking","sender":"owner"});
        let delivery = json!({"chat":"delivery","sender":"owner"});
        for (chat, id, stage) in [
            ("booking", "b1", "received"),
            ("delivery", "d1", "reply"),
            ("delivery", "d2", "received"),
        ] {
            let body = json!({"id":id,"guha_delivery":chat=="delivery"});
            db.execute("insert into replies(chat,sender,id,body,stage,decision,ack_id,reaction_id,reply_id)
                        values(?,'owner',?,?,?,'trial',?,?,?)",
                       params![chat,id,body.to_string(),stage,id,id,id])?;
            db.execute(
                "insert into queue_reactions(chat,sender,id) values(?,'owner',?)",
                params![chat, id],
            )?;
        }
        let pending = (|| -> Result<()> {
            for (scope, emoji) in [(&booking, "⚙️"), (&delivery, "⚙️"), (&delivery, "1️⃣")]
            {
                let mark = next(&root, &db, scope)?;
                assert_eq!(mark["action"]["text"], emoji);
                complete(&root, &db, &mark)?;
            }
            let folder = trial_folder(&root, &json!({"id":"d1"}))?;
            fs::create_dir_all(&folder)?;
            for p in PLATFORMS {
                fs::write(folder.join(format!("{p}.status")), "delivery_verified")?;
                fs::write(
                    folder.join(format!("{p}.ready")),
                    json!(format!("guha-xlsx:{p}")).to_string(),
                )?;
            }
            for p in PLATFORMS {
                let send = next(&root, &db, &delivery)?;
                assert_eq!(send["id"], "d1");
                assert_eq!(send["action"]["kind"], "reply");
                assert_eq!(send["action"]["platform"], p);
                let mut result = send;
                result["platform"] = json!(p);
                complete(&root, &db, &result)?;
            }
            let final_mark = next(&root, &db, &delivery)?;
            assert_eq!(final_mark["stage"], "queue-final");
            assert_eq!(final_mark["decision"], "✅");
            complete(&root, &db, &final_mark)?;
            let shown: String = db.query_row(
                "select shown from queue_reactions where chat='delivery' and id='d1'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(shown, "✅");
            let next_mark = next(&root, &db, &delivery)?;
            assert_eq!(next_mark["id"], "d2");
            assert_eq!(next_mark["decision"], "⚙️");
            fs::write(folder.join("Orca.status"), "clarification")?;
            assert_eq!(final_reaction(&root, &json!({"body":{"id":"d1"}}))?, "❓");
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        pending
    }
    #[test]
    fn burst_counts_down_and_dispatches_only_the_head() -> Result<()> {
        let db = Connection::open_in_memory()?;
        initialize(&db)?;
        let root = Path::new("runtime");
        let scope = json!({"chat":"test","sender":"user"});
        for i in 1..=10 {
            let id = i.to_string();
            db.execute(
                "insert into replies(chat,sender,id,body,ack_id,reaction_id,reply_id) values('test','user',?1,'{}',?1,?1,?1)",
                [&id],
            )?;
            db.execute(
                "insert into queue_reactions(chat,sender,id) values('test','user',?)",
                [&id],
            )?;
        }
        for (finished, eighth, ninth) in [(0, "8️⃣", "9️⃣"), (1, "7️⃣", "8️⃣"), (2, "6️⃣", "7️⃣")]
        {
            let mut tail = Vec::new();
            while let Some(mark) = queue_mark(&db, "test", "user")? {
                if ["9", "10"].contains(&string(&mark, "id")?) {
                    tail.push(mark["decision"].as_str().unwrap().to_owned());
                }
                complete(root, &db, &mark)?;
            }
            assert_eq!(tail, [eighth, ninth]);
            let head = next(root, &db, &scope)?;
            assert_eq!(head["id"], (finished + 1).to_string());
            assert_eq!(head["action"]["kind"], "process");
            db.execute(
                "update replies set due=? where id=? and chat='test'",
                params![millis() / 1000 + 30, (finished + 1).to_string()],
            )?;
            assert!(
                next(root, &db, &scope)?.is_null(),
                "a waiting head must block later dispatch"
            );
            db.execute(
                "update replies set stage='done' where id=? and chat='test'",
                [(finished + 1).to_string()],
            )?;
        }
        Ok(())
    }
    #[test]
    fn quote_uses_original_message_only_within_its_chat_and_sender() -> Result<()> {
        let db = Connection::open_in_memory()?;
        initialize(&db)?;
        db.execute("insert into replies(chat,sender,id,reply_id,decision) values('group','sender','original','seed','trial')",[])?;
        db.execute(
            "insert into reply_sources values('group','sender','sent','original')",
            [],
        )?;
        let legacy = platform_reply_id("seed", "Orca");
        for quote in ["seed", "sent", &legacy] {
            assert_eq!(resolve_quote(&db, "group", "sender", quote)?, "original");
            assert_eq!(resolve_quote(&db, "other", "sender", quote)?, quote);
            assert_eq!(resolve_quote(&db, "group", "other", quote)?, quote);
        }
        Ok(())
    }
}
