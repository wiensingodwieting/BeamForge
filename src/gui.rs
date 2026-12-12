//! Slint event wiring and application lifecycle.
use crate::{
    app::{matches_filter, sanitize_profile_name, AppState, PROFILES_DIR},
    config::{self, load_server_config_toml, save_server_config_toml},
    filesystem, platform, profiles, AppWindow,
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::RefCell, fs, path::Path, rc::Rc};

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

pub(crate) fn run() -> Result<(), slint::PlatformError> {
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
                show_toast(
                    &ui_weak,
                    "Stop the managed server before closing BeamForge".into(),
                    true,
                );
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
                let catalog_changed = st.poll_catalog();
                let previews_changed = st.poll_previews();
                let new_lines = st.server.poll();
                let running = st.is_server_running();
                let logs_updated = !new_lines.is_empty();
                for line in new_lines {
                    st.push_server_log(line);
                }

                if let Some(ui) = ui_weak.upgrade() {
                    if catalog_changed || previews_changed {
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
                        if st.show_server_config {
                            let items = st.get_map_items();
                            let image = items
                                .iter()
                                .find(|item| item.path == ui.get_cfg_map())
                                .map(|item| item.preview.clone())
                                .unwrap_or_default();
                            ui.set_preview_map_img(image);
                            ui.set_map_items(ModelRc::new(VecModel::from(items)));
                        }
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
        ui.on_delete_preset_by_name(move |name| {
            if state.borrow().current_preset != name.as_str() {
                show_toast(&ui_weak, "Select the profile before archiving".into(), true);
                return;
            }
            let answer = rfd::MessageDialog::new()
                .set_title("Archive profile")
                .set_description(format!("Archive profile '{}' ? The saved file will be backed up. Unsaved selection changes will be discarded; deployed mods will not change.", name))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if answer != rfd::MessageDialogResult::Yes {
                return;
            }
            let mut st = state.borrow_mut();
            match st.delete_preset_by_name(&name) {
                Ok(backup) => {
                    eprintln!("Archived profile backup: {}", backup.display());
                    if let Some(ui) = ui_weak.upgrade() {
                        st.sync_ui(&ui);
                    }
                    show_toast(&ui_weak, "Profile archived; backup in profiles/.beamforge-profile-backup-*".into(), false);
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
            let path = Path::new(PROFILES_DIR).join(format!("{}.json", clean_name));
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
                .filter(|m| matches_filter(m, &st.active_mods, &q, &cat, &st.sub_filter))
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
                .filter(|m| matches_filter(m, &st.active_mods, &q, &cat, &st.sub_filter))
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
                st.sync_mods_ui(&ui);
                show_toast(&ui_weak, "Storage scan requested".into(), false);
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
                show_toast(
                    &ui_weak,
                    "Select a valid profile before applying".into(),
                    true,
                );
                return;
            }
            if let Err(e) = st.ensure_server_idle() {
                show_toast(&ui_weak, format!("Cannot apply mods: {e}"), true);
                return;
            }
            if let Some(ui) = ui_weak.upgrade() {
                match st.activate() {
                    Ok(count) => {
                        st.sync_ui(&ui);
                        show_toast(
                            &ui_weak,
                            format!("Applied {count} managed links; profile not saved"),
                            false,
                        );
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
        ui.on_toggle_server(move |action| {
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
            let cmd = match platform::server_command(Path::new(&st.config.server_bin_path)) {
                Ok(cmd) => cmd,
                Err(e) => {
                    show_toast(&ui_weak, e, true);
                    return;
                }
            };
            let result = (|| -> Result<usize, String> {
                let workdir = cmd.get_current_dir().ok_or("Missing server working directory")?;
                let expected = workdir.join("Resources/Client").canonicalize().map_err(|e| e.to_string())?;
                let target = Path::new(&st.config.target_path).canonicalize().map_err(|e| e.to_string())?;
                if expected != target {
                    return Err("Target must match the selected server's Resources/Client directory".into());
                }
                let storage = Path::new(&st.config.storage_path);
                let applied = filesystem::deployment::verify_applied(storage, &target)?;
                st.verify_archives(&applied)?;
                if filesystem::deployment::verify_applied(storage, &target)? != applied {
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
            match st.server.start(cmd) {
                Ok(()) => {
                    st.push_server_log(
                        format!("--- Managed process launched with {count} applied links; readiness not checked ---"),
                    );
                    show_toast(
                        &ui_weak,
                        format!("Started applied deployment ({count} links); readiness not checked"),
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
                return;
            }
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
                        ui.set_show_server_config(false);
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
            if let Some(file) = rfd::FileDialog::new().pick_file() {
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
    if let Err(e) = state.borrow_mut().server.shutdown() {
        eprintln!("Managed server shutdown failed: {e}");
    }
    result
}
