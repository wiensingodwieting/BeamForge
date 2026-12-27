//! Managed deployment. Unknown target entries are never removed.
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MANIFEST: &str = ".beamforge-managed.json";
const LOCK: &str = ".beamforge-transaction";
type Links = BTreeMap<String, PathBuf>;
type Result<T> = std::result::Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

use super::validate_name;
use crate::platform::files::{self, FileStamp};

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LegacyPlan {
    storage: PathBuf,
    target: PathBuf,
    storage_id: (u64, u64),
    target_id: (u64, u64),
    links: BTreeMap<String, LegacyLink>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LegacyLink {
    destination: PathBuf,
    link_id: (u64, u64, i64, i64),
    source_stamp: FileStamp,
}

impl LegacyPlan {
    pub(crate) fn confirmation(&self) -> String {
        fn short(value: String, limit: usize) -> String {
            if value.chars().count() <= limit {
                return value;
            }
            let half = (limit - 1) / 2;
            let head: String = value.chars().take(half).collect();
            let tail: String = value
                .chars()
                .rev()
                .take(half)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            format!("{head}…{tail}")
        }
        let examples = self
            .links
            .keys()
            .take(3)
            .map(|name| short(format!("{name:?}"), 48))
            .collect::<Vec<_>>()
            .join(", ");
        let rest = self.links.len().saturating_sub(3);
        let examples = if rest == 0 {
            examples
        } else {
            format!("{examples}, and {rest} more")
        };
        format!(
            "Register {} existing ZIP symlinks as managed?\nClient: {}\nStorage: {}\nExamples: {}.\nThis changes only the manifest. Confirm only if you recognize the old deployment. Press Apply again to change active links; source ZIPs and profiles stay unchanged.",
            self.links.len(),
            short(format!("{:?}", self.target), 96),
            short(format!("{:?}", self.storage), 96),
            examples
        )
    }
}

fn directory_identity(path: &Path) -> Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path).map_err(err)?;
    // SAFETY: geteuid has no arguments.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
        return Err(format!(
            "Migration requires private user-owned Storage and Client: {}",
            path.display()
        ));
    }
    Ok((meta.dev(), meta.ino()))
}

// The old 0.3.x deployer used canonical absolute paths and same-named ZIP links.
// Mere existence, file size, and symlink resolution through an alias do not establish ownership.
fn inspect_legacy(storage: &Path, target: &Path) -> Result<Option<LegacyPlan>> {
    let uid = unsafe { libc::geteuid() };
    let mut links = BTreeMap::new();
    let mut blocked = None;
    for (index, item) in fs::read_dir(target).map_err(err)?.enumerate() {
        if index >= 100_000 {
            return Err("Client entry limit exceeded; review and migrate manually".into());
        }
        let item = item.map_err(err)?;
        let file_name = item.file_name();
        let path = item.path();
        let meta = item.file_type().map_err(err)?;
        if !file_name.as_bytes().ends_with(b".zip") {
            if meta.is_symlink() {
                let raw = fs::read_link(&path).map_err(err)?;
                let resolved = if raw.is_absolute() {
                    raw
                } else {
                    target.join(raw)
                };
                if resolved.starts_with(storage)
                    || resolved
                        .canonicalize()
                        .is_ok_and(|p| p.starts_with(storage))
                {
                    blocked.get_or_insert_with(|| format!("non-ZIP storage link {file_name:?}"));
                }
            }
            continue;
        }
        let Some(name) = file_name.to_str() else {
            blocked.get_or_insert_with(|| format!("non-Unicode ZIP name {file_name:?}"));
            continue;
        };
        if validate_name(name).is_err() || !meta.is_symlink() {
            blocked.get_or_insert_with(|| format!("not a legacy ZIP symlink: {file_name:?}"));
            continue;
        }
        let destination = storage.join(name);
        // Compare raw link bytes, never canonicalize an unfamiliar destination into ownership.
        if fs::read_link(&path).map_err(err)?.as_os_str() != destination.as_os_str() {
            blocked
                .get_or_insert_with(|| format!("relative or foreign ZIP symlink: {file_name:?}"));
            continue;
        }
        let link_meta = fs::symlink_metadata(&path).map_err(err)?;
        if !link_meta.file_type().is_symlink() || link_meta.uid() != uid {
            blocked
                .get_or_insert_with(|| format!("ZIP link not owned by this user: {file_name:?}"));
            continue;
        }
        let source_meta = match fs::symlink_metadata(&destination) {
            Ok(meta)
                if meta.is_file()
                    && (meta.uid() == uid || meta.uid() == 0)
                    && meta.mode() & 0o022 == 0 =>
            {
                meta
            }
            _ => {
                blocked.get_or_insert_with(|| {
                    format!("missing, linked, or unsafe source for {file_name:?}")
                });
                continue;
            }
        };
        let source_stamp = FileStamp::from_metadata(&source_meta).map_err(err)?;
        let link_id = (
            link_meta.dev(),
            link_meta.ino(),
            link_meta.ctime(),
            link_meta.ctime_nsec(),
        );
        if links.len() >= 4096 {
            return Err("Legacy ZIP link limit exceeded; review and migrate manually".into());
        }
        links.insert(
            name.to_owned(),
            LegacyLink {
                destination,
                link_id,
                source_stamp,
            },
        );
    }
    if links.is_empty() {
        return Ok(None);
    }
    if let Some(reason) = blocked {
        return Err(format!("Legacy migration refused: {reason}. Back up and review Client without touching Storage."));
    }
    files::check_trusted_directory_tree(storage)?;
    files::check_trusted_directory_tree(target)?;
    let plan = LegacyPlan {
        storage: storage.to_owned(),
        target: target.to_owned(),
        storage_id: directory_identity(storage)?,
        target_id: directory_identity(target)?,
        links,
    };
    Ok(Some(plan))
}

pub(crate) fn plan_legacy_migration(storage: &Path, target: &Path) -> Result<Option<LegacyPlan>> {
    let (canonical_storage, canonical_target) = roots(storage, target)?;
    if entry(&canonical_target.join(MANIFEST))?.is_some()
        || entry(&canonical_target.join(LOCK))?.is_some()
    {
        return Ok(None);
    }
    let plan = inspect_legacy(&canonical_storage, &canonical_target)?;
    if plan.is_some() {
        // Reject aliases/detours in configured paths before offering migration.
        files::check_trusted_directory_tree(storage)?;
        files::check_trusted_directory_tree(target)?;
        if storage != canonical_storage || target != canonical_target {
            return Err(
                "Select canonical absolute Storage and Client paths before migration".into(),
            );
        }
    }
    Ok(plan)
}

// Publish only the agreed manifest. This does not add or remove any Client link.
pub(crate) fn migrate_legacy(
    storage: &Path,
    target: &Path,
    approved: &LegacyPlan,
) -> Result<usize> {
    let (canonical_storage, canonical_target) = roots(storage, target)?;
    if storage != canonical_storage
        || target != canonical_target
        || approved.storage != canonical_storage
        || approved.target != canonical_target
    {
        return Err("Migration paths changed; review again".into());
    }
    files::check_trusted_directory_tree(storage)?;
    files::check_trusted_directory_tree(target)?;
    if directory_identity(storage)? != approved.storage_id
        || directory_identity(target)? != approved.target_id
    {
        return Err("Migration directory changed; review again".into());
    }
    locked(target, |lock| {
        let manifest = target.join(MANIFEST);
        if entry(&manifest)?.is_some()
            || inspect_legacy(storage, target)?.as_ref() != Some(approved)
        {
            return Err("Legacy deployment changed; review again".into());
        }
        let links: Links = approved
            .links
            .iter()
            .map(|(name, link)| (name.clone(), link.destination.clone()))
            .collect();
        let bytes = serde_json::to_vec_pretty(&links).map_err(err)?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err("Manifest exceeds limit".into());
        }
        write_new(&lock.join("before.json"), b"{}")?;
        write_new(&lock.join("before.present"), b"absent\n")?;
        write_new(&lock.join("after.json"), &bytes)?;
        let stage = lock.join("manifest.new");
        write_new(&stage, &bytes)?;
        write_new(&lock.join("keep"), b"Pending legacy manifest migration\n")?;
        sync_dir(lock)?;
        sync_dir(target)?;
        if entry(&manifest)?.is_some()
            || inspect_legacy(storage, target)?.as_ref() != Some(approved)
        {
            return Err("Legacy deployment changed during migration; inspect the journal".into());
        }
        // Creating a hard link to a private staged file is atomic and cannot overwrite.
        fs::hard_link(&stage, &manifest).map_err(|e| {
            format!("Cannot publish legacy manifest without overwriting; inspect the journal: {e}")
        })?;
        sync_dir(target).map_err(|e| {
            format!("Migration manifest published but sync failed; inspect the journal: {e}")
        })?;
        sync_dir(lock)?;
        fs::remove_file(lock.join("keep")).map_err(err)?;
        Ok(links.len())
    })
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
                return Err(format!(
                    "Unmanaged target entry blocks deployment: {name}. This entry is not managed; review Client or back it up outside Client. Storage archives are unchanged."
                ));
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
    #[test]
    fn explicit_legacy_registration_preserves_links_until_normal_apply() {
        let (_tmp, s, t) = dirs();
        for name in ["a.zip", "b.zip", "c.zip"] {
            fs::write(s.join(name), name.as_bytes()).unwrap();
        }
        symlink(s.join("a.zip"), t.join("a.zip")).unwrap();
        symlink(s.join("b.zip"), t.join("b.zip")).unwrap();
        let a_inode = fs::symlink_metadata(t.join("a.zip")).unwrap().ino();
        let b_inode = fs::symlink_metadata(t.join("b.zip")).unwrap().ino();
        let selected = names(&["b.zip", "c.zip"]);
        let expected = selected
            .iter()
            .map(|name| (name.clone(), FileStamp::at(&s.join(name)).unwrap()))
            .collect();
        let fake_server = s.join("not-a-server");
        // The same backend entry point used by the application must still refuse
        // the unconfirmed/unmanaged legacy layout.
        let err = super::super::apply(&s, &t, &selected, &fake_server, &expected).unwrap_err();
        assert!(err.contains("Unmanaged target entry blocks deployment"));
        assert!(verify_applied(&s, &t).is_err());
        let plan = plan_legacy_migration(&s, &t).unwrap().unwrap();
        assert_eq!(plan.links.len(), 2);
        assert!(!t.join(MANIFEST).exists());
        assert!(!t.join(LOCK).exists());
        assert_eq!(
            super::super::migrate_legacy(&s, &t, &fake_server, &plan).unwrap(),
            2
        );
        assert_eq!(verify_applied(&s, &t).unwrap(), names(&["a.zip", "b.zip"]));
        assert_eq!(
            fs::symlink_metadata(t.join("a.zip")).unwrap().ino(),
            a_inode
        );
        assert_eq!(
            fs::symlink_metadata(t.join("b.zip")).unwrap().ino(),
            b_inode
        );
        assert!(!t.join("c.zip").exists());
        assert!(plan_legacy_migration(&s, &t).unwrap().is_none());
        // Apply is a distinct operation and uses the original deployment path.
        assert_eq!(
            super::super::apply(&s, &t, &selected, &fake_server, &expected).unwrap(),
            2
        );
        assert_eq!(verify_applied(&s, &t).unwrap(), selected);
        assert!(entry(&t.join("a.zip")).unwrap().is_none());
        assert_eq!(
            fs::symlink_metadata(t.join("b.zip")).unwrap().ino(),
            b_inode
        );
        assert_eq!(fs::read_link(t.join("c.zip")).unwrap(), s.join("c.zip"));
        assert!(!t.join(LOCK).exists());
        for name in ["a.zip", "b.zip", "c.zip"] {
            assert_eq!(fs::read(s.join(name)).unwrap(), name.as_bytes());
        }
    }

    #[test]
    fn mixed_legacy_layouts_are_never_migrated() {
        for kind in [
            "regular",
            "external",
            "relative",
            "wrong-name",
            "dangling",
            "source-link",
            "directory",
            "nonzip",
        ] {
            let (_tmp, s, t) = dirs();
            fs::write(s.join("a.zip"), b"original").unwrap();
            symlink(s.join("a.zip"), t.join("a.zip")).unwrap();
            let blocked = if kind == "nonzip" {
                t.join("manual")
            } else {
                t.join("b.zip")
            };
            match kind {
                "regular" => fs::write(&blocked, b"foreign").unwrap(),
                "external" => {
                    let other = s.parent().unwrap().join("other.zip");
                    fs::write(&other, b"foreign").unwrap();
                    symlink(other, &blocked).unwrap();
                }
                "relative" => {
                    fs::write(s.join("b.zip"), b"keep").unwrap();
                    symlink("../storage/b.zip", &blocked).unwrap();
                }
                "wrong-name" | "nonzip" => symlink(s.join("a.zip"), &blocked).unwrap(),
                "dangling" => symlink(s.join("b.zip"), &blocked).unwrap(),
                "source-link" => {
                    symlink(s.join("a.zip"), s.join("b.zip")).unwrap();
                    symlink(s.join("b.zip"), &blocked).unwrap();
                }
                "directory" => fs::create_dir(&blocked).unwrap(),
                _ => unreachable!(),
            }
            let blocked_meta = fs::symlink_metadata(&blocked).unwrap();
            assert!(plan_legacy_migration(&s, &t).is_err(), "{kind}");
            assert!(apply(&s, &t, &names(&["a.zip"])).is_err());
            assert!(!t.join(MANIFEST).exists(), "{kind}");
            assert!(!t.join(LOCK).exists(), "{kind}");
            assert_eq!(
                fs::symlink_metadata(&blocked).unwrap().ino(),
                blocked_meta.ino()
            );
            assert_eq!(fs::read(s.join("a.zip")).unwrap(), b"original");
            assert_eq!(fs::read_link(t.join("a.zip")).unwrap(), s.join("a.zip"));
        }
    }

    #[test]
    fn lone_unmanaged_collision_is_never_adopted() {
        for kind in ["regular", "foreign", "dangling", "relative"] {
            let (_tmp, s, t) = dirs();
            fs::write(s.join("a.zip"), b"source").unwrap();
            let p = t.join("a.zip");
            match kind {
                "regular" => fs::write(&p, b"foreign").unwrap(),
                "foreign" => {
                    fs::write(s.join("b.zip"), b"source b").unwrap();
                    symlink(s.join("b.zip"), &p).unwrap();
                }
                "dangling" => symlink(s.join("missing.zip"), &p).unwrap(),
                "relative" => symlink("../storage/a.zip", &p).unwrap(),
                _ => unreachable!(),
            }
            let before = fs::symlink_metadata(&p).unwrap();
            assert!(plan_legacy_migration(&s, &t).unwrap().is_none(), "{kind}");
            assert!(apply(&s, &t, &names(&["a.zip"])).is_err(), "{kind}");
            assert!(verify_applied(&s, &t).is_err());
            assert_eq!(fs::symlink_metadata(&p).unwrap().ino(), before.ino());
            assert_eq!(fs::read(s.join("a.zip")).unwrap(), b"source");
            assert!(!t.join(MANIFEST).exists());
        }
    }

    #[test]
    fn stale_approval_manifest_or_pending_transaction_never_overwrite() {
        for change in [
            "source",
            "link",
            "extra-link",
            "manifest",
            "pending",
            "root",
        ] {
            let (_tmp, s, t) = dirs();
            fs::write(s.join("a.zip"), b"original").unwrap();
            symlink(s.join("a.zip"), t.join("a.zip")).unwrap();
            let approved = plan_legacy_migration(&s, &t).unwrap().unwrap();
            match change {
                "source" => {
                    fs::write(s.join("replacement"), b"original").unwrap();
                    fs::rename(s.join("replacement"), s.join("a.zip")).unwrap();
                }
                "link" => {
                    symlink(s.join("a.zip"), t.join("replacement")).unwrap();
                    fs::rename(t.join("replacement"), t.join("a.zip")).unwrap();
                }
                "extra-link" => {
                    fs::write(s.join("b.zip"), b"b").unwrap();
                    symlink(s.join("b.zip"), t.join("b.zip")).unwrap();
                }
                "manifest" => fs::write(t.join(MANIFEST), b"foreign manifest").unwrap(),
                "pending" => fs::create_dir(t.join(LOCK)).unwrap(),
                "root" => {
                    fs::rename(&t, t.with_file_name("old-target")).unwrap();
                    fs::create_dir(&t).unwrap();
                    symlink(s.join("a.zip"), t.join("a.zip")).unwrap();
                }
                _ => unreachable!(),
            }
            let before = fs::symlink_metadata(t.join("a.zip")).unwrap().ino();
            if matches!(change, "manifest" | "pending") {
                assert!(plan_legacy_migration(&s, &t).unwrap().is_none());
            }
            assert!(migrate_legacy(&s, &t, &approved).is_err(), "{change}");
            assert_eq!(fs::symlink_metadata(t.join("a.zip")).unwrap().ino(), before);
            assert_eq!(fs::read(s.join("a.zip")).unwrap(), b"original");
            if change == "manifest" {
                assert_eq!(fs::read(t.join(MANIFEST)).unwrap(), b"foreign manifest");
            } else {
                assert!(!t.join(MANIFEST).exists(), "{change}");
            }
            assert_eq!(t.join(LOCK).exists(), change == "pending", "{change}");
        }
    }

    #[test]
    fn manifest_presence_never_silently_imports_an_additional_link() {
        let (_tmp, s, t) = dirs();
        for name in ["a.zip", "b.zip"] {
            fs::write(s.join(name), name.as_bytes()).unwrap();
        }
        apply(&s, &t, &names(&["a.zip"])).unwrap();
        let before = fs::read(t.join(MANIFEST)).unwrap();
        symlink(s.join("b.zip"), t.join("b.zip")).unwrap();
        assert!(plan_legacy_migration(&s, &t).unwrap().is_none());
        assert!(apply(&s, &t, &names(&["b.zip"])).is_err());
        assert!(verify_applied(&s, &t).is_err());
        assert_eq!(fs::read(t.join(MANIFEST)).unwrap(), before);
        assert!(t.join("a.zip").is_symlink() && t.join("b.zip").is_symlink());
    }
    #[test]
    fn clean_client_and_invalid_pending_marker_never_prompt_for_migration() {
        let (_tmp, s, t) = dirs();
        fs::write(s.join("a.zip"), b"a").unwrap();
        assert!(plan_legacy_migration(&s, &t).unwrap().is_none());
        assert!(!t.join(MANIFEST).exists());
        assert!(!t.join(LOCK).exists());
        symlink(s.join("a.zip"), t.join("a.zip")).unwrap();
        let approved = plan_legacy_migration(&s, &t).unwrap().unwrap();
        fs::write(t.join(LOCK), b"unrecognized pending marker").unwrap();
        assert!(plan_legacy_migration(&s, &t).unwrap().is_none());
        assert!(migrate_legacy(&s, &t, &approved).is_err());
        assert!(apply(&s, &t, &names(&["a.zip"])).is_err());
        assert_eq!(
            fs::read(t.join(LOCK)).unwrap(),
            b"unrecognized pending marker"
        );
        assert!(!t.join(MANIFEST).exists());
        assert_eq!(fs::read_link(t.join("a.zip")).unwrap(), s.join("a.zip"));
    }

    #[test]
    fn migration_confirmation_bounds_long_archive_names() {
        let (_tmp, s, t) = dirs();
        for i in 0..3 {
            let name = format!("{i}-{}.zip", "界".repeat(75));
            fs::write(s.join(&name), b"original").unwrap();
            symlink(s.join(&name), t.join(&name)).unwrap();
        }
        let plan = plan_legacy_migration(&s, &t).unwrap().unwrap();
        let msg = plan.confirmation();
        assert!(msg.chars().count() < 650);
        assert!(msg.contains("Register 3"));
        assert!(msg.contains("Press Apply again"));
        assert!(msg.contains("…"));
    }
}
