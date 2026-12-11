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

fn main() -> Result<(), slint::PlatformError> {
    gui::run()
}
