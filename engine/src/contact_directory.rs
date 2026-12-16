use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

#[derive(Deserialize)]
struct Snapshot {
    version: u32,
    aliases: HashMap<String, Vec<String>>,
    companies: HashMap<String, Company>,
    #[serde(skip)]
    max_alias_words: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Company {
    legal_name: String,
}

type Signature = (PathBuf, SystemTime, u64);
static SNAPSHOT: Mutex<Option<(Signature, Arc<Snapshot>)>> = Mutex::new(None);

pub enum Match {
    Missing,
    Unique(String),
    Ambiguous(Vec<String>),
}

fn snapshot() -> Option<Arc<Snapshot>> {
    let Some(path) = std::env::var_os("BULLION_CONTACTS_FILE").map(PathBuf::from) else {
        return None;
    };
    let Ok(meta) = fs::metadata(&path) else { return None };
    let Ok(modified) = meta.modified() else { return None };
    let signature = (path.clone(), modified, meta.len());
    let Ok(mut cache) = SNAPSHOT.lock() else { return None };
    if cache.as_ref().is_none_or(|(old, _)| old != &signature) {
        let Ok(raw) = fs::read(path) else { return None };
        let Ok(mut value) = serde_json::from_slice::<Snapshot>(&raw) else { return None };
        if value.version != 1 {
            return None;
        }
        value.max_alias_words = value.aliases.keys().map(|key| WORD.find_iter(key).count()).max().unwrap_or(0);
        *cache = Some((signature, Arc::new(value)));
    }
    let Some((_, value)) = cache.as_ref() else { return None };
    Some(Arc::clone(value))
}

pub fn lookup(label: &str) -> Match {
    let Some(value) = snapshot() else { return Match::Missing };
    let key = label.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let Some(ids) = value.aliases.get(&key) else { return Match::Missing };
    let names = ids.iter().filter_map(|id| value.companies.get(id)).map(|company| company.legal_name.clone()).collect::<Vec<_>>();
    match names.as_slice() {
        [name] if ids.len() == 1 => Match::Unique(name.clone()),
        [] => Match::Missing,
        _ => Match::Ambiguous(names),
    }
}

pub struct Conflict {
    pub label: String,
    pub choices: Vec<String>,
    pub body: String,
}

impl Conflict {
    pub fn question(&self) -> String {
        format!("Which legal company should I use for {}? Matches: {}.", self.label, self.choices.join(", "))
    }
}

pub fn unavailable() -> bool {
    std::env::var_os("BULLION_CONTACTS_FILE").is_some() && snapshot().is_none()
}

pub fn conflict(text: &str, legacy: &BTreeMap<String, String>) -> Option<Conflict> {
    let data = snapshot()?;
    find_conflict(text, legacy, &data)
}

static WORD: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"[\pL\pM\pN]+").unwrap());

fn find_conflict(text: &str, legacy: &BTreeMap<String, String>, data: &Snapshot) -> Option<Conflict> {
    let tokens: Vec<_> = WORD.find_iter(text).collect();
    let max_words = data.max_alias_words.max(legacy.keys().map(|alias| WORD.find_iter(alias).count()).max().unwrap_or(0));
    let mut index = 0;
    let mut conflict = None;
    while index < tokens.len() {
        let matched = (1..=max_words.min(tokens.len()-index)).rev().find_map(|len| {
            let range = tokens[index].start()..tokens[index+len-1].end();
            let key = text[range.clone()].split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
            let ids = data.aliases.get(&key);
            let old = legacy.get(&key);
            (ids.is_some() || old.is_some()).then_some((range, len, ids, old))
        });
        let Some((range, len, ids, old)) = matched else { index += 1; continue };
        index += len;
        let Some(ids) = ids else { continue };
        let mut choices = ids.iter().filter_map(|id| data.companies.get(id))
            .map(|company| company.legal_name.clone()).collect::<Vec<_>>();
        if let Some(name) = old.filter(|name| !choices.iter().any(|candidate| candidate.eq_ignore_ascii_case(name))) {
            choices.push(name.clone());
        }
        if ids.len() > 1 || choices.len() > 1 {
            if conflict.is_some() {
                return Some(Conflict { label: "this message".into(), choices: vec!["Please restate one booking with its exact legal company".into()], body: String::new() });
            }
            let label = text[range.clone()].to_owned();
            let mut body = text.to_owned();
            body.replace_range(range, " ");
            conflict = Some(Conflict { label, choices, body });
        }
    }
    conflict
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_guard_checks_every_price_format_and_preserves_terms() {
        let mut data: Snapshot = serde_json::from_value(serde_json::json!({
            "version":1, "aliases":{"counter":["north"],"north test ltd":["north"]},
            "companies":{"north":{"legalName":"North Test Ltd"}}
        })).unwrap();
        data.max_alias_words = 3;
        let legacy = BTreeMap::from([("counter".to_owned(), "South Test Ltd".to_owned())]);
        for order in [
            "Counter 2 peti -1100",
            "Counter ki 2 peti silver direct 159000/kg GST included",
            "New order: 2 peti Counter MCX 151200 premium -200",
            "Counter se 1 kg gold 995 purchase spot 2100 fx 90 duty 0 per 10g",
            "Purchase from COUNTER at direct rate",
            "use Counter",
        ] {
            let conflict = find_conflict(order, &legacy, &data).unwrap();
            assert_eq!(conflict.choices, ["North Test Ltd", "South Test Ltd"]);
            assert!(!conflict.body.to_lowercase().contains("counter"));
        }
        assert!(find_conflict("North Test Ltd 2 peti -1100", &legacy, &data).is_none());
        assert!(find_conflict("Counterparty 2 peti -1100", &legacy, &data).is_none());
    }
}
