use serde::Deserialize;
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::Mutex,
    time::SystemTime,
};

#[derive(Deserialize)]
struct Snapshot {
    version: u32,
    aliases: HashMap<String, Vec<String>>,
    companies: HashMap<String, Company>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Company {
    legal_name: String,
}

type Signature = (PathBuf, SystemTime, u64);
static SNAPSHOT: Mutex<Option<(Signature, Snapshot)>> = Mutex::new(None);

pub enum Match {
    Missing,
    Unique(String),
    Ambiguous(Vec<String>),
}

pub fn lookup(label: &str) -> Match {
    let Some(path) = std::env::var_os("BULLION_CONTACTS_FILE").map(PathBuf::from) else {
        return Match::Missing;
    };
    let Ok(meta) = fs::metadata(&path) else { return Match::Missing };
    let Ok(modified) = meta.modified() else { return Match::Missing };
    let signature = (path.clone(), modified, meta.len());
    let Ok(mut cache) = SNAPSHOT.lock() else { return Match::Missing };
    if cache.as_ref().is_none_or(|(old, _)| old != &signature) {
        let Ok(raw) = fs::read(path) else { return Match::Missing };
        let Ok(value) = serde_json::from_slice::<Snapshot>(&raw) else { return Match::Missing };
        if value.version != 1 {
            return Match::Missing;
        }
        *cache = Some((signature, value));
    }
    let Some((_, value)) = cache.as_ref() else { return Match::Missing };
    let key = label.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let Some(ids) = value.aliases.get(&key) else { return Match::Missing };
    let names = ids.iter().filter_map(|id| value.companies.get(id)).map(|company| company.legal_name.clone()).collect::<Vec<_>>();
    match names.as_slice() {
        [name] if ids.len() == 1 => Match::Unique(name.clone()),
        [] => Match::Missing,
        _ => Match::Ambiguous(names),
    }
}
