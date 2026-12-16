use super::*;
use std::io::Write;

pub fn request(root: &Path, event: &Value) -> Result<Option<Value>> {
    let input = string(event, "text")?;
    let Some((prefix, text)) = input.split_once(':') else {
        return Ok(None);
    };
    let target = if prefix == "Modifier" {
        None
    } else {
        let Some(target) = prefix.strip_prefix("Modifier ") else {
            return Ok(None);
        };
        if !["Okra", "OpenBot", "Rakazo"].iter().any(|name| name.eq_ignore_ascii_case(target)) {
            return Ok(None);
        }
        Some(target)
    };
    let worker = config(root, "modifier-worker.json")?;
    let Some(platform @ ("Orca" | "OpenBot" | "Rakazo")) = worker["platform"].as_str() else {
        return Ok(Some(json!({"status":"handled","group_response":"say:The Modifier worker has not been enabled for this installation."})));
    };
    let edition = if platform == "Orca" { "Okra" } else { platform };
    if target.is_some_and(|value| !edition.eq_ignore_ascii_case(value)) {
        return Ok(Some(json!({"status":"ignored","group_response":"ignored"})));
    }
    let say = |body| Some(json!({"status":"handled","group_response":format!("say:Modifier · {platform}\n{body}")}));
    let owner = config(root, "booking-owner.json")?;
    let id = string(event, "id")?;
    if event["chat_jid"] != owner["group"]
        || !group(id, &owner["group"])
        || !event["sender"].as_str().is_some_and(|sender| is_owner(&owner, sender))
        || ["media", "forwarded", "edited", "quoted"].iter().any(|field| event[*field] == true)
        || event["quoted_id"].as_str().is_some_and(|s| !s.is_empty())
    {
        return Ok(say("Only the enrolled owner can send a fresh Modifier message in this group."));
    }
    let request = text.trim();
    if request.is_empty() || request.len() > 1300 {
        return Ok(say("Describe the change in one short message after Modifier:."));
    }
    let (action, rest) = request.split_once(char::is_whitespace).unwrap_or((request, ""));
    let (action, value) = match action.to_ascii_lowercase().as_str() {
        "approve" | "status" | "review" => {
            let value = rest.trim();
            if value.len() != 64 || !value.bytes().all(|ch| ch.is_ascii_hexdigit()) {
                return Ok(say("Send the command and the full 64-character review ID."));
            }
            (action.to_ascii_lowercase(), value.to_ascii_lowercase())
        }
        _ => ("prepare".to_owned(), request.to_owned()),
    };
    if action == "status" {
        let plan = config(root, &format!("modifier-state/plans/{value}.json"))?;
        let body = if plan["scope"] != json!([owner["group"], owner["owner"]])
            || plan["platform"] != platform
        {
            "I can’t find that review in this installation."
        } else {
            match plan["state"].as_str() {
                Some("applying") => "The approved change is being applied and tested.",
                Some("reviewed") => "Awaiting owner approval.",
                _ => plan["result"].as_str().unwrap_or("The result is pending."),
            }
        };
        return Ok(say(body));
    }
    let key = hash(id);
    let inbox = root.join("modifier-jobs");
    fs::create_dir_all(&inbox)?;
    let path = inbox.join(format!("{key}.json"));
    let folder = root.parent().ok_or("Missing runtime parent")?.join("training/sequential").join(&key);
    fs::create_dir_all(&folder)?;
    for name in ["Orca", "OpenBot", "Rakazo"] {
        if name != platform {
            fs::write(folder.join(format!("{name}.withdrawn")), "")?;
        }
    }
    if !path.exists() {
        let payload = serde_json::to_vec(&json!({
            "id": id, "platform": platform, "scope":[owner["group"],owner["owner"]],
            "action": action, "value":value
        }))?;
        let temporary = inbox.join(format!("{key}.{}.tmp", std::process::id()));
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        drop(file);
        // A hard link gives create-once publication on both NTFS and Linux.
        let publish = fs::hard_link(&temporary, &path);
        fs::remove_file(&temporary)?;
        if let Err(error) = publish {
            if error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(error.into());
            }
        }
    }
    Ok(Some(json!({"status":"modifier_request","group_response":"modifier"})))
}
