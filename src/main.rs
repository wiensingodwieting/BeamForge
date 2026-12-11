mod app;
mod config;
mod filesystem;
mod gui;
mod mods;
mod platform;
mod profiles;
mod server;
#[path = "app/worker.rs"]
mod worker;

slint::include_modules!();

fn main() -> std::process::ExitCode {
    // Keep the guard alive until the GUI and its state have been dropped.
    #[cfg(target_os = "linux")]
    let _instance_guard = match platform::instance::acquire() {
        Ok(guard) => guard,
        Err(error) => {
            eprintln!(
                "Cannot acquire BeamForge instance guard: {error}. Close the other instance first."
            );
            return std::process::ExitCode::FAILURE;
        }
    };
    match gui::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Cannot run BeamForge: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
