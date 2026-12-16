#![windows_subsystem = "windows"]

mod api;
mod db;
mod fetch;
mod textures;
mod ui;
#[cfg(test)]
mod ui_tests;
mod win;

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mut fetch_only = false;
    let mut daily = None;
    let mut limit = None;
    let mut root = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fetch" => fetch_only = true,
            "--daily" => daily = args.next().map(|v| v == "on"),
            "--limit" => limit = args.next().and_then(|n| n.parse().ok()),
            "--vault" => root = args.next().map(PathBuf::from),
            _ => {}
        }
    }
    // The vault is wherever the .exe sits, so the folder can be moved as a whole.
    let root = root
        .or_else(|| Some(std::env::current_exe().ok()?.parent()?.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    if let Some(on) = daily {
        match win::set_daily_task(&root, on) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        }
    } else if fetch_only {
        match fetch::run_headless(&root, limit) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        }
    } else {
        match ui::run(root) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        }
    }
}
