use super::packing::{Manifest, Page, Pages, from_pages};
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};
use wait_timeout::ChildExt;

const MAX_PAGES: usize = 40;
const MAX_BYTES: u64 = 16 * 1024 * 1024;

fn command(program: &str) -> Command {
    if cfg!(windows) {
        let mut cmd = Command::new("wsl");
        cmd.args(["-d", "Ubuntu", "--exec", program]);
        cmd
    } else {
        Command::new(program)
    }
}

fn output(mut cmd: Command, input: Option<Vec<u8>>) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Poppler and Tesseract must be available on the allocation host")?;
    let input = input.map(|data| {
        let mut stdin = child.stdin.take().unwrap();
        thread::spawn(move || stdin.write_all(&data))
    });
    let mut stdout = child.stdout.take().unwrap().take(MAX_BYTES + 1);
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(bytes)
    });
    if let Some(status) = child.wait_timeout(Duration::from_secs(30))? {
        ensure!(status.success(), "packing-list extraction command failed");
    } else {
        child.kill()?;
        let _ = child.wait();
        bail!("packing-list extraction timed out");
    }
    if let Some(input) = input {
        input
            .join()
            .map_err(|_| anyhow::anyhow!("OCR input failed"))??;
    }
    let bytes = reader
        .join()
        .map_err(|_| anyhow::anyhow!("OCR output failed"))??;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "packing-list extraction exceeded the size limit"
    );
    Ok(bytes)
}

pub fn read(path: &Path) -> Result<Manifest> {
    ensure!(
        path.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf")),
        "provide a packing-list PDF"
    );
    let path = path.canonicalize()?;
    ensure!(
        std::fs::metadata(&path)?.len() <= MAX_BYTES,
        "packing-list PDF exceeds 16 MB"
    );
    let source = path
        .file_name()
        .context("missing PDF name")?
        .to_string_lossy()
        .into_owned();
    let raw_path = path.to_str().context("PDF path is not valid UTF-8")?;
    let file = if cfg!(windows) {
        let mut wslpath = command("wslpath");
        wslpath.arg("-a").arg(raw_path.trim_start_matches(r"\?\"));
        String::from_utf8(output(wslpath, None)?)?.trim().to_owned()
    } else {
        raw_path.to_owned()
    };
    let mut info = command("pdfinfo");
    info.arg(&file).env("LC_ALL", "C");
    let metadata = String::from_utf8(output(info, None)?)?;
    let pages: usize = metadata
        .lines()
        .find_map(|l| l.strip_prefix("Pages:"))
        .context("could not determine the PDF page count")?
        .trim()
        .parse()?;
    ensure!(
        (1..=MAX_PAGES).contains(&pages),
        "use a packing-list PDF of up to {MAX_PAGES} pages"
    );
    let mut extract = command("pdftotext");
    extract.args(["-layout", &file, "-"]);
    let native = String::from_utf8(output(extract, None)?)?;
    let extracted: Vec<_> = native
        .split('\x0c')
        .take(pages)
        .enumerate()
        .map(|(page, text)| Page {
            page: page + 1,
            text: text.into(),
        })
        .collect();
    let complete_text =
        extracted.len() == pages && extracted.iter().all(|p| !p.text.trim().is_empty());
    let initial = from_pages(Pages {
        source: source.clone(),
        pages: extracted,
    })?;
    if complete_text && initial.uncertainties.is_empty() {
        return Ok(initial);
    }
    let mut images = Vec::with_capacity(pages);
    for page in 1..=pages {
        let n = page.to_string();
        let mut render = command("pdftoppm");
        render.args([
            "-f",
            &n,
            "-l",
            &n,
            "-singlefile",
            "-scale-to",
            "2200",
            "-png",
            &file,
        ]);
        images.push(output(render, None)?);
    }
    let total_bytes: usize = images.iter().map(Vec::len).sum();
    ensure!(
        total_bytes <= 64 * 1024 * 1024,
        "packing-list page images exceed the OCR limit"
    );
    let recognize = |mode: &str| -> Result<Manifest> {
        let mut scanned = Vec::with_capacity(pages);
        for (index, image) in images.iter().enumerate() {
            let mut ocr = command("tesseract");
            ocr.args(["stdin", "stdout", "--psm", mode]);
            let text = String::from_utf8(output(ocr, Some(image.clone()))?)?;
            scanned.push(Page {
                page: index + 1,
                text,
            });
        }
        let incomplete = scanned.iter().any(|p| p.text.trim().is_empty());
        let mut manifest = from_pages(Pages {
            source: source.clone(),
            pages: scanned,
        })?;
        if incomplete {
            manifest.uncertainties.push(
                "At least one PDF page was unreadable. Please send a clearer packing list.".into(),
            );
        }
        Ok(manifest)
    };
    let first = recognize("6")?;
    if first.uncertainties.is_empty() {
        return Ok(first);
    }
    let alternative = recognize("4")?;
    if alternative.uncertainties.is_empty()
        && first.bars.iter().all(|bar| {
            alternative
                .bars
                .iter()
                .any(|other| other.id == bar.id && other.kg == bar.kg && other.page == bar.page)
        })
    {
        Ok(alternative)
    } else {
        Ok(first)
    }
}
