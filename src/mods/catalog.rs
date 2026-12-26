//! Read-only catalog indexing and conflict summaries, independent of Slint.
use super::{archive, duplicates, parse_mod_zip, ModMeta};
use crate::{filesystem::deployment, platform::files};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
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

pub(crate) type Index = HashMap<String, Vec<String>>;
pub(crate) type Overlaps = HashMap<String, String>;
pub(crate) struct Catalog {
    pub(crate) mods: Vec<ModMeta>,
    pub(crate) index: Arc<Index>,
    pub(crate) library_overlaps: Overlaps,
    pub(crate) duplicates: duplicates::Candidates,
    pub(crate) rejected: usize,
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

pub(crate) fn scan(storage: &Path, cancel: &AtomicBool) -> Result<Catalog, String> {
    let mut catalog = Catalog {
        mods: Vec::new(),
        index: Arc::new(HashMap::new()),
        library_overlaps: HashMap::new(),
        duplicates: HashMap::new(),
        rejected: 0,
    };
    if storage.as_os_str().is_empty() {
        return Err("Choose a mod storage directory".into());
    }
    if !files::is_plain_dir(&fs::symlink_metadata(storage).map_err(|e| e.to_string())?) {
        return Err("Storage must be a regular directory".into());
    }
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
        let mut zip = match archive::open(&path) {
            Ok(zip) => zip,
            Err(e) => {
                eprintln!("Skipping invalid archive {name:?}: {e:?}");
                catalog.rejected += 1;
                continue;
            }
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut item = parse_mod_zip(&path, mtime, meta.len(), &mut zip)?;
        text_bytes = text_bytes.saturating_add(
            [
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
            .sum::<usize>(),
        );
        if text_bytes > MAX_CATALOG_TEXT_BYTES {
            return Err(
                "Catalog metadata exceeds text budget; narrow the storage collection".into(),
            );
        }
        let mut resources = Vec::new();
        let mut fingerprint_entries = Vec::with_capacity(zip.len());
        for i in 0..zip.len() {
            cancelled(cancel)?;
            let entry = zip.by_index_data(i).map_err(|e| e.to_string())?;
            let name = entry.name().map_err(|e| e.to_string())?;
            fingerprint_entries.push(duplicates::entry_fingerprint(
                &name,
                entry.size(),
                entry.crc32(),
            ));
            if let Some(resource) = resource_name(&name) {
                paths = paths.saturating_add(1);
                bytes = bytes.saturating_add(resource.len());
                if paths > MAX_INDEX_PATHS || bytes > MAX_INDEX_BYTES {
                    return Err(
                        "Conflict index exceeds resource budget; narrow the storage collection"
                            .into(),
                    );
                }
                resources.push(resource);
            }
        }
        resources.sort_unstable();
        resources.dedup();
        if files::FileStamp::at(&path).map_err(|e| e.to_string())? != stamp {
            return Err(format!(
                "Archive changed during scan: {name}; refresh the library"
            ));
        }
        item.stamp = Some(stamp);
        index.insert(name.to_owned(), resources);
        fingerprints.insert(
            name.to_owned(),
            duplicates::archive_fingerprint(&mut fingerprint_entries),
        );
        catalog.mods.push(item);
    }
    cancelled(cancel)?;
    catalog.mods.sort_by(|a, b| {
        a.filename
            .to_lowercase()
            .cmp(&b.filename.to_lowercase())
            .then_with(|| a.filename.cmp(&b.filename))
    });
    // Analyze all admitted archives once per scan, independently of any
    // draft/profile. This runs off the UI thread and shares the same bounded
    // index as the selected-only analysis; profile edits do not repeat it.
    catalog.library_overlaps = library_conflicts(&index, cancel)?;
    catalog.duplicates = duplicates::candidates(&catalog.mods, &index, &fingerprints, cancel)?;
    catalog.index = Arc::new(index);
    Ok(catalog)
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
            for path in paths {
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
            for path in paths {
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
        assert_eq!(catalog.index["good.zip"], vec!["vehicles/demo/default.png"]);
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
            for path in paths {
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
            .map(|n| (format!("mod-{n:04}.zip"), vec!["art/shared.dds".into()]))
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
            ("a".into(), vec!["art/shared.dds".into(), "solo".into()]),
            ("b".into(), vec!["art/shared.dds".into()]),
            ("c".into(), vec!["art/shared.dds".into()]),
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
            ("a.zip".into(), paths.clone()),
            ("b.zip".into(), paths.clone()),
            ("c.zip".into(), paths),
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
