//! Managed deployment: Linux links, Windows owned copies.
use crate::platform::files::validate_component;

pub(crate) fn is_zip_name(name: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        name.rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("zip"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        name.ends_with(".zip")
    }
}

pub(crate) fn validate_name(name: &str) -> Result<(), String> {
    validate_component(name)?;
    if !is_zip_name(name) {
        return Err(format!("Invalid mod filename: {name:?}"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[path = "deployment_linux.rs"]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::{delete_archive, plan_legacy_migration, verify_applied, LegacyPlan};
#[cfg(target_os = "linux")]
pub(crate) fn migrate_legacy(
    storage: &std::path::Path,
    target: &std::path::Path,
    server_bin: &std::path::Path,
    approved: &LegacyPlan,
) -> Result<usize, String> {
    crate::platform::ensure_no_external_server(server_bin)?;
    linux::migrate_legacy(storage, target, approved)
}
#[cfg(target_os = "linux")]
pub(crate) fn apply(
    storage: &std::path::Path,
    target: &std::path::Path,
    active: &std::collections::HashSet<String>,
    server_bin: &std::path::Path,
    expected: &std::collections::HashMap<String, crate::platform::files::FileStamp>,
) -> Result<usize, String> {
    for name in active {
        validate_name(name)?;
        if expected.get(name)
            != Some(
                &crate::platform::files::FileStamp::at(&storage.join(name))
                    .map_err(|e| e.to_string())?,
            )
        {
            return Err(format!("Storage archive changed: {name}; refresh first"));
        }
    }
    crate::platform::ensure_no_external_server(server_bin)?;
    linux::apply(storage, target, active)
}

#[cfg(target_os = "windows")]
#[path = "deployment_windows.rs"]
mod windows;
#[cfg(target_os = "windows")]
pub(crate) use windows::{apply, delete_archive, verify_applied};

#[cfg(any(not(any(target_os = "linux", target_os = "windows")), test))]
mod disabled {
    use std::{collections::HashSet, path::Path};

    pub(crate) fn apply(_: &Path, _: &Path, _: &HashSet<String>) -> Result<usize, String> {
        Err("Mod deployment is not enabled on this platform".into())
    }

    pub(crate) fn delete_archive(_: &Path, _: &Path, _: &str) -> Result<(), String> {
        Err("Mod deletion is not enabled on this platform".into())
    }

    pub(crate) fn verify_applied(_: &Path, _: &Path) -> Result<HashSet<String>, String> {
        Err("Mod deployment is not enabled on this platform".into())
    }

    #[cfg(test)]
    #[test]
    fn disabled_backend_never_changes_files() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("storage");
        let target = dir.path().join("target");
        std::fs::create_dir(&storage).unwrap();
        std::fs::create_dir(&target).unwrap();
        std::fs::write(storage.join("mod.zip"), b"source").unwrap();
        std::fs::write(target.join("manual.zip"), b"foreign").unwrap();
        assert!(apply(&storage, &target, &HashSet::from(["mod.zip".into()])).is_err());
        assert!(delete_archive(&storage, &target, "mod.zip").is_err());
        assert!(verify_applied(&storage, &target).is_err());
        assert_eq!(std::fs::read(storage.join("mod.zip")).unwrap(), b"source");
        assert_eq!(
            std::fs::read(target.join("manual.zip")).unwrap(),
            b"foreign"
        );
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
    }
}
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub(crate) use disabled::{delete_archive, verify_applied};
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub(crate) fn apply(
    storage: &std::path::Path,
    target: &std::path::Path,
    active: &std::collections::HashSet<String>,
    _: &std::path::Path,
    _: &std::collections::HashMap<String, crate::platform::files::FileStamp>,
) -> Result<usize, String> {
    disabled::apply(storage, target, active)
}
