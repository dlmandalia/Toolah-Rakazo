use super::*;
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
pub struct Usage {
    orca: Vec<(String, i64)>,
    openbot: Option<Connection>,
    rakazo: HashMap<String, i64>,
}
impl Usage {
    pub fn load() -> Self {
        Self::load_for(None, None)
    }

    pub fn load_for(platform: Option<&str>, orca_session: Option<&str>) -> Self {
        let include = |name| platform.is_none_or(|p| p == name);
        let app = env::var_os("APPDATA").map(PathBuf::from);
        let home = env::var_os("USERPROFILE")
            .or_else(|| env::var_os("HOME"))
            .map(PathBuf::from);
        let index = app.as_ref().map(|p| p.join("orca/agent-session-domain.db"));
        let usage = app.as_ref().map(|p| p.join("OpenBot/openbot.db"));
        let orca = if include("Orca") {
            index
                .zip(home)
                .context("missing Orca profile")
                .and_then(|(index, home)| orca(&index, &home.join(".codex/sessions"), orca_session))
        } else {
            Ok(vec![])
        };
        let openbot = if include("OpenBot") {
            usage
                .context("missing OpenBot profile")
                .and_then(|p| read_db(&p))
                .map(Some)
        } else {
            Ok(None)
        };
        let rakazo = if include("Rakazo") {
            rakazo()
        } else {
            Ok(HashMap::new())
        };
        for (name, failed) in [
            ("Orca", orca.is_err()),
            ("OpenBot", openbot.is_err()),
            ("Rakazo", rakazo.is_err()),
        ] {
            if failed {
                eprintln!("{name} usage unavailable. Its token totals will be blank.");
            }
        }
        Self {
            orca: orca.unwrap_or_default(),
            openbot: openbot.unwrap_or_default(),
            rakazo: rakazo.unwrap_or_default(),
        }
    }
    pub fn tokens(
        &self,
        p: &str,
        source: &str,
        attempt: usize,
        receipt: &str,
    ) -> Result<Option<i64>> {
        match p {
            "Orca" => {
                let tag = hash(&format!("{source}{p}{attempt}"));
                Ok(self.orca_tokens(&tag[..18]))
            }
            "OpenBot" => {
                let Some(db) = &self.openbot else {
                    return Ok(None);
                };
                let mut q=db.prepare("select u.tokens_json from projection_deliveries d join agent_usage_records u on d.turn_id=u.turn_id and d.recipient_agent_id=u.agent_id where d.delivery_id=?")?;
                let mut rows = q.query([receipt])?;
                let mut total = None;
                while let Some(row) = rows.next()? {
                    let v: V = serde_json::from_str(&row.get::<_, String>(0)?)?;
                    *total.get_or_insert(0) +=
                        ["uncachedInput", "cachedInput", "cacheCreation", "output"]
                            .iter()
                            .filter_map(|k| v[k].as_i64())
                            .sum::<i64>();
                }
                Ok(total)
            }
            "Rakazo" => Ok(self.rakazo.get(receipt).copied()),
            _ => Ok(None),
        }
    }

    pub fn orca_tokens(&self, tag: &str) -> Option<i64> {
        let mut matching = self.orca.iter().filter(|(s, _)| s.contains(tag));
        let first = matching.next().map(|(_, n)| *n);
        if matching.next().is_some() {
            None
        } else {
            first
        }
    }
}
fn orca(index: &Path, sessions: &Path, session: Option<&str>) -> Result<Vec<(String, i64)>> {
    let db = read_db(index)?;
    let mut q=db.prepare("select codex_thread_id,codex_turn_id,payload_json from journal_items where session_id=? and message_role='assistant' and codex_turn_id is not null order by ordinal")?;
    let mut rows = q.query([session.unwrap_or("d286d79e-05e3-4ab7-9c42-44a162008782")])?;
    let mut mapping = HashMap::new();
    let mut threads = HashSet::new();
    while let Some(r) = rows.next()? {
        if let Some(t) = r.get::<_, Option<String>>(0)? {
            threads.insert(t);
        }
        mapping.insert(
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?.unwrap_or_default(),
        );
    }
    let mut usage = HashMap::new();
    let mut dirs = vec![sessions.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            if ty.is_dir() {
                dirs.push(entry.path());
                continue;
            }
            if !ty.is_file() {
                continue;
            }
            let path = entry.path();
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if path.extension().and_then(|x| x.to_str()) != Some("jsonl")
                || !threads.iter().any(|id| stem.ends_with(id))
            {
                continue;
            }
            let mut active = String::new();
            let mut last = None;
            for line in BufReader::new(fs::File::open(path)?).lines() {
                let v: V = serde_json::from_str(&line?)?;
                let data = &v["payload"];
                if (v["type"] == "turn_context" || data["type"] == "task_started")
                    && let Some(turn) = data["turn_id"].as_str()
                {
                    active = turn.into();
                }
                if data["type"] == "token_count"
                    && let Some(total) = data["info"]["total_token_usage"]["total_tokens"].as_i64()
                {
                    if Some(total) != last && mapping.contains_key(&active) {
                        *usage.entry(active.clone()).or_insert(0) +=
                            data["info"]["last_token_usage"]["total_tokens"]
                                .as_i64()
                                .unwrap_or(0);
                    }
                    last = Some(total);
                }
            }
        }
    }
    Ok(usage
        .into_iter()
        .filter_map(|(turn, n)| Some((mapping.remove(&turn)?, n)))
        .collect())
}
fn rakazo() -> Result<HashMap<String, i64>> {
    let mut c = if cfg!(windows) {
        let mut c = Command::new("wsl");
        c.args(["-d", "Ubuntu", "--exec", "docker"]);
        c
    } else {
        Command::new("docker")
    };
    let sql = r#"select json_build_array("runId",sum("totalTokens")) from usage_records where "totalTokens" is not null group by "runId";"#;
    let mut child = c
        .args([
            "exec",
            "-i",
            "rakazo-postgres-1",
            "sh",
            "-c",
            r#"exec psql -XqAt -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$POSTGRES_DB""#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    child
        .stdin
        .take()
        .context("missing stdin")?
        .write_all(sql.as_bytes())?;
    let out = child.wait_with_output()?;
    ensure!(out.status.success(), "provider usage unavailable");
    String::from_utf8(out.stdout)?
        .lines()
        .filter(|s| !s.trim().is_empty())
        .map(|l| Ok(serde_json::from_str::<(String, i64)>(l)?))
        .collect()
}
