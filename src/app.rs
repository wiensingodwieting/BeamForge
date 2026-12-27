//! Application state and Slint model adapter. Heavy indexing lives in mods::catalog.
use crate::{
    config::{self, Config},
    filesystem,
    mods::{
        self,
        catalog::{self, Catalog, Index, Overlaps, Snapshot},
        duplicates::{self, Candidates, CompareJob},
        format_size, ModMeta,
    },
    platform, profiles, server, worker, AppWindow, MapItem, ModItem, PresetItem,
};
use slint::{Model, ModelRc, VecModel};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

fn verify_archive_items(storage: &Path, items: &[ModMeta]) -> Result<(), String> {
    for item in items {
        let path = storage.join(&item.filename);
        item.verify_scanned_file(&path)?;
        mods::archive::open(&path)?;
        item.verify_scanned_file(&path)?;
    }
    Ok(())
}

const PAGE_SIZE: usize = 64;

fn page_bounds(
    total: usize,
    requested: usize,
    size: usize,
) -> (usize, usize, std::ops::Range<usize>) {
    let pages = total.div_ceil(size).max(1);
    let page = requested.min(pages - 1);
    let start = page * size;
    (page, pages, start..start.saturating_add(size).min(total))
}

// Inspect by the archive's exact identity, never its display title or row number.
fn inspected_on_page<'a>(rows: &'a [ModItem], name: &str) -> Option<&'a ModItem> {
    if name.is_empty() {
        return None;
    }
    rows.iter().find(|item| item.name.as_str() == name)
}

pub(crate) fn matches_filter(
    m: &ModMeta,
    selected: &HashSet<String>,
    query: &str,
    cat: &str,
    sub: &str,
    library_overlap: bool,
    duplicate_candidate: bool,
) -> bool {
    (cat == "All" || m.category == cat)
        && (query.is_empty()
            || [&m.filename, &m.title, &m.category, &m.author, &m.version]
                .iter()
                .any(|s| s.to_lowercase().contains(query)))
        && match sub {
            "active" => selected.contains(&m.filename),
            "inactive" => !selected.contains(&m.filename),
            "overlaps" => library_overlap,
            "duplicates" => duplicate_candidate,
            _ => true,
        }
}

fn next_preview_job<T>(
    priority: &Mutex<VecDeque<String>>,
    order: &mut VecDeque<String>,
    jobs: &mut HashMap<String, T>,
) -> Option<(String, T)> {
    loop {
        let name = priority
            .lock()
            .ok()
            .and_then(|mut queue| queue.pop_front())
            .or_else(|| order.pop_front())?;
        if let Some(job) = jobs.remove(&name) {
            return Some((name, job));
        }
    }
}

const CONFIG_FILE: &str = "config.json";
const PROFILES_DIR: &str = "profiles";

pub(crate) fn sanitize_profile_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-' || *c == ' ')
        .collect::<String>()
        .trim()
        .to_string()
}

fn editable_profile_path(
    dir: &Path,
    name: &str,
    current: &str,
    load_failed: bool,
) -> Result<PathBuf, String> {
    let safe_name = sanitize_profile_name(name);
    if load_failed || safe_name.is_empty() || safe_name != name || name != current {
        return Err("Select a valid profile before editing it".into());
    }
    let filename = format!("{safe_name}.json");
    platform::files::validate_component(&filename)?;
    Ok(dir.join(filename))
}

fn missing_archives(selected: &HashSet<String>, catalog: &[ModMeta]) -> Vec<String> {
    let available: HashSet<&str> = catalog.iter().map(|m| m.filename.as_str()).collect();
    let mut missing: Vec<String> = selected
        .iter()
        .filter(|n| !available.contains(n.as_str()))
        .cloned()
        .collect();
    missing.sort();
    missing
}

// Preserve the draft when switching profile or closing the application. A
// profile is a selection set, so formatting, ordering and duplicates do not
// constitute a change. This comparison is only needed on a destructive UI action.
fn selection_changed(selected: &HashSet<String>, snapshot: Option<&[u8]>) -> bool {
    match snapshot {
        None => !selected.is_empty(),
        Some(bytes) => serde_json::from_slice::<HashSet<String>>(bytes)
            .map_or(true, |saved| saved != *selected),
    }
}

const MAX_EAGER_MOD_MAPS: usize = 32;

fn load_map_thumb(map_count: usize, path: &str, selected: &str) -> bool {
    map_count <= MAX_EAGER_MOD_MAPS || path == selected
}

const VANILLA_MAPS: &[(&str, &str, &str, &[u8])] = &[
    (
        "West Coast, USA",
        "/levels/west_coast_usa/info.json",
        "west_coast_usa.jpg",
        include_bytes!("../ui/maps/west_coast_usa.jpg"),
    ),
    (
        "Gridmap v2",
        "/levels/gridmap_v2/info.json",
        "gridmap_v2.jpg",
        include_bytes!("../ui/maps/gridmap_v2.jpg"),
    ),
    (
        "Utah, USA",
        "/levels/utah/info.json",
        "utah.jpg",
        include_bytes!("../ui/maps/utah.jpg"),
    ),
    (
        "East Coast, USA",
        "/levels/east_coast_usa/info.json",
        "east_coast_usa.jpg",
        include_bytes!("../ui/maps/east_coast_usa.jpg"),
    ),
    (
        "Italy",
        "/levels/italy/info.json",
        "italy.jpg",
        include_bytes!("../ui/maps/italy.jpg"),
    ),
    (
        "Jungle Rock Island",
        "/levels/jungle_rock_island/info.json",
        "jungle_rock_island.jpg",
        include_bytes!("../ui/maps/jungle_rock_island.jpg"),
    ),
    (
        "Industrial Site",
        "/levels/industrial/info.json",
        "industrial.jpg",
        include_bytes!("../ui/maps/industrial.jpg"),
    ),
    (
        "Small Island, USA",
        "/levels/small_island/info.json",
        "small_island.jpg",
        include_bytes!("../ui/maps/small_island.jpg"),
    ),
    (
        "Johnson Valley",
        "/levels/johnson_valley/info.json",
        "johnson_valley.jpg",
        include_bytes!("../ui/maps/johnson_valley.jpg"),
    ),
    (
        "Automation Test Track",
        "/levels/automation_test_track/info.json",
        "automation_test_track.jpg",
        include_bytes!("../ui/maps/automation_test_track.jpg"),
    ),
    (
        "Hirochi Raceway",
        "/levels/hirochi_raceway/info.json",
        "hirochi_raceway.jpg",
        include_bytes!("../ui/maps/hirochi_raceway.jpg"),
    ),
    (
        "Derby Arena",
        "/levels/derby/info.json",
        "derby.jpg",
        include_bytes!("../ui/maps/derby.jpg"),
    ),
];

type ConflictJob = (Arc<Index>, HashSet<String>);
type ConflictResult = Overlaps;
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ApplyOutcome {
    Applied(usize, String),
    #[cfg(target_os = "linux")]
    LegacyMigrated(usize),
}
type ApplyResult = Result<ApplyOutcome, String>;

pub(crate) struct AppState {
    pub(crate) config: Config,
    config_file: Result<config::app_config::AppConfigFile, String>,
    pub(crate) profiles_dir: PathBuf,
    map_previews: Option<PathBuf>,
    preview_cache: Option<mods::PreviewCache>,
    mod_preview_dir: Option<std::sync::Arc<tempfile::TempDir>>,
    preview_rx: Option<std::sync::mpsc::Receiver<(String, String)>>,
    preview_worker: Option<std::thread::JoinHandle<()>>,
    preview_pending: bool,
    preview_priority: Option<Arc<Mutex<VecDeque<String>>>>,
    changed_previews: HashSet<String>,
    pub(crate) all_mods: Vec<ModMeta>,
    pub(crate) active_mods: HashSet<String>,
    pub(crate) profile_load_failed: bool,
    profile_snapshot: Option<Vec<u8>>,
    pub(crate) presets: Vec<PresetItem>,
    pub(crate) current_preset: String,
    pub(crate) search_query: String,
    pub(crate) category_filter: String,
    pub(crate) sub_filter: String,
    pub(crate) show_settings: bool,
    pub(crate) show_new_profile_input: bool,
    pub(crate) server: server::Supervisor,
    apply_worker: Option<std::thread::JoinHandle<ApplyResult>>,
    pub(crate) server_logs: Vec<String>,
    pub(crate) show_console: bool,
    pub(crate) show_server_config: bool,
    pub(crate) server_config_edit: Option<config::ServerConfigEdit>,
    image_cache: HashMap<String, Option<slint::Image>>,
    map_image_cache: RefCell<HashMap<String, slint::Image>>,
    active_conflicts: Overlaps,
    library_conflicts: Overlaps,
    duplicates: Candidates,
    compare_worker: worker::Latest<CompareJob, bool>,
    compare_pending: Option<(String, String)>,
    visible_mods: HashSet<String>,
    mod_positions: HashMap<String, usize>,
    catalog_worker: worker::Latest<(PathBuf, Arc<Snapshot>), Catalog>,
    catalog_snapshot: Arc<Snapshot>,
    conflict_worker: worker::Latest<ConflictJob, ConflictResult>,
    index: Arc<Index>,
    pub(crate) catalog_ready: bool,
    conflicts_ready: bool,
    pub(crate) catalog_status: String,
    pub(crate) conflict_status: String,
    preview_warning: String,
    pub(crate) page: usize,
    pub(crate) page_count: usize,
}

impl AppState {
    pub(crate) fn new(data_dir: &Path, map_previews: Option<PathBuf>) -> Self {
        let profiles_dir = data_dir.join(PROFILES_DIR);
        let _ = fs::create_dir_all(&profiles_dir);
        let (config_file, config) =
            match config::app_config::AppConfigFile::load(&data_dir.join(CONFIG_FILE)) {
                Ok((file, config)) => (Ok(file), config),
                Err(error) => (Err(error), Config::default()),
            };

        let is_first_run = config.storage_path.is_empty()
            || config.target_path.is_empty()
            || config.server_bin_path.is_empty();

        let preview_cache = map_previews
            .as_deref()
            .and_then(|dir| mods::PreviewCache::open(dir, data_dir));
        let mut state = Self {
            config,
            config_file,
            profiles_dir,
            preview_cache,
            map_previews,
            mod_preview_dir: None,
            preview_rx: None,
            preview_worker: None,
            preview_pending: false,
            preview_priority: None,
            changed_previews: HashSet::new(),
            all_mods: Vec::new(),
            active_mods: HashSet::new(),
            profile_load_failed: false,
            profile_snapshot: None,
            presets: Vec::new(),
            current_preset: String::new(),
            search_query: String::new(),
            category_filter: "All".into(),
            sub_filter: "all".into(),
            show_settings: is_first_run || std::env::args().any(|a| a == "--test-settings"),
            show_new_profile_input: false,
            server: server::Supervisor::default(),
            apply_worker: None,
            server_logs: Vec::new(),
            show_console: false,
            show_server_config: false,
            server_config_edit: None,
            image_cache: HashMap::new(),
            map_image_cache: RefCell::new(HashMap::new()),
            active_conflicts: HashMap::new(),
            library_conflicts: HashMap::new(),
            duplicates: HashMap::new(),
            compare_worker: worker::Latest::new(duplicates::compare),
            compare_pending: None,
            visible_mods: HashSet::new(),
            mod_positions: HashMap::new(),
            catalog_worker: worker::Latest::new(|(path, previous), cancel| {
                catalog::scan_incremental(&path, &previous, cancel)
            }),
            catalog_snapshot: Arc::new(Snapshot::default()),
            conflict_worker: worker::Latest::new(
                |(index, selected): (Arc<Index>, HashSet<String>), cancel| {
                    catalog::conflicts(&index, &selected, cancel)
                },
            ),
            index: Arc::new(Index::new()),
            catalog_ready: false,
            conflicts_ready: false,
            catalog_status: String::new(),
            conflict_status: String::new(),
            preview_warning: String::new(),
            page: 0,
            page_count: 1,
        };
        state.scan_mods();
        state.scan_presets();

        state
    }

    pub(crate) fn saved_grid_view(&self) -> bool {
        self.preview_cache
            .as_ref()
            .and_then(mods::PreviewCache::grid_view)
            .unwrap_or(true)
    }

    pub(crate) fn save_grid_view(&self, grid: bool) {
        if let Some(cache) = &self.preview_cache {
            cache.save_grid_view(grid);
        }
    }

    pub(crate) fn map_preview(&self, path: &str) -> slint::Image {
        self.all_mods
            .iter()
            .find(|m| m.category == "Maps" && m.map_path == path)
            .map(|item| self.mod_map_preview(item))
            .unwrap_or_default()
    }

    fn mod_map_preview(&self, item: &ModMeta) -> slint::Image {
        if item.preview_file.is_empty() {
            return slint::Image::default();
        }
        if let Some(Some(image)) = self.image_cache.get(&item.filename) {
            return image.clone();
        }
        let mut cache = self.map_image_cache.borrow_mut();
        if let Some(image) = cache.get(&item.preview_file) {
            return image.clone();
        }
        let Some(image) = mods::read_session_preview(Path::new(&item.preview_file)) else {
            return slint::Image::default();
        };
        if cache.len() >= MAX_EAGER_MOD_MAPS {
            cache.clear();
        }
        cache.insert(item.preview_file.clone(), image.clone());
        image
    }

    pub(crate) fn get_map_items(&self, selected: &str) -> Vec<MapItem> {
        let preview_dir = self.map_previews.as_deref();

        let mut items = Vec::new();
        let mut added_paths = HashSet::new();

        // 1. Vanilla maps
        for (title, path, filename, bytes) in VANILLA_MAPS {
            let img = preview_dir
                .and_then(|dir| {
                    let target_file = dir.join(filename);
                    if !target_file.exists() && fs::write(&target_file, bytes).is_err() {
                        return None;
                    }
                    slint::Image::load_from_path(&target_file).ok()
                })
                .unwrap_or_default();
            items.push(MapItem {
                title: (*title).into(),
                path: (*path).into(),
                badge: "VANILLA".into(),
                preview: img,
            });
            added_paths.insert((*path).to_string());
        }

        // Always keep every map selectable. Avoid decoding thousands of large
        // thumbnails at once; the detail pane can load one on hover or click.
        let map_count = self
            .all_mods
            .iter()
            .filter(|m| m.category == "Maps")
            .count();
        for m in &self.all_mods {
            if m.category == "Maps" {
                let map_path = m.map_path.clone();
                if map_path.is_empty() || added_paths.contains(&map_path) {
                    continue;
                }
                let img = if load_map_thumb(map_count, &map_path, selected) {
                    self.mod_map_preview(m)
                } else {
                    slint::Image::default()
                };

                items.push(MapItem {
                    title: m.title.clone().into(),
                    path: map_path.clone().into(),
                    badge: "MOD".into(),
                    preview: img,
                });
                added_paths.insert(map_path);
            }
        }

        items
    }

    pub(crate) fn config_error(&self) -> Option<&str> {
        self.config_file.as_ref().err().map(String::as_str)
    }

    pub(crate) fn save_config(&mut self, next: Config) -> Result<(), String> {
        if self.is_applying() {
            return Err("Wait for the current deployment before changing paths".into());
        }
        self.config_file
            .as_mut()
            .map_err(|e| e.clone())?
            .save(&next)?;
        self.config = next;
        Ok(())
    }

    pub(crate) fn scan_mods(&mut self) {
        // Drop old preview results and cancel old scan/conflict snapshots.
        self.preview_rx = None;
        self.preview_pending = false;
        self.preview_priority = None;
        self.changed_previews.clear();
        self.mod_preview_dir = None;
        self.all_mods.clear();
        self.image_cache.clear();
        self.map_image_cache.get_mut().clear();
        self.active_conflicts.clear();
        self.library_conflicts.clear();
        self.duplicates.clear();
        self.compare_worker.cancel();
        self.compare_pending = None;
        self.visible_mods.clear();
        self.mod_positions.clear();
        self.index = Arc::new(Index::new());
        self.catalog_ready = false;
        self.conflicts_ready = false;
        self.catalog_status = "Scanning mod library…".into();
        self.conflict_status.clear();
        self.preview_warning.clear();
        self.page = 0;
        self.conflict_worker.cancel();
        if let Some(error) = self.config_error().map(str::to_owned) {
            self.catalog_worker.cancel();
            self.catalog_status = error;
            return;
        }
        self.catalog_worker.request((
            PathBuf::from(&self.config.storage_path),
            self.catalog_snapshot.clone(),
        ));
    }

    pub(crate) fn poll_catalog(&mut self) -> bool {
        let mut changed = false;
        if let Some(result) = self.catalog_worker.poll() {
            match result {
                Ok(catalog) => {
                    self.catalog_ready = true;
                    self.catalog_status = format!(
                        "{} mods · {} rejected",
                        catalog.mods.len(),
                        catalog.rejected
                    );
                    println!(
                        "Found {} valid mods in storage ({} reused)",
                        catalog.mods.len(),
                        catalog.reused
                    );
                    self.catalog_snapshot = catalog.snapshot;
                    self.all_mods = catalog.mods;
                    self.mod_positions = self
                        .all_mods
                        .iter()
                        .enumerate()
                        .map(|(index, item)| (item.filename.clone(), index))
                        .collect();
                    self.index = catalog.index;
                    self.library_conflicts = catalog.library_overlaps;
                    self.duplicates = catalog.duplicates;
                    self.recalculate_conflicts();
                    self.start_previews();
                }
                Err(e) => {
                    self.catalog_ready = false;
                    self.catalog_status = format!("Scan unavailable: {e}");
                }
            }
            changed = true;
        }
        if let Some(result) = self.conflict_worker.poll() {
            match result {
                Ok(conflicts) => {
                    self.active_conflicts = conflicts;
                    self.conflicts_ready = true;
                    self.conflict_status = format!(
                        "{} selected mods with overlaps",
                        self.active_conflicts.len()
                    );
                }
                Err(e) => {
                    self.conflicts_ready = false;
                    self.conflict_status = format!("Conflict analysis unavailable: {e}");
                }
            }
            changed = true;
        }
        if let Some(result) = self.compare_worker.poll() {
            if let Some((left, right)) = self.compare_pending.take() {
                if let Some(candidate) = self.duplicates.get_mut(&left) {
                    candidate.record(&right, &result);
                }
                if let Some(candidate) = self.duplicates.get_mut(&right) {
                    candidate.record(&left, &result);
                }
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn verify_duplicate(&mut self, name: &str, peer: &str) -> Result<(), String> {
        self.ensure_catalog_ready()?;
        if self.compare_pending.is_some() {
            return Err("Another byte comparison is running".into());
        }
        let candidate = self
            .duplicates
            .get(name)
            .ok_or("No such candidate; Refresh and reselect")?;
        if candidate.peer != peer || name == peer {
            return Err("Candidate changed; reselect the archive".into());
        }
        let stamp = |filename: &str| {
            self.all_mods
                .iter()
                .find(|item| item.filename == filename)
                .and_then(|item| item.stamp.clone())
                .ok_or("Archive not in current scan")
        };
        let job = CompareJob {
            storage: PathBuf::from(&self.config.storage_path),
            left: name.to_owned(),
            right: peer.to_owned(),
            left_stamp: stamp(name)?,
            right_stamp: stamp(peer)?,
        };
        self.compare_pending = Some((job.left.clone(), job.right.clone()));
        self.compare_worker.request(job);
        Ok(())
    }

    pub(crate) fn next_duplicate_peer(&mut self, name: &str, peer: &str) -> Result<(), String> {
        self.ensure_catalog_ready()?;
        if self.compare_pending.is_some() {
            return Err("A byte comparison is running".into());
        }
        self.duplicates
            .get_mut(name)
            .ok_or("No such candidate")?
            .next_peer(name, peer)
    }

    pub(crate) fn ensure_catalog_ready(&self) -> Result<(), String> {
        if let Some(error) = self.config_error() {
            return Err(error.into());
        }
        if self.catalog_ready {
            Ok(())
        } else {
            Err("Mod catalog is unavailable; finish a successful Refresh first".into())
        }
    }

    fn start_previews(&mut self) {
        if self
            .preview_worker
            .as_ref()
            .is_some_and(|w| !w.is_finished())
        {
            self.preview_pending = true;
            return;
        }
        if let Some(worker) = self.preview_worker.take() {
            let _ = worker.join(); // already finished
        }
        self.preview_pending = false;
        if self.all_mods.is_empty() {
            return;
        }
        let dir = match platform::files::preview_tempdir() {
            Ok(dir) => dir,
            Err(e) => {
                self.preview_warning = format!("Preview directory unavailable: {e}");
                return;
            }
        };
        let dir = std::sync::Arc::new(dir);
        let worker_dir = dir.clone();
        let query = self.search_query.to_lowercase();
        let visible: Vec<_> = self
            .all_mods
            .iter()
            .filter(|m| self.matches_current_filter(m, &query, &self.category_filter))
            .collect();
        let (_, _, range) = page_bounds(visible.len(), self.page, PAGE_SIZE);
        let priority = Arc::new(Mutex::new(
            visible[range].iter().map(|m| m.filename.clone()).collect(),
        ));
        let worker_priority = priority.clone();
        let mut jobs: HashMap<_, _> = self
            .all_mods
            .iter()
            .enumerate()
            .map(|(index, item)| (item.filename.clone(), (index, item.stamp.clone())))
            .collect();
        let mut order: VecDeque<_> = self.all_mods.iter().map(|m| m.filename.clone()).collect();
        let prefer_raw = mods::prefer_raw_previews(jobs.len());
        let storage = PathBuf::from(&self.config.storage_path);
        let cache = self.preview_cache.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(16);
        let worker = std::thread::Builder::new()
            .name("beamforge-previews".into())
            .spawn(move || {
                let mut written = 0u64;
                let mut hits = 0usize;
                let mut generated = 0usize;
                while let Some((filename, (index, stamp))) =
                    next_preview_job(&worker_priority, &mut order, &mut jobs)
                {
                    let source = storage.join(&filename);
                    let base = worker_dir.path().join(format!("mod-{index}"));
                    let still_current = || {
                        stamp.as_ref().is_some_and(|expected| {
                            platform::files::FileStamp::at(&source)
                                .is_ok_and(|actual| actual == *expected)
                        })
                    };
                    let result = still_current()
                        .then(|| {
                            mods::extract_session_preview(
                                &source,
                                &base,
                                cache.as_ref(),
                                prefer_raw,
                            )
                        })
                        .flatten();
                    let result = if let Some((path, hit, size)) = result {
                        if !still_current() {
                            let _ = fs::remove_file(path);
                            continue;
                        }
                        if hit {
                            hits += 1;
                        } else {
                            generated += 1;
                        }
                        if written.saturating_add(size) > mods::SESSION_PREVIEW_BUDGET {
                            let _ = fs::remove_file(path);
                            let _ = tx.send((String::new(), "Preview disk budget reached".into()));
                            break;
                        }
                        written += size;
                        path.to_string_lossy().into_owned()
                    } else {
                        String::new()
                    };
                    if tx.send((filename, result)).is_err() {
                        break;
                    }
                }
                println!(
                    "Preview cache: {} hits, {} generated (enabled: {})",
                    hits,
                    generated,
                    cache.is_some()
                );
            });
        match worker {
            Ok(worker) => {
                self.mod_preview_dir = Some(dir);
                self.preview_rx = Some(rx);
                self.preview_worker = Some(worker);
                self.preview_priority = Some(priority);
            }
            Err(e) => self.preview_warning = format!("Cannot start preview worker: {e}"),
        }
    }

    // (visible library status/row changed, a selectable map's thumbnail changed).
    pub(crate) fn poll_previews(&mut self) -> (bool, bool) {
        if self.preview_pending && self.preview_worker.as_ref().is_none_or(|w| w.is_finished()) {
            self.start_previews();
            return (true, false);
        }
        let mut changed = false;
        let mut map_changed = false;
        let mut done = false;
        if let Some(rx) = &self.preview_rx {
            for _ in 0..16 {
                match rx.try_recv() {
                    Ok((name, path)) => {
                        if name.is_empty() {
                            self.preview_warning = path;
                            changed = true;
                        } else if let Some(m) = self
                            .mod_positions
                            .get(&name)
                            .and_then(|&i| self.all_mods.get_mut(i))
                        {
                            if m.preview_file != path {
                                map_changed |= m.category == "Maps" && !m.map_path.is_empty();
                                m.preview_file = path;
                                self.image_cache.remove(&name);
                                if self.visible_mods.contains(&name) {
                                    self.changed_previews.insert(name);
                                    changed = true;
                                }
                            }
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        done = true;
                        break;
                    }
                }
            }
        }
        if done {
            self.preview_rx = None;
            self.preview_priority = None;
        }
        (changed, map_changed)
    }

    pub(crate) fn scan_presets(&mut self) {
        self.presets.clear();
        if !fs::symlink_metadata(&self.profiles_dir)
            .is_ok_and(|m| platform::files::is_plain_dir(&m))
        {
            return;
        }
        if let Ok(entries) = fs::read_dir(&self.profiles_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json")
                    && fs::symlink_metadata(&path).is_ok_and(|m| platform::files::is_plain_file(&m))
                    && path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| platform::files::validate_component(n).is_ok())
                {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        let count = profiles::load(&path)
                            .ok()
                            .map(|v| v.len() as i32)
                            .unwrap_or(0);
                        self.presets.push(PresetItem {
                            name: stem.into(),
                            count,
                        });
                    }
                }
            }
        }

        self.presets.sort_by(|a, b| a.name.cmp(&b.name));
    }

    pub(crate) fn recalculate_conflicts(&mut self) {
        self.active_conflicts.clear();
        self.conflicts_ready = false;
        if self.catalog_ready {
            self.conflict_status = "Checking selected overlaps…".into();
            self.conflict_worker
                .request((self.index.clone(), self.active_mods.clone()));
        }
    }

    pub(crate) fn load_preset(&mut self, name: &str) -> Result<(), String> {
        let result = (|| -> Result<(Vec<String>, Vec<u8>), String> {
            let safe_name = sanitize_profile_name(name);
            if safe_name.is_empty() || safe_name != name {
                return Err("Invalid profile name".into());
            }
            let dir = self.profiles_dir.as_path();
            if !platform::files::is_plain_dir(
                &fs::symlink_metadata(dir).map_err(|e| e.to_string())?,
            ) {
                return Err("Profile directory must not be a symlink".into());
            }
            let filename = format!("{}.json", safe_name);
            platform::files::validate_component(&filename)?;
            let path = dir.join(filename);
            profiles::snapshot(&path)
        })();
        match result {
            Ok((mods, snapshot)) => {
                self.profile_snapshot = Some(snapshot);
                self.current_preset = name.to_string();
                self.active_mods = mods.into_iter().collect();
                self.profile_load_failed = false;
                self.recalculate_conflicts();
                Ok(())
            }
            Err(e) => {
                // The old draft is still displayed. Keep its original bytes for
                // dirty-state comparison; profile_load_failed forbids writes.
                self.profile_load_failed = true;
                Err(e)
            }
        }
    }

    pub(crate) fn has_unsaved_selection(&self) -> bool {
        selection_changed(&self.active_mods, self.profile_snapshot.as_deref())
    }

    pub(crate) fn save_preset_by_name(&mut self, name: &str) -> Result<(), String> {
        let path = editable_profile_path(
            &self.profiles_dir,
            name,
            &self.current_preset,
            self.profile_load_failed,
        )?;
        let mut mods_vec: Vec<&String> = self.active_mods.iter().collect();
        for name in &mods_vec {
            filesystem::deployment::validate_name(name)?;
        }
        mods_vec.sort();
        let json = serde_json::to_string_pretty(&mods_vec).map_err(|e| e.to_string())?;
        let expected = self
            .profile_snapshot
            .as_deref()
            .ok_or("Select the profile before saving")?;
        profiles::save(&path, json.as_bytes(), Some(expected))?;
        self.profile_snapshot = Some(json.into_bytes());
        self.scan_presets();
        Ok(())
    }

    pub(crate) fn delete_preset_by_name(&mut self, name: &str) -> Result<PathBuf, String> {
        let path = editable_profile_path(
            &self.profiles_dir,
            name,
            &self.current_preset,
            self.profile_load_failed,
        )?;
        let expected = self
            .profile_snapshot
            .as_deref()
            .ok_or("Select the profile before archiving")?;
        let backup = profiles::archive(&path, expected)?;
        self.current_preset.clear();
        self.profile_snapshot = None;
        self.active_mods.clear();
        self.recalculate_conflicts();
        self.scan_presets();
        Ok(backup)
    }

    pub(crate) fn missing_mods(&self) -> Vec<String> {
        missing_archives(&self.active_mods, &self.all_mods)
    }

    pub(crate) fn remove_missing_mods(&mut self) -> Result<usize, String> {
        self.ensure_catalog_ready()?;
        if self.profile_load_failed {
            return Err("Select a valid profile first".into());
        }
        let missing = self.missing_mods();
        for name in &missing {
            self.active_mods.remove(name);
        }
        self.recalculate_conflicts();
        Ok(missing.len())
    }

    pub(crate) fn is_server_running(&self) -> bool {
        self.server.is_busy()
    }

    pub(crate) fn ensure_server_idle(&self) -> Result<(), String> {
        if self.is_applying() {
            return Err("Wait for the current deployment to finish".into());
        }
        self.config_file
            .as_ref()
            .map_err(|e| e.clone())?
            .ensure_current()?;
        self.server.can_start()?;
        platform::ensure_no_external_server(Path::new(&self.config.server_bin_path))
    }

    pub(crate) fn push_server_log(&mut self, line: String) {
        self.server_logs.push(line);
        if self.server_logs.len() > 1000 {
            let excess = self.server_logs.len() - 1000;
            self.server_logs.drain(0..excess);
        }
    }

    pub(crate) fn is_applying(&self) -> bool {
        self.apply_worker.is_some()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn legacy_migration_plan(
        &self,
    ) -> Result<Option<filesystem::deployment::LegacyPlan>, String> {
        self.ensure_server_idle()?;
        self.ensure_catalog_ready()?;
        filesystem::deployment::plan_legacy_migration(
            Path::new(&self.config.storage_path),
            Path::new(&self.config.target_path),
        )
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn start_legacy_migration(
        &mut self,
        approved: filesystem::deployment::LegacyPlan,
    ) -> Result<(), String> {
        self.ensure_server_idle()?;
        self.ensure_catalog_ready()?;
        let config = self.config.clone();
        self.apply_worker = Some(
            std::thread::Builder::new()
                .name("beamforge-migrate".into())
                .spawn(move || {
                    filesystem::deployment::migrate_legacy(
                        Path::new(&config.storage_path),
                        Path::new(&config.target_path),
                        Path::new(&config.server_bin_path),
                        &approved,
                    )
                    .map(ApplyOutcome::LegacyMigrated)
                })
                .map_err(|e| format!("Cannot start migration worker: {e}"))?,
        );
        Ok(())
    }

    pub(crate) fn start_apply(&mut self) -> Result<(), String> {
        self.ensure_server_idle()?;
        self.ensure_catalog_ready()?;
        if !self.conflicts_ready {
            return Err("Wait for successful conflict analysis".into());
        }
        if self.profile_load_failed || self.current_preset.is_empty() {
            return Err("Select or create a valid profile before applying mods".into());
        }
        let selected = self.active_mods.clone();
        let items = self.selected_archives(&selected)?;
        let config = self.config.clone();
        let profile = self.current_preset.clone();
        self.apply_worker = Some(
            std::thread::Builder::new()
                .name("beamforge-deploy".into())
                .spawn(move || {
                    let storage = Path::new(&config.storage_path);
                    let target = Path::new(&config.target_path);
                    verify_archive_items(storage, &items)?;
                    let expected: HashMap<_, _> = items
                        .iter()
                        .map(|item| {
                            item.stamp
                                .clone()
                                .map(|stamp| (item.filename.clone(), stamp))
                                .ok_or_else(|| {
                                    format!("Missing scan identity for {}", item.filename)
                                })
                        })
                        .collect::<Result<_, _>>()?;
                    platform::ensure_no_external_server(Path::new(&config.server_bin_path))?;
                    filesystem::deployment::apply(
                        storage,
                        target,
                        &selected,
                        Path::new(&config.server_bin_path),
                        &expected,
                    )
                    .map(|count| ApplyOutcome::Applied(count, profile))
                })
                .map_err(|e| format!("Cannot start deployment worker: {e}"))?,
        );
        Ok(())
    }

    pub(crate) fn poll_apply(&mut self) -> Option<ApplyResult> {
        if self
            .apply_worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            self.finish_apply()
        } else {
            None
        }
    }

    pub(crate) fn finish_apply(&mut self) -> Option<ApplyResult> {
        self.apply_worker.take().map(|worker| {
            worker.join().unwrap_or_else(|_| {
                Err("Deployment worker interrupted; inspect the target before retrying".into())
            })
        })
    }

    fn selected_archives(&self, names: &HashSet<String>) -> Result<Vec<ModMeta>, String> {
        names
            .iter()
            .map(|name| {
                filesystem::deployment::validate_name(name)?;
                self.all_mods
                    .iter()
                    .find(|item| &item.filename == name)
                    .cloned()
                    .ok_or_else(|| format!("Selected archive is missing or invalid: {name}"))
            })
            .collect()
    }

    pub(crate) fn verify_archives(&self, names: &HashSet<String>) -> Result<(), String> {
        self.ensure_catalog_ready()?;
        let items = self.selected_archives(names)?;
        verify_archive_items(Path::new(&self.config.storage_path), &items)
    }

    pub(crate) fn sync_ui(&mut self, ui: &AppWindow) {
        ui.set_storage_path(self.config.storage_path.clone().into());
        ui.set_target_path(self.config.target_path.clone().into());
        ui.set_server_bin_path(self.config.server_bin_path.clone().into());
        ui.set_current_preset(self.current_preset.clone().into());
        ui.set_active_category(self.category_filter.clone().into());
        ui.set_sub_filter(self.sub_filter.clone().into());
        ui.set_show_settings(self.show_settings);
        ui.set_show_new_profile_input(self.show_new_profile_input);
        ui.set_show_console(self.show_console);
        ui.set_console_text(self.server_logs.join("\n").into());
        ui.set_show_server_config(self.show_server_config);

        let running = self.is_server_running();
        ui.set_server_running(running);
        ui.set_applying(self.is_applying());
        ui.set_server_stop_phase(self.server.stop_phase());

        ui.set_presets(ModelRc::new(VecModel::from(self.presets.clone())));

        self.sync_mods_ui(ui);
    }

    pub(crate) fn matches_current_filter(&self, item: &ModMeta, query: &str, cat: &str) -> bool {
        matches_filter(
            item,
            &self.active_mods,
            query,
            cat,
            &self.sub_filter,
            self.library_conflicts.contains_key(&item.filename),
            self.duplicates.contains_key(&item.filename),
        )
    }

    fn sync_catalog_status(&self, ui: &AppWindow) {
        let conflict_error = if self
            .conflict_status
            .starts_with("Conflict analysis unavailable:")
        {
            self.conflict_status.as_str()
        } else {
            ""
        };
        ui.set_catalog_status(
            format!(
                "{}  {}  {}",
                self.catalog_status, conflict_error, self.preview_warning
            )
            .trim()
            .into(),
        );
    }

    pub(crate) fn sync_previews_ui(&mut self, ui: &AppWindow) {
        self.sync_catalog_status(ui);
        let model = ui.get_mods();
        let inspector = ui.get_inspector_open().then(|| ui.get_inspected_mod().name);
        for i in 0..model.row_count() {
            let Some(mut row) = model.row_data(i) else {
                continue;
            };
            if !self.changed_previews.remove(row.name.as_str()) {
                continue;
            }
            let image = self
                .mod_positions
                .get(row.name.as_str())
                .and_then(|&index| self.all_mods.get(index))
                .and_then(|item| mods::read_session_preview(Path::new(&item.preview_file)));
            row.has_preview = image.is_some();
            row.preview = image.clone().unwrap_or_default();
            self.image_cache.insert(row.name.to_string(), image);
            if inspector.as_ref() == Some(&row.name) {
                ui.set_inspected_mod(row.clone());
            }
            model.set_row_data(i, row);
        }
        self.changed_previews.clear();
    }

    pub(crate) fn sync_mods_ui(&mut self, ui: &AppWindow) {
        self.changed_previews.clear();
        if matches!(self.sub_filter.as_str(), "overlaps" | "duplicates") && !self.catalog_ready {
            // No valid library result after refresh/failure. Do not leave
            // a stale overlap-only filter that looks like an empty result.
            self.sub_filter = "all".into();
            ui.set_sub_filter("all".into());
        }
        let query = self.search_query.to_lowercase();
        let cat = &self.category_filter;
        let total = self.all_mods.len();
        let active = self
            .all_mods
            .iter()
            .filter(|m| self.active_mods.contains(&m.filename))
            .count();
        let inactive = total.saturating_sub(active);

        let total_active_bytes: u64 = self
            .all_mods
            .iter()
            .filter(|m| self.active_mods.contains(&m.filename))
            .map(|m| m.size_bytes)
            .sum();

        ui.set_total_count(total as i32);
        ui.set_active_count(active as i32);
        ui.set_missing_count(if self.catalog_ready {
            self.missing_mods().len() as i32
        } else {
            0
        });
        ui.set_inactive_count(inactive as i32);
        ui.set_total_size_str(format_size(total_active_bytes).into());

        // The library-wide warning is a persistent result of the catalog
        // scan; the selected warning is reset and recomputed for every draft.
        ui.set_conflict_count(self.active_conflicts.len() as i32);
        ui.set_library_conflict_count(self.library_conflicts.len() as i32);
        ui.set_library_conflicts_ready(self.catalog_ready);
        ui.set_duplicate_count(self.duplicates.len() as i32);
        let visible: Vec<_> = self
            .all_mods
            .iter()
            .filter(|m| self.matches_current_filter(m, &query, cat))
            .collect();
        let (page_index, page_count, range) = page_bounds(visible.len(), self.page, PAGE_SIZE);
        self.page = page_index;
        self.page_count = page_count;
        let page = &visible[range];
        let visible_mods = page.iter().map(|m| m.filename.clone()).collect();
        if self.visible_mods != visible_mods {
            if let Some(priority) = &self.preview_priority {
                if let Ok(mut pending) = priority.lock() {
                    *pending = page.iter().map(|m| m.filename.clone()).collect();
                }
            }
            self.visible_mods = visible_mods;
        }
        self.image_cache
            .retain(|name, _| self.visible_mods.contains(name));
        ui.set_has_previous_page(self.page > 0);
        ui.set_has_next_page(self.page + 1 < self.page_count);
        ui.set_page_label(format!("Page {} / {}", self.page + 1, self.page_count).into());
        self.sync_catalog_status(ui);
        ui.set_catalog_ready(self.catalog_ready);
        ui.set_conflicts_ready(self.conflicts_ready);
        let filtered: Vec<ModItem> = page
            .iter()
            .map(|m| {
                let (has_conflict, conflict_desc) =
                    if let Some(desc) = self.active_conflicts.get(&m.filename) {
                        (true, desc.clone())
                    } else {
                        (false, String::new())
                    };

                let library_desc = self.library_conflicts.get(&m.filename);
                let duplicate = self.duplicates.get(&m.filename);
                let peer = duplicate
                    .and_then(|d| self.mod_positions.get(&d.peer))
                    .and_then(|&i| self.all_mods.get(i));

                let (has_preview, img) = match self.image_cache.get(&m.filename) {
                    Some(Some(img)) => (true, img.clone()),
                    Some(None) => (false, slint::Image::default()),
                    None => {
                        let img_opt = if !m.preview_file.is_empty() && m.preview_file != "none" {
                            mods::read_session_preview(Path::new(&m.preview_file))
                        } else {
                            None
                        };
                        let has_p = img_opt.is_some();
                        let fallback_img = img_opt.clone().unwrap_or_default();
                        self.image_cache.insert(m.filename.clone(), img_opt);
                        (has_p, fallback_img)
                    }
                };

                ModItem {
                    name: m.filename.clone().into(),
                    title: m.title.clone().into(),
                    category: m.category.clone().into(),
                    author: m.author.clone().into(),
                    version: m.version.clone().into(),
                    archive_bytes: m.size_bytes.to_string().into(),
                    duplicate_peer_bytes: peer
                        .map(|m| m.size_bytes.to_string())
                        .unwrap_or_default()
                        .into(),
                    duplicate_peer_version: peer
                        .map(|m| m.version.as_str())
                        .unwrap_or_default()
                        .into(),
                    size_str: m.size_str.clone().into(),
                    checked: self.active_mods.contains(&m.filename),
                    has_preview,
                    preview: img,
                    has_conflict,
                    conflict_desc: conflict_desc.into(),
                    has_library_conflict: library_desc.is_some(),
                    library_conflict_desc: library_desc
                        .map(String::as_str)
                        .unwrap_or_default()
                        .into(),
                    duplicate_kind: duplicate.map_or(0, |d| d.shown_kind()),
                    duplicate_desc: duplicate
                        .map(|d| d.description())
                        .unwrap_or_default()
                        .into(),
                    duplicate_peer: duplicate
                        .map(|d| d.peer.as_str())
                        .unwrap_or_default()
                        .into(),
                    duplicate_peer_count: duplicate.map_or(0, |d| d.peer_count()),
                    duplicate_busy: self.compare_pending.is_some(),
                }
            })
            .collect();

        // The inspector is a snapshot of the same page model, not an independent selection.
        // Rebind it after preview, selection and conflict updates; clear it on a page/filter
        // change that removes its archive, or while a new storage is being indexed.
        let inspected = if self.catalog_ready && ui.get_inspector_open() {
            let previous = ui.get_inspected_mod();
            inspected_on_page(&filtered, previous.name.as_str()).cloned()
        } else {
            None
        };
        if let Some(item) = inspected {
            ui.set_inspected_mod(item);
        } else {
            ui.set_inspector_open(false);
            ui.set_inspected_mod(ModItem::default());
        }
        ui.set_mods(ModelRc::new(VecModel::from(filtered)));
    }

    pub(crate) fn delete_mod_from_storage(&mut self, filename: &str) -> Result<(), String> {
        // Keep the backend refusal authoritative even if an old UI invokes it.
        filesystem::deployment::delete_archive(
            Path::new(&self.config.storage_path),
            Path::new(&self.config.target_path),
            filename,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn map_thumbnail_cache_is_reused_and_cleared_on_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = AppState::new(dir.path(), None);
        let zip = dir.path().join("map.zip");
        fs::write(&zip, mods::archive::fixtures::VALID_PREVIEW).unwrap();
        let (path, _, _) =
            mods::extract_session_preview(&zip, &dir.path().join("map"), None, true).unwrap();
        let item = ModMeta {
            filename: "map.zip".into(),
            category: "Maps".into(),
            preview_file: path.to_string_lossy().into_owned(),
            ..ModMeta::default()
        };
        assert_eq!(app.mod_map_preview(&item).size().width, 640);
        assert_eq!(app.map_image_cache.borrow().len(), 1);
        assert_eq!(app.mod_map_preview(&item).size().width, 640);
        assert_eq!(app.map_image_cache.borrow().len(), 1);
        app.scan_mods();
        assert!(app.map_image_cache.borrow().is_empty());
    }

    #[test]
    fn preview_priority_follows_latest_page_without_repeating_jobs() {
        let mut order = VecDeque::from(["a".into(), "b".into(), "c".into(), "d".into()]);
        let priority = Mutex::new(VecDeque::from(["b".into()]));
        let mut jobs = HashMap::from([
            ("a".into(), 0),
            ("b".into(), 1),
            ("c".into(), 2),
            ("d".into(), 3),
        ]);
        assert_eq!(
            next_preview_job(&priority, &mut order, &mut jobs),
            Some(("b".into(), 1))
        );
        *priority.lock().unwrap() = VecDeque::from(["d".into(), "b".into(), "c".into()]);
        assert_eq!(
            next_preview_job(&priority, &mut order, &mut jobs),
            Some(("d".into(), 3))
        );
        assert_eq!(
            next_preview_job(&priority, &mut order, &mut jobs),
            Some(("c".into(), 2))
        );
        assert_eq!(
            next_preview_job(&priority, &mut order, &mut jobs),
            Some(("a".into(), 0))
        );
        assert!(next_preview_job(&priority, &mut order, &mut jobs).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn migration_worker_registers_legacy_links_before_separate_apply() {
        use std::os::unix::fs::symlink;
        use std::time::{Duration, Instant};
        let root = tempfile::tempdir().unwrap();
        let storage = root.path().join("storage");
        let target = root.path().join("Client");
        let profiles = root.path().join(PROFILES_DIR);
        for dir in [&storage, &target, &profiles] {
            fs::create_dir(dir).unwrap();
        }
        let archive = mods::archive::fixtures::VALID_PREVIEW;
        for name in ["old.zip", "selected.zip"] {
            fs::write(storage.join(name), archive).unwrap();
            symlink(storage.join(name), target.join(name)).unwrap();
        }
        let config = Config {
            storage_path: storage.to_str().unwrap().into(),
            target_path: target.to_str().unwrap().into(),
            server_bin_path: root.path().join("fixture-server").to_str().unwrap().into(),
        };
        let config_bytes = serde_json::to_vec(&config).unwrap();
        fs::write(root.path().join(CONFIG_FILE), &config_bytes).unwrap();
        let profile = profiles.join("track.json");
        let profile_bytes = br#"["selected.zip"]"#;
        fs::write(&profile, profile_bytes).unwrap();

        let mut app = AppState::new(root.path(), None);
        app.load_preset("track").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.catalog_ready || !app.conflicts_ready {
            assert!(Instant::now() < deadline, "{}", app.catalog_status);
            app.poll_catalog();
            std::thread::sleep(Duration::from_millis(5));
        }
        let approved = app.legacy_migration_plan().unwrap().unwrap();
        assert!(target.join("old.zip").is_symlink());
        assert!(!target.join(".beamforge-managed.json").exists());

        app.start_legacy_migration(approved).unwrap();
        assert_eq!(
            app.finish_apply().unwrap().unwrap(),
            ApplyOutcome::LegacyMigrated(2)
        );
        assert!(target.join("old.zip").is_symlink());
        assert!(target.join("selected.zip").is_symlink());
        assert!(app.legacy_migration_plan().unwrap().is_none());
        assert_eq!(fs::read(&profile).unwrap(), profile_bytes);

        app.start_apply().unwrap();
        assert_eq!(
            app.finish_apply().unwrap().unwrap(),
            ApplyOutcome::Applied(1, "track".into())
        );
        assert!(!target.join("old.zip").is_symlink());
        assert!(target.join("selected.zip").is_symlink());
        assert_eq!(fs::read(storage.join("old.zip")).unwrap(), archive);
        assert_eq!(fs::read(storage.join("selected.zip")).unwrap(), archive);
        assert_eq!(fs::read(&profile).unwrap(), profile_bytes);
        assert_eq!(
            fs::read(root.path().join(CONFIG_FILE)).unwrap(),
            config_bytes
        );
    }

    #[test]
    fn deployment_worker_blocks_path_changes_and_preserves_snapshot_result() {
        let root = tempfile::tempdir().unwrap();
        let mut app = AppState::new(root.path(), None);
        let (tx, rx) = std::sync::mpsc::channel();
        app.apply_worker = Some(std::thread::spawn(move || {
            rx.recv().unwrap();
            Ok(ApplyOutcome::Applied(2, "track".into()))
        }));
        assert!(app.is_applying());
        assert!(app.poll_apply().is_none());
        assert!(app.save_config(Config::default()).is_err());
        assert!(app.ensure_server_idle().is_err());
        assert!(!root.path().join(CONFIG_FILE).exists());
        tx.send(()).unwrap();
        assert_eq!(
            app.finish_apply().unwrap().unwrap(),
            ApplyOutcome::Applied(2, "track".into())
        );
        assert!(!app.is_applying());
    }

    #[test]
    fn draft_comparison_uses_exact_sets_and_initial_empty_state() {
        let selected = HashSet::from(["a.zip".into(), "b.zip".into()]);
        assert!(!selection_changed(&HashSet::new(), None));
        assert!(selection_changed(&selected, None));
        assert!(!selection_changed(
            &selected,
            Some(br#"[ "b.zip", "a.zip", "a.zip" ]"#)
        ));
        assert!(selection_changed(&selected, Some(br#"["A.zip","b.zip"]"#)));
        assert!(selection_changed(&HashSet::new(), Some(br#"["a.zip"]"#)));
    }

    #[test]
    fn large_map_models_only_load_the_selected_mod_thumbnail() {
        assert!(load_map_thumb(MAX_EAGER_MOD_MAPS, "/map-a", ""));
        assert!(!load_map_thumb(MAX_EAGER_MOD_MAPS + 1, "/map-a", "/map-b"));
        assert!(load_map_thumb(MAX_EAGER_MOD_MAPS + 1, "/map-b", "/map-b"));
    }

    #[test]
    fn only_selected_valid_profile_can_be_edited() {
        assert_eq!(
            editable_profile_path(Path::new(PROFILES_DIR), "A", "A", false).unwrap(),
            Path::new(PROFILES_DIR).join("A.json")
        );
        assert!(editable_profile_path(Path::new(PROFILES_DIR), "B", "A", false).is_err());
        assert!(editable_profile_path(Path::new(PROFILES_DIR), "A", "A", true).is_err());
        assert!(editable_profile_path(Path::new(PROFILES_DIR), "", "", false).is_err());
        assert!(editable_profile_path(Path::new(PROFILES_DIR), "../A", "../A", false).is_err());
    }

    #[test]
    fn missing_archives_are_identified_by_exact_filename() {
        let selected = HashSet::from([
            "present.zip".into(),
            "missing.zip".into(),
            "other.zip".into(),
        ]);
        let catalog = vec![ModMeta {
            filename: "present.zip".into(),
            ..Default::default()
        }];
        assert_eq!(
            missing_archives(&selected, &catalog),
            vec!["missing.zip".to_owned(), "other.zip".to_owned()]
        );
        assert_eq!(selected.len(), 3);
    }

    #[test]
    fn page_bounds_never_skip_or_duplicate_items() {
        assert_eq!(page_bounds(0, 99, 64), (0, 1, 0..0));
        assert_eq!(page_bounds(160, 0, 64), (0, 3, 0..64));
        assert_eq!(page_bounds(160, 1, 64), (1, 3, 64..128));
        assert_eq!(page_bounds(160, 99, 64), (2, 3, 128..160));
    }
    #[test]
    fn inspector_tracks_exact_archive_and_latest_snapshot() {
        let old = ModItem {
            name: "a.zip".into(),
            title: "Same title".into(),
            checked: false,
            ..Default::default()
        };
        let updated = ModItem {
            checked: true,
            conflict_desc: "new overlap".into(),
            ..old.clone()
        };
        let other = ModItem {
            name: "b.zip".into(),
            title: old.title.clone(),
            ..Default::default()
        };
        let page = [other.clone(), updated];
        let inspected = inspected_on_page(&page, old.name.as_str()).unwrap();
        assert!(inspected.checked);
        assert_eq!(inspected.conflict_desc.as_str(), "new overlap");
        assert!(inspected_on_page(&[other], old.name.as_str()).is_none());
        assert!(inspected_on_page(&page, "").is_none());
    }
    #[test]
    fn overlaps_filter_can_show_inactive_archives_and_respects_other_filters() {
        let item = ModMeta {
            filename: "inactive.zip".into(),
            title: "Toyota".into(),
            category: "Cars".into(),
            ..Default::default()
        };
        let selected = HashSet::new();
        assert!(matches_filter(
            &item, &selected, "toyota", "Cars", "overlaps", true, false
        ));
        assert!(!matches_filter(
            &item, &selected, "toyota", "Cars", "overlaps", false, false
        ));
        assert!(!matches_filter(
            &item, &selected, "nissan", "Cars", "overlaps", true, false
        ));
        assert!(!matches_filter(
            &item, &selected, "toyota", "Maps", "overlaps", true, false
        ));
    }

    #[test]
    fn duplicate_filter_is_independent_of_overlaps_and_searches_metadata_version() {
        let item = ModMeta {
            filename: "archive.zip".into(),
            category: "Cars".into(),
            version: "v1.2".into(),
            ..Default::default()
        };
        let selected = HashSet::new();
        assert!(matches_filter(
            &item,
            &selected,
            "v1.2",
            "Cars",
            "duplicates",
            false,
            true
        ));
        assert!(!matches_filter(
            &item,
            &selected,
            "",
            "Cars",
            "duplicates",
            true,
            false
        ));
        assert!(!matches_filter(
            &item, &selected, "", "Cars", "overlaps", false, true
        ));
    }

    #[test]
    fn bulk_and_display_filters_agree_on_selection_and_search() {
        let item = ModMeta {
            filename: "мод.zip".into(),
            title: "Toyota".into(),
            category: "Cars".into(),
            ..Default::default()
        };
        let selected = HashSet::from([item.filename.clone()]);
        assert!(matches_filter(
            &item, &selected, "toyota", "Cars", "active", false, false
        ));
        assert!(!matches_filter(
            &item, &selected, "toyota", "Cars", "inactive", false, false
        ));
        assert!(!matches_filter(
            &item, &selected, "toyota", "Maps", "all", false, false
        ));
    }
}
