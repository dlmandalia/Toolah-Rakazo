use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
    thread,
    time::Duration,
};
use wait_timeout::ChildExt;

const SNIPPET_BYTES: usize = 700;
const MAX_PDF: u64 = 16 << 20;
const MAX_TEXT: u64 = 4 << 20;
static PAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:page|pg)\s*#?\s*([0-9]+)\b").unwrap());
static MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(pdf|document|attachment|invoice|statement)\b").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\pL\pM\pN]+").unwrap());

#[derive(Deserialize, Default)]
#[serde(default)]
struct Request {
    chat: String,
    sender: String,
    id: String,
    at: i64,
    hash: String,
    size: u64,
    query: String,
    quote: String,
    path: PathBuf,
}
#[derive(Clone, Serialize, Deserialize)]
struct Page {
    page: usize,
    text: String,
}
#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
struct Index {
    status: String,
    #[serde(default)]
    ocr: bool,
    #[serde(deserialize_with = "null_as_default", default)]
    chunks: Vec<Page>,
    #[serde(deserialize_with = "null_as_default", default)]
    terms: BTreeMap<String, Vec<usize>>,
}
fn null_as_default<'de, T: Deserialize<'de> + Default, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reference {
    key: String,
    at: i64,
}

fn digest(s: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(s))
}
fn response(status: &str) -> Value {
    json!({"status":status})
}
fn load<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::File::open(path) {
        Ok(f) => Ok(Some(serde_json::from_reader(BufReader::new(f))?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
// Called under the per-scope file lock. Keep the preceding version if a write is interrupted.
fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let tmp = path.with_extension("pending");
    let mut f = io::BufWriter::new(fs::File::create(&tmp)?);
    serde_json::to_writer(&mut f, value)?;
    f.flush()?;
    drop(f);
    fs::rename(tmp, path)?;
    Ok(())
}
impl Index {
    fn from_text(text: &str) -> Self {
        let mut idx = Self {
            status: "unreadable".into(),
            ..Default::default()
        };
        for (n, page) in text.split('\x0c').enumerate() {
            let mut rest = page.trim();
            while !rest.is_empty() {
                let mut end = rest.len().min(SNIPPET_BYTES);
                if end < rest.len() {
                    while !rest.is_char_boundary(end) {
                        end -= 1
                    }
                    if let Some(cut) = rest[..end].rfind([' ', '\t', '\n']).filter(|&v| v > 0) {
                        end = cut
                    }
                }
                let chunk = rest[..end].trim();
                let id = idx.chunks.len();
                for word in WORD.find_iter(&chunk.to_lowercase()) {
                    let posts = idx.terms.entry(word.as_str().into()).or_default();
                    if posts.last() != Some(&id) {
                        posts.push(id)
                    }
                }
                idx.chunks.push(Page {
                    page: n + 1,
                    text: chunk.into(),
                });
                rest = rest[end..].trim();
            }
        }
        if !idx.terms.is_empty() {
            idx.status = "indexed".into()
        }
        idx
    }
    fn lookup(&self, query: &str) -> Value {
        if self.status != "indexed" || query.trim().is_empty() {
            return response(&self.status);
        }
        let requested = PAGE
            .captures(query)
            .map(|m| m[1].parse::<usize>().unwrap_or(0));
        if requested == Some(0) {
            return response("no_match");
        }
        let mut scores = BTreeMap::<usize, usize>::new();
        if let Some(page) = requested {
            for (i, c) in self
                .chunks
                .iter()
                .enumerate()
                .filter(|(_, c)| c.page == page)
            {
                let _ = c;
                scores.insert(i, 1);
            }
        }
        let lower = query.to_lowercase();
        let words: BTreeSet<_> = WORD.find_iter(&lower).map(|w| w.as_str()).collect();
        let ignore = "a an in is are the this that what how of for me on from and to pdf document attachment please page pg";
        for word in words {
            if ignore.split_whitespace().any(|w| w == word) {
                continue;
            }
            if let Some(posts) = self.terms.get(word) {
                for &i in posts {
                    if self
                        .chunks
                        .get(i)
                        .is_some_and(|c| requested.is_none_or(|n| n == c.page))
                    {
                        *scores.entry(i).or_default() += 1 + self.chunks.len() / posts.len();
                    }
                }
            }
        }
        let mut ranked: Vec<_> = scores.into_iter().collect();
        ranked.sort_by_key(|&(i, score)| (std::cmp::Reverse(score), i));
        if ranked.is_empty() && requested.is_none() && specialist(query) {
            ranked.extend((0..self.chunks.len().min(3)).map(|i| (i, 0)));
        }
        let pages: Vec<_> = ranked
            .iter()
            .take(3)
            .map(|&(i, _)| &self.chunks[i])
            .collect();
        if pages.is_empty() {
            response("no_match")
        } else {
            json!({"status":if self.ocr {"ocr_matched"} else {"matched"},"pages":pages})
        }
    }
}

fn specialist(query: &str) -> bool {
    query.starts_with("File Processing:")
}

fn specialist_ingest(root: &Path, request: &Request) -> bool {
    let Some(base) = root.parent().and_then(Path::parent) else {
        return false;
    };
    let runtime = env::var_os("BULLION_ROOT").map(PathBuf::from).unwrap_or_else(|| {
        let packaged = base.join("runtime");
        if packaged.is_dir() { packaged } else { base.join("whatsapp") }
    });
    if !runtime.join("role-service.json").is_file()
        || !(request.query.trim().is_empty() || specialist(&request.query))
    {
        return false;
    }
    if load::<Value>(&runtime.join("native-broadcast.json")).ok().flatten()
        .is_some_and(|cfg| cfg["production"] == true)
    {
        return load::<Value>(&runtime.join("production-operators.json")).ok().flatten()
            .and_then(|ids| ids.as_array().map(|ids| ids.iter().any(|id| id == &request.sender)))
            .unwrap_or(false);
    }
    let Ok(Some(owner)) = load::<Value>(&runtime.join("booking-owner.json")) else {
        return false;
    };
    let account = |value: &str| {
        value
            .split_once('@')
            .map(|(local, server)| format!("{}@{server}", local.split(':').next().unwrap_or(local)))
    };
    owner["group"] == request.chat
        && [owner["owner"].as_str(), owner["owner_phone"].as_str()]
            .into_iter()
            .flatten()
            .any(|value| account(value).is_some_and(|id| Some(id) == account(&request.sender)))
}

fn scan_ocr(path: &Path) -> Result<Index> {
    // Keep large scans local. The isolated raster worker has its own deadline
    // so it also stops if the WhatsApp hook is interrupted.
    let script = r#"
set -eu
export LC_ALL=C
file=$1
if command -v wslpath >/dev/null && [ ! -f "$file" ]; then file=$(wslpath -a "$file"); fi
dir=$(mktemp -d)
trap 'rm -f "$dir"/page-*.png; rmdir "$dir"' EXIT
timeout 6 pdftoppm -q -f 1 -l 3 -scale-to 1800 -png "$file" "$dir/page"
for image in "$dir"/page-*.png; do
  [ -f "$image" ] || exit 1
  timeout 3 tesseract "$image" stdout 2>/dev/null || true
  printf '\f'
done
"#;
    let mut command = if cfg!(windows) {
        let mut wsl = Command::new("wsl");
        wsl.args(["-d", "Ubuntu", "--exec", "bash"]);
        wsl
    } else {
        Command::new("bash")
    };
    let mut child = command
        .args(["-c", script, "bullion-ocr"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().context("OCR output")?;
    let reader = thread::spawn(move || {
        let mut b = Vec::new();
        stdout.take(MAX_TEXT + 1).read_to_end(&mut b).map(|_| b)
    });
    let Some(status) = child.wait_timeout(Duration::from_secs(19))? else {
        let _ = child.kill();
        let _ = child.wait();
        bail!("OCR timeout");
    };
    let data = reader
        .join()
        .map_err(|_| anyhow::anyhow!("OCR output unavailable"))??;
    ensure!(
        status.success() && data.len() as u64 <= MAX_TEXT,
        "OCR failed"
    );
    let mut idx = Index::from_text(&String::from_utf8_lossy(&data));
    idx.ocr = true;
    Ok(idx)
}
fn extractor() -> PathBuf {
    for dir in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        let path = dir.join(if cfg!(windows) {
            "pdftotext.exe"
        } else {
            "pdftotext"
        });
        if path.is_file() {
            return path;
        }
    }
    #[cfg(windows)]
    for dir in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        if dir.join("git.exe").is_file()
            && let Some(p) = dir.parent()
        {
            let path = p.join("mingw64/bin/pdftotext.exe");
            if path.is_file() {
                return path;
            }
        }
    }
    "pdftotext".into()
}
fn extract(r: &Request) -> Result<Index> {
    ensure!(
        r.size > 0 && r.size <= MAX_PDF && fs::metadata(&r.path)?.len() == r.size,
        "invalid document size"
    );
    let bytes = fs::read(&r.path)?;
    ensure!(
        r.hash.is_empty() || digest(&bytes) == r.hash,
        "document digest mismatch"
    );
    if !bytes.starts_with(b"%PDF-") {
        return Ok(Index::from_text(""));
    }
    let mut child = Command::new(extractor())
        .args(["-q", "-enc", "UTF-8", "-layout"])
        .arg(&r.path)
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start pdftotext")?;
    let stdout = child.stdout.take().context("extractor output")?;
    let reader = thread::spawn(move || {
        let mut b = Vec::new();
        stdout.take(MAX_TEXT + 1).read_to_end(&mut b).map(|_| b)
    });
    let status = match child.wait_timeout(Duration::from_secs(12))? {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            bail!("PDF extraction timeout")
        }
    };
    let data = reader
        .join()
        .map_err(|_| anyhow::anyhow!("extractor output unavailable"))??;
    if !status.success() || data.len() as u64 > MAX_TEXT {
        return Ok(Index::from_text(""));
    }
    Ok(Index::from_text(&String::from_utf8_lossy(&data)))
}
fn handle(root: &Path, op: &str, r: &Request) -> Result<Value> {
    ensure!(!r.chat.is_empty() && !r.sender.is_empty(), "missing scope");
    let scope = root.join(digest(format!("{}\0{}", r.chat, r.sender)));
    let explicit = MENTION.is_match(&r.query) || PAGE.is_match(&r.query);
    if op == "lookup" {
        if r.quote.is_empty() && !explicit {
            return Ok(Value::Null);
        }
        let file = if r.quote.is_empty() {
            "latest".into()
        } else {
            format!("ref-{}", digest(&r.quote))
        };
        let Some(reference) = load::<Reference>(&scope.join(file))? else {
            return Ok(if explicit {
                response("no_match")
            } else {
                Value::Null
            });
        };
        let idx = load::<Index>(&scope.join(format!("{}.json", reference.key)))?;
        return Ok(idx.map_or_else(|| response("unavailable"), |i| i.lookup(&r.query)));
    }
    ensure!(
        op == "begin" || op == "complete",
        "unknown document operation"
    );
    ensure!(
        !r.id.is_empty()
            && (r.hash.is_empty()
                || (r.hash.len() == 64 && r.hash.bytes().all(|c| c.is_ascii_hexdigit()))),
        "invalid document reference"
    );
    fs::create_dir_all(&scope)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(scope.join(".lock"))?;
    lock.lock()?;
    let key = if r.hash.is_empty() {
        format!("event-{}", digest(&r.id))
    } else {
        format!("file-{}", r.hash)
    };
    let reference = Reference {
        key: key.clone(),
        at: r.at,
    };
    let path = scope.join(format!("{key}.json"));
    let ref_path = scope.join(format!("ref-{}", digest(&r.id)));
    if op == "begin" {
        let new = !ref_path.try_exists()?;
        save(&ref_path, &reference)?;
        let latest = scope.join("latest");
        if load::<Reference>(&latest)?.is_none_or(|v| r.at > v.at || (r.at == v.at && new)) {
            save(&latest, &reference)?;
        }
    } else {
        ensure!(
            load::<Reference>(&ref_path)?.is_some_and(|v| v.key == key),
            "document reference changed"
        );
    }
    let use_ocr = specialist_ingest(root, r);
    let query = if use_ocr && r.query.trim().is_empty() {
        "File Processing:"
    } else {
        &r.query
    };
    if let Some(idx) = load::<Index>(&path)?
        && (idx.status == "indexed" || !use_ocr)
    {
        return Ok(idx.lookup(query));
    }
    if r.size == 0 || r.size > MAX_PDF {
        return Ok(response("unavailable"));
    }
    if op == "begin" {
        return Ok(json!({"download":true}));
    }
    let mut idx = extract(r)?;
    if idx.status != "indexed"
        && use_ocr
        && let Ok(ocr) = scan_ocr(&r.path)
    {
        idx = ocr;
    }
    save(&path, &idx)?;
    Ok(idx.lookup(query))
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().collect();
    ensure!(
        args.len() == 3,
        "usage: bullion-documents <index-directory> <operation>"
    );
    let r: Request = serde_json::from_reader(io::stdin().lock())?;
    let v = handle(
        Path::new(&args[1]),
        args[2].to_str().context("operation")?,
        &r,
    )?;
    serde_json::to_writer(io::stdout().lock(), &v)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extracts_bounded_unicode_snippets_and_respects_page() {
        let idx = Index::from_text(&format!("reference\x0c{}", "चाँदी metal ".repeat(1000)));
        let value = idx.lookup("page 2");
        let pages = value["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 3);
        assert!(
            pages
                .iter()
                .all(|p| p["page"] == 2 && p["text"].as_str().unwrap().len() <= SNIPPET_BYTES)
        );
        assert_eq!(idx.lookup("page 3 metal")["status"], "no_match");
        assert_eq!(idx.lookup("unknown")["status"], "no_match");
        assert_eq!(Index::from_text("\x0c").status, "unreadable");
    }
    #[test]
    fn reads_existing_cache_format() {
        let idx: Index =
            serde_json::from_str(r#"{"Status":"unreadable","Chunks":null,"Terms":null}"#).unwrap();
        assert_eq!(idx.lookup("invoice")["status"], "unreadable");
    }
}
