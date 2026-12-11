use slint::{ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::UNIX_EPOCH;

mod config;
mod mods;
mod filesystem;
mod profiles;
mod platform;
mod server;

use config::{load_server_config_toml, save_server_config_toml, Config};
use mods::{format_size, parse_mod_zip, ModMeta};

slint::include_modules!();

const CONFIG_FILE: &str = "config.json";
const PROFILES_DIR: &str = "profiles";

fn sanitize_profile_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-' || *c == ' ')
        .collect::<String>()
        .trim()
        .to_string()
}

const VANILLA_MAPS: &[(&str, &str, &str, &[u8])] = &[
    ("West Coast, USA", "/levels/west_coast_usa/info.json", "west_coast_usa.jpg", include_bytes!("../ui/maps/west_coast_usa.jpg")),
    ("Gridmap v2", "/levels/gridmap_v2/info.json", "gridmap_v2.jpg", include_bytes!("../ui/maps/gridmap_v2.jpg")),
    ("Utah, USA", "/levels/utah/info.json", "utah.jpg", include_bytes!("../ui/maps/utah.jpg")),
    ("East Coast, USA", "/levels/east_coast_usa/info.json", "east_coast_usa.jpg", include_bytes!("../ui/maps/east_coast_usa.jpg")),
    ("Italy", "/levels/italy/info.json", "italy.jpg", include_bytes!("../ui/maps/italy.jpg")),
    ("Jungle Rock Island", "/levels/jungle_rock_island/info.json", "jungle_rock_island.jpg", include_bytes!("../ui/maps/jungle_rock_island.jpg")),
    ("Industrial Site", "/levels/industrial/info.json", "industrial.jpg", include_bytes!("../ui/maps/industrial.jpg")),
    ("Small Island, USA", "/levels/small_island/info.json", "small_island.jpg", include_bytes!("../ui/maps/small_island.jpg")),
    ("Johnson Valley", "/levels/johnson_valley/info.json", "johnson_valley.jpg", include_bytes!("../ui/maps/johnson_valley.jpg")),
    ("Automation Test Track", "/levels/automation_test_track/info.json", "automation_test_track.jpg", include_bytes!("../ui/maps/automation_test_track.jpg")),
    ("Hirochi Raceway", "/levels/hirochi_raceway/info.json", "hirochi_raceway.jpg", include_bytes!("../ui/maps/hirochi_raceway.jpg")),
    ("Derby Arena", "/levels/derby/info.json", "derby.jpg", include_bytes!("../ui/maps/derby.jpg")),
];

struct AppState {
    config: Config,
    map_previews: Option<PathBuf>,
    mod_preview_dir: Option<std::sync::Arc<tempfile::TempDir>>,
    preview_rx: Option<std::sync::mpsc::Receiver<(String, String)>>,
    preview_worker: Option<std::thread::JoinHandle<()>>,
    preview_pending: bool,
    all_mods: Vec<ModMeta>,
    active_mods: HashSet<String>,
    profile_load_failed: bool,
    presets: Vec<PresetItem>,
    current_preset: String,
    search_query: String,
    category_filter: String,
    sub_filter: String, // "all", "active", "inactive"
    show_settings: bool,
    show_new_profile_input: bool,
    server: server::Supervisor,
    server_logs: Vec<String>,
    show_console: bool,
    show_server_config: bool,
    server_config_edit: Option<config::ServerConfigEdit>,
    image_cache: HashMap<String, Option<slint::Image>>,
    active_conflicts: HashMap<String, String>,
    mod_files_cache: HashMap<String, Vec<String>>,
}

impl AppState {
    fn new(map_previews: Option<PathBuf>) -> Self {
        let _ = fs::create_dir_all(PROFILES_DIR);
        let config: Config = fs::read_to_string(CONFIG_FILE)
            .ok()
            .and_then(|data| serde_json::from_str(&data).ok())
            .unwrap_or_default();

        let is_first_run = config.storage_path.is_empty() || config.target_path.is_empty();

        let mut state = Self {
            config,
            map_previews,
            mod_preview_dir: None,
            preview_rx: None,
            preview_worker: None,
            preview_pending: false,
            all_mods: Vec::new(),
            active_mods: HashSet::new(),
            profile_load_failed: false,
            presets: Vec::new(),
            current_preset: String::new(),
            search_query: String::new(),
            category_filter: "All".into(),
            sub_filter: "all".into(),
            show_settings: is_first_run || std::env::args().any(|a| a == "--test-settings"),
            show_new_profile_input: false,
            server: server::Supervisor::default(),
            server_logs: Vec::new(),
            show_console: false,
            show_server_config: false,
            server_config_edit: None,
            image_cache: HashMap::new(),
            active_conflicts: HashMap::new(),
            mod_files_cache: HashMap::new(),
        };
        state.scan_mods();
        state.scan_presets();

        if let Some(first) = state.presets.first() {
            let name = first.name.clone();
            if let Err(e) = state.load_preset(&name) {
                eprintln!("Profile load failed: {e}");
            }
        }

        state.recalculate_conflicts();
        state
    }

    fn get_map_items(&self) -> Vec<MapItem> {
        let preview_dir = self.map_previews.as_deref();

        let mut items = Vec::new();
        let mut added_paths = HashSet::new();

        // 1. Vanilla maps
        for (title, path, filename, bytes) in VANILLA_MAPS {
            let img = preview_dir.and_then(|dir| {
                let target_file = dir.join(filename);
                if !target_file.exists() && fs::write(&target_file, bytes).is_err() { return None; }
                slint::Image::load_from_path(&target_file).ok()
            }).unwrap_or_default();
            items.push(MapItem {
                title: (*title).into(),
                path: (*path).into(),
                badge: "VANILLA".into(),
                preview: img,
            });
            added_paths.insert((*path).to_string());
        }

        // 2. Mod maps
        for m in &self.all_mods {
            if m.category == "Maps" {
                let map_path = m.map_path.clone();
                if map_path.is_empty() || added_paths.contains(&map_path) { continue; }
                let img = if m.preview_file.is_empty() { slint::Image::default() } else {
                    slint::Image::load_from_path(Path::new(&m.preview_file)).unwrap_or_default()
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

    fn save_config(&self) {
        if let Ok(json) = serde_json::to_string_pretty(&self.config) {
            let _ = fs::write(CONFIG_FILE, json);
        }
    }

    fn scan_mods(&mut self) {
        // Old workers see a disconnected receiver. They cannot update this generation.
        self.preview_rx = None;
        self.mod_preview_dir = None;
        self.all_mods.clear();
        self.image_cache.clear();
        self.mod_files_cache.clear();
        if let Ok(entries) = fs::read_dir(&self.config.storage_path) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(filename) = path.file_name().and_then(|n| n.to_str()) else { continue; };
                if filesystem::deployment::validate_name(filename).is_err() { continue; }
                let Ok(meta) = fs::symlink_metadata(&path) else { continue; };
                if !platform::files::is_plain_file(&meta) { continue; }
                let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs()).unwrap_or(0);
                match parse_mod_zip(&path, mtime, meta.len()) {
                    Ok(m) => self.all_mods.push(m),
                    Err(e) => eprintln!("Skipping invalid archive {filename:?}: {e:?}"),
                }
            }
        }
        self.all_mods.sort_by_key(|a| a.filename.to_lowercase());
        self.recalculate_conflicts();
        self.start_previews();
        println!("Found {} valid mods in storage", self.all_mods.len());
    }

    fn start_previews(&mut self) {
        if self.preview_worker.as_ref().is_some_and(|w| !w.is_finished()) {
            self.preview_pending = true;
            return;
        }
        if let Some(worker) = self.preview_worker.take() {
            let _ = worker.join(); // already finished
        }
        self.preview_pending = false;
        if self.all_mods.is_empty() { return; }
        let Ok(dir) = platform::files::preview_tempdir() else { return; };
        let dir = std::sync::Arc::new(dir);
        let worker_dir = dir.clone();
        let jobs: Vec<_> = self.all_mods.iter().map(|m| m.filename.clone()).collect();
        let storage = PathBuf::from(&self.config.storage_path);
        let (tx, rx) = std::sync::mpsc::sync_channel(16);
        let worker = std::thread::Builder::new().name("beamforge-previews".into()).spawn(move || {
            for (index, filename) in jobs.into_iter().enumerate() {
                let source = storage.join(&filename);
                let base = worker_dir.path().join(format!("mod-{index}"));
                let result = mods::extract_zip_preview(&source, &base)
                    .map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                if tx.send((filename, result)).is_err() { break; }
            }
        });
        if let Ok(worker) = worker {
            self.mod_preview_dir = Some(dir);
            self.preview_rx = Some(rx);
            self.preview_worker = Some(worker);
        }
    }

    fn poll_previews(&mut self) -> bool {
        if self.preview_pending && self.preview_worker.as_ref().is_none_or(|w| w.is_finished()) {
            self.start_previews();
        }
        let mut changed = false;
        let mut done = false;
        if let Some(rx) = &self.preview_rx {
            for _ in 0..16 {
                match rx.try_recv() {
                    Ok((name, path)) => {
                        if let Some(m) = self.all_mods.iter_mut().find(|m| m.filename == name) {
                            m.preview_file = path;
                            self.image_cache.remove(&name);
                            changed = true;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => { done = true; break; }
                }
            }
        }
        if done { self.preview_rx = None; }
        changed
    }

    fn scan_presets(&mut self) {
        self.presets.clear();
        if !fs::symlink_metadata(PROFILES_DIR).is_ok_and(|m| platform::files::is_plain_dir(&m)) { return; }
        if let Ok(entries) = fs::read_dir(PROFILES_DIR) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json")
                    && fs::symlink_metadata(&path).is_ok_and(|m| platform::files::is_plain_file(&m))
                    && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| platform::files::validate_component(n).is_ok()) {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        let count = fs::read_to_string(&path)
                            .ok()
                            .and_then(|d| serde_json::from_str::<Vec<String>>(&d).ok())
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

    fn recalculate_conflicts(&mut self) {
        let storage = Path::new(&self.config.storage_path);
        let mut file_to_mod: HashMap<String, String> = HashMap::new();
        let mut mod_conflicts: HashMap<String, Vec<(String, String)>> = HashMap::new();

        for mod_name in &self.active_mods {
            if !self.mod_files_cache.contains_key(mod_name) {
                let zip_path = storage.join(mod_name);
                let mut list = Vec::new();
                if filesystem::deployment::validate_name(mod_name).is_ok() {
                    if let Ok(mut archive) = mods::archive::open(&zip_path) {
                        for i in 0..archive.len() {
                            if let Ok(entry) = archive.by_index(i) {
                                if let Ok(name) = entry.name() {
                                    if !name.ends_with('/') && !name.starts_with("__MACOSX") {
                                        let lower = name.to_lowercase();
                                        // Ignore global metadata, licenses, thumbnails and shared common asset directories
                                        if lower != "info.json"
                                            && lower != "mod_info.json"
                                            && lower != "icon.png"
                                            && lower != "preview.png"
                                            && lower != "preview.jpg"
                                            && !lower.ends_with(".txt")
                                            && !lower.ends_with(".md")
                                        {
                                            list.push(name.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                self.mod_files_cache.insert(mod_name.clone(), list);
            }

            if let Some(files) = self.mod_files_cache.get(mod_name) {
                for file in files {
                    let lower = file.to_lowercase();
                    if let Some(other_mod) = file_to_mod.get(&lower) {
                        if other_mod != mod_name {
                            mod_conflicts.entry(mod_name.clone()).or_default().push((other_mod.clone(), file.clone()));
                            mod_conflicts.entry(other_mod.clone()).or_default().push((mod_name.clone(), file.clone()));
                        }
                    } else {
                        file_to_mod.insert(lower, mod_name.clone());
                    }
                }
            }
        }

        let mut result = HashMap::new();
        for (m, list) in mod_conflicts {
            if let Some((other, file)) = list.first() {
                let more = if list.len() > 1 {
                    format!(" (+{} other files)", list.len() - 1)
                } else {
                    String::new()
                };
                result.insert(m, format!("Overlaps with '{}': {}{}", other, file, more));
            }
        }
        self.active_conflicts = result;
    }

    fn load_preset(&mut self, name: &str) -> Result<(), String> {
        let result = (|| -> Result<Vec<String>, String> {
            let safe_name = sanitize_profile_name(name);
            if safe_name.is_empty() || safe_name != name { return Err("Invalid profile name".into()); }
            let dir = Path::new(PROFILES_DIR);
            if !platform::files::is_plain_dir(&fs::symlink_metadata(dir).map_err(|e| e.to_string())?) { return Err("Profile directory must not be a symlink".into()); }
            let filename = format!("{}.json", safe_name);
            platform::files::validate_component(&filename)?;
            let path = dir.join(filename);
            if !platform::files::is_plain_file(&fs::symlink_metadata(&path).map_err(|e| e.to_string())?) {
                return Err("Profile is not a regular file".into());
            }
            let data = fs::read_to_string(path).map_err(|e| e.to_string())?;
            let mods: Vec<String> = serde_json::from_str(&data).map_err(|e| e.to_string())?;
            for name in &mods { filesystem::deployment::validate_name(name)?; }
            Ok(mods)
        })();
        match result {
            Ok(mods) => {
                self.current_preset = name.to_string();
                self.active_mods = mods.into_iter().collect();
                self.profile_load_failed = false;
                self.recalculate_conflicts();
                Ok(())
            }
            Err(e) => { self.profile_load_failed = true; Err(e) }
        }
    }

    fn save_preset_by_name(&mut self, name: &str) -> Result<(), String> {
        let safe_name = sanitize_profile_name(name);
        if self.profile_load_failed || safe_name.is_empty() || safe_name != name {
            return Err("Select a valid profile first; invalid profile name or state".into());
        }
        let path = Path::new(PROFILES_DIR).join(format!("{}.json", safe_name));
        let mut mods_vec: Vec<&String> = self.active_mods.iter().collect();
        for name in &mods_vec { filesystem::deployment::validate_name(name)?; }
        mods_vec.sort();
        let json = serde_json::to_string_pretty(&mods_vec).map_err(|e| e.to_string())?;
        profiles::save(&path, json.as_bytes(), false)?;
        self.scan_presets();
        Ok(())
    }

    fn delete_preset_by_name(&mut self, name: &str) -> Result<(), String> {
        let safe_name = sanitize_profile_name(name);
        if safe_name.is_empty() || safe_name != name { return Err("Invalid profile name".into()); }
        let dir = Path::new(PROFILES_DIR);
        if !platform::files::is_plain_dir(&fs::symlink_metadata(dir).map_err(|e| e.to_string())?) {
            return Err("Profile directory must not be a symlink".into());
        }
        let filename = format!("{}.json", safe_name);
        platform::files::validate_component(&filename)?;
        let path = dir.join(filename);
        if !platform::files::is_plain_file(&fs::symlink_metadata(&path).map_err(|e| e.to_string())?) {
            return Err("Profile is not a regular file".into());
        }
        fs::remove_file(path).map_err(|e| e.to_string())?;
        if self.current_preset == safe_name {
            self.current_preset.clear();
        }
        self.scan_presets();
        Ok(())
    }

    fn is_server_running(&self) -> bool {
        self.server.is_active()
    }

    fn ensure_server_idle(&self) -> Result<(), String> {
        self.server.can_start()?;
        platform::ensure_no_external_server()
    }

    fn push_server_log(&mut self, line: String) {
        self.server_logs.push(line);
        if self.server_logs.len() > 1000 {
            let excess = self.server_logs.len() - 1000;
            self.server_logs.drain(0..excess);
        }
    }

    fn activate(&self) -> Result<usize, String> {
        if self.profile_load_failed {
            return Err("Select a valid profile before applying mods".into());
        }
        for name in &self.active_mods {
            filesystem::deployment::validate_name(name)?;
            if !self.all_mods.iter().any(|m| &m.filename == name) {
                return Err(format!("Selected archive is missing or invalid: {name}"));
            }
            mods::archive::open(&Path::new(&self.config.storage_path).join(name))?;
        }
        filesystem::deployment::apply(
            Path::new(&self.config.storage_path),
            Path::new(&self.config.target_path),
            &self.active_mods,
        )
    }

    fn sync_ui(&mut self, ui: &AppWindow) {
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

        ui.set_presets(ModelRc::new(VecModel::from(self.presets.clone())));

        self.sync_mods_ui(ui);
    }

    fn sync_mods_ui(&mut self, ui: &AppWindow) {
        let query = self.search_query.to_lowercase();
        let cat = &self.category_filter;
        let sub = &self.sub_filter;

        let total = self.all_mods.len();
        let active = self.all_mods.iter().filter(|m| self.active_mods.contains(&m.filename)).count();
        let inactive = total.saturating_sub(active);

        let total_active_bytes: u64 = self
            .all_mods
            .iter()
            .filter(|m| self.active_mods.contains(&m.filename))
            .map(|m| m.size_bytes)
            .sum();

        ui.set_total_count(total as i32);
        ui.set_active_count(active as i32);
        ui.set_inactive_count(inactive as i32);
        ui.set_total_size_str(format_size(total_active_bytes).into());

        // Feature 3: Active mod conflicts
        ui.set_conflict_count(self.active_conflicts.len() as i32);

        let filtered: Vec<ModItem> = self
            .all_mods
            .iter()
            .filter(|m| {
                let matches_cat = cat == "All" || m.category == *cat;

                let matches_query = query.is_empty()
                    || m.filename.to_lowercase().contains(&query)
                    || m.title.to_lowercase().contains(&query)
                    || m.category.to_lowercase().contains(&query)
                    || m.author.to_lowercase().contains(&query);

                let matches_sub = match sub.as_str() {
                    "active" => self.active_mods.contains(&m.filename),
                    "inactive" => !self.active_mods.contains(&m.filename),
                    _ => true,
                };

                matches_cat && matches_query && matches_sub
            })
            .map(|m| {
                let (has_conflict, conflict_desc) = if let Some(desc) = self.active_conflicts.get(&m.filename) {
                    (true, desc.clone())
                } else {
                    (false, String::new())
                };

                let (has_preview, img) = match self.image_cache.get(&m.filename) {
                    Some(Some(img)) => (true, img.clone()),
                    Some(None) => (false, slint::Image::default()),
                    None => {
                        let img_opt = if !m.preview_file.is_empty() && m.preview_file != "none" {
                            let p = Path::new(&m.preview_file);
                            if p.exists() {
                                slint::Image::load_from_path(p).ok()
                            } else {
                                None
                            }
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
                    size_str: m.size_str.clone().into(),
                    checked: self.active_mods.contains(&m.filename),
                    has_preview,
                    preview: img,
                    has_conflict,
                    conflict_desc: conflict_desc.into(),
                }
            })
            .collect();

        ui.set_mods(ModelRc::new(VecModel::from(filtered)));
    }

    fn delete_mod_from_storage(&mut self, filename: &str) -> Result<(), String> {
        let safe_filename = filename.to_string();
        if !self.all_mods.iter().any(|m| m.filename == safe_filename) {
            return Err("Mod is not present in the scanned storage".into());
        }
        filesystem::deployment::delete_archive(
            Path::new(&self.config.storage_path),
            Path::new(&self.config.target_path),
            filename,
        )?;

        // Update in-memory state
        self.all_mods.retain(|m| m.filename != safe_filename);
        self.active_mods.remove(&safe_filename);
        self.image_cache.remove(&safe_filename);
        self.mod_files_cache.remove(&safe_filename);
        self.recalculate_conflicts();

        Ok(())
    }
}

fn show_toast(ui_weak: &slint::Weak<AppWindow>, text: String, is_error: bool) {
    if let Some(ui) = ui_weak.upgrade() {
        ui.set_status_is_error(is_error);
        ui.set_status_text(text.clone().into());
    }
    let weak = ui_weak.clone();
    slint::Timer::single_shot(std::time::Duration::from_millis(3000), move || {
        if let Some(ui) = weak.upgrade() {
            if ui.get_status_text() == text.as_str() {
                ui.set_status_text("".into());
            }
        }
    });
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    // Keep the owner alive for the application session.
    let map_previews = platform::files::preview_tempdir()
        .map_err(|e| eprintln!("Cannot create map preview directory: {e}"))
        .ok();
    let state = Rc::new(RefCell::new(AppState::new(
        map_previews.as_ref().map(|dir| dir.path().to_owned()),
    )));

    // Require an explicit Stop before closing a managed server during normal UI use.
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.window().on_close_requested(move || {
            if state.borrow().is_server_running() {
                show_toast(&ui_weak, "Stop the managed server before closing BeamForge".into(), true);
                slint::CloseRequestResponse::KeepWindowShown
            } else {
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    state.borrow_mut().sync_ui(&ui);

    // Background timer to poll server process state and stream logs
    let timer = slint::Timer::default();
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(250),
            move || {
                let mut st = state.borrow_mut();
                let previews_changed = st.poll_previews();
                let new_lines = st.server.poll();
                let running = st.is_server_running();
                let logs_updated = !new_lines.is_empty();
                for line in new_lines {
                    st.push_server_log(line);
                }

                if let Some(ui) = ui_weak.upgrade() {
                    if previews_changed {
                        st.sync_mods_ui(&ui);
                        if st.show_server_config {
                            let items = st.get_map_items();
                            if let Some(m) = items.iter().find(|item| item.path == ui.get_cfg_map()) {
                                ui.set_preview_map_img(m.preview.clone());
                            }
                            ui.set_map_items(ModelRc::new(VecModel::from(items)));
                        }
                    }
                    if ui.get_server_running() != running {
                        ui.set_server_running(running);
                    }
                    if logs_updated && st.show_console {
                        ui.set_console_text(st.server_logs.join("\n").into());
                    }
                }
            },
        );
    }

    // Preset selection
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_select_preset(move |name| {
            let mut st = state.borrow_mut();
            if let Err(e) = st.load_preset(&name) {
                show_toast(&ui_weak, format!("Profile load error: {e}"), true);
                return;
            }
            if let Some(ui) = ui_weak.upgrade() {
                st.sync_ui(&ui);
                ui.set_status_is_error(false);
                ui.set_status_text("".into());
            }
        });
    }

    // Save active preset
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_save_preset_by_name(move |name| {
            let mut st = state.borrow_mut();
            let count = st.active_mods.len();
            if let Some(ui) = ui_weak.upgrade() {
                match st.save_preset_by_name(&name) {
                    Ok(_) => {
                        st.sync_ui(&ui);
                        show_toast(&ui_weak, format!("Saved {} mods to profile '{}'", count, name), false);
                    }
                    Err(e) => {
                        show_toast(&ui_weak, format!("Error saving profile: {}", e), true);
                    }
                }
            }
        });
    }

    // Delete preset
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_delete_preset_by_name(move |name| {
            let mut st = state.borrow_mut();
            if let Err(e) = st.delete_preset_by_name(&name) {
                show_toast(&ui_weak, format!("Delete profile failed: {e}"), true);
                return;
            }
            if let Some(ui) = ui_weak.upgrade() {
                st.sync_ui(&ui);
                show_toast(&ui_weak, format!("Deleted profile '{}'", name), false);
            }
        });
    }

    // Create preset
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_create_preset(move |name| {
            let clean_name = sanitize_profile_name(&name);
            if clean_name.is_empty() {
                show_toast(&ui_weak, "Invalid profile name".into(), true);
                return;
            }
            let mut st = state.borrow_mut();
            let path = Path::new(PROFILES_DIR).join(format!("{}.json", clean_name));
            if clean_name.as_str() != name.as_str() || fs::symlink_metadata(&path).is_ok() {
                show_toast(&ui_weak, "Invalid or existing profile name".into(), true);
                return;
            }
            let mut mods: Vec<&String> = st.active_mods.iter().collect();
            mods.sort();
            let result = mods.iter().try_for_each(|name| filesystem::deployment::validate_name(name))
                .and_then(|_| serde_json::to_vec_pretty(&mods).map_err(|e| e.to_string()))
                .and_then(|json| profiles::save(&path, &json, true));
            if let Err(e) = result {
                show_toast(&ui_weak, format!("Create profile failed: {e}"), true);
                return;
            }
            st.profile_load_failed = false;
            st.scan_presets();
            st.current_preset = clean_name.clone();
            st.show_new_profile_input = false;
            if let Some(ui) = ui_weak.upgrade() {
                st.sync_ui(&ui);
                show_toast(&ui_weak, format!("Created profile '{}'", clean_name), false);
            }
        });
    }

    // Toggle new profile input row
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_new_profile(move || {
            let mut st = state.borrow_mut();
            st.show_new_profile_input = !st.show_new_profile_input;
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_show_new_profile_input(st.show_new_profile_input);
            }
        });
    }

    // Search query
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_search_changed(move |query| {
            let mut st = state.borrow_mut();
            st.search_query = query.to_string();
            if let Some(ui) = ui_weak.upgrade() {
                st.sync_mods_ui(&ui);
            }
        });
    }

    // Category filter
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_filter_category(move |cat| {
            let mut st = state.borrow_mut();
            st.category_filter = cat.to_string();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_active_category(cat);
                st.sync_mods_ui(&ui);
            }
        });
    }

    // Sub filter (all / active / inactive)
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_filter_sub(move |sub| {
            let mut st = state.borrow_mut();
            st.sub_filter = sub.to_string();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_sub_filter(sub);
                st.sync_mods_ui(&ui);
            }
        });
    }

    // Toggle mod item
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_mod(move |name, checked| {
            let mut st = state.borrow_mut();
            if checked {
                st.active_mods.insert(name.to_string());
            } else {
                st.active_mods.remove(name.as_str());
            }
            st.recalculate_conflicts();
            if let Some(ui) = ui_weak.upgrade() {
                st.sync_mods_ui(&ui);
            }
        });
    }

    // Select all
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_select_all(move || {
            let mut st = state.borrow_mut();
            let q = st.search_query.to_lowercase();
            let cat = st.category_filter.clone();
            let to_add: Vec<String> = st
                .all_mods
                .iter()
                .filter(|m| {
                    let matches_cat = cat == "All" || m.category == cat;
                    let matches_query = q.is_empty()
                        || m.filename.to_lowercase().contains(&q)
                        || m.title.to_lowercase().contains(&q)
                        || m.category.to_lowercase().contains(&q)
                        || m.author.to_lowercase().contains(&q);
                    matches_cat && matches_query
                })
                .map(|m| m.filename.clone())
                .collect();

            for m in to_add {
                st.active_mods.insert(m);
            }
            st.recalculate_conflicts();
            if let Some(ui) = ui_weak.upgrade() {
                st.sync_mods_ui(&ui);
            }
        });
    }

    // Deselect all
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_deselect_all(move || {
            let mut st = state.borrow_mut();
            let q = st.search_query.to_lowercase();
            let cat = st.category_filter.clone();
            let to_remove: Vec<String> = st
                .all_mods
                .iter()
                .filter(|m| {
                    let matches_cat = cat == "All" || m.category == cat;
                    let matches_query = q.is_empty()
                        || m.filename.to_lowercase().contains(&q)
                        || m.title.to_lowercase().contains(&q)
                        || m.category.to_lowercase().contains(&q)
                        || m.author.to_lowercase().contains(&q);
                    matches_cat && matches_query
                })
                .map(|m| m.filename.clone())
                .collect();

            for m in to_remove {
                st.active_mods.remove(&m);
            }
            st.recalculate_conflicts();
            if let Some(ui) = ui_weak.upgrade() {
                st.sync_mods_ui(&ui);
            }
        });
    }

    // Refresh mods
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_refresh_mods(move || {
            let mut st = state.borrow_mut();
            st.scan_mods();
            if let Some(ui) = ui_weak.upgrade() {
                st.sync_mods_ui(&ui);
                show_toast(&ui_weak, format!("Refreshed storage: {} mods found", st.all_mods.len()), false);
            }
        });
    }

    // Apply active profile
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_apply_mods(move || {
            let mut st = state.borrow_mut();
            if st.profile_load_failed {
                show_toast(&ui_weak, "Select a valid profile before applying".into(), true);
                return;
            }
            if let Err(e) = st.ensure_server_idle() {
                show_toast(&ui_weak, format!("Cannot apply mods: {e}"), true);
                return;
            }
            if let Some(ui) = ui_weak.upgrade() {
                match st.activate() {
                    Ok(count) => {
                        if !st.current_preset.is_empty() {
                            let cur = st.current_preset.clone();
                            if let Err(e) = st.save_preset_by_name(&cur) {
                                st.sync_ui(&ui);
                                show_toast(&ui_weak, format!("Mods applied, but profile save failed: {e}"), true);
                                return;
                            }
                        }
                        st.sync_ui(&ui);
                        show_toast(&ui_weak, format!("Applied! {} managed symlinks in Resources/Client", count), false);
                    }
                    Err(e) => {
                        show_toast(&ui_weak, format!("Apply error: {}", e), true);
                    }
                }
            }
        });
    }

    // Server launcher / process supervisor
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_server(move || {
            let mut st = state.borrow_mut();
            if st.is_server_running() {
                match st.server.request_stop() {
                    Ok(()) => show_toast(&ui_weak, "Stop requested; awaiting process exit".into(), false),
                    Err(e) => show_toast(&ui_weak, e, true),
                }
                return;
            }
            if let Err(e) = st.ensure_server_idle() {
                show_toast(&ui_weak, e, true);
                return;
            }
            let cmd = match platform::server_command(Path::new(&st.config.server_bin_path)) {
                Ok(cmd) => cmd,
                Err(e) => { show_toast(&ui_weak, e, true); return; }
            };
            if let Err(e) = st.activate() {
                show_toast(&ui_weak, format!("Activation error before launch: {e}"), true);
                return;
            }
            match st.server.start(cmd) {
                Ok(()) => {
                    st.push_server_log("--- Managed process launched; network readiness not checked ---".into());
                    show_toast(&ui_weak, "Process launched; readiness not checked".into(), false);
                }
                Err(e) => show_toast(&ui_weak, e, true),
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_server_running(st.is_server_running());
                ui.set_console_text(st.server_logs.join("\n").into());
            }
        });
    }

    // Toggle live console modal
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_console(move || {
            let mut st = state.borrow_mut();
            st.show_console = !st.show_console;
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_show_console(st.show_console);
                ui.set_console_text(st.server_logs.join("\n").into());
            }
        });
    }

    // Clear console output
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_clear_console(move || {
            let mut st = state.borrow_mut();
            st.server_logs.clear();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_console_text("".into());
            }
        });
    }

    // Send command to server stdin
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_send_console_command(move |cmd_str| {
            let mut st = state.borrow_mut();
            let cmd = cmd_str.trim().to_string();
            if cmd.is_empty() { return; }
            match st.server.send_command(cmd) {
                Ok(()) => st.push_server_log("--- Command queued ---".into()),
                Err(e) => show_toast(&ui_weak, e, true),
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_console_text(st.server_logs.join("\n").into());
            }
        });
    }

    // Toggle server config editor modal
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_server_config(move || {
            let mut st = state.borrow_mut();
            st.show_server_config = !st.show_server_config;
            if st.show_server_config {
                let loaded = config::server_config_path(Path::new(&st.config.server_bin_path))
                    .and_then(|path| load_server_config_toml(&path));
                let (edit, data) = match loaded {
                    Ok(value) => value,
                    Err(e) => {
                        st.show_server_config = false;
                        st.server_config_edit = None;
                        show_toast(&ui_weak, e, true);
                        return;
                    }
                };
                st.server_config_edit = Some(edit);
                let map_items = st.get_map_items();

                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_cfg_name(data.name.into());
                    ui.set_cfg_desc(data.description.into());
                    ui.set_cfg_map(data.map.clone().into());
                    ui.set_cfg_max_players(data.max_players.into());
                    ui.set_cfg_max_cars(data.max_cars.into());
                    ui.set_cfg_port(data.port.into());
                    ui.set_cfg_private(data.private);
                    ui.set_cfg_auth_key(data.auth_key.into());

                    if let Some(m) = map_items.iter().find(|item| item.path == data.map) {
                        ui.set_preview_map_img(m.preview.clone());
                        ui.set_preview_map_title(m.title.clone());
                        ui.set_preview_map_badge(m.badge.clone());
                        ui.set_preview_map_path(m.path.clone());
                    } else {
                        ui.set_preview_map_img(slint::Image::default());
                        ui.set_preview_map_title("Unknown map".into());
                        ui.set_preview_map_badge("".into());
                        ui.set_preview_map_path(data.map.into());
                    }

                    ui.set_map_items(ModelRc::new(VecModel::from(map_items)));
                    ui.set_show_server_config(true);
                }
            } else {
                st.server_config_edit = None;
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_show_server_config(false);
                }
            }
        });
    }

    // Select map from suggestions
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_select_map(move |map| {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_cfg_map(map.clone());
                let st = state.borrow();
                let map_items = st.get_map_items();
                if let Some(m) = map_items.iter().find(|item| item.path == map.as_str()) {
                    ui.set_preview_map_img(m.preview.clone());
                    ui.set_preview_map_title(m.title.clone());
                    ui.set_preview_map_badge(m.badge.clone());
                    ui.set_preview_map_path(m.path.clone());
                }
            }
        });
    }

    // Save server configuration
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_save_server_config(move |name, desc, map, max_p, max_c, port, priv_srv, auth| {
            let mut st = state.borrow_mut();
            if let Err(e) = st.ensure_server_idle() {
                show_toast(&ui_weak, e, true);
                return;
            }
            let data = config::ServerConfigData {
                name: name.to_string(), description: desc.to_string(), map: map.to_string(),
                max_players: max_p.to_string(), max_cars: max_c.to_string(), port: port.to_string(),
                private: priv_srv, auth_key: auth.to_string(),
            };
            let result = st.server_config_edit.as_ref().ok_or_else(|| "Reopen the server config editor".to_string())
                .and_then(|edit| {
                    let current = config::server_config_path(Path::new(&st.config.server_bin_path))?;
                    if !edit.is_for(&current) { return Err("Server path changed; reopen the editor".into()); }
                    save_server_config_toml(edit, &data)
                });
            match result {
                Ok(_) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_show_server_config(false);
                    }
                    st.show_server_config = false;
                    st.server_config_edit = None;
                    show_toast(&ui_weak, "ServerConfig.toml saved successfully!".into(), false);
                }
                Err(e) => {
                    show_toast(&ui_weak, format!("Failed to save config: {}", e), true);
                }
            }
        });
    }

    // Open ServerConfig.toml in external editor
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_server_config(move || {
            let st = state.borrow();
            let result = config::server_config_path(Path::new(&st.config.server_bin_path)).and_then(|cfg| {
                match fs::symlink_metadata(&cfg) {
                    Ok(m) if platform::files::is_plain_file(&m) => platform::open_path(&cfg),
                    Ok(_) => Err("Server config is not a regular file".into()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => platform::open_path(cfg.parent().ok_or("Missing server directory")?),
                    Err(_) => Err("Cannot inspect server config".into()),
                }
            });
            if let Err(e) = result { show_toast(&ui_weak, e, true); }
        });
    }

    // Reveal mod in file manager (Feature 2)
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_mod_file(move |mod_name| {
            let name_str = mod_name.as_str();
            if let Err(e) = filesystem::deployment::validate_name(name_str) {
                show_toast(&ui_weak, e, true);
                return;
            }
            let st = state.borrow();
            let storage = Path::new(&st.config.storage_path);
            let file = storage.join(name_str);
            if file.exists() {
                match platform::reveal_file(&file) {
                    Ok(()) => show_toast(&ui_weak, format!("Requested file manager for '{}'", name_str), false),
                    Err(e) => show_toast(&ui_weak, e, true),
                }
            } else if storage.exists() {
                if let Err(e) = platform::open_path(storage) { show_toast(&ui_weak, e, true); }
            }
        });
    }

    // Request delete mod (Feature 4)
    {
        let ui_weak = ui.as_weak();
        ui.on_request_delete_mod(move |name| {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_mod_to_delete(name);
                ui.set_show_delete_modal(true);
            }
        });
    }

    // Confirm delete mod (Feature 4)
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_confirm_delete_mod(move |name| {
            let mut st = state.borrow_mut();
            if let Err(e) = st.ensure_server_idle() {
                show_toast(&ui_weak, format!("Cannot delete mod: {e}"), true);
                return;
            }
            let res = st.delete_mod_from_storage(&name);
            if let Some(ui) = ui_weak.upgrade() {
                match res {
                    Ok(_) => {
                        st.sync_ui(&ui);
                        show_toast(&ui_weak, format!("Deleted '{}' from storage", name), false);
                    }
                    Err(e) => {
                        show_toast(&ui_weak, format!("Failed to delete: {}", e), true);
                    }
                }
            }
        });
    }

    // Show conflict details toast (Feature 3)
    {
        let ui_weak = ui.as_weak();
        ui.on_show_conflict_details(move |name, desc| {
            show_toast(&ui_weak, format!("Conflict in '{}': {}", name, desc), true);
        });
    }

    // Toggle settings modal
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_settings(move || {
            let mut st = state.borrow_mut();
            st.show_settings = !st.show_settings;
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_show_settings(st.show_settings);
            }
        });
    }

    // Pick storage folder
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_pick_storage(move || {
            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                let mut st = state.borrow_mut();
                if st.is_server_running() {
                    show_toast(&ui_weak, "Stop the managed server before changing paths".into(), true);
                    return;
                }
                st.config.storage_path = folder.to_string_lossy().to_string();
                st.save_config();
                st.scan_mods();
                if let Some(ui) = ui_weak.upgrade() {
                    st.sync_ui(&ui);
                }
            }
        });
    }

    // Pick server target folder
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_pick_target(move || {
            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                let mut st = state.borrow_mut();
                if st.is_server_running() {
                    show_toast(&ui_weak, "Stop the managed server before changing paths".into(), true);
                    return;
                }
                st.config.target_path = folder.to_string_lossy().to_string();
                st.save_config();
                if let Some(ui) = ui_weak.upgrade() {
                    st.sync_ui(&ui);
                }
            }
        });
    }

    // Pick server executable
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_pick_server_bin(move || {
            if let Some(file) = rfd::FileDialog::new().pick_file() {
                let mut st = state.borrow_mut();
                if st.is_server_running() {
                    show_toast(&ui_weak, "Stop the managed server before changing paths".into(), true);
                    return;
                }
                st.config.server_bin_path = file.to_string_lossy().to_string();
                st.save_config();
                if let Some(ui) = ui_weak.upgrade() {
                    st.sync_ui(&ui);
                }
            }
        });
    }

    let result = ui.run();
    if let Err(e) = state.borrow_mut().server.shutdown() {
        eprintln!("Managed server shutdown failed: {e}");
    }
    result
}
