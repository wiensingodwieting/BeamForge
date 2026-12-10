//! Managed deployment. Unknown target entries are never removed.
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MANIFEST: &str = ".beamforge-managed.json";
const LOCK: &str = ".beamforge-transaction";
type Links = BTreeMap<String, PathBuf>;
type Result<T> = std::result::Result<T, String>;

fn err(e: impl std::fmt::Display) -> String { e.to_string() }

pub(crate) fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() || !name.ends_with(".zip") || name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err(format!("Invalid mod filename: {name:?}"));
    }
    Ok(())
}

fn roots(storage: &Path, target: &Path) -> Result<(PathBuf, PathBuf)> {
    if !storage.is_dir() || !target.is_dir() { return Err("Storage and target must be existing directories".into()); }
    let s = storage.canonicalize().map_err(err)?;
    let t = target.canonicalize().map_err(err)?;
    if s.starts_with(&t) || t.starts_with(&s) { return Err("Storage and target must not overlap".into()); }
    Ok((s,t))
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
    if !entry(&p)?.is_some_and(|m| m.is_file()) { return Err(format!("Not a regular storage file: {name}")); }
    if p.canonicalize().map_err(err)? != p { return Err(format!("Unexpected source path: {name}")); }
    Ok(p)
}

fn matches_link(path: &Path, dest: &Path) -> Result<bool> {
    match entry(path)? {
        Some(m) if m.file_type().is_symlink() => Ok(fs::read_link(path).map_err(err)?.as_path() == dest),
        _ => Ok(false),
    }
}

fn read_manifest(target: &Path, storage: &Path) -> Result<Links> {
    let p = target.join(MANIFEST);
    match entry(&p)? {
        None => Ok(Links::new()),
        Some(m) if m.is_file() && m.len() <= 4 * 1024 * 1024 => {
            let data = fs::read(&p).map_err(err)?;
            let links: Links = serde_json::from_slice(&data).map_err(err)?;
            for (name, dest) in &links {
                validate_name(name)?;
                if *dest != storage.join(name) { return Err("Manifest belongs to another storage or is invalid".into()); }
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
    fs::DirBuilder::new().mode(0o700).create(&lock).map_err(|e| format!("Cannot acquire deployment lock (inspect pending transaction): {e}"))?;
    let result = f(&lock);
    if entry(&lock.join("keep"))?.is_some() { return result; }
    for name in ["before.json", "after.json"] {
        let p = lock.join(name);
        if entry(&p)?.is_some() { fs::remove_file(p).map_err(err)?; }
    }
    if let Err(e) = fs::remove_dir(&lock) { return Err(format!("Transaction lock cleanup failed: {e}; outcome: {}", if result.is_ok() { "committed" } else { "failed" })); }
    result
}

fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).map_err(err)?;
    f.write_all(data).and_then(|_| f.sync_all()).map_err(err)
}

pub(crate) fn apply(storage: &Path, target: &Path, active: &HashSet<String>) -> Result<usize> {
    apply_inner(storage, target, active, || Ok(()))
}

fn apply_inner(storage: &Path, target: &Path, active: &HashSet<String>, before_commit: impl FnOnce() -> Result<()>) -> Result<usize> {
    let (storage,target) = roots(storage,target)?;
    locked(&target, |lock| {
        let old = read_manifest(&target,&storage)?;
        let mut new = Links::new();
        for name in active { new.insert(name.clone(), source(&storage,name)?); }
        for (name,dest) in &old {
            if !matches_link(&target.join(name),dest)? { return Err(format!("Managed link changed or missing: {name}")); }
        }
        for name in new.keys() {
            if !old.contains_key(name) && entry(&target.join(name))?.is_some() {
                return Err(format!("Unmanaged target entry blocks deployment: {name}"));
            }
        }
        // Refuse legacy storage links rather than silently leave old mods active.
        for item in fs::read_dir(&target).map_err(err)? {
            let item = item.map_err(err)?;
            if item.file_type().map_err(err)?.is_symlink() {
                let name = item.file_name();
                let dest = fs::read_link(item.path()).map_err(err)?;
                let resolved = if dest.is_absolute() { dest } else { target.join(dest) };
                let in_storage = resolved.starts_with(&storage) || resolved.canonicalize().is_ok_and(|p| p.starts_with(&storage));
                if in_storage && !name.to_str().is_some_and(|n| old.contains_key(n)) {
                    return Err(format!("Unmanaged storage link: {:?}; migrate manually", name));
                }
            }
        }
        let old_json = serde_json::to_vec_pretty(&old).map_err(err)?;
        let new_json = serde_json::to_vec_pretty(&new).map_err(err)?;
        if new_json.len() > 4 * 1024 * 1024 { return Err("Manifest exceeds limit".into()); }
        write_new(&lock.join("before.json"), &old_json)?;
        write_new(&lock.join("after.json"), &new_json)?;
        write_new(&lock.join("keep"), b"Pending deployment\n")?;
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let change = (|| -> Result<()> {
            for (name,dest) in &new {
                if !old.contains_key(name) {
                    symlink(dest,target.join(name)).map_err(err)?;
                    added.push(name);
                }
            }
            for (name,dest) in &old {
                if !new.contains_key(name) {
                    let p = target.join(name);
                    if !matches_link(&p,dest)? { return Err(format!("Link changed: {name}")); }
                    fs::remove_file(p).map_err(err)?;
                    removed.push(name);
                }
            }
            before_commit()?;
            fs::rename(lock.join("after.json"),target.join(MANIFEST)).map_err(err)?;
            Ok(())
        })();
        if let Err(e) = change {
            let mut failures = Vec::new();
            for name in removed.into_iter().rev() {
                if let Err(e) = symlink(&old[name],target.join(name)) { failures.push(err(e)); }
            }
            for name in added.into_iter().rev() {
                let p = target.join(name);
                match matches_link(&p,&new[name]) {
                    Ok(true) => if let Err(e) = fs::remove_file(p) { failures.push(err(e)); },
                    _ => failures.push(format!("Cannot safely roll back {name}")),
                }
            }
            if failures.is_empty() {
                fs::remove_file(lock.join("keep")).map_err(err)?;
                return Err(format!("Deployment rolled back: {e}"));
            }
            return Err(format!("Deployment failed: {e}; rollback incomplete: {failures:?}; recovery required"));
        }
        fs::remove_file(lock.join("keep")).map_err(err)?;
        Ok(new.len())
    })
}

pub(crate) fn delete_archive(storage: &Path, target: &Path, name: &str) -> Result<()> {
    let (storage,target) = roots(storage,target)?;
    locked(&target, |_| {
        let src = source(&storage,name)?;
        let manifest = read_manifest(&target,&storage)?;
        if manifest.contains_key(name) || entry(&target.join(name))?.is_some() {
            return Err("Deactivate the mod and resolve target entries before deleting".into());
        }
        // Only the exact regular source file; never delete target entries.
        fs::remove_file(src).map_err(err)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let s = tmp.path().join("storage"); let t = tmp.path().join("target");
        fs::create_dir(&s).unwrap(); fs::create_dir(&t).unwrap();
        (tmp,s,t)
    }
    fn names(n: &[&str]) -> HashSet<String> { n.iter().map(|x| x.to_string()).collect() }
    #[test]
    fn deployment_preserves_foreign_entries_and_switches_owned_links() {
        let (_tmp,s,t)=dirs();
        for n in ["a.zip","b.zip"] { fs::write(s.join(n),b"fixture").unwrap(); }
        fs::write(t.join("manual.zip"),b"keep").unwrap();
        symlink("unrelated",t.join("foreign")).unwrap();
        apply(&s,&t,&names(&["a.zip"])).unwrap();
        apply(&s,&t,&names(&["b.zip"])).unwrap();
        assert!(entry(&t.join("a.zip")).unwrap().is_none());
        assert!(matches_link(&t.join("b.zip"),&s.join("b.zip")).unwrap());
        assert_eq!(fs::read(t.join("manual.zip")).unwrap(),b"keep");
        assert!(t.join("foreign").is_symlink());
    }
    #[test]
    fn failed_preflight_preserves_previous_deployment() {
        let (_tmp,s,t)=dirs();
        fs::write(s.join("a.zip"),b"a").unwrap();
        apply(&s,&t,&names(&["a.zip"])).unwrap();
        assert!(apply(&s,&t,&names(&["missing.zip"])).is_err());
        fs::write(s.join("b.zip"),b"b").unwrap();
        fs::write(t.join("b.zip"),b"foreign").unwrap();
        assert!(apply(&s,&t,&names(&["b.zip"])).is_err());
        assert!(t.join("a.zip").is_symlink());
        assert_eq!(fs::read(t.join("b.zip")).unwrap(),b"foreign");
    }
    #[test]
    fn injected_commit_failure_restores_links_and_manifest() {
        let (_tmp,s,t)=dirs();
        for n in ["a.zip","b.zip"] { fs::write(s.join(n),b"fixture").unwrap(); }
        apply(&s,&t,&names(&["a.zip"])).unwrap();
        let before=fs::read(t.join(MANIFEST)).unwrap();
        assert!(apply_inner(&s,&t,&names(&["b.zip"]), || Err("injected failure".into())).is_err());
        assert!(t.join("a.zip").is_symlink());
        assert!(entry(&t.join("b.zip")).unwrap().is_none());
        assert_eq!(fs::read(t.join(MANIFEST)).unwrap(),before);
        assert!(!t.join(LOCK).exists());
    }
    #[test]
    fn exact_delete_and_symlink_rejection() {
        let (_tmp,s,t)=dirs();
        fs::write(s.join("a..b.zip"),b"a").unwrap();
        fs::write(s.join("ab.zip"),b"b").unwrap();
        delete_archive(&s,&t,"a..b.zip").unwrap();
        assert_eq!(fs::read(s.join("ab.zip")).unwrap(),b"b");
        symlink(s.join("ab.zip"),s.join("alias.zip")).unwrap();
        assert!(delete_archive(&s,&t,"alias.zip").is_err());
        assert!(apply(&s,&t,&names(&["alias.zip"])).is_err());
        assert!(delete_archive(&s,&t,"../ab.zip").is_err());
    }
    #[test]
    fn legacy_links_and_pending_transactions_fail_closed() {
        let (_tmp,s,t)=dirs();
        fs::write(s.join("a.zip"),b"a").unwrap();
        symlink(s.join("a.zip"),t.join("a.zip")).unwrap();
        assert!(apply(&s,&t,&names(&[])).is_err());
        assert!(t.join("a.zip").is_symlink());
        fs::create_dir(t.join(LOCK)).unwrap();
        assert!(delete_archive(&s,&t,"a.zip").is_err());
        assert!(s.join("a.zip").is_file());
    }
}
