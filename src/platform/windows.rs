use std::path::Path;
use std::process::Command;

pub(super) fn server_command(bin: &Path) -> Result<Command, String> {
    if !bin.extension().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case("exe")) {
        return Err("Select a native BeamMP Server .exe; batch scripts are not supported".into());
    }
    Ok(Command::new(bin))
}

pub(super) fn ensure_no_external_server() -> Result<(), String> {
    // Deliberately fail closed until Windows process discovery and filesystem
    // deployment are implemented and tested on a native Windows runner.
    Err("Windows deployment is not enabled yet".into())
}
