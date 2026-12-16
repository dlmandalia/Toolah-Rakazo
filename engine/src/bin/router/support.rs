use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use wait_timeout::ChildExt;

pub fn hash(input: &str) -> String {
    format!("{:x}", Sha256::digest(input.as_bytes()))
}
pub fn b64(input: &str) -> String {
    STANDARD.encode(input.as_bytes())
}
pub fn millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
pub fn utc() -> String {
    chrono::DateTime::from_timestamp_millis(millis() as i64)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
pub fn config(root: &Path, name: &str) -> Result<Value> {
    let data = match fs::read_to_string(root.join(name)) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Null),
        Err(e) => return Err(e.into()),
    };
    Ok(serde_json::from_str(data.trim_start_matches('\u{feff}'))?)
}
pub fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .ok_or_else(|| format!("Missing string {key}").into())
}
pub fn group(id: &str, chat: &Value) -> bool {
    chat.as_str()
        .is_some_and(|g| id.starts_with(&format!("wa-{g}-")))
}
pub fn connect(root: &Path, name: &str) -> Result<Connection> {
    let db = Connection::open(root.join(name))?;
    db.busy_timeout(Duration::from_secs(30))?;
    Ok(db)
}
pub fn command(args: &[String], input: &str, secs: u64) -> Result<String> {
    let (program, args) = args.split_first().ok_or("Empty command")?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("Missing stdin")?;
    let mut stdout = child.stdout.take().ok_or("Missing stdout")?;
    let mut stderr = child.stderr.take().ok_or("Missing stderr")?;
    let bytes = input.as_bytes().to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&bytes));
    let out = std::thread::spawn(move || {
        let mut b = Vec::new();
        stdout.read_to_end(&mut b).map(|_| b)
    });
    let err = std::thread::spawn(move || {
        let mut b = Vec::new();
        stderr.read_to_end(&mut b).map(|_| b)
    });
    let Some(status) = child.wait_timeout(Duration::from_secs(secs))? else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("{program} timeout").into());
    };
    let errors = err.join().map_err(|_| "stderr reader failed")??;
    if !status.success() {
        return Err(format!("{program} {status}: {}", String::from_utf8_lossy(&errors)).into());
    }
    writer.join().map_err(|_| "stdin writer failed")??;
    Ok(
        String::from_utf8(out.join().map_err(|_| "stdout reader failed")??)?
            .trim()
            .to_string(),
    )
}
pub fn sibling(name: &str) -> Result<String> {
    let exe = std::env::current_exe()?.with_file_name(OsString::from(format!(
        "{name}{}",
        std::env::consts::EXE_SUFFIX
    )));
    Ok(exe.to_string_lossy().into_owned())
}
pub fn call(name: &str, action: &str, input: &Value) -> Result<Value> {
    Ok(serde_json::from_str(&command(
        &[sibling(name)?, action.into()],
        &input.to_string(),
        100,
    )?)?)
}
pub fn domain(action: &str, input: Value) -> Result<Value> {
    call("bullion-demo", action, &input)
}
pub fn programs() -> Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("Missing LOCALAPPDATA")?)
            .join("Programs"),
    )
}
pub fn openbot() -> Result<String> {
    Ok(programs()?
        .join("OpenBot/resources/cli/openbot-cli.mjs")
        .to_string_lossy()
        .into_owned())
}
pub fn ascii_json(v: &Value) -> String {
    // Existing delivery uniqueness and reviewer identifiers use Python's ASCII compact JSON.
    let mut out = String::new();
    for ch in v.to_string().chars() {
        if ch.is_ascii() && ch != '\u{7f}' {
            out.push(ch)
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}
pub fn start_container(route: &[String]) -> Result<()> {
    let flag = route
        .iter()
        .position(|x| x == "-i")
        .ok_or("Missing docker -i")?;
    let container = route.get(flag + 1).ok_or("Missing docker container")?;
    let docker = route
        .iter()
        .position(|x| x == "docker")
        .ok_or("Missing docker")?;
    let exec = route[docker..]
        .iter()
        .position(|x| x == "exec")
        .ok_or("Missing docker exec")?
        + docker;
    let mut cmd = route[..exec].to_vec();
    cmd.extend(["start".into(), container.clone()]);
    command(&cmd, "", 20)?;
    Ok(())
}
