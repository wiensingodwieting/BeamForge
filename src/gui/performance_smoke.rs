use super::*;
use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        Platform, WindowAdapter,
    },
    PhysicalSize, Rgb8Pixel,
};
use std::{
    io::{Cursor, Write},
    time::{Duration, Instant},
};

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn fixture(path: &Path, number: usize, preview: &[u8]) {
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file(format!("vehicles/car{number:03}/info.json"), options)
        .unwrap();
    write!(zip, r#"{{"title":"Car {number:03}","version":"1.0"}}"#).unwrap();
    zip.start_file(format!("vehicles/car{number:03}/default.png"), options)
        .unwrap();
    zip.write_all(preview).unwrap();
    for n in 0..30 {
        zip.start_file(format!("vehicles/car{number:03}/part{n:03}.jbeam"), options)
            .unwrap();
        zip.write_all(b"{}").unwrap();
    }
    zip.finish().unwrap();
}

fn wait_catalog(state: &mut AppState, ui: &AppWindow) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !state.catalog_ready {
        state.poll_catalog();
        if state.catalog_status.starts_with("Scan unavailable:") {
            panic!("{}", state.catalog_status);
        }
        assert!(Instant::now() < deadline, "catalog timeout");
        std::thread::sleep(Duration::from_millis(2));
    }
    state.sync_ui(ui);
}

fn wait_visible_previews(state: &mut AppState, ui: &AppWindow, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let catalog_changed = state.poll_catalog();
        let (previews_changed, _) = state.poll_previews();
        if catalog_changed {
            state.sync_mods_ui(ui);
        } else if previews_changed {
            let before = ui.get_mods();
            state.sync_previews_ui(ui);
            assert_eq!(before, ui.get_mods(), "preview replaced the page model");
        }
        if ui.get_mods().iter().filter(|row| row.has_preview).count() >= expected {
            return;
        }
        assert!(Instant::now() < deadline, "preview timeout");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
#[ignore = "offscreen desktop smoke test with 188 synthetic archives"]
fn library_refresh_renders_previews_and_retains_page_model() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("storage");
    fs::create_dir(&storage).unwrap();
    let mut preview = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(240, 135, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 80])
    }))
    .write_to(&mut preview, image::ImageFormat::Png)
    .unwrap();
    for i in 0..188 {
        fixture(
            &storage.join(format!("car{i:03}.zip")),
            i,
            preview.get_ref(),
        );
    }
    let settings = config::Config {
        storage_path: storage.to_str().unwrap().into(),
        target_path: dir.path().join("target").to_str().unwrap().into(),
        server_bin_path: dir.path().join("unused-server").to_str().unwrap().into(),
    };
    let (mut file, _) =
        config::app_config::AppConfigFile::load(&dir.path().join("config.json")).unwrap();
    file.save(&settings).unwrap();

    let started = Instant::now();
    let mut state = AppState::new(dir.path(), None);
    wait_catalog(&mut state, &ui);
    let cold = started.elapsed();
    assert_eq!(ui.get_total_count(), 188);
    assert_eq!(ui.get_mods().row_count(), 64);
    assert_eq!(ui.get_page_label().as_str(), "Page 1 / 3");

    state.page = 2;
    state.sync_mods_ui(&ui);
    assert_eq!(ui.get_mods().row_count(), 60);
    assert_eq!(
        ui.get_mods().row_data(0).unwrap().name.as_str(),
        "car128.zip"
    );
    wait_visible_previews(&mut state, &ui, 60);
    ui.set_inspector_open(true);
    ui.set_inspected_mod(ui.get_mods().row_data(0).unwrap());
    assert!(ui.get_inspected_mod().has_preview);

    state.search_query = "Car 187".into();
    state.page = 0;
    state.sync_mods_ui(&ui);
    assert_eq!(ui.get_mods().row_count(), 1);
    assert_eq!(
        ui.get_mods().row_data(0).unwrap().name.as_str(),
        "car187.zip"
    );
    assert!(!ui.get_inspector_open());

    state.search_query.clear();
    state.scan_mods();
    let started = Instant::now();
    wait_catalog(&mut state, &ui);
    let warm = started.elapsed();
    assert_eq!(ui.get_total_count(), 188);
    wait_visible_previews(&mut state, &ui, 64);
    window.set_size(PhysicalSize::new(1280, 800));
    ui.show().unwrap();
    let mut pixels = vec![Rgb8Pixel::default(); 1280 * 800];
    assert!(window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, 1280);
    }));
    assert!(pixels.windows(2).any(|pair| pair[0] != pair[1]));
    eprintln!("UI scan cold={cold:?} refresh={warm:?}");
    ui.hide().unwrap();
}
