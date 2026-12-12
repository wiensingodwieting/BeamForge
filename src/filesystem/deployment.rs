//! Deployment API: Linux implementation; Windows mutations remain disabled.
use crate::platform::files::validate_component;

pub(crate) fn validate_name(name: &str) -> Result<(), String> {
    validate_component(name)?;
    if !name.ends_with(".zip") {
        return Err(format!("Invalid mod filename: {name:?}"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[path = "deployment_linux.rs"]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::{apply, delete_archive, verify_applied};

#[cfg(any(not(target_os = "linux"), test))]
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
#[cfg(not(target_os = "linux"))]
pub(crate) use disabled::{apply, delete_archive, verify_applied};
