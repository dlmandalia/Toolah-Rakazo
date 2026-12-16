use super::*;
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

pub fn platform_change_request(text: &str) -> bool {
    let text = text.trim().to_lowercase();
    text.split_once(':').is_some_and(|(prefix, _)| {
        matches!(prefix.trim(), "modifier" | "modifier rakazo" | "modifier okra" | "modifier openbot")
    }) || contains(&text, &[
        "change the script", "update the script", "upgrade the script", "modify the script",
        "upgrade the booking script", "change the rule", "change the booking rule",
        "change the format", "change the reply format", "compact format", "separate lines format",
        "reply style", "require customer name", "only allow customer", "allow whole-book",
        "whole book balance off", "whole book balance on",
    ])
}

pub fn role_request(root: &Path, event: &Value) -> Result<Option<Value>> {
    let text = string(event, "text")?;
    let (role, request) = if let Some(s) = text.strip_prefix("Guha review:") {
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
    let id = string(event, "id")?;
    let sender = string(event, "sender")?;
    let production = config(root, "native-broadcast.json")?["production"] == true;
    let authorized = if production {
        service["production"] == true && group(id, &event["chat_jid"])
            && config(root, "production-operators.json")?
                .as_array().is_some_and(|ids| ids.iter().any(|value| value == sender))
    } else {
        let owner = config(root, "booking-owner.json")?;
        let in_scope = if role == "delivery" {
            (service["guha_booking_review"] == true
                && event["chat_jid"] == owner["group"] && group(id, &owner["group"]))
                || (event["guha_delivery"] == true
                    && config(root, "delivery-groups.json")?.as_array().is_some_and(|groups| {
                        groups.iter().any(|chat| event["chat_jid"] == *chat && group(id, chat))
                    }))
        } else {
            event["chat_jid"] == owner["group"] && group(id, &owner["group"])
        };
        in_scope && is_owner(&owner, sender)
    };
    let say = |text: &str| Some(json!({"status":"handled","group_response":format!("say:{text}")}));
    if !authorized || event["edited"] == true || event["forwarded"] == true {
        return Ok(say("Ask from an authorized WhatsApp number and send a fresh message or PDF."));
    }
    let request = request.trim();
    if request.is_empty() || request.len() > 1300 {
        return Ok(say("Please send a short request after the role name."));
    }
    if (role == "files" && (event["media"] != true || event["document_context"].is_null()))
        || (matches!(role, "delivery" | "nala") && event["media"] == true)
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
                "document_trial":(!production).then_some(&service["document_trial"]),
                "production":production,"booking_date":event["booking_date"],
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
")?;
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
    Ok(None)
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
