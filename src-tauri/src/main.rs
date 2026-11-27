// Prevents an additional console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = kantoku_lib::daemon::run_from_args(&args) {
        std::process::exit(code);
    }
    if let Some(code) = kantoku_lib::headless::run_from_args(&args) {
        std::process::exit(code);
    }
    kantoku_lib::run();
}
