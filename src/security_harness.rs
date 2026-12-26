//! Synthetic, isolated parser exercises. Never execute a mod or a server.
use std::{
    fs,
    io::{Cursor, Write},
    path::Path,
};

pub const MAX_INPUT: usize = 65_536;
pub const MODES: [&str; 9] = [
    "zip-structure",
    "zip-payload",
    "mod-metadata",
    "png-preview",
    "jpeg-preview",
    "app-json",
    "profile-json",
    "server-toml",
    "manifest-json",
];

fn zip_bytes(name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file(
            name,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .expect("construct synthetic ZIP");
    writer.write_all(bytes).expect("write synthetic ZIP");
    writer.finish().expect("finish synthetic ZIP").into_inner()
}

fn image_bytes(format: image::ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(8, 8)
        .write_to(&mut bytes, format)
        .expect("encode synthetic seed");
    bytes.into_inner()
}

/// One known-good, synthetic seed for each actual parser entry point.
pub fn seeds() -> Vec<Vec<u8>> {
    let archive = zip_bytes("vehicles/fixture/resource.txt", b"test payload");
    vec![
        archive.clone(),
        archive,
        br#"{"title":"fixture","Author":"tester"}"#.to_vec(),
        image_bytes(image::ImageFormat::Png),
        image_bytes(image::ImageFormat::Jpeg),
        br#"{"storage_path":"unused","target_path":"unused","server_bin_path":"unused"}"#.to_vec(),
        br#"["fixture.zip"]"#.to_vec(),
        b"[General]\nName = \"fixture\"\nAuthKey = \"BF_SYNTHETIC_NOT_A_SECRET\"\nPort = 30814\n"
            .to_vec(),
        br#"{"fixture.zip":"@fixture"}"#.to_vec(),
    ]
}

fn write(root: &Path, name: &str, data: &[u8]) -> std::path::PathBuf {
    let path = root.join(name);
    fs::write(&path, data).expect("write isolated fixture");
    path
}

/// Exercise production parser sources with fixed paths inside a new TempDir.
/// A normal parse rejection is not a crash. A panic or failed invariant is.
/// The boolean denotes acceptance, not safety. Callers supply time/RSS limits.
pub fn exercise(mode: u8, data: &[u8]) -> bool {
    if data.len() > MAX_INPUT || usize::from(mode) >= MODES.len() {
        return false;
    }
    let root = tempfile::tempdir().expect("private test directory");
    let root = root.path();
    let (path, original, accepted) = match mode {
        0 | 1 => {
            let path = write(root, "fixture.zip", data);
            let accepted = if mode == 0 {
                crate::mods::archive::open(&path).is_ok()
            } else {
                let valid = crate::mods::archive::verify_payloads(&path).is_ok();
                if valid {
                    assert!(crate::mods::archive::open(&path).is_ok());
                }
                valid
            };
            (path, data.to_vec(), accepted)
        }
        2..=4 => {
            // Keep the container valid to reach the real metadata/image decoder.
            let member = match mode {
                2 => "vehicles/fixture/info.json",
                3 => "vehicles/fixture/default.png",
                _ => "vehicles/fixture/default.jpg",
            };
            let archive = zip_bytes(member, data);
            let path = write(root, "fixture.zip", &archive);
            let accepted = if mode == 2 {
                let mut parsed =
                    crate::mods::archive::open(&path).expect("generated ZIP must be admitted");
                match crate::mods::parse_mod_zip(
                    &path,
                    0,
                    archive.len() as u64,
                    &mut parsed,
                    |_, _, _| Ok(()),
                ) {
                    Ok(meta) => {
                        for field in [&meta.title, &meta.author] {
                            assert!(field.chars().count() <= 256);
                            assert!(!field.chars().any(char::is_control));
                        }
                        true
                    }
                    Err(_) => false,
                }
            } else {
                let base = root.join("thumbnail");
                if let Some((output, _, _)) =
                    crate::mods::extract_session_preview(&path, &base, None, false)
                {
                    assert_eq!(output, base.with_extension("png"));
                    let (w, h) = image::image_dimensions(&output).expect("valid thumbnail");
                    assert!((1..=640).contains(&w) && (1..=360).contains(&h));
                    true
                } else {
                    false
                }
            };
            (path, archive, accepted)
        }
        5 => {
            let path = write(root, "config.json", data);
            let accepted = crate::config::app_config::AppConfigFile::load(&path).is_ok();
            (path, data.to_vec(), accepted)
        }
        6 => {
            let path = write(root, "profile.json", data);
            let accepted = match crate::profiles::load(&path) {
                Ok(names) => {
                    assert!(names.len() <= 4096);
                    for name in names {
                        assert!(name.ends_with(".zip"));
                        assert!(!name.contains(['/', '\\', '\0']));
                    }
                    true
                }
                Err(_) => false,
            };
            (path, data.to_vec(), accepted)
        }
        7 => {
            let path = write(root, "ServerConfig.toml", data);
            let accepted = match crate::config::load_server_config_toml(&path) {
                Ok(_) => true,
                Err(error) => {
                    assert!(!error.contains("BF_SYNTHETIC_NOT_A_SECRET"));
                    false
                }
            };
            (path, data.to_vec(), accepted)
        }
        8 => {
            // Fixed storage/target roots; no mutation or application of the manifest.
            let storage = root.join("storage");
            let target = root.join("target");
            fs::create_dir(&storage).unwrap();
            fs::create_dir(&target).unwrap();
            #[cfg(target_os = "linux")]
            {
                let source = write(&storage, "fixture.zip", b"fixture");
                let link = target.join("fixture.zip");
                std::os::unix::fs::symlink(&source, &link).unwrap();
                // A token represents the unpredictable absolute path in this TempDir.
                let mut manifest = data.to_vec();
                if let Ok(mut doc) =
                    serde_json::from_slice::<std::collections::BTreeMap<String, String>>(data)
                {
                    if doc.get("fixture.zip").is_some_and(|v| v == "@fixture") {
                        doc.insert("fixture.zip".into(), source.to_str().unwrap().into());
                        manifest = serde_json::to_vec(&doc).unwrap();
                    }
                }
                let path = write(&target, ".beamforge-managed.json", &manifest);
                let accepted =
                    crate::filesystem::deployment::verify_applied(&storage, &target).is_ok();
                if accepted {
                    let parsed: std::collections::BTreeMap<String, std::path::PathBuf> =
                        serde_json::from_slice(&manifest).unwrap();
                    assert_eq!(parsed.len(), 1);
                    assert_eq!(parsed.get("fixture.zip"), Some(&source));
                }
                assert_eq!(fs::read_link(link).unwrap(), source);
                assert_eq!(fs::read(source).unwrap(), b"fixture");
                assert_eq!(fs::read_dir(&target).unwrap().count(), 2);
                (path, manifest, accepted)
            }
            #[cfg(not(target_os = "linux"))]
            return false;
        }
        _ => unreachable!(),
    };
    assert_eq!(fs::read(&path).expect("input still exists"), original);
    accepted
}
