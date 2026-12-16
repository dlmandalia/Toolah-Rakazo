use super::*;
use std::{
    io::{BufRead, BufReader},
    process::{Child, ChildStdin},
    sync::mpsc::{self, Receiver},
};
pub trait Sheet {
    fn call(&mut self, tool: &str, args: Value) -> Result<Value>;
}
pub struct Connector {
    child: Child,
    input: ChildStdin,
    messages: Receiver<Value>,
    next: u64,
    thread_id: String,
}
impl Connector {
    pub fn open(cfg: &Value) -> Result<Self> {
        let mut child = command(cfg["codex"].as_str().unwrap_or("codex"))
            .args(["app-server", "--stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (sender, messages) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(output)
                .lines()
                .map_while(std::result::Result::ok)
            {
                let Ok(msg) = serde_json::from_str(&line) else {
                    break;
                };
                if sender.send(msg).is_err() {
                    break;
                }
            }
        });
        let mut conn = Self {
            child,
            input,
            messages,
            next: 0,
            thread_id: String::new(),
        };
        conn.rpc("initialize",json!({"clientInfo":{"name":"bullion_sheet_writer","title":"Bullion Sheet Writer","version":"1"},"capabilities":{"experimentalApi":true}}))?;
        conn.send(json!({"method":"initialized"}))?;
        let value = conn.rpc("thread/start", json!({"ephemeral":true}))?;
        conn.thread_id = field(&value["thread"], "id")?.into();
        Ok(conn)
    }
    fn send(&mut self, msg: Value) -> Result<()> {
        serde_json::to_writer(&mut self.input, &msg)?;
        self.input.write_all(b"\n")?;
        self.input.flush()?;
        Ok(())
    }
    fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        self.send(json!({"id":self.next,"method":method,"params":params}))?;
        let deadline = std::time::Instant::now() + Duration::from_secs(50);
        loop {
            let msg = self
                .messages
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))?;
            if msg["id"] != self.next || msg.get("method").is_some() {
                continue;
            }
            if let Some(e) = msg.get("error") {
                bail!("connector error: {}", e["message"])
            }
            return msg
                .get("result")
                .cloned()
                .context("missing connector result");
        }
    }
}
impl Sheet for Connector {
    fn call(&mut self, tool: &str, args: Value) -> Result<Value> {
        let msg=self.rpc("mcpServer/tool/call",json!({"threadId":self.thread_id,"server":"codex_apps","tool":format!("google_drive.{tool}"),"arguments":args}))?;
        if msg["isError"] == true {
            bail!(
                "sheet connector: {}",
                msg["content"]
                    .to_string()
                    .chars()
                    .take(400)
                    .collect::<String>()
            )
        }
        Ok(msg["structuredContent"].clone())
    }
}
impl Drop for Connector {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
