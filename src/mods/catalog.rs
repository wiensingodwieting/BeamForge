//! Read-only catalog indexing and conflict summaries, independent of Slint.
use super::{archive, duplicates, parse_mod_zip, ModMeta};
use crate::{filesystem::deployment, platform::files};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::UNIX_EPOCH,
};

const MAX_MODS: usize = 4096;
const MAX_DIRECTORY_ENTRIES: usize = 100_000;
const MAX_INDEX_PATHS: usize = 500_000;
const MAX_INDEX_BYTES: usize = 64 * 1024 * 1024;
const MAX_CATALOG_TEXT_BYTES: usize = 24 * 1024 * 1024;

pub(crate) type Index = HashMap<String, Arc<[String]>>;
pub(crate) type Overlaps = HashMap<String, String>;
pub(crate) struct Catalog {
    pub(crate) mods: Vec<ModMeta>,
    pub(crate) index: Arc<Index>,
    pub(crate) library_overlaps: Overlaps,
    pub(crate) duplicates: duplicates::Candidates,
    pub(crate) rejected: usize,
    pub(crate) snapshot: Arc<Snapshot>,
    pub(crate) reused: usize,
}

#[derive(Default)]
pub(crate) struct Snapshot {
    storage: PathBuf,
    records: HashMap<String, Arc<IndexedArchive>>,
}

struct IndexedArchive {
    item: ModMeta,
    resources: Arc<[String]>,
    fingerprint: u64,
    path_count: usize,
    path_bytes: usize,
    text_bytes: usize,
}

fn cancelled(flag: &AtomicBool) -> Result<(), String> {
    if flag.load(Ordering::Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

fn resource_name(name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    if name.ends_with('/')
        || lower.starts_with("__macosx/")
        || matches!(
            lower.as_str(),
            "info.json" | "mod_info.json" | "icon.png" | "preview.png" | "preview.jpg"
        )
        || lower.ends_with(".txt")
        || lower.ends_with(".md")
    {
        None
    } else {
        Some(lower)
    }
}

#[cfg(test)]
pub(crate) fn scan(storage: &Path, cancel: &AtomicBool) -> Result<Catalog, String> {
    scan_incremental(storage, &Snapshot::default(), cancel)
}

pub(crate) fn scan_incremental(
    storage: &Path,
    previous: &Snapshot,
    cancel: &AtomicBool,
) -> Result<Catalog, String> {
    let mut catalog = Catalog {
        mods: Vec::new(),
        index: Arc::new(HashMap::new()),
        library_overlaps: HashMap::new(),
        duplicates: HashMap::new(),
        rejected: 0,
        snapshot: Arc::new(Snapshot::default()),
        reused: 0,
    };
    if storage.as_os_str().is_empty() {
        return Err("Choose a mod storage directory".into());
    }
    if !files::is_plain_dir(&fs::symlink_metadata(storage).map_err(|e| e.to_string())?) {
        return Err("Storage must be a regular directory".into());
    }
    let mut records = HashMap::new();
    let mut index = Index::new();
    let mut fingerprints = HashMap::new();
    let mut bytes = 0usize;
    let mut paths = 0usize;
    let mut text_bytes = 0usize;
    for (number, entry) in fs::read_dir(storage)
        .map_err(|e| e.to_string())?
        .enumerate()
    {
        cancelled(cancel)?;
        if number >= MAX_DIRECTORY_ENTRIES {
            return Err("Storage directory exceeds entry budget".into());
        }
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !deployment::is_zip_name(name) {
            continue;
        }
        if deployment::validate_name(name).is_err() {
            catalog.rejected += 1;
            continue;
        }
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if !files::is_plain_file(&meta) {
            catalog.rejected += 1;
            continue;
        }
        if catalog.mods.len() >= MAX_MODS {
            return Err("Storage exceeds mod count budget".into());
        }
        #[cfg(not(target_os = "windows"))]
        let stamp = files::FileStamp::from_metadata(&meta).map_err(|e| e.to_string())?;
        #[cfg(target_os = "windows")]
        let stamp = files::FileStamp::at(&path).map_err(|e| e.to_string())?;
        let cacheable = stamp.cacheable(&path);
        let cached = if cacheable && previous.storage == storage {
            previous
                .records
                .get(name)
                .filter(|record| record.item.stamp.as_ref() == Some(&stamp))
        } else {
            None
        };
        let record = if let Some(record) = cached {
            catalog.reused += 1;
            record.clone()
        } else {
            let mut zip = match archive::open(&path) {
                Ok(zip) => zip,
                Err(e) => {
                    eprintln!("Skipping invalid archive {name:?}: {e:?}");
                    catalog.rejected += 1;
                    continue;
                }
            };
            let mtime = stamp
                .modified()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let mut resources = Vec::new();
            let mut path_count = 0usize;
            let mut path_bytes = 0usize;
            let mut fingerprint_entries = Vec::with_capacity(zip.len());
            let mut item = parse_mod_zip(
                &path,
                mtime,
                stamp.size_bytes(),
                &mut zip,
                |name, size, crc| {
                    cancelled(cancel)?;
                    fingerprint_entries.push(duplicates::entry_fingerprint(name, size, crc));
                    if let Some(resource) = resource_name(name) {
                        path_count = path_count.saturating_add(1);
                        path_bytes = path_bytes.saturating_add(resource.len());
                        check_index_budget(
                            paths.saturating_add(path_count),
                            bytes.saturating_add(path_bytes),
                        )?;
                        resources.push(resource);
                    }
                    Ok(())
                },
            )?;
            let record_text_bytes = [
                &item.filename,
                &item.title,
                &item.author,
                &item.version,
                &item.category,
                &item.map_path,
                &item.size_str,
            ]
            .iter()
            .map(|s| s.capacity())
            .sum::<usize>();
            check_text_budget(text_bytes.saturating_add(record_text_bytes))?;
            resources.sort_unstable();
            resources.dedup();
            item.stamp = Some(stamp);
            Arc::new(IndexedArchive {
                item,
                resources: resources.into(),
                fingerprint: duplicates::archive_fingerprint(&mut fingerprint_entries),
                path_count,
                path_bytes,
                text_bytes: record_text_bytes,
            })
        };
        paths = paths.saturating_add(record.path_count);
        bytes = bytes.saturating_add(record.path_bytes);
        check_index_budget(paths, bytes)?;
        text_bytes = text_bytes.saturating_add(record.text_bytes);
        check_text_budget(text_bytes)?;
        record.item.verify_scanned_file(&path)?;
        index.insert(name.to_owned(), record.resources.clone());
        fingerprints.insert(name.to_owned(), record.fingerprint);
        catalog.mods.push(record.item.clone());
        if cacheable {
            records.insert(name.to_owned(), record);
        }
    }
    cancelled(cancel)?;
    catalog
        .mods
        .sort_by_cached_key(|item| (item.filename.to_lowercase(), item.filename.clone()));
    // Analyze all admitted archives once per scan, independently of any
    // draft/profile. This runs off the UI thread and shares the same bounded
    // index as the selected-only analysis; profile edits do not repeat it.
    catalog.library_overlaps = library_conflicts(&index, cancel)?;
    catalog.duplicates = duplicates::candidates(&catalog.mods, &index, &fingerprints, cancel)?;
    // The cache is process-local and contains only successfully inspected archives.
    // Apply and Start still reopen and validate each selected ZIP.
    for item in &catalog.mods {
        cancelled(cancel)?;
        item.verify_scanned_file(&storage.join(&item.filename))?;
    }
    catalog.index = Arc::new(index);
    catalog.snapshot = Arc::new(Snapshot {
        storage: storage.to_owned(),
        records,
    });
    Ok(catalog)
}

fn check_text_budget(text_bytes: usize) -> Result<(), String> {
    if text_bytes > MAX_CATALOG_TEXT_BYTES {
        return Err("Catalog metadata exceeds text budget; narrow the storage collection".into());
    }
    Ok(())
}

fn check_index_budget(paths: usize, bytes: usize) -> Result<(), String> {
    if paths > MAX_INDEX_PATHS || bytes > MAX_INDEX_BYTES {
        return Err("Conflict index exceeds resource budget; narrow the storage collection".into());
    }
    Ok(())
}

// Bound displayed text separately from index memory. Control characters in untrusted
// resource names must not change the inspector's line structure.
fn display_fragment(s: &str) -> String {
    const MAX_CHARS: usize = 160;
    let mut chars = s.chars();
    let mut text: String = chars
        .by_ref()
        .take(MAX_CHARS)
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

const MAX_CONFLICT_EXAMPLES: usize = 6;

fn library_conflicts(index: &Index, cancel: &AtomicBool) -> Result<Overlaps, String> {
    summarize_overlaps(
        index,
        index.keys().map(String::as_str).collect(),
        "library",
        cancel,
    )
}

pub(crate) fn conflicts(
    index: &Index,
    selected: &HashSet<String>,
    cancel: &AtomicBool,
) -> Result<Overlaps, String> {
    summarize_overlaps(
        index,
        selected.iter().map(String::as_str).collect(),
        "selected",
        cancel,
    )
}

fn summarize_overlaps(
    index: &Index,
    mut names: Vec<&str>,
    scope: &str,
    cancel: &AtomicBool,
) -> Result<Overlaps, String> {
    // Borrow indexed paths rather than copying their strings. Count distinct shared paths,
    // and store a bounded sample per affected mod, not a quadratic list of pairs.
    cancelled(cancel)?;
    if names.len() < 2 {
        return Ok(HashMap::new());
    }
    let mut owners: HashMap<&str, (&str, Option<&str>, usize)> = HashMap::new();
    names.sort_unstable();
    for name in &names {
        cancelled(cancel)?;
        if let Some(paths) = index.get(*name) {
            for path in paths.iter() {
                cancelled(cancel)?;
                let owner = owners.entry(path.as_str()).or_insert((*name, None, 0));
                owner.2 += 1;
                if owner.0 != *name && owner.1.is_none() {
                    owner.1 = Some(*name);
                }
            }
        }
    }
    let mut result = HashMap::new();
    for name in names {
        cancelled(cancel)?;
        if let Some(paths) = index.get(name) {
            let mut count = 0usize;
            let mut examples = Vec::new();
            for path in paths.iter() {
                cancelled(cancel)?;
                if let Some(&(first, second, n)) = owners.get(path.as_str()) {
                    if n > 1 {
                        count += 1;
                        if examples.len() < MAX_CONFLICT_EXAMPLES {
                            let other = if first == name {
                                second.unwrap_or(first)
                            } else {
                                first
                            };
                            let more = if n > 2 {
                                format!(" (+{} other {scope} archives)", n - 2)
                            } else {
                                String::new()
                            };
                            examples.push(format!(
                                "{}\n  {}{more}",
                                display_fragment(path),
                                display_fragment(other)
                            ));
                        }
                    }
                }
            }
            if count > 0 {
                let mut summary = format!(
                    "{count} shared resource path(s).\nExamples (path / other archive):\n\n{}",
                    examples.join("\n\n")
                );
                if count > examples.len() {
                    summary.push_str(&format!(
                        "\n\n{} more shared paths not shown.",
                        count - examples.len()
                    ));
                }
                result.insert(name.to_owned(), summary);
            }
        }
    }
    cancelled(cancel)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    #[test]
    fn scan_snapshot_refuses_replaced_archive() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("good.zip");
        fs::write(&path, archive::fixtures::VALID_PREVIEW).unwrap();
        let catalog = scan(root.path(), &AtomicBool::new(false)).unwrap();
        let item = &catalog.mods[0];
        item.verify_scanned_file(&path).unwrap();
        let replacement = root.path().join("replacement");
        fs::write(&replacement, archive::fixtures::VALID_PREVIEW).unwrap();
        fs::rename(replacement, &path).unwrap();
        assert!(item.verify_scanned_file(&path).is_err());
    }

    #[test]
    fn indexes_valid_archives_and_rejects_invalid() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("good.zip"),
            archive::fixtures::VALID_PREVIEW,
        )
        .unwrap();
        fs::write(root.path().join("bad.zip"), b"bad").unwrap();
        let catalog = scan(root.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(catalog.mods.len(), 1);
        assert_eq!(catalog.rejected, 1);
        assert_eq!(
            catalog.index["good.zip"].as_ref(),
            ["vehicles/demo/default.png"]
        );
    }
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn incremental_refresh_reuses_only_unchanged_valid_archives() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("one.zip");
        let second = root.path().join("two.zip");
        let third = root.path().join("three.zip");
        for path in [&first, &second, &third] {
            fs::write(path, archive::fixtures::VALID_PREVIEW).unwrap();
        }
        let cancel = AtomicBool::new(false);
        let cold = scan(root.path(), &cancel).unwrap();
        assert_eq!(cold.reused, 0);
        let warm = scan_incremental(root.path(), &cold.snapshot, &cancel).unwrap();
        assert_eq!(warm.rejected, 0);
        assert_eq!(warm.reused, cold.snapshot.records.len());
        assert_eq!(warm.library_overlaps, cold.library_overlaps);
        assert_eq!(warm.duplicates.len(), cold.duplicates.len());
        if warm.reused != 3 {
            eprintln!("Temporary filesystem cannot support all incremental stamp fixtures");
            return;
        }
        assert!(Arc::ptr_eq(&warm.index["one.zip"], &cold.index["one.zip"]));

        // A replacement with identical length and modification time must not hit.
        let modified = fs::metadata(&second).unwrap().modified().unwrap();
        let replace = root.path().join("replacement");
        let mut replacement = fs::File::create(&replace).unwrap();
        let mut bad = archive::fixtures::VALID_PREVIEW.to_vec();
        bad[0] = 0;
        replacement.write_all(&bad).unwrap();
        replacement.set_modified(modified).unwrap();
        drop(replacement);
        fs::rename(replace, &second).unwrap();
        fs::remove_file(third).unwrap();
        fs::write(
            root.path().join("four.zip"),
            archive::fixtures::VALID_PREVIEW,
        )
        .unwrap();

        let changed = scan_incremental(root.path(), &warm.snapshot, &cancel).unwrap();
        assert_eq!(changed.reused, 1);
        assert_eq!(changed.rejected, 1);
        assert_eq!(changed.mods.len(), 2);
        assert!(!changed.index.contains_key("two.zip"));
        assert!(!changed.index.contains_key("three.zip"));
        assert!(!changed.snapshot.records.contains_key("two.zip"));
        assert!(!changed.snapshot.records.contains_key("three.zip"));
        let independent = scan(root.path(), &cancel).unwrap();
        assert_eq!(changed.index, independent.index);
        assert_eq!(changed.library_overlaps, independent.library_overlaps);

        fs::write(&second, archive::fixtures::VALID_PREVIEW).unwrap();
        let restored = scan_incremental(root.path(), &changed.snapshot, &cancel).unwrap();
        assert_eq!(restored.reused, 2);
        assert_eq!(restored.mods.len(), 3);
        assert_eq!(restored.rejected, 0);
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn an_in_place_same_length_edit_with_restored_mtime_invalidates_cache() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("one.zip");
        fs::write(&path, archive::fixtures::VALID_PREVIEW).unwrap();
        let before = files::FileStamp::at(&path).unwrap();
        let cancel = AtomicBool::new(false);
        let cold = scan(root.path(), &cancel).unwrap();
        if before.cacheable(&path) {
            assert_eq!(cold.snapshot.records.len(), 1);
            assert_eq!(
                scan_incremental(root.path(), &cold.snapshot, &cancel)
                    .unwrap()
                    .reused,
                1
            );
        }

        std::thread::sleep(std::time::Duration::from_millis(30));
        let mut bad = archive::fixtures::VALID_PREVIEW.to_vec();
        bad[0] = 0;
        let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.write_all(&bad).unwrap();
        file.set_modified(before.modified()).unwrap();
        drop(file);
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            before.modified()
        );
        let changed = scan_incremental(root.path(), &cold.snapshot, &cancel).unwrap();
        assert_eq!(changed.reused, 0);
        assert_eq!(changed.rejected, 1);
        assert!(changed.mods.is_empty());
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn changed_resource_names_update_conflict_and_duplicate_groups() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        let create = |filename: &str, resource: &str| {
            let mut writer =
                zip::ZipWriter::new(fs::File::create(root.path().join(filename)).unwrap());
            writer
                .start_file(resource, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"data").unwrap();
            writer.finish().unwrap();
        };
        create("a.zip", "art/model-a.dds");
        create("b.zip", "art/model-a.dds");
        let cancel = AtomicBool::new(false);
        let cold = scan(root.path(), &cancel).unwrap();
        assert_eq!(cold.library_overlaps.len(), 2);
        assert_eq!(cold.duplicates.len(), 2);
        create("b.zip", "art/model-b.dds");
        let changed = scan_incremental(root.path(), &cold.snapshot, &cancel).unwrap();
        assert_eq!(
            changed.reused,
            usize::from(cold.snapshot.records.contains_key("a.zip"))
        );
        assert!(changed.library_overlaps.is_empty());
        assert!(changed.duplicates.is_empty());
        assert_eq!(changed.index["b.zip"].as_ref(), ["art/model-b.dds"]);
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn a_cache_is_scoped_to_storage_and_cancel_does_not_mutate_it() {
        let left = tempfile::tempdir().unwrap();
        let right = tempfile::tempdir().unwrap();
        let name = "mod.zip";
        fs::write(left.path().join(name), archive::fixtures::VALID_PREVIEW).unwrap();
        fs::hard_link(left.path().join(name), right.path().join(name)).unwrap();
        let cancel = AtomicBool::new(false);
        let original = scan(left.path(), &cancel).unwrap();
        let other = scan_incremental(right.path(), &original.snapshot, &cancel).unwrap();
        assert_eq!(other.reused, 0);
        assert!(scan_incremental(left.path(), &original.snapshot, &AtomicBool::new(true)).is_err());
        assert_eq!(
            scan_incremental(left.path(), &original.snapshot, &cancel)
                .unwrap()
                .reused,
            original.snapshot.records.len()
        );
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn cache_hits_still_count_against_global_budgets() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("mod.zip"), archive::fixtures::VALID_PREVIEW).unwrap();
        let cancel = AtomicBool::new(false);
        for budget in [0, 1, 2] {
            let mut first = scan(dir.path(), &cancel).unwrap();
            if first.snapshot.records.is_empty() {
                eprintln!("Temporary filesystem does not support incremental stamps");
                return;
            }
            let record = Arc::get_mut(
                Arc::get_mut(&mut first.snapshot)
                    .unwrap()
                    .records
                    .get_mut("mod.zip")
                    .unwrap(),
            )
            .unwrap();
            match budget {
                0 => record.path_count = MAX_INDEX_PATHS + 1,
                1 => record.path_bytes = MAX_INDEX_BYTES + 1,
                _ => record.text_bytes = MAX_CATALOG_TEXT_BYTES + 1,
            }
            assert!(scan_incremental(dir.path(), &first.snapshot, &cancel).is_err());
        }
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    #[ignore = "synthetic performance benchmark"]
    fn benchmark_incremental_refresh() {
        use std::{io::Write, time::Instant};
        let root = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let write_mod = |i: usize, revision: usize| {
            let mut zip = zip::ZipWriter::new(
                fs::File::create(root.path().join(format!("mod-{i:03}.zip"))).unwrap(),
            );
            for n in 0..276 {
                zip.start_file(
                    format!("vehicles/model-{i:03}/part-{n:04}.jbeam"),
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
                zip.write_all(&[revision as u8; 128]).unwrap();
            }
            zip.finish().unwrap();
        };
        for i in 0..188 {
            write_mod(i, 0);
        }
        let mut previous = scan(root.path(), &cancel).unwrap();
        if previous.snapshot.records.len() != 188 {
            eprintln!("Benchmark requires reliable local change timestamps on every fixture");
            return;
        }
        let mut complete = Vec::new();
        let mut unchanged = Vec::new();
        let mut changed = Vec::new();
        for revision in 1..=9 {
            let time = Instant::now();
            let cold = scan(root.path(), &cancel).unwrap();
            complete.push(time.elapsed());
            let time = Instant::now();
            let warm = scan_incremental(root.path(), &previous.snapshot, &cancel).unwrap();
            unchanged.push(time.elapsed());
            assert_eq!(warm.reused, 188);
            assert_eq!(cold.index, warm.index);
            assert_eq!(cold.library_overlaps, warm.library_overlaps);
            write_mod(revision, revision);
            let time = Instant::now();
            previous = scan_incremental(root.path(), &warm.snapshot, &cancel).unwrap();
            changed.push(time.elapsed());
            assert_eq!(previous.reused, 187);
        }
        complete.sort_unstable();
        unchanged.sort_unstable();
        changed.sort_unstable();
        eprintln!("188 ZIPs, 51,888 paths, warm filesystem; median full scan {:?}, unchanged refresh {:?}, one changed archive {:?}", complete[4], unchanged[4], changed[4]);
    }

    #[test]
    fn complete_library_is_analyzed_independently_of_draft_selection() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        // Same resource bytes may legitimately be shared: the report is
        // a path overlap, not proof that the archives are incompatible.
        for (name, paths) in [
            ("a.zip", vec!["vehicles/a/main.jbeam", "info.json"]),
            ("b.zip", vec!["Vehicles/A/MAIN.JBEAM", "mod_info.json"]),
            (
                "c.zip",
                vec![
                    "vehicles/c/main.jbeam",
                    "Vehicles/C/MAIN.JBEAM",
                    "info.json",
                ],
            ),
        ] {
            let mut writer = zip::ZipWriter::new(fs::File::create(root.path().join(name)).unwrap());
            for path in paths.iter() {
                writer
                    .start_file(
                        path,
                        zip::write::SimpleFileOptions::default()
                            .compression_method(zip::CompressionMethod::Stored),
                    )
                    .unwrap();
                writer.write_all(b"{}").unwrap();
            }
            drop(writer.finish().unwrap());
        }
        fs::write(root.path().join("bad.zip"), b"bad").unwrap();
        let cancel = AtomicBool::new(false);
        let catalog = scan(root.path(), &cancel).unwrap();
        assert_eq!(catalog.mods.len(), 3);
        assert_eq!(catalog.rejected, 1);
        let library = &catalog.library_overlaps;
        assert_eq!(library.len(), 2);
        assert!(library["a.zip"].contains("vehicles/a/main.jbeam"));
        assert!(library["a.zip"].contains("b.zip"));
        assert!(library["b.zip"].contains("a.zip"));
        assert!(!library.contains_key("c.zip"));

        for selected in [
            HashSet::new(),
            HashSet::from(["a.zip".into(), "c.zip".into()]),
        ] {
            assert!(conflicts(&catalog.index, &selected, &cancel)
                .unwrap()
                .is_empty());
            assert_eq!(catalog.library_overlaps.len(), 2);
        }
        let selected = HashSet::from(["a.zip".into(), "b.zip".into(), "missing.zip".into()]);
        assert_eq!(
            conflicts(&catalog.index, &selected, &cancel).unwrap().len(),
            2
        );
    }

    #[test]
    fn many_owners_of_one_path_keep_one_example_per_archive() {
        // 4096 owners of one resource would imply >8 million distinct pairs.
        // We keep one bounded summary per archive instead.
        let index = (0..MAX_MODS)
            .map(|n| {
                (
                    format!("mod-{n:04}.zip"),
                    vec!["art/shared.dds".into()].into(),
                )
            })
            .collect();
        let cancel = AtomicBool::new(false);
        let library = library_conflicts(&index, &cancel).unwrap();
        assert_eq!(library.len(), MAX_MODS);
        let sample = &library["mod-0000.zip"];
        assert!(sample.starts_with("1 shared"));
        assert!(sample.contains("mod-0001.zip"));
        assert!(sample.contains("(+4094 other library archives)"));
        assert!(library.values().all(|report| report.len() < 512));

        let cancelled = AtomicBool::new(true);
        assert!(library_conflicts(&index, &cancelled).is_err());
        assert!(conflicts(&index, &HashSet::new(), &cancelled).is_err());
    }

    #[test]
    fn three_owners_all_report_conflicts_and_selection_is_respected() {
        let index = Index::from([
            (
                "a".into(),
                vec!["art/shared.dds".into(), "solo".into()].into(),
            ),
            ("b".into(), vec!["art/shared.dds".into()].into()),
            ("c".into(), vec!["art/shared.dds".into()].into()),
        ]);
        let cancel = AtomicBool::new(false);
        let all = HashSet::from(["a".into(), "b".into(), "c".into()]);
        let result = conflicts(&index, &all, &cancel).unwrap();
        assert_eq!(result.len(), 3);
        assert!(result.values().all(|v| v.starts_with("1 shared")));
        assert!(conflicts(&index, &HashSet::from(["a".into()]), &cancel)
            .unwrap()
            .is_empty());
    }
    #[test]
    fn overlap_examples_are_bounded_and_report_omissions() {
        let paths: Vec<_> = (0..9).map(|n| format!("art/{n}.dds")).collect();
        let index = Index::from([
            ("a.zip".into(), paths.clone().into()),
            ("b.zip".into(), paths.clone().into()),
            ("c.zip".into(), paths.into()),
        ]);
        let selected = HashSet::from(["a.zip".into(), "b.zip".into(), "c.zip".into()]);
        let result = conflicts(&index, &selected, &AtomicBool::new(false)).unwrap();
        let report = &result["a.zip"];
        assert!(report.starts_with("9 shared"));
        assert!(report.contains("3 more shared paths not shown"));
        assert!(report.contains("(+1 other selected archives)"));
        assert_eq!(report.matches(".dds").count(), MAX_CONFLICT_EXAMPLES);
        assert!(!report.contains("a.zip"));
    }

    #[test]
    fn overlap_display_bounds_unicode_and_control_characters() {
        let input = format!("line\n{}", "車".repeat(200));
        let rendered = display_fragment(&input);
        assert_eq!(rendered.chars().count(), 161);
        assert!(!rendered.contains('\n'));
        assert!(rendered.ends_with('…'));
    }
    #[test]
    fn cancellation_and_missing_storage_fail_explicitly() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("good.zip"),
            archive::fixtures::VALID_PREVIEW,
        )
        .unwrap();
        assert!(scan(root.path(), &AtomicBool::new(true)).is_err());
        assert!(scan(&root.path().join("missing"), &AtomicBool::new(false)).is_err());
        assert!(scan(Path::new(""), &AtomicBool::new(false)).is_err());
    }
}
