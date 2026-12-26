use super::ModMeta;
use crate::{filesystem::deployment, platform::files};
use std::{
    collections::{hash_map::DefaultHasher, HashMap},
    fs::File,
    hash::{Hash, Hasher},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

const MAX_COMPARE_BYTES: u64 = 1024 * 1024 * 1024;
const COMPARE_CHUNK_BYTES: usize = 64 * 1024;

pub(crate) type Candidates = HashMap<String, Candidate>;

pub(crate) struct Candidate {
    pub(crate) kind: i32,
    pub(crate) peer: String,
    evidence: &'static str,
    group: Arc<[String]>,
    last_check: Option<String>,
    last_checked_peer: Option<String>,
    same_bytes: bool,
}

impl Candidate {
    pub(crate) fn shown_kind(&self) -> i32 {
        if self.same_bytes && self.last_checked_peer.as_deref() == Some(self.peer.as_str()) {
            3
        } else {
            self.kind
        }
    }

    pub(crate) fn description(&self) -> String {
        let mut text = format!(
            "{} ({} archives in this candidate group).\n{}",
            self.evidence,
            self.group.len(),
            self.last_check
                .as_deref()
                .unwrap_or("ZIP bytes have not been compared.")
        );
        if self
            .last_checked_peer
            .as_deref()
            .is_some_and(|peer| peer != self.peer)
        {
            text.push_str("\nThe current peer differs from the last comparison.");
        }
        text.push_str("\nThe source/original cannot be inferred.");
        text
    }

    pub(crate) fn peer_count(&self) -> i32 {
        self.group.len().saturating_sub(1) as i32
    }

    pub(crate) fn next_peer(&mut self, name: &str, current: &str) -> Result<(), String> {
        if self.peer != current {
            return Err("Candidate changed; reselect the archive".into());
        }
        let i = self
            .group
            .binary_search_by(|entry| entry.as_str().cmp(current))
            .map_err(|_| "Candidate group changed")?;
        let mut next = (i + 1) % self.group.len();
        if self.group[next] == name {
            next = (next + 1) % self.group.len();
        }
        self.peer = self.group[next].clone();
        Ok(())
    }

    pub(crate) fn record(&mut self, peer: &str, result: &Result<bool, String>) {
        self.last_checked_peer = Some(peer.to_owned());
        self.same_bytes = matches!(result, Ok(true));
        self.last_check = Some(match result {
            Ok(true) => format!("Last comparison with {peer:?}: byte-identical ZIP files."),
            Ok(false) => format!("Last comparison with {peer:?}: different ZIP bytes."),
            Err(error) => format!("Comparison with {peer:?} unavailable: {error}"),
        });
    }
}

pub(crate) fn entry_fingerprint(name: &str, size: u64, crc: u32) -> u64 {
    let mut hasher = DefaultHasher::new();
    (name, size, crc).hash(&mut hasher);
    hasher.finish()
}

pub(crate) fn archive_fingerprint(entries: &mut [u64]) -> u64 {
    entries.sort_unstable();
    let mut hasher = DefaultHasher::new();
    entries.hash(&mut hasher);
    hasher.finish()
}

fn add_groups<K: Eq + Hash>(
    candidates: &mut Candidates,
    groups: HashMap<K, Vec<&str>>,
    kind: i32,
    evidence: &'static str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    for mut names in groups.into_values() {
        check_cancelled(cancel)?;
        if names.len() < 2 {
            continue;
        }
        names.sort_unstable();
        let group: Arc<[String]> = names.iter().map(|name| (*name).to_owned()).collect();
        for (i, name) in names.iter().enumerate() {
            check_cancelled(cancel)?;
            candidates
                .entry((*name).into())
                .or_insert_with(|| Candidate {
                    kind,
                    peer: if i == 0 { names[1] } else { names[0] }.into(),
                    evidence,
                    group: group.clone(),
                    last_check: None,
                    last_checked_peer: None,
                    same_bytes: false,
                });
        }
    }
    Ok(())
}

pub(crate) fn candidates(
    mods: &[ModMeta],
    index: &super::catalog::Index,
    fingerprints: &HashMap<String, u64>,
    cancel: &AtomicBool,
) -> Result<Candidates, String> {
    let mut candidates = HashMap::new();
    let mut metadata = HashMap::<u64, Vec<&str>>::new();
    let mut paths = HashMap::<&[String], Vec<&str>>::new();
    let mut maps = HashMap::<&str, Vec<&str>>::new();
    let mut titles = HashMap::<(&str, String), Vec<&str>>::new();
    for item in mods {
        check_cancelled(cancel)?;
        let name = item.filename.as_str();
        if let Some(fingerprint) = fingerprints.get(name) {
            metadata.entry(*fingerprint).or_default().push(name);
        }
        if let Some(resources) = index.get(name).filter(|paths| !paths.is_empty()) {
            paths.entry(resources).or_default().push(name);
        }
        if !item.map_path.is_empty() {
            maps.entry(&item.map_path).or_default().push(name);
        }
        if !item.title.is_empty() {
            titles
                .entry((&item.category, item.title.to_lowercase()))
                .or_default()
                .push(name);
        }
    }
    add_groups(
        &mut candidates,
        metadata,
        2,
        "Matching ZIP entry metadata fingerprint (names, sizes, CRCs); this is not byte verification.",
        cancel,
    )?;
    add_groups(
        &mut candidates,
        maps,
        1,
        "Same map descriptor path; these may be different releases or unrelated modifications.",
        cancel,
    )?;
    add_groups(
        &mut candidates,
        paths,
        1,
        "Same indexed resource paths; contents may be different.",
        cancel,
    )?;
    add_groups(
        &mut candidates,
        titles,
        1,
        "Same display title and category; archives may be unrelated.",
        cancel,
    )?;
    check_cancelled(cancel)?;
    Ok(candidates)
}

pub(crate) struct CompareJob {
    pub(crate) storage: PathBuf,
    pub(crate) left: String,
    pub(crate) right: String,
    pub(crate) left_stamp: files::FileStamp,
    pub(crate) right_stamp: files::FileStamp,
}

fn check_cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

fn check_stamp(path: &Path, file: &File, stamp: &files::FileStamp) -> Result<(), String> {
    let current = files::FileStamp::at(path).map_err(|e| e.to_string())?;
    let opened = files::FileStamp::from_metadata(&file.metadata().map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    if stamp != &current || stamp != &opened {
        return Err("Archive changed since scan; Refresh before comparing".into());
    }
    Ok(())
}

pub(crate) fn compare(job: CompareJob, cancel: &AtomicBool) -> Result<bool, String> {
    check_cancelled(cancel)?;
    deployment::validate_name(&job.left)?;
    deployment::validate_name(&job.right)?;
    if job.left == job.right {
        return Err("Choose two different archives".into());
    }
    let left_path = job.storage.join(&job.left);
    let right_path = job.storage.join(&job.right);
    let mut left = files::open_plain_file(&left_path).map_err(|e| e.to_string())?;
    let mut right = files::open_plain_file(&right_path).map_err(|e| e.to_string())?;
    check_stamp(&left_path, &left, &job.left_stamp)?;
    check_stamp(&right_path, &right, &job.right_stamp)?;

    let left_len = left.metadata().map_err(|e| e.to_string())?.len();
    let right_len = right.metadata().map_err(|e| e.to_string())?.len();
    let mut equal = left_len == right_len;
    if equal {
        if left_len > MAX_COMPARE_BYTES {
            return Err("Byte comparison is limited to 1 GiB per ZIP".into());
        }
        let mut a = [0; COMPARE_CHUNK_BYTES];
        let mut b = [0; COMPARE_CHUNK_BYTES];
        let mut remaining = left_len;
        while remaining > 0 {
            check_cancelled(cancel)?;
            let n = remaining.min(COMPARE_CHUNK_BYTES as u64) as usize;
            left.read_exact(&mut a[..n]).map_err(|e| e.to_string())?;
            right.read_exact(&mut b[..n]).map_err(|e| e.to_string())?;
            if a[..n] != b[..n] {
                equal = false;
                break;
            }
            remaining -= n as u64;
        }
    }
    check_cancelled(cancel)?;
    check_stamp(&left_path, &left, &job.left_stamp)?;
    check_stamp(&right_path, &right, &job.right_stamp)?;
    Ok(equal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{Cursor, Write},
    };

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            writer
                .start_file(
                    *name,
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn job(storage: &Path, left: &str, right: &str) -> CompareJob {
        CompareJob {
            storage: storage.to_owned(),
            left: left.into(),
            right: right.into(),
            left_stamp: files::FileStamp::at(&storage.join(left)).unwrap(),
            right_stamp: files::FileStamp::at(&storage.join(right)).unwrap(),
        }
    }

    #[test]
    fn fingerprint_is_order_independent_but_names_sizes_and_crc_matter() {
        let a = entry_fingerprint("levels/A/info.json", 10, 123);
        let b = entry_fingerprint("levels/A/preview.png", 4, 456);
        assert_eq!(
            archive_fingerprint(&mut [a, b]),
            archive_fingerprint(&mut [b, a])
        );
        for different in [
            entry_fingerprint("levels/a/info.json", 10, 123),
            entry_fingerprint("levels/A/info.json", 11, 123),
            entry_fingerprint("levels/A/info.json", 10, 124),
        ] {
            assert_ne!(
                archive_fingerprint(&mut [a, b]),
                archive_fingerprint(&mut [different, b])
            );
        }
    }

    #[test]
    fn actual_zip_scan_distinguishes_title_metadata_and_exact_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path();
        let original = zip_bytes(&[
            ("levels/akagi/info.json", br#"{"title":"Mt. Akagi"}"#),
            ("levels/akagi/main.level.json", b"aaaa"),
        ]);
        fs::write(storage.join("b.zip"), &original).unwrap();
        fs::write(storage.join("c.zip"), &original).unwrap();
        let reordered = zip_bytes(&[
            ("levels/akagi/main.level.json", b"aaaa"),
            ("levels/akagi/info.json", br#"{"title":"Mt. Akagi"}"#),
        ]);
        fs::write(storage.join("a-repacked.zip"), &reordered).unwrap();
        let changed = zip_bytes(&[
            ("levels/akagi/info.json", br#"{"title":"Mt. Akagi"}"#),
            ("levels/akagi/main.level.json", b"bbbb"),
        ]);
        fs::write(storage.join("changed.zip"), changed).unwrap();
        let unrelated = zip_bytes(&[
            ("levels/other/info.json", br#"{"title":"Mt. Akagi"}"#),
            ("levels/other/main.level.json", b"cccc"),
        ]);
        fs::write(storage.join("other.zip"), unrelated).unwrap();
        let cancel = AtomicBool::new(false);
        let catalog = super::super::catalog::scan(storage, &cancel).unwrap();
        let candidates = catalog.duplicates;
        for name in ["a-repacked.zip", "b.zip", "c.zip"] {
            assert_eq!(candidates[name].shown_kind(), 2);
        }
        assert_eq!(candidates["changed.zip"].shown_kind(), 1);
        assert!(candidates["changed.zip"]
            .description()
            .contains("map descriptor"));
        assert_eq!(candidates["other.zip"].shown_kind(), 1);
        assert!(candidates["other.zip"]
            .description()
            .contains("display title"));
        let mut candidates = candidates;
        let initial = candidates["b.zip"].peer.clone();
        assert_eq!(initial, "a-repacked.zip");
        assert!(!compare(job(storage, "b.zip", &initial), &cancel).unwrap());
        candidates
            .get_mut("b.zip")
            .unwrap()
            .next_peer("b.zip", &initial)
            .unwrap();
        let next = candidates["b.zip"].peer.clone();
        assert_eq!(next, "c.zip");
        assert!(compare(job(storage, "b.zip", &next), &cancel).unwrap());
        assert!(candidates
            .get_mut("b.zip")
            .unwrap()
            .next_peer("b.zip", &initial)
            .is_err());
        assert!(!compare(job(storage, "b.zip", "changed.zip"), &cancel).unwrap());
    }

    #[test]
    fn case_folded_resources_do_not_make_metadata_fingerprints_equal() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path();
        fs::write(
            storage.join("lower.zip"),
            zip_bytes(&[("levels/map/main.json", b"{}")]),
        )
        .unwrap();
        fs::write(
            storage.join("upper.zip"),
            zip_bytes(&[("Levels/MAP/MAIN.JSON", b"{}")]),
        )
        .unwrap();
        let catalog = super::super::catalog::scan(storage, &AtomicBool::new(false)).unwrap();
        assert_eq!(catalog.library_overlaps.len(), 2);
        let candidates = catalog.duplicates;
        for name in ["lower.zip", "upper.zip"] {
            assert_eq!(candidates[name].shown_kind(), 1);
            assert!(candidates[name]
                .description()
                .contains("indexed resource paths"));
        }
        assert!(!compare(
            job(storage, "lower.zip", "upper.zip"),
            &AtomicBool::new(false)
        )
        .unwrap());
    }

    #[test]
    fn ignored_overlap_metadata_still_affects_copy_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path();
        for (name, metadata) in [
            ("a.zip", br#"{"title":"A","version":"1"}"#),
            ("b.zip", br#"{"title":"A","version":"2"}"#),
        ] {
            fs::write(
                storage.join(name),
                zip_bytes(&[("mod_info.json", metadata)]),
            )
            .unwrap();
        }
        let catalog = super::super::catalog::scan(storage, &AtomicBool::new(false)).unwrap();
        assert!(catalog.library_overlaps.is_empty());
        for candidate in catalog.duplicates.values() {
            assert_eq!(candidate.shown_kind(), 1);
        }
        assert_eq!(catalog.duplicates.len(), 2);
    }

    #[test]
    fn peer_selection_does_not_reuse_a_different_pairs_byte_match() {
        let names = vec!["a.zip", "b.zip", "c.zip"];
        let mut candidates = HashMap::new();
        add_groups(
            &mut candidates,
            HashMap::from([(1, names)]),
            2,
            "fixture",
            &AtomicBool::new(false),
        )
        .unwrap();
        let a = candidates.get_mut("a.zip").unwrap();
        a.record("b.zip", &Ok(true));
        assert_eq!(a.shown_kind(), 3);
        a.next_peer("a.zip", "b.zip").unwrap();
        assert_eq!(a.peer, "c.zip");
        assert_eq!(a.shown_kind(), 2);
        assert!(a.description().contains("b.zip"));
        let b = candidates.get_mut("b.zip").unwrap();
        b.next_peer("b.zip", "a.zip").unwrap();
        b.record("a.zip", &Ok(true)); // completed comparison initiated from A
        assert_eq!(b.peer, "c.zip");
        assert_eq!(b.shown_kind(), 2);
        b.record("c.zip", &Err("Cancelled".into()));
        assert_eq!(b.shown_kind(), 2);
        assert!(b.description().contains("unavailable"));
        assert!(!b.description().contains("different ZIP bytes"));
        assert!(Arc::ptr_eq(
            &candidates["a.zip"].group,
            &candidates["b.zip"].group
        ));
    }

    #[test]
    fn large_candidate_groups_share_membership_and_cancel() {
        let names: Vec<_> = (0..4096).map(|n| format!("mod-{n:04}.zip")).collect();
        let mut result = HashMap::new();
        let groups = HashMap::from([(1, names.iter().map(String::as_str).collect())]);
        add_groups(&mut result, groups, 2, "fixture", &AtomicBool::new(false)).unwrap();
        assert_eq!(result.len(), 4096);
        assert_eq!(result["mod-0000.zip"].peer_count(), 4095);
        assert!(Arc::ptr_eq(
            &result["mod-0000.zip"].group,
            &result["mod-4095.zip"].group
        ));
        assert!(candidates(
            &[],
            &HashMap::new(),
            &HashMap::new(),
            &AtomicBool::new(true)
        )
        .is_err());
    }

    #[test]
    fn comparison_rejects_stale_or_cancelled_and_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path();
        let a = storage.join("a.zip");
        let b = storage.join("b.zip");
        fs::write(&a, b"keep").unwrap();
        fs::write(&b, b"keep").unwrap();
        let pending = job(storage, "a.zip", "b.zip");
        fs::write(&b, b"not the same").unwrap();
        assert!(compare(pending, &AtomicBool::new(false)).is_err());
        assert!(compare(job(storage, "a.zip", "b.zip"), &AtomicBool::new(true)).is_err());
        for path in [&a, &b] {
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_len(MAX_COMPARE_BYTES + 1)
                .unwrap();
        }
        assert!(compare(job(storage, "a.zip", "b.zip"), &AtomicBool::new(false)).is_err());
        assert!(a.is_file() && b.is_file());
    }
}
