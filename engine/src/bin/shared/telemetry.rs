pub fn footer(
    queued: Option<i64>,
    started: Option<i64>,
    ready: Option<i64>,
    tokens: Option<i64>,
) -> String {
    let elapsed = |start: Option<i64>, end: Option<i64>| {
        Some(end?.checked_sub(start?)?.max(0) as f64 / 1000.)
    };
    let timing = match (
        elapsed(queued, started),
        elapsed(started, ready),
        elapsed(queued, ready),
    ) {
        (Some(wait), Some(work), Some(total)) => {
            format!("{total:.2} s to confirmation · {wait:.2} s queued · {work:.2} s processing")
        }
        (_, Some(work), _) => format!("{work:.2} s processing"),
        (_, _, Some(total)) => format!("{total:.2} s to reply dispatch"),
        _ => "Processing time unavailable".into(),
    };
    let usage = match tokens {
        Some(n) if n >= 50_000 => format!("🔥 {n} AI tokens"),
        Some(n) if n >= 0 => format!("{n} AI tokens"),
        _ => "AI tokens not yet reported".into(),
    };
    format!("\n\n⏱️ {timing}\n🧮 {usage}")
}
