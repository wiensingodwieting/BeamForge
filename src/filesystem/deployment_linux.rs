//! Managed deployment. Unknown target entries are never removed.
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MANIFEST: &str = ".beamforge-managed.json";
const LOCK: &str = ".beamforge-transaction";
type Links = BTreeMap<String, PathBuf>;
type Result<T> = std::result::Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

use super::validate_name;

fn roots(storage: &Path, target: &Path) -> Result<(PathBuf, PathBuf)> {
    if !storage.is_dir() || !target.is_dir() {
        return Err("Storage and target must be existing directories".into());
    }
    let s = storage.canonicalize().map_err(err)?;
    let t = target.canonicalize().map_err(err)?;
    if s.starts_with(&t) || t.starts_with(&s) {
        return Err("Storage and target must not overlap".into());
    }
    Ok((s, t))
}

fn entry(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(err(e)),
    }
}

fn source(storage: &Path, name: &str) -> Result<PathBuf> {
    validate_name(name)?;
    let p = storage.join(name);
    if !entry(&p)?.is_some_and(|m| m.is_file()) {
        return Err(format!("Not a regular storage file: {name}"));
    }
    if p.canonicalize().map_err(err)? != p {
        return Err(format!("Unexpected source path: {name}"));
    }
    Ok(p)
}

fn matches_link(path: &Path, dest: &Path) -> Result<bool> {
    match entry(path)? {
        Some(m) if m.file_type().is_symlink() => {
            Ok(fs::read_link(path).map_err(err)?.as_path() == dest)
        }
        _ => Ok(false),
    }
}

fn read_manifest(target: &Path, storage: &Path) -> Result<Links> {
    let p = target.join(MANIFEST);
    match entry(&p)? {
        None => Ok(Links::new()),
        Some(m) if m.is_file() && m.len() <= 4 * 1024 * 1024 => {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&p)
                .map_err(err)?;
            let meta = file.metadata().map_err(err)?;
            if !meta.is_file() || meta.len() > 4 * 1024 * 1024 {
                return Err("Invalid deployment manifest".into());
            }
            let mut data = Vec::new();
            file.take(4 * 1024 * 1024 + 1)
                .read_to_end(&mut data)
                .map_err(err)?;
            if data.len() > 4 * 1024 * 1024 {
                return Err("Manifest exceeds limit".into());
            }
            let links: Links = serde_json::from_slice(&data).map_err(err)?;
            for (name, dest) in &links {
                validate_name(name)?;
                if *dest != storage.join(name) {
                    return Err("Manifest belongs to another storage or is invalid".into());
                }
            }
            Ok(links)
        }
        _ => Err("Invalid deployment manifest".into()),
    }
}

// A retained transaction directory is a fail-closed recovery marker. Never
// automatically remove it after a crash or unsuccessful rollback.
fn locked<T>(target: &Path, f: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    let lock = target.join(LOCK);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&lock)
        .map_err(|e| {
            format!("Cannot acquire deployment lock (inspect pending transaction): {e}")
        })?;
    let result = f(&lock);
    if entry(&lock.join("keep"))?.is_some() {
        return result;
    }
    for name in [
        "before.json",
        "after.json",
        "before.present",
        "manifest.new",
    ] {
        let p = lock.join(name);
        if entry(&p)?.is_some() {
            fs::remove_file(p).map_err(err)?;
        }
    }
    if let Err(e) = fs::remove_dir(&lock) {
        return Err(format!(
            "Transaction lock cleanup failed: {e}; outcome: {}",
            if result.is_ok() {
                "committed"
            } else {
                "failed"
            }
        ));
    }
    sync_dir(target).map_err(|e| {
        format!("Transaction cleanup sync failed; inspect deployment before retry: {e}")
    })?;
    result
}

fn sync_dir(path: &Path) -> Result<()> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(err)
}

fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(err)?;
    f.write_all(data).and_then(|_| f.sync_all()).map_err(err)
}

fn refuse_legacy_links(target: &Path, storage: &Path, old: &Links) -> Result<()> {
    // Refuse legacy storage links rather than silently leave old mods active.
    for item in fs::read_dir(target).map_err(err)? {
        let item = item.map_err(err)?;
        if item.file_type().map_err(err)?.is_symlink() {
            let name = item.file_name();
            let dest = fs::read_link(item.path()).map_err(err)?;
            let resolved = if dest.is_absolute() {
                dest
            } else {
                target.join(dest)
            };
            let in_storage = resolved.starts_with(storage)
                || resolved
                    .canonicalize()
                    .is_ok_and(|p| p.starts_with(storage));
            if in_storage && !name.to_str().is_some_and(|n| old.contains_key(n)) {
                return Err(format!(
                    "Unmanaged storage link: {:?}; migrate manually",
                    name
                ));
            }
        }
    }
    Ok(())
}

// Read-only preflight. The persisted manifest, not the GUI draft, is the
// authority for Start. A missing manifest requires an explicit first Apply.
pub(crate) fn verify_applied(storage: &Path, target: &Path) -> Result<HashSet<String>> {
    let (storage, target) = roots(storage, target)?;
    if entry(&target.join(LOCK))?.is_some() {
        return Err("Pending deployment; follow recovery instructions".into());
    }
    if entry(&target.join(MANIFEST))?.is_none() {
        return Err("No applied deployment; select a profile and Apply mods first".into());
    }
    let links = read_manifest(&target, &storage)?;
    for (name, dest) in &links {
        if source(&storage, name)? != *dest || !matches_link(&target.join(name), dest)? {
            return Err(format!("Applied archive or link changed: {name}"));
        }
    }
    refuse_legacy_links(&target, &storage, &links)?;
    // BeamMP enumerates Client independently, including regular files and
    // links outside Storage. Preserve foreign entries but refuse to serve them.
    use std::os::unix::ffi::OsStrExt;
    for entry in fs::read_dir(&target).map_err(err)? {
        let name = entry.map_err(err)?.file_name();
        if name.as_bytes().ends_with(b".zip")
            && !name.to_str().is_some_and(|n| links.contains_key(n))
        {
            return Err(format!(
                "Unmanaged ZIP in Client: {name:?}. Move it out before starting"
            ));
        }
    }
    Ok(links.into_keys().collect())
}

pub(crate) fn apply(storage: &Path, target: &Path, active: &HashSet<String>) -> Result<usize> {
    apply_inner(storage, target, active, || Ok(()))
}

fn apply_inner(
    storage: &Path,
    target: &Path,
    active: &HashSet<String>,
    before_commit: impl FnOnce() -> Result<()>,
) -> Result<usize> {
    let (storage, target) = roots(storage, target)?;
    locked(&target, |lock| {
        let manifest_existed = entry(&target.join(MANIFEST))?.is_some();
        let old = read_manifest(&target, &storage)?;
        let mut new = Links::new();
        for name in active {
            new.insert(name.clone(), source(&storage, name)?);
        }
        for (name, dest) in &old {
            if !matches_link(&target.join(name), dest)? {
                return Err(format!("Managed link changed or missing: {name}"));
            }
        }
        for name in new.keys() {
            if !old.contains_key(name) && entry(&target.join(name))?.is_some() {
                return Err(format!("Unmanaged target entry blocks deployment: {name}"));
            }
        }
        refuse_legacy_links(&target, &storage, &old)?;
        let old_json = serde_json::to_vec_pretty(&old).map_err(err)?;
        let new_json = serde_json::to_vec_pretty(&new).map_err(err)?;
        if old_json.len() > 4 * 1024 * 1024 || new_json.len() > 4 * 1024 * 1024 {
            return Err("Manifest exceeds limit".into());
        }
        write_new(&lock.join("before.json"), &old_json)?;
        write_new(&lock.join("after.json"), &new_json)?;
        write_new(
            &lock.join("before.present"),
            if manifest_existed {
                b"present\n"
            } else {
                b"absent\n"
            },
        )?;
        // Preserve both snapshots even after the commit rename.
        write_new(&lock.join("manifest.new"), &new_json)?;
        write_new(&lock.join("keep"), b"Pending deployment\n")?;
        // No target mutations until the journal and its directory entry are synced.
        sync_dir(lock)?;
        sync_dir(&target)?;
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let change = (|| -> Result<()> {
            for (name, dest) in &new {
                if !old.contains_key(name) {
                    symlink(dest, target.join(name)).map_err(err)?;
                    added.push(name);
                }
            }
            for (name, dest) in &old {
                if !new.contains_key(name) {
                    let p = target.join(name);
                    if !matches_link(&p, dest)? {
                        return Err(format!("Link changed: {name}"));
                    }
                    fs::remove_file(p).map_err(err)?;
                    removed.push(name);
                }
            }
            before_commit()?;
            if entry(&target.join(MANIFEST))?.is_some() != manifest_existed
                || read_manifest(&target, &storage)? != old
            {
                return Err("Deployment manifest changed externally".into());
            }
            sync_dir(&target)?;
            fs::rename(lock.join("manifest.new"), target.join(MANIFEST)).map_err(err)?;
            Ok(())
        })();
        if let Err(e) = change {
            let mut failures = Vec::new();
            for name in removed.into_iter().rev() {
                if let Err(e) = symlink(&old[name], target.join(name)) {
                    failures.push(err(e));
                }
            }
            for name in added.into_iter().rev() {
                let p = target.join(name);
                match matches_link(&p, &new[name]) {
                    Ok(true) => {
                        if let Err(e) = fs::remove_file(p) {
                            failures.push(err(e));
                        }
                    }
                    _ => failures.push(format!("Cannot safely roll back {name}")),
                }
            }
            if failures.is_empty() {
                // If ownership information changed, do not unlock an uncertain state.
                if entry(&target.join(MANIFEST))?.is_some() != manifest_existed
                    || !read_manifest(&target, &storage).is_ok_and(|manifest| manifest == old)
                {
                    return Err(format!(
                        "Deployment rolled back links: {e}; manifest changed, recovery required"
                    ));
                }
                sync_dir(&target)?;
                fs::remove_file(lock.join("keep")).map_err(err)?;
                return Err(format!("Deployment rolled back: {e}"));
            }
            return Err(format!(
                "Deployment failed: {e}; rollback incomplete: {failures:?}; recovery required"
            ));
        }
        // Rename succeeded: do not roll back after this point. A sync failure
        // leaves both snapshots and the lock for manual recovery.
        sync_dir(&target)
            .map_err(|e| format!("Manifest committed but sync failed; recovery required: {e}"))?;
        sync_dir(lock).map_err(|e| {
            format!("Manifest committed but journal sync failed; recovery required: {e}")
        })?;
        fs::remove_file(lock.join("keep")).map_err(err)?;
        Ok(new.len())
    })
}

pub(crate) fn delete_archive(_: &Path, _: &Path, _: &str) -> Result<()> {
    // A single target manifest cannot prove an archive is unreferenced by
    // previously configured targets. No unlink or move is safe here.
    Err("Archive deletion disabled: earlier targets may still depend on it".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let s = tmp.path().join("storage");
        let t = tmp.path().join("target");
        fs::create_dir(&s).unwrap();
        fs::create_dir(&t).unwrap();
        (tmp, s, t)
    }
    fn delete_current(storage: &Path, target: &Path, name: &str) -> Result<()> {
        delete_archive(storage, target, name)
    }
    #[test]
    fn deletion_preserves_replaced_archive() {
        let (_tmp, s, t) = dirs();
        let path = s.join("a.zip");
        fs::write(&path, b"old").unwrap();
        fs::write(s.join("replacement"), b"new contents").unwrap();
        fs::rename(s.join("replacement"), &path).unwrap();
        assert!(delete_archive(&s, &t, "a.zip").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new contents");
        assert!(!t.join(LOCK).exists());
    }
    fn names(n: &[&str]) -> HashSet<String> {
        n.iter().map(|x| x.to_string()).collect()
    }
    #[test]
    fn previous_target_archive_cannot_be_deleted_from_new_target() {
        let (_tmp, s, t) = dirs();
        let other = t.with_file_name("other-target");
        fs::create_dir(&other).unwrap();
        fs::write(s.join("a.zip"), b"keep").unwrap();
        apply(&s, &t, &names(&["a.zip"])).unwrap();
        assert!(delete_archive(&s, &other, "a.zip").is_err());
        assert_eq!(fs::read(t.join("a.zip")).unwrap(), b"keep");
        assert_eq!(fs::read(s.join("a.zip")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
    }

    #[test]
    fn start_preflight_is_read_only_and_uses_applied_manifest() {
        let (_tmp, s, t) = dirs();
        fs::write(s.join("b.zip"), b"b").unwrap();
        assert!(verify_applied(&s, &t).is_err());
        apply(&s, &t, &names(&["b.zip"])).unwrap();
        let before = fs::read(t.join(MANIFEST)).unwrap();
        assert_eq!(verify_applied(&s, &t).unwrap(), names(&["b.zip"]));
        assert_eq!(fs::read(t.join(MANIFEST)).unwrap(), before);
        assert!(!t.join(LOCK).exists());
        fs::create_dir(t.join(LOCK)).unwrap();
        assert!(verify_applied(&s, &t).is_err());
        fs::remove_dir(t.join(LOCK)).unwrap();
        fs::remove_file(s.join("b.zip")).unwrap();
        assert!(verify_applied(&s, &t).is_err());
        assert!(t.join("b.zip").is_symlink());
        assert_eq!(fs::read(t.join(MANIFEST)).unwrap(), before);
    }

    #[test]
    fn deployment_preserves_foreign_entries_and_switches_owned_links() {
        let (_tmp, s, t) = dirs();
        for n in ["a.zip", "b.zip"] {
            fs::write(s.join(n), b"fixture").unwrap();
        }
        fs::write(t.join("manual.zip"), b"keep").unwrap();
        symlink("unrelated", t.join("foreign")).unwrap();
        apply(&s, &t, &names(&["a.zip"])).unwrap();
        apply(&s, &t, &names(&["b.zip"])).unwrap();
        assert!(entry(&t.join("a.zip")).unwrap().is_none());
        assert!(matches_link(&t.join("b.zip"), &s.join("b.zip")).unwrap());
        assert!(verify_applied(&s, &t).is_err());
        assert_eq!(fs::read(t.join("manual.zip")).unwrap(), b"keep");
        fs::remove_file(t.join("manual.zip")).unwrap();
        assert!(verify_applied(&s, &t).is_ok());
        symlink("unrelated", t.join("external.zip")).unwrap();
        assert!(verify_applied(&s, &t).is_err());
        assert!(t.join("foreign").is_symlink());
    }
    #[test]
    fn failed_preflight_preserves_previous_deployment() {
        let (_tmp, s, t) = dirs();
        fs::write(s.join("a.zip"), b"a").unwrap();
        apply(&s, &t, &names(&["a.zip"])).unwrap();
        assert!(apply(&s, &t, &names(&["missing.zip"])).is_err());
        fs::write(s.join("b.zip"), b"b").unwrap();
        fs::write(t.join("b.zip"), b"foreign").unwrap();
        assert!(apply(&s, &t, &names(&["b.zip"])).is_err());
        assert!(t.join("a.zip").is_symlink());
        assert_eq!(fs::read(t.join("b.zip")).unwrap(), b"foreign");
    }
    #[test]
    fn injected_commit_failure_restores_links_and_manifest() {
        let (_tmp, s, t) = dirs();
        for n in ["a.zip", "b.zip"] {
            fs::write(s.join(n), b"fixture").unwrap();
        }
        apply(&s, &t, &names(&["a.zip"])).unwrap();
        let before = fs::read(t.join(MANIFEST)).unwrap();
        assert!(apply_inner(
            &s,
            &t,
            &names(&["b.zip"]),
            || Err("injected failure".into())
        )
        .is_err());
        assert!(t.join("a.zip").is_symlink());
        assert!(entry(&t.join("b.zip")).unwrap().is_none());
        assert_eq!(fs::read(t.join(MANIFEST)).unwrap(), before);
        assert!(!t.join(LOCK).exists());
    }
    #[test]
    fn exact_delete_and_symlink_rejection() {
        let (_tmp, s, t) = dirs();
        fs::write(s.join("a..b.zip"), b"a").unwrap();
        fs::write(s.join("ab.zip"), b"b").unwrap();
        assert!(delete_current(&s, &t, "a..b.zip").is_err());
        assert_eq!(fs::read(s.join("a..b.zip")).unwrap(), b"a");
        assert_eq!(fs::read(s.join("ab.zip")).unwrap(), b"b");
        symlink(s.join("ab.zip"), s.join("alias.zip")).unwrap();
        assert!(delete_archive(&s, &t, "alias.zip").is_err());
        assert!(apply(&s, &t, &names(&["alias.zip"])).is_err());
        assert!(delete_archive(&s, &t, "../ab.zip").is_err());
    }
    #[test]
    fn legacy_links_and_pending_transactions_fail_closed() {
        let (_tmp, s, t) = dirs();
        fs::write(s.join("a.zip"), b"a").unwrap();
        symlink(s.join("a.zip"), t.join("a.zip")).unwrap();
        assert!(apply(&s, &t, &names(&[])).is_err());
        assert!(t.join("a.zip").is_symlink());
        fs::create_dir(t.join(LOCK)).unwrap();
        assert!(delete_current(&s, &t, "a.zip").is_err());
        assert!(s.join("a.zip").is_file());
    }
    #[test]
    fn interrupted_deployment_preserves_both_snapshots_and_blocks_mutations() {
        let (_tmp, s, t) = dirs();
        for n in ["a.zip", "b.zip"] {
            fs::write(s.join(n), b"fixture").unwrap();
        }
        apply(&s, &t, &names(&["a.zip"])).unwrap();
        fs::write(t.join("manual.zip"), b"keep").unwrap();
        let interrupted = std::panic::catch_unwind(|| {
            let _ = apply_inner(&s, &t, &names(&["b.zip"]), || {
                panic!("simulated interrupted transaction")
            });
        });
        assert!(interrupted.is_err());
        let lock = t.join(LOCK);
        let before: Links =
            serde_json::from_slice(&fs::read(lock.join("before.json")).unwrap()).unwrap();
        let after: Links =
            serde_json::from_slice(&fs::read(lock.join("after.json")).unwrap()).unwrap();
        assert!(before.contains_key("a.zip"));
        assert!(after.contains_key("b.zip"));
        assert_eq!(fs::read(lock.join("before.present")).unwrap(), b"present\n");
        assert!(lock.join("keep").is_file());
        assert!(apply(&s, &t, &names(&["a.zip"])).is_err());
        assert!(delete_current(&s, &t, "a.zip").is_err());
        assert!(verify_applied(&s, &t).is_err());
        assert_eq!(fs::read(t.join("manual.zip")).unwrap(), b"keep");
    }
    #[test]
    fn external_manifest_edit_preserves_original_and_retains_journal() {
        let (_tmp, s, t) = dirs();
        for n in ["a.zip", "b.zip"] {
            fs::write(s.join(n), b"fixture").unwrap();
        }
        apply(&s, &t, &names(&["a.zip"])).unwrap();
        let result = apply_inner(&s, &t, &names(&["b.zip"]), || {
            fs::write(t.join(MANIFEST), b"external edit").map_err(err)
        });
        assert!(result.is_err());
        assert_eq!(fs::read(t.join(MANIFEST)).unwrap(), b"external edit");
        assert!(matches_link(&t.join("a.zip"), &s.join("a.zip")).unwrap());
        assert!(entry(&t.join("b.zip")).unwrap().is_none());
        assert!(t.join(LOCK).join("keep").is_file());
        assert!(t.join(LOCK).join("after.json").is_file());
    }
}
