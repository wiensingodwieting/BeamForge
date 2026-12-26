use std::path::PathBuf;

pub(crate) fn resolve() -> Result<PathBuf, String> {
    #[cfg(target_os = "windows")]
    {
        let root = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or("LOCALAPPDATA is not available")?;
        windows_data_dir(&root)
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::current_dir().map_err(|e| e.to_string())
    }
}

#[cfg(target_os = "windows")]
fn windows_data_dir(root: &std::path::Path) -> Result<PathBuf, String> {
    use crate::platform::files;
    use std::{fs, io};
    files::check_trusted_directory_tree(root)?;
    let path = root.join("BeamForge");
    for dir in [&path, &path.join("profiles")] {
        match fs::symlink_metadata(dir) {
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                files::create_private_dir(dir).map_err(|e| e.to_string())?;
            }
            Err(e) => return Err(e.to_string()),
        }
        files::check_trusted_directory_tree(dir)?;
    }
    Ok(path)
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn creates_no_settings_or_profiles_without_user_action() {
        let root = tempfile::tempdir().unwrap();
        let path = windows_data_dir(root.path()).unwrap();
        assert!(path.join("profiles").is_dir());
        assert!(!path.join("config.json").exists());
        assert_eq!(windows_data_dir(root.path()).unwrap(), path);
    }

    #[test]
    fn does_not_follow_existing_junction() {
        let root = tempfile::tempdir().unwrap();
        let foreign = root.path().join("foreign");
        std::fs::create_dir(&foreign).unwrap();
        let output = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink /J BeamForge foreign"])
            .current_dir(root.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        let result = windows_data_dir(root.path());
        std::fs::remove_dir(root.path().join("BeamForge")).unwrap();
        assert!(result.is_err());
        assert!(!foreign.join("profiles").exists());
    }
}
