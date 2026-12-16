//! Deterministic silver allocation for any Toolah platform's own booking ledger.
#[path = "allocation/packing.rs"]
mod packing;
#[path = "allocation/pdf.rs"]
mod pdf;
#[path = "../contact_directory.rs"]
mod contact_directory;
#[path = "allocation/planner.rs"]
mod planner;
#[path = "allocation/whatsapp_trial.rs"]
mod whatsapp_trial;
#[path = "allocation/workbook.rs"]
mod workbook;

use anyhow::{Context, Result, bail, ensure};
use std::{env, io, path::Path};

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let stdout = io::stdout().lock();
    match args.as_slice() {
        [command] if command == "packing-list" => {
            let pages = serde_json::from_reader(io::stdin().lock())?;
            serde_json::to_writer_pretty(stdout, &packing::from_pages(pages)?)?;
        }
        [command, file] if command == "packing-list-pdf" => {
            serde_json::to_writer_pretty(stdout, &pdf::read(Path::new(file))?)?;
        }
        [command] if command == "interpret" => {
            let text: String = serde_json::from_reader(io::stdin().lock())?;
            serde_json::to_writer_pretty(stdout, &planner::command_requests(&text)?)?;
        }
        [command] if command == "fixing" => {
            let reply = serde_json::from_reader(io::stdin().lock())?;
            serde_json::to_writer_pretty(stdout, &planner::interpret_fixing(reply)?)?;
        }
        [command, config] if command == "whatsapp-trial" => {
            let event = serde_json::from_reader(io::stdin().lock())?;
            serde_json::to_writer(stdout, &whatsapp_trial::handle(Path::new(config), event)?)?;
        }
        [command] if command == "plan" => {
            let input = serde_json::from_reader(io::stdin().lock())?;
            serde_json::to_writer_pretty(stdout, &planner::plan(input)?)?;
        }
        [command, template, output] if command == "workbook" => {
            let input = serde_json::from_reader(io::stdin().lock())?;
            let plan = planner::plan(input)?;
            let output = Path::new(output);
            ensure!(
                output.extension().is_some_and(|e| e == "xlsx"),
                "use an .xlsx output path"
            );
            workbook::write(Path::new(template), output, &plan)
                .context("could not create allocation workbook")?;
        }
        _ => bail!(
            "use packing-list, packing-list-pdf <input.pdf>, interpret, fixing, plan, or workbook <template.xlsx> <output.xlsx>; pass JSON on stdin"
        ),
    }
    Ok(())
}
