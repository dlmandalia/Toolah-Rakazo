use super::*;
#[path = "modifier.rs"]
mod modifier;
fn scoped(root: &Path, e: &Value) -> Result<Option<Value>> {
    let cfg = config(root, "booking-owner.json")?;
    let id = string(e, "id")?;
    let dm = [&cfg["owner"], &cfg["owner_phone"]]
        .iter()
        .any(|a| a.as_str().is_some() && group(id, a))
        && e["sender"]
            .as_str()
            .is_some_and(|sender| is_owner(&cfg, sender));
    Ok((group(id, &cfg["group"]) || dm).then_some(cfg))
}
fn is_owner(cfg: &Value, sender: &str) -> bool {
    [&cfg["owner"], &cfg["owner_phone"]]
        .iter()
        .filter_map(|v| v.as_str())
        .any(|owner| account(sender) == account(owner))
}

pub fn role_request(root: &Path, event: &Value) -> Result<Option<Value>> {
    if let Some(response) = modifier::request(root, event)? { return Ok(Some(response)); }
    let text = string(event, "text")?;
    let (role, request) = if let Some(s) = text.strip_prefix("Modifier:") {
        ("modifier", s)
    } else if let Some(s) = text.strip_prefix("Guha review:") {
        ("delivery", s)
    } else if let Some(s) = text.strip_prefix("Nala:") {
        ("nala", s)
    } else if let Some(s) = text.strip_prefix("File Processing:") {
        ("files", s)
    } else if text == "PDF attachment"
        && event["media"] == true
        && event["document_context"].is_object()
    {
        (
            "files",
            "Identify the document by its contents. Route a booking or pricing document to Booking, a packing list or dispatch document to Delivery, or ask one question if the intended action is unclear.",
        )
    } else {
        return Ok(None);
    };
    let service = config(root, "role-service.json")?;
    if service.is_null() {
        return Ok(None);
    }
    let owner = config(root, "booking-owner.json")?;
    let id = string(event, "id")?;
    let in_scope = if role == "delivery" {
        (service["guha_booking_review"] == true
            && event["chat_jid"] == owner["group"] && group(id, &owner["group"]))
        || (event["guha_delivery"] == true
            && config(root, "delivery-groups.json")?
                .as_array()
                .is_some_and(|groups| {
                    groups
                        .iter()
                        .any(|chat| event["chat_jid"] == *chat && group(id, chat))
                }))
    } else {
        event["chat_jid"] == owner["group"] && group(id, &owner["group"])
    };
    if !in_scope {
        return Ok(None);
    }
    let say = |text: &str| Some(json!({"status":"handled","group_response":format!("say:{text}")}));
    if event["edited"] == true
        || event["forwarded"] == true
        || !event["sender"]
            .as_str()
            .is_some_and(|sender| is_owner(&owner, sender))
    {
        return Ok(say(
            "Only the verified test-group owner can invoke this specialist pilot.",
        ));
    }
    let request = request.trim();
    if request.is_empty() || request.len() > 1300 {
        return Ok(say("Please send a short request after the role name."));
    }
    if (role == "files" && (event["media"] != true || event["document_context"].is_null()))
        || (matches!(role, "modifier" | "delivery" | "nala") && event["media"] == true)
    {
        return Ok(say(if role == "files" {
            "Attach a PDF to use File Processing."
        } else {
            "Send the specialist request as a text message."
        }));
    }
    if role == "files"
        && !event["document_context"]["pages"]
            .as_array()
            .is_some_and(|pages| !pages.is_empty())
    {
        return Ok(say(
            "I couldn't read usable text from this PDF. Please send a clearer PDF or the relevant page.",
        ));
    }
    let platforms = ["Orca", "OpenBot", "Rakazo"];
    if !platforms
        .iter()
        .any(|name| service[role][name].as_str().is_some_and(|v| !v.is_empty()))
    {
        return Ok(say("This specialist has no active platform in the trial."));
    }
    let key = hash(id);
    let folder = root
        .parent()
        .ok_or("Missing training root")?
        .join("training/sequential")
        .join(&key);
    fs::create_dir_all(&folder)?;
    for name in platforms {
        if !service[role][name].is_string() {
            fs::write(folder.join(format!("{name}.withdrawn")), "")?;
        }
    }
    let inbox = root.join("role-inbox");
    fs::create_dir_all(&inbox)?;
    let pending = inbox.join(format!("{key}.json"));
    if !pending.try_exists()? && !folder.join("role.finished").try_exists()? {
        let temp = inbox.join(format!("{key}.pending"));
        fs::write(
            &temp,
            serde_json::to_vec(&json!({
                "id":id,"role":role,"request":request,"document":event["document_context"],
                "targets":service[role],"booking":service["booking"],"delivery":service["delivery"],
                "document_trial":service["document_trial"],"booking_date":event["booking_date"],
                "created_ms":millis()
            }))?,
        )?;
        fs::rename(temp, pending)?;
    }
    Ok(Some(
        json!({"status":"role_request","group_response":"trial"}),
    ))
}

pub fn role_trial(root: &Path, event: &Value) -> Result<Option<Value>> {
    let Some(request) = event["text"]
        .as_str()
        .and_then(|s| s.strip_prefix("Role trial: "))
    else {
        return Ok(None);
    };
    let config_path = root.join("role-trial.json");
    if !config_path.try_exists()? {
        return Ok(None);
    }
    let config: Value = serde_json::from_slice(&fs::read(config_path)?)?;
    let owner = super::config(root, "booking-owner.json")?;
    if event["chat_jid"] != owner["group"]
        || !event["sender"]
            .as_str()
            .is_some_and(|sender| is_owner(&owner, sender))
        || event["edited"] == true
    {
        return Ok(None);
    }
    let Some((case, _)) = request.split_once(' ') else {
        return Ok(None);
    };
    if !config["cases"]
        .as_array()
        .is_some_and(|cases| cases.iter().any(|id| id.as_str() == Some(case)))
    {
        return Ok(None);
    }
    let id = string(event, "id")?;
    let key = hash(id);
    let folder = root
        .parent()
        .ok_or("Missing runtime parent")?
        .join("training/sequential")
        .join(&key);
    fs::create_dir_all(&folder)?;
    let temp = folder.join("role-request.tmp");
    fs::write(
        &temp,
        serde_json::to_vec(
            &json!({"source":id,"case":case,"text":request,"document_context":event["document_context"]}),
        )?,
    )?;
    fs::rename(temp, folder.join("role-request.json"))?;
    Ok(Some(
        json!({"status":"role_trial","group_response":"trial"}),
    ))
}
fn db(root: &Path) -> Result<Connection> {
    let c = connect(root, "booking-controls.db")?;
    c.execute_batch("CREATE TABLE IF NOT EXISTS settings(book TEXT,key TEXT,value TEXT,PRIMARY KEY(book,key));
        CREATE TABLE IF NOT EXISTS proposals(id TEXT PRIMARY KEY,book TEXT,owner TEXT,request TEXT,kind TEXT,value TEXT,state TEXT,created REAL);
        CREATE TABLE IF NOT EXISTS answers(id TEXT PRIMARY KEY,reply TEXT);")?;
    Ok(c)
}
fn setting(db: &Connection, g: &str, k: &str, default: &str) -> Result<String> {
    Ok(db
        .query_row(
            "select value from settings where book=? and key=?",
            params![g, k],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| default.into()))
}
fn contains(s: &str, opts: &[&str]) -> bool {
    opts.iter().any(|p| s.contains(p))
}
fn account(jid: &str) -> (&str, &str) {
    let Some((local, server)) = jid.split_once('@') else {
        return (jid, "");
    };
    if matches!(server, "lid" | "s.whatsapp.net") {
        if let Some((number, device)) = local.split_once(':') {
            if !number.is_empty()
                && number.bytes().all(|b| b.is_ascii_digit())
                && device.parse::<u16>().is_ok()
                && device.bytes().all(|b| b.is_ascii_digit())
            {
                return (number, server);
            }
        }
    }
    (local, server)
}
fn style(s: &str) -> Option<&'static str> {
    if contains(
        s,
        &[
            "one line",
            "one-line",
            "single line",
            "short format",
            "compact format",
            "ek line",
        ],
    ) {
        Some("compact")
    } else if contains(
        s,
        &[
            "separate lines",
            "multiple lines",
            "multiline",
            "each field on",
            "har field",
            "line by line",
        ],
    ) {
        Some("lines")
    } else if contains(s, &["default format", "normal format"]) {
        Some("default")
    } else {
        None
    }
}
pub fn preference(root: &Path, e: &Value, k: &str, default: &str) -> Result<String> {
    match scoped(root, e)? {
        Some(c) => setting(&db(root)?, string(&c, "group")?, k, default),
        None => Ok(default.into()),
    }
}
fn cleanup_command(text: &str, mentioned: bool) -> Option<(&'static str, Option<&'static str>)> {
    let words: Vec<_> = text
        .split_whitespace()
        .filter(|word| !word.starts_with('@'))
        .collect();
    let explicit = matches!(
        words.as_slice(),
        ["cleanup"]
            | ["cleanup", "status"]
            | ["cleanup", "menu"]
            | ["cleanup", "orca" | "openbot" | "rakazo" | "all"]
    );
    let negated = ["don't", "dont", "not", "never", "mat"]
        .iter()
        .any(|word| words.contains(word));
    let directed = matches!(
        words.as_slice(),
        ["cleanup", ..]
            | ["clean", "up", ..]
            | ["please" | "run" | "do", "cleanup", ..]
            | ["please", "clean", "up", ..]
            | ["can" | "could", "you", "cleanup", ..]
            | ["can" | "could", "you", "clean", "up", ..]
            | ["can" | "could", "you", "run", "cleanup", ..]
    );
    if !explicit && !(mentioned && directed && !negated) {
        return None;
    }
    let mode = if words.contains(&"status") || words.contains(&"menu") {
        "status"
    } else {
        "request"
    };
    let platform = [
        ("orca", "Orca"),
        ("openbot", "OpenBot"),
        ("rakazo", "Rakazo"),
    ]
    .into_iter()
    .find(|(key, _)| words.contains(key))
    .map(|(_, name)| name);
    Some((mode, platform))
}

pub fn manage(root: &Path, e: &Value) -> Result<Option<String>> {
    let Some(cfg) = scoped(root, e)? else {
        return Ok(None);
    };
    if e["media"] == true || e["edited"] == true {
        return Ok(None);
    }
    let request = string(e, "text")?;
    let t = request
        .trim_matches([' ', '.', '!', '?'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if e["quoted"] != true || e["bot_mentioned"] == true {
        if let Some((mode, platform)) = cleanup_command(&t, e["bot_mentioned"] == true) {
            if !is_owner(&cfg, string(e, "sender")?) {
                return Ok(Some(
                    "Only the booking owner can manage AI session cleanup.".into(),
                ));
            }
            let result = call(
                "bullion-native",
                "cleanup",
                &json!({"id":e["id"],"mode":mode,"platform":platform}),
            )?;
            let mut lines = vec!["AI session cleanup".to_owned()];
            for name in ["Orca", "OpenBot", "Rakazo"] {
                if let Some(status) = result[name]["status"].as_str() {
                    let usage = result[name]["last_tokens"]
                        .as_i64()
                        .map_or(String::new(), |n| format!(" · last {n} tokens"));
                    lines.push(format!("{name} · {status}{usage}"));
                }
            }
            if mode == "status" {
                lines.push("Commands: cleanup orca, cleanup openbot, cleanup all.".into());
            }
            return Ok(Some(lines.join("\n")));
        }
    }
    let cmd = contains(
        &t,
        &[
            "format",
            "reply style",
            "upgrade the script",
            "change the script",
            "change the rule",
            "change the booking rule",
            "update the script",
            "upgrade the booking script",
            "modify the script",
            "only allow customer",
            "allow whole-book",
            "require customer name",
            "whole book balance off",
            "whole book balance on",
        ],
    );
    let g = string(&cfg, "group")?;
    let owner = string(&cfg, "owner")?;
    let id = string(e, "id")?;
    if !is_owner(&cfg, string(e, "sender")?) {
        return Ok(cmd
            .then(|| "Only the booking owner can change reply settings or booking rules.".into()));
    }
    let mut conn = db(root)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(reply) = tx
        .query_row("select reply from answers where id=?", [id], |r| r.get(0))
        .optional()?
    {
        return Ok(Some(reply));
    }
    let now = millis() as f64 / 1000.0;
    let pending:Option<(String,String,String)>=tx.query_row("select id,kind,value from proposals where book=? and owner=? and state='pending' and created>? order by created desc limit 1",params![g,owner,now-86400.0],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let yes = [
        "yes",
        "yes do it",
        "go ahead",
        "approved",
        "approve",
        "haan",
        "yes please",
        "i agree",
        "do it",
        "ok do it",
    ];
    let no = ["no", "cancel", "reject", "nahi", "leave it"];
    let decision = pending.filter(|(pid, _, _)| {
        yes.contains(&t.as_str())
            || no.contains(&t.as_str())
            || ["approve ", "reject "]
                .iter()
                .any(|p| t.strip_prefix(p) == Some(&pid.to_lowercase()))
    });
    let save = |k: &str, v: &str| {
        tx.execute(
            "insert or replace into settings values(?,?,?)",
            params![g, k, v],
        )
    };
    let s = style(&t);
    let waiting = s.is_some() && setting(&tx, g, "await_style", "0")? == "1";
    let reply = if let Some((pid, kind, val)) = decision {
        let approved = !no.contains(&t.as_str()) && !t.starts_with("reject ");
        let state = if !approved {
            "cancelled"
        } else if kind == "custom" {
            "approved"
        } else {
            "applied"
        };
        tx.execute(
            "update proposals set state=? where id=?",
            params![state, pid],
        )?;
        if !approved {
            format!("Cancelled {pid}.")
        } else if kind == "total_balance" {
            save(&kind, &val)?;
            format!(
                "Changed. Whole-book balance requests now {}",
                if val == "off" {
                    "ask for a customer name."
                } else {
                    "show the total from PostgreSQL."
                }
            )
        } else {
            format!(
                "Approved change {pid} is queued for implementation and testing. I’ll keep the current rules until a tested release is ready."
            )
        }
    } else if cmd || waiting {
        if (contains(&t, &["format", "reply style"]) || waiting)
            && !contains(
                &t,
                &[
                    "change the script",
                    "update the script",
                    "upgrade the script",
                    "modify the script",
                ],
            )
        {
            if let Some(mode) = s {
                save("format", mode)?;
                save("await_style", "0")?;
                format!("Updated. Booking replies will use the {mode} format.")
            } else {
                save("await_style", "1")?;
                "What would you like changed? For example, one line for the whole booking, or separate lines for each field?".into()
            }
        } else {
            let (kind, val, change) = if contains(
                &t,
                &["allow whole-book", "whole book balance on"],
            ) {
                ("total_balance","on","Allow members of this booking group to request the whole-book PostgreSQL total.".into())
            } else if contains(
                &t,
                &[
                    "only allow customer",
                    "require customer name",
                    "whole book balance off",
                ],
            ) {
                ("total_balance","off","Ask for a customer name on balance requests; this disables the book-wide total.".into())
            } else {
                (
                    "custom",
                    request,
                    format!(
                        "Prepare and test this script change: {request}. A custom change still needs implementation and release."
                    ),
                )
            };
            let pid = hash(id)[..8].to_uppercase();
            tx.execute("update proposals set state='superseded' where book=? and owner=? and state='pending'",params![g,owner])?;
            tx.execute(
                "insert into proposals values(?,?,?,?,?,?,'pending',?)",
                params![pid, g, owner, request, kind, val, now],
            )?;
            format!("Proposed change {pid}: {change} Shall I do it? Reply yes or no.")
        }
    } else {
        return Ok(None);
    };
    tx.execute("insert into answers values(?,?)", params![id, reply])?;
    tx.commit()?;
    Ok(Some(reply))
}
pub fn format_reply(root: &Path, e: &Value, response: String) -> Result<String> {
    let Some(body) = response.strip_prefix("say:") else {
        return Ok(response);
    };
    Ok(match preference(root, e, "format", "default")?.as_str() {
        "compact" => format!(
            "say:{}",
            body.split_whitespace().collect::<Vec<_>>().join(" ")
        ),
        "lines" => {
            let a = regex::Regex::new(r"([.?])\s+")?.replace_all(body, "$1\n");
            format!(
                "say:{}",
                regex::Regex::new(r"\s+[·/]\s+")?.replace_all(&a, "\n")
            )
        }
        _ => response,
    })
}
pub fn dispatch(root: &Path) -> Result<()> {
    if !root.join("booking-controls.db").exists() {
        return Ok(());
    }
    let mut conn = db(root)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row:Option<(String,String)>=tx.query_row("select id,request from proposals where state='approved' and kind='custom' order by created limit 1",[],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    if let Some((id, request)) = row {
        let cfg = config(root, "booking-owner.json")?;
        let prompt = format!(
            "Owner-approved Bullion change {id}. Work in the shared Bullion project at {}. The owner's requested change is {}. Implement the approved scope in the shared source for Orca, OpenBot and Rakazo. Use isolated test ledgers. Run the relevant regression tests, describe affected behavior and provide test evidence. Do not modify historical bookings or send live test messages. If implementation would expand the approved scope, request a new approval.",
            string(&cfg, "project")?,
            json!(request)
        );
        let ack: Value = serde_json::from_str(&command(
            &[
                "node".into(),
                openbot()?,
                "run".into(),
                "Sugriva".into(),
                "-".into(),
                "--id".into(),
                format!("bullion-change-{id}"),
                "--json".into(),
            ],
            &prompt,
            20,
        )?)?;
        let delivery = string(&ack, "deliveryId")?;
        if delivery.is_empty() {
            return Err("Empty change delivery receipt".into());
        }
        tx.execute_batch(
            "create table if not exists change_deliveries(proposal text primary key,delivery text)",
        )?;
        tx.execute(
            "insert or ignore into change_deliveries values(?,?)",
            params![id, delivery],
        )?;
        tx.execute(
            "update proposals set state='submitted' where id=? and state='approved'",
            [id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;
    #[test]
    fn explicit_and_tagged_cleanup_commands() {
        assert_eq!(
            cleanup_command("cleanup orca", false),
            Some(("request", Some("Orca")))
        );
        assert_eq!(
            cleanup_command("@123 can you clean up openbot", true),
            Some(("request", Some("OpenBot")))
        );
        assert_eq!(
            cleanup_command("@123 can you clean up openbot", false),
            None
        );
        assert_eq!(
            cleanup_command("cleanup menu", false),
            Some(("status", None))
        );
    }
}
