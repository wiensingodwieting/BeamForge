//! Slint event wiring and application lifecycle.
use crate::{
    app::{sanitize_profile_name, AppState, ApplyOutcome},
    config::{self, load_server_config_toml, save_server_config_toml},
    filesystem, platform, profiles, AppWindow, MapItem,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{cell::RefCell, fs, path::Path, rc::Rc};

fn show_toast(ui_weak: &slint::Weak<AppWindow>, text: String, is_error: bool) {
    let Some(ui) = ui_weak.upgrade() else { return };
    ui.set_status_is_error(is_error);
    ui.set_status_text(text.into());
    // One restartable timer per window. Errors stay visible until dismissed.
    ui.invoke_status_changed();
}

// Only replay the specific action the user confirmed. Its original handler
// still checks the current process/profile state before doing any work.
#[derive(Clone, PartialEq)]
enum Intent {
    Close,
    Load(slint::SharedString),
    Archive(slint::SharedString),
    ForceStop,
    #[cfg(target_os = "linux")]
    MigrateLegacy(filesystem::deployment::LegacyPlan),
}
#[derive(Default)]
struct Confirmation {
    pending: RefCell<Option<Intent>>,
    approved: RefCell<Option<Intent>>,
}
impl Confirmation {
    fn allows(&self, weak: &slint::Weak<AppWindow>, intent: Intent) -> bool {
        if self.approved.borrow().as_ref() == Some(&intent) {
            return true;
        }
        if self.pending.borrow().is_some() {
            return false;
        }
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        let (title, details, button) = match &intent {
            Intent::Close => ("Unsaved mod selection", "Close without saving the current mod selection?".into(), "Discard and close"),
            Intent::Load(name) => ("Unsaved mod selection", format!("Load profile '{name}' and discard the unsaved selection?"), "Discard and load"),
            Intent::Archive(name) => ("Archive profile", format!("Archive '{name}'? Its saved file will be backed up. Unsaved selection changes will be discarded; deployed mods will not change."), "Archive"),
            Intent::ForceStop => ("Force stop server", "Force stop the managed server now? Unsaved server state may be lost.".into(), "Force stop"),
            #[cfg(target_os = "linux")]
            Intent::MigrateLegacy(plan) => ("Migrate existing deployment", plan.confirmation(), "Register links"),
        };
        self.pending.replace(Some(intent));
        ui.set_confirm_message(details.into());
        ui.set_confirm_label(button.into());
        ui.set_confirm_title(title.into());
        false
    }
}

// All four fields refer to the same path, including unknown/manual paths.
// The model retains only a bounded number of thumbnails; load at most the
// currently inspected mod's image on demand. Never open a path typed in the UI.
fn preview_for_path(
    path: &str,
    item: Option<MapItem>,
    load_mod: impl FnOnce(&str) -> slint::Image,
) -> MapItem {
    if let Some(mut item) = item {
        if item.badge.as_str() == "MOD" && item.preview.size().width == 0 {
            item.preview = load_mod(path);
        }
        item
    } else {
        MapItem {
            title: (if path.is_empty() {
                "Select a map"
            } else {
                "Unknown map"
            })
            .into(),
            path: path.into(),
            ..Default::default()
        }
    }
}

fn present_map(ui: &AppWindow, state: &AppState, path: &str) {
    let item = ui
        .get_map_items()
        .iter()
        .find(|item| item.path.as_str() == path);
    let preview = preview_for_path(path, item, |path| state.map_preview(path));
    ui.set_preview_map_img(preview.preview);
    ui.set_preview_map_title(preview.title);
    ui.set_preview_map_badge(preview.badge);
    ui.set_preview_map_path(preview.path);
}

fn refresh_maps(ui: &AppWindow, state: &AppState) {
    let selected = ui.get_cfg_map();
    let items = state.get_map_items(&selected);
    let hover = ui.get_hover_map_path();
    let show_hover = !hover.is_empty() && items.iter().any(|m| m.path == hover);
    if !show_hover {
        ui.set_hover_map_path("".into());
    }
    ui.set_map_items(ModelRc::new(VecModel::from(items)));
    present_map(ui, state, if show_hover { &hover } else { &selected });
}

fn close_config(ui: &AppWindow) {
    ui.set_show_server_config(false);
    ui.set_cfg_auth_key("".into());
    ui.set_hover_map_path("".into());
    ui.set_map_items(ModelRc::default());
    ui.set_preview_map_img(slint::Image::default());
}

pub(crate) fn run(data_dir: &Path) -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    ui.set_deployment_supported(cfg!(any(target_os = "linux", target_os = "windows")));
    ui.set_windows_platform(cfg!(target_os = "windows"));
    {
        let timer = slint::Timer::default();
        let weak = ui.as_weak();
        ui.on_status_changed(move || {
            timer.stop();
            if weak.upgrade().is_some_and(|ui| !ui.get_status_is_error()) {
                let weak = weak.clone();
                timer.start(
                    slint::TimerMode::SingleShot,
                    std::time::Duration::from_secs(3),
                    move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_status_text("".into());
                        }
                    },
                );
            }
        });
    }

    // Keep the owner alive for the application session.
    let map_previews = platform::files::preview_tempdir()
        .map_err(|e| eprintln!("Cannot create map preview directory: {e}"))
        .ok();
    let state = Rc::new(RefCell::new(AppState::new(
        data_dir,
        map_previews.as_ref().map(|dir| dir.path().to_owned()),
    )));

    let confirmation = Rc::new(Confirmation::default());
    {
        let confirmation = confirmation.clone();
        let weak = ui.as_weak();
        #[cfg(target_os = "linux")]
        let state = state.clone();
        ui.on_resolve_confirmation(move |yes| {
            let intent = confirmation.pending.take();
            let Some(ui) = weak.upgrade() else { return };
            ui.set_confirm_title("".into());
            if let Some(intent) = intent.filter(|_| yes) {
                confirmation.approved.replace(Some(intent.clone()));
                match intent {
                    Intent::Close => ui
                        .window()
                        .dispatch_event(slint::platform::WindowEvent::CloseRequested),
                    Intent::Load(name) => ui.invoke_select_preset(name),
                    Intent::Archive(name) => ui.invoke_delete_preset_by_name(name),
                    Intent::ForceStop => ui.invoke_toggle_server(2),
                    #[cfg(target_os = "linux")]
                    Intent::MigrateLegacy(plan) => {
                        match state.borrow_mut().start_legacy_migration(plan) {
                            Ok(()) => ui.set_applying(true),
                            Err(e) => {
                                show_toast(&weak, format!("Cannot migrate legacy links: {e}"), true)
                            }
                        }
                    }
                }
                confirmation.approved.take();
            }
        });
    }

    // Require an explicit Stop before closing a managed server during normal UI use.
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let confirmation = confirmation.clone();
        ui.window().on_close_requested(move || {
            if state.borrow().is_applying() {
                show_toast(
                    &ui_weak,
                    "Wait for the current deployment before closing".into(),
                    true,
                );
                slint::CloseRequestResponse::KeepWindowShown
            } else if state.borrow().is_server_running() {
                show_toast(
                    &ui_weak,
                    "Stop the managed server before closing BeamForge".into(),
                    true,
                );
                slint::CloseRequestResponse::KeepWindowShown
            } else if state.borrow().show_server_config {
                show_toast(
                    &ui_weak,
                    "Save or cancel server settings before closing BeamForge".into(),
                    true,
                );
                slint::CloseRequestResponse::KeepWindowShown
            } else if state.borrow().has_unsaved_selection()
                && !confirmation.allows(&ui_weak, Intent::Close)
            {
                slint::CloseRequestResponse::KeepWindowShown
            } else {
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    ui.set_grid_view(state.borrow().saved_grid_view());
    state.borrow_mut().sync_ui(&ui);
    if let Some(error) = state.borrow().config_error() {
        eprintln!("Application settings unavailable: {error}");
        show_toast(&ui.as_weak(), error.to_owned(), true);
    }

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
                let was_catalog_ready = st.catalog_ready;
                let catalog_changed = st.poll_catalog();
                let (previews_changed, map_previews_changed) = st.poll_previews();
                let applied = st.poll_apply();
                let new_lines = st.server.poll();
                let running = st.is_server_running();
                let logs_updated = !new_lines.is_empty();
                for line in new_lines {
                    st.push_server_log(line);
                }

                if let Some(ui) = ui_weak.upgrade() {
                    if let Some(result) = applied {
                        ui.set_applying(false);
                        match result {
                            Ok(ApplyOutcome::Applied(count, profile)) => show_toast(&ui_weak, format!("Applied {count} archives from '{profile}' at Apply; later edits not deployed"), false),
                            #[cfg(target_os = "linux")]
                            Ok(ApplyOutcome::LegacyMigrated(count)) => show_toast(&ui_weak, format!("Registered {count} existing links. Press Apply again to deploy your selected mods; source archives and profiles are unchanged."), false),
                            Err(e) => show_toast(&ui_weak, format!("Apply error: {e}"), true),
                        }
                    }
                    if catalog_changed {
                        st.sync_mods_ui(&ui);
                        if catalog_changed && !st.catalog_ready {
                            show_toast(&ui_weak, st.catalog_status.clone(), true);
                        } else if catalog_changed
                            && st
                                .conflict_status
                                .starts_with("Conflict analysis unavailable:")
                        {
                            show_toast(&ui_weak, st.conflict_status.clone(), true);
                        }
                    } else if previews_changed {
                        st.sync_previews_ui(&ui);
                    }
                    if st.show_server_config
                        && (was_catalog_ready != st.catalog_ready || map_previews_changed)
                    {
                        refresh_maps(&ui, &st);
                    }
                    if ui.get_server_running() != running {
                        ui.set_server_running(running);
                    }
                    let phase = st.server.stop_phase();
                    if ui.get_server_stop_phase() != phase {
                        ui.set_server_stop_phase(phase);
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
        let confirmation = confirmation.clone();
        ui.on_select_preset(move |name| {
            let dirty = state.borrow().has_unsaved_selection();
            if dirty && !confirmation.allows(&ui_weak, Intent::Load(name.clone())) {
                return;
            }
            let mut st = state.borrow_mut();
            if let Err(e) = st.load_preset(&name) {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_profile_load_failed(true);
                }
                show_toast(
                    &ui_weak,
                    format!("Profile load error: {e}. Select a valid profile."),
                    true,
                );
                return;
            }
            if let Some(ui) = ui_weak.upgrade() {
                st.sync_ui(&ui);
                ui.set_profile_load_failed(false);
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
                        show_toast(
                            &ui_weak,
                            format!("Saved {} mods to profile '{}'", count, name),
                            false,
                        );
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
        let confirmation = confirmation.clone();
        ui.on_delete_preset_by_name(move |name| {
            if state.borrow().current_preset != name.as_str() {
                show_toast(&ui_weak, "Select the profile before archiving".into(), true);
                return;
            }
            if !confirmation.allows(&ui_weak, Intent::Archive(name.clone())) {
                return;
            }
            let mut st = state.borrow_mut();
            match st.delete_preset_by_name(&name) {
                Ok(backup) => {
                    eprintln!("Archived profile backup: {}", backup.display());
                    if let Some(ui) = ui_weak.upgrade() {
                        st.sync_ui(&ui);
                    }
                    show_toast(
                        &ui_weak,
                        "Profile archived; backup in profiles/.beamforge-profile-backup-*".into(),
                        false,
                    );
                }
                Err(e) => show_toast(&ui_weak, format!("Archive profile failed: {e}"), true),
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
            let path = st.profiles_dir.join(format!("{}.json", clean_name));
            if clean_name.as_str() != name.as_str() || fs::symlink_metadata(&path).is_ok() {
                show_toast(&ui_weak, "Invalid or existing profile name".into(), true);
                return;
            }
            if st.profile_load_failed {
                show_toast(
                    &ui_weak,
                    "Select a valid profile or restart before creating a profile".into(),
                    true,
                );
                return;
            }
            let mut mods: Vec<&String> = st.active_mods.iter().collect();
            mods.sort();
            let result = mods
                .iter()
                .try_for_each(|name| filesystem::deployment::validate_name(name))
                .and_then(|_| serde_json::to_vec_pretty(&mods).map_err(|e| e.to_string()))
                .and_then(|json| profiles::save(&path, &json, None));
            if let Err(e) = result {
                show_toast(&ui_weak, format!("Create profile failed: {e}"), true);
                return;
            }
            st.scan_presets();
            if let Err(e) = st.load_preset(&clean_name) {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_profile_load_failed(true);
                    st.sync_ui(&ui);
                }
                show_toast(
                    &ui_weak,
                    format!("Profile created but cannot load it: {e}"),
                    true,
                );
                return;
            }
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
            st.page = 0;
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
            st.page = 0;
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
            st.page = 0;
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
            if let Err(e) = st.ensure_catalog_ready() {
                show_toast(&ui_weak, e, true);
                return;
            }
            if !st.all_mods.iter().any(|m| m.filename == name.as_str()) {
                return;
            }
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
            if let Err(e) = st.ensure_catalog_ready() {
                show_toast(&ui_weak, e, true);
                return;
            }
            let q = st.search_query.to_lowercase();
            let cat = st.category_filter.clone();
            let to_add: Vec<String> = st
                .all_mods
                .iter()
                .filter(|m| st.matches_current_filter(m, &q, &cat))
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
            if let Err(e) = st.ensure_catalog_ready() {
                show_toast(&ui_weak, e, true);
                return;
            }
            let q = st.search_query.to_lowercase();
            let cat = st.category_filter.clone();
            let to_remove: Vec<String> = st
                .all_mods
                .iter()
                .filter(|m| st.matches_current_filter(m, &q, &cat))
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

    // Remove missing entries from the draft only; Save and Apply stay explicit.
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_remove_missing_mods(move || {
            let mut st = state.borrow_mut();
            match st.remove_missing_mods() {
                Ok(count) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        st.sync_mods_ui(&ui);
                    }
                    show_toast(
                        &ui_weak,
                        format!("Removed {count} missing entries from draft; Save separately"),
                        false,
                    );
                }
                Err(e) => show_toast(&ui_weak, e, true),
            }
        });
    }

    // Page navigation limits the number of decoded thumbnails held by the list model.
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_previous_page(move || {
            let mut st = state.borrow_mut();
            st.page = st.page.saturating_sub(1);
            if let Some(ui) = ui_weak.upgrade() {
                st.sync_mods_ui(&ui);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_next_page(move || {
            let mut st = state.borrow_mut();
            st.page = (st.page + 1).min(st.page_count.saturating_sub(1));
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
                if st.show_server_config {
                    refresh_maps(&ui, &st);
                }
                st.sync_mods_ui(&ui);
                show_toast(&ui_weak, "Storage scan requested".into(), false);
            }
        });
    }

    // Apply active profile
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        #[cfg(target_os = "linux")]
        let confirmation = confirmation.clone();
        ui.on_apply_mods(move || {
            let mut st = state.borrow_mut();
            if st.profile_load_failed {
                show_toast(
                    &ui_weak,
                    "Select a valid profile before applying".into(),
                    true,
                );
                return;
            }
            #[cfg(target_os = "linux")]
            match st.legacy_migration_plan() {
                Ok(Some(plan)) => {
                    drop(st);
                    confirmation.allows(&ui_weak, Intent::MigrateLegacy(plan));
                    return;
                }
                Ok(None) => (),
                Err(e) => {
                    show_toast(&ui_weak, format!("Cannot apply mods: {e}"), true);
                    return;
                }
            }
            match st.start_apply() {
                Ok(()) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_applying(true);
                    }
                }
                Err(e) => show_toast(&ui_weak, format!("Cannot apply mods: {e}"), true),
            }
        });
    }

    // Server launcher / process supervisor
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let confirmation = confirmation.clone();
        ui.on_toggle_server(move |action| {
            if action == 2 && !confirmation.allows(&ui_weak, Intent::ForceStop) {
                return;
            }
            let mut st = state.borrow_mut();
            if action == 1 || action == 2 {
                let (result, message) = if action == 2 {
                    (st.server.force_stop(), "Force stop requested; unsaved state may be lost")
                } else {
                    (st.server.request_stop(), "Graceful stop requested; waiting up to 10 seconds")
                };
                match result {
                    Ok(()) => show_toast(&ui_weak, message.into(), false),
                    Err(e) => show_toast(&ui_weak, e, true),
                }
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_server_stop_phase(st.server.stop_phase());
                }
                return;
            }
            if action != 0 {
                show_toast(&ui_weak, "Invalid server action".into(), true);
                return;
            }
            if let Err(e) = st.ensure_server_idle() {
                show_toast(&ui_weak, e, true);
                return;
            }
            let launch = match crate::launch::prepare(Path::new(&st.config.server_bin_path),Path::new(&st.config.target_path)) {
                Ok(cmd) => cmd,
                Err(e) => {
                    show_toast(&ui_weak, e, true);
                    return;
                }
            };
            let result = (|| -> Result<usize, String> {
                let target = Path::new(&st.config.target_path);
                let storage = Path::new(&st.config.storage_path);
                let applied = filesystem::deployment::verify_applied(storage, target)?;
                st.verify_archives(&applied)?;
                if filesystem::deployment::verify_applied(storage, target)? != applied {
                    return Err("Applied deployment changed during preflight".into());
                }
                Ok(applied.len())
            })();
            let count = match result {
                Ok(count) => count,
                Err(e) => {
                    show_toast(&ui_weak, format!("Cannot start applied deployment: {e}"), true);
                    return;
                }
            };
            if let Err(e) = st.ensure_server_idle() {
                show_toast(&ui_weak, format!("Cannot start server: {e}"), true);
                return;
            }
            match st.server.launch(launch) {
                Ok(()) => {
                    st.push_server_log(
                        format!("--- Managed process launched with {count} applied archives; readiness not checked ---"),
                    );
                    show_toast(
                        &ui_weak,
                        format!("Started applied deployment ({count} archives); readiness not checked"),
                        false,
                    );
                }
                Err(e) => show_toast(&ui_weak, e, true),
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_server_running(st.is_server_running());
                ui.set_server_stop_phase(st.server.stop_phase());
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
            if cmd.is_empty() {
                return false;
            }
            if let Err(e) = st.server.send_command(cmd) {
                show_toast(&ui_weak, e, true);
                return false;
            }
            st.push_server_log("--- Command queued ---".into());
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_console_text(st.server_logs.join("\n").into());
            }
            true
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
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_cfg_name(data.name.into());
                    ui.set_cfg_desc(data.description.into());
                    ui.set_cfg_map(data.map.into());
                    ui.set_cfg_max_players(data.max_players.into());
                    ui.set_cfg_max_cars(data.max_cars.into());
                    ui.set_cfg_port(data.port.into());
                    ui.set_cfg_private(data.private);
                    ui.set_cfg_auth_key(data.auth_key.into());

                    refresh_maps(&ui, &st);
                    ui.set_show_server_config(true);
                }
            } else {
                st.server_config_edit = None;
                if let Some(ui) = ui_weak.upgrade() {
                    close_config(&ui);
                }
            }
        });
    }

    // Hover changes only the preview; the selected path is owned by the editor.
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_preview_map(move |path| {
            if let Some(ui) = ui_weak.upgrade() {
                // Replacing a virtualized model may itself notify hover observers.
                // A refresh already owns the state and presents its final frame.
                if let Ok(st) = state.try_borrow() {
                    present_map(&ui, &st, &path);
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
                name: name.to_string(),
                description: desc.to_string(),
                map: map.to_string(),
                max_players: max_p.to_string(),
                max_cars: max_c.to_string(),
                port: port.to_string(),
                private: priv_srv,
                auth_key: auth.to_string(),
            };
            let result = st
                .server_config_edit
                .as_ref()
                .ok_or_else(|| "Reopen the server config editor".to_string())
                .and_then(|edit| {
                    let current =
                        config::server_config_path(Path::new(&st.config.server_bin_path))?;
                    if !edit.is_for(&current) {
                        return Err("Server path changed; reopen the editor".into());
                    }
                    save_server_config_toml(edit, &data)
                });
            match result {
                Ok(_) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        close_config(&ui);
                    }
                    st.show_server_config = false;
                    st.server_config_edit = None;
                    show_toast(
                        &ui_weak,
                        "ServerConfig.toml saved successfully!".into(),
                        false,
                    );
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
            let result = config::server_config_path(Path::new(&st.config.server_bin_path))
                .and_then(|cfg| match fs::symlink_metadata(&cfg) {
                    Ok(m) if platform::files::is_plain_file(&m) => platform::open_path(&cfg),
                    Ok(_) => Err("Server config is not a regular file".into()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        platform::open_path(cfg.parent().ok_or("Missing server directory")?)
                    }
                    Err(_) => Err("Cannot inspect server config".into()),
                });
            if let Err(e) = result {
                show_toast(&ui_weak, e, true);
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_verify_duplicate(move |name, peer| {
            let mut st = state.borrow_mut();
            match st.verify_duplicate(&name, &peer) {
                Ok(()) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        st.sync_mods_ui(&ui);
                    }
                }
                Err(e) => show_toast(&ui_weak, e, true),
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_next_duplicate_peer(move |name, peer| {
            let mut st = state.borrow_mut();
            match st.next_duplicate_peer(&name, &peer) {
                Ok(()) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        st.sync_mods_ui(&ui);
                    }
                }
                Err(e) => show_toast(&ui_weak, e, true),
            }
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
            if !st.catalog_ready || !st.all_mods.iter().any(|m| m.filename == name_str) {
                show_toast(&ui_weak, "Mod is not in the current catalog".into(), true);
                return;
            }
            let storage = Path::new(&st.config.storage_path);
            let file = storage.join(name_str);
            if fs::symlink_metadata(&file).is_ok_and(|m| platform::files::is_plain_file(&m)) {
                match platform::reveal_file(&file) {
                    Ok(()) => show_toast(
                        &ui_weak,
                        format!("Requested file manager for '{}'", name_str),
                        false,
                    ),
                    Err(e) => show_toast(&ui_weak, e, true),
                }
            } else if storage.exists() {
                if let Err(e) = platform::open_path(storage) {
                    show_toast(&ui_weak, e, true);
                }
            }
        });
    }

    // Request delete mod (Feature 4)
    {
        let ui_weak = ui.as_weak();
        ui.on_request_delete_mod(move |_| {
            show_toast(
                &ui_weak,
                "Archive deletion disabled: older targets may still depend on it".into(),
                true,
            );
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
                    show_toast(
                        &ui_weak,
                        "Stop the managed server before changing paths".into(),
                        true,
                    );
                    return;
                }
                let Some(path) = folder.to_str() else {
                    show_toast(&ui_weak, "Path is not valid Unicode".into(), true);
                    return;
                };
                let mut next = st.config.clone();
                next.storage_path = path.to_owned();
                if let Err(e) = st.save_config(next) {
                    show_toast(&ui_weak, e, true);
                    return;
                }
                st.scan_mods();
                if let Some(ui) = ui_weak.upgrade() {
                    if st.show_server_config {
                        refresh_maps(&ui, &st);
                    }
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
                    show_toast(
                        &ui_weak,
                        "Stop the managed server before changing paths".into(),
                        true,
                    );
                    return;
                }
                let Some(path) = folder.to_str() else {
                    show_toast(&ui_weak, "Path is not valid Unicode".into(), true);
                    return;
                };
                let mut next = st.config.clone();
                next.target_path = path.to_owned();
                if let Err(e) = st.save_config(next) {
                    show_toast(&ui_weak, e, true);
                    return;
                }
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
            let picker = rfd::FileDialog::new();
            #[cfg(target_os = "windows")]
            let picker = picker.add_filter("BeamMP Server", &["exe"]);
            if let Some(file) = picker.pick_file() {
                let mut st = state.borrow_mut();
                if st.is_server_running() {
                    show_toast(
                        &ui_weak,
                        "Stop the managed server before changing paths".into(),
                        true,
                    );
                    return;
                }
                let Some(path) = file.to_str() else {
                    show_toast(&ui_weak, "Path is not valid Unicode".into(), true);
                    return;
                };
                let mut next = st.config.clone();
                next.server_bin_path = path.to_owned();
                if let Err(e) = st.save_config(next) {
                    show_toast(&ui_weak, e, true);
                    return;
                }
                if let Some(ui) = ui_weak.upgrade() {
                    st.sync_ui(&ui);
                }
            }
        });
    }

    let result = ui.run();
    if result.is_ok() {
        state.borrow().save_grid_view(ui.get_grid_view());
    }
    if let Some(Err(e)) = state.borrow_mut().finish_apply() {
        eprintln!("Deployment did not finish: {e}");
    }
    if let Err(e) = state.borrow_mut().server.shutdown() {
        eprintln!("Managed server shutdown failed: {e}");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_or_empty_map_paths_never_open_a_file_or_inherit_labels() {
        for (path, title) in [
            ("/levels/custom/info.json", "Unknown map"),
            ("", "Select a map"),
        ] {
            let shown = preview_for_path(path, None, |_| panic!("attempted to load a manual path"));
            assert_eq!(shown.path.as_str(), path);
            assert_eq!(shown.title.as_str(), title);
            assert!(shown.badge.is_empty());
            assert_eq!(shown.preview.size().width, 0);
        }
    }

    #[test]
    fn missing_mod_thumbnail_loads_only_the_preview_being_displayed() {
        let path = "/levels/local_map/info.json";
        let item = MapItem {
            title: "Fixture".into(),
            path: path.into(),
            badge: "MOD".into(),
            ..Default::default()
        };
        let loaded = preview_for_path(path, Some(item), |actual| {
            assert_eq!(actual, path);
            slint::Image::from_rgb8(slint::SharedPixelBuffer::new(2, 1))
        });
        assert_eq!(loaded.preview.size().width, 2);
        assert_eq!(loaded.title.as_str(), "Fixture");
        let reused = preview_for_path(path, Some(loaded), |_| panic!("decoded twice"));
        assert_eq!(reused.preview.size().width, 2);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod performance_smoke;
