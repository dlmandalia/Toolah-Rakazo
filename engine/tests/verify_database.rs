use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!("bullion-verify-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn booking_executable() -> Command {
    Command::new(
        env::var_os("BULLION_TEST_EXE")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_bullion-demo").into()),
    )
}

fn process(ledger: &Path, event: &Value) -> Value {
    let mut child = booking_executable()
        .arg("process")
        .arg(ledger)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write!(child.stdin.take().unwrap(), "{event}").unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}

fn count(ledger: &Path) -> i64 {
    Connection::open_with_flags(ledger, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row("SELECT count(*) FROM events", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn executable_verifies_booking_retries_and_restored_ledger() {
    let folder = TestDirectory::new();
    let ledger = folder.0.join("test.db");
    let event =
        json!({"chat":"demo-booking","id":"1","sender":"tester","text":"2 peti -1100 demo metals"});
    let first = process(&ledger, &event);
    assert_eq!(first["status"], "demo_booked");

    thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                for _ in 0..2 {
                    assert_eq!(
                        process(&ledger, &event),
                        json!({"status":"duplicate","original":first})
                    );
                }
            });
        }
    });
    assert_eq!(count(&ledger), 1);

    for (id, field, value, result_field, expected) in [
        (
            "1",
            "text",
            json!("3 peti -1100 demo metals"),
            "reason",
            "id_conflict",
        ),
        (
            "2",
            "text",
            json!("purchase 1 peti"),
            "reason",
            "supplier_purchase",
        ),
        ("3", "chat", json!("real"), "status", "ignored"),
        ("4", "text", json!("packing list"), "owner", "Guha"),
        ("5", "quoted", json!(true), "status", "review"),
        ("6", "edited", json!(true), "status", "review"),
    ] {
        let mut input = event.clone();
        input["id"] = json!(id);
        input[field] = value;
        assert_eq!(
            process(&ledger, &input)[result_field],
            expected,
            "event {id}"
        );
    }

    let snapshots: Vec<_> = fs::read_dir(ledger.with_extension("snapshots"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "db"))
        .collect();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(count(&snapshots[0]), 0);

    let backup = folder.0.join("backup.db");
    let result = booking_executable()
        .arg("backup")
        .arg(&ledger)
        .arg(&backup)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(count(&ledger), 5);
    assert_eq!(count(&backup), 5);

    for (index, (text, expected)) in [
        ("1 peti demo metals-3900", "demo_booked"),
        (
            "1 peti -3200 demo metals and 1 peti -3300 dm test",
            "review",
        ),
        ("supplier packing list 2 bars", "review"),
        ("MCX 152038 demo metals", "review"),
        ("-2500", "review"),
        ("1", "review"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut input = event.clone();
        input["id"] = json!(format!("fresh-{index}"));
        input["text"] = json!(text);
        assert_eq!(process(&ledger, &input)["status"], expected, "{text}");
    }
    assert_eq!(
        process(&backup, &event),
        json!({"status":"duplicate","original":first})
    );
}
