mod app;
mod config;
mod filesystem;
mod gui;
mod launch;
mod mods;
mod platform;
mod profiles;
mod server;
#[path = "app/worker.rs"]
mod worker;

slint::include_modules!();

fn main() -> std::process::ExitCode {
    // Read-only diagnostics bypass GUI, profile/config initialization and the
    // single-instance socket. Do not use these commands as a trust decision.
    let mut args = std::env::args_os().skip(1);
    if let Some(mode) = args.next() {
        let mode = mode.to_str();
        if mode == Some("--version") {
            if args.next().is_some() {
                eprintln!("--version takes no arguments");
                return std::process::ExitCode::FAILURE;
            }
            println!("BeamForge {}", env!("CARGO_PKG_VERSION"));
            return std::process::ExitCode::SUCCESS;
        }
        if !matches!(mode, Some("--check-archive" | "--verify-archive")) {
            eprintln!(
                "Usage: beamforge [--version | --check-archive PATH | --verify-archive PATH]"
            );
            return std::process::ExitCode::FAILURE;
        }
        let Some(path) = args.next() else {
            eprintln!("Missing ZIP path");
            return std::process::ExitCode::FAILURE;
        };
        if args.next().is_some() {
            eprintln!("Expected exactly one ZIP path");
            return std::process::ExitCode::FAILURE;
        }
        let path = std::path::Path::new(&path);
        let result = if mode == Some("--check-archive") {
            mods::archive::open(path).map(|archive| {
                format!(
                    "STRUCTURE OK: {} entries; payloads not verified",
                    archive.len()
                )
            })
        } else {
            mods::archive::verify_payloads(path).map(|(entries, bytes)| {
                format!("PAYLOAD CHECK OK: {entries} entries; {bytes} decoded bytes")
            })
        };
        #[cfg(target_os = "linux")]
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            if let Some(peak) = status.lines().find(|line| line.starts_with("VmHWM:")) {
                eprintln!("{peak}");
            }
        }
        return match result {
            Ok(message) => {
                println!("{message}");
                std::process::ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Archive rejected: {error:?}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    // Keep the guard alive until the GUI and its state have been dropped.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let _instance_guard = match platform::instance::acquire() {
        Ok(guard) => guard,
        Err(error) => {
            eprintln!(
                "Cannot acquire BeamForge instance guard: {error}. Close the other instance first."
            );
            return std::process::ExitCode::FAILURE;
        }
    };
    let data_dir = match config::data_dir::resolve() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Cannot open BeamForge data directory: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    match gui::run(&data_dir) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Cannot run BeamForge: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
