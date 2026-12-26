use super::archive;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Default)]
pub(crate) struct ModMeta {
    pub(crate) filename: String,
    pub(crate) title: String,
    pub(crate) category: String,
    pub(crate) author: String,
    #[serde(default)]
    pub(crate) version: String,
    pub(crate) size_bytes: u64,
    pub(crate) size_str: String,
    pub(crate) mtime: u64,
    #[serde(skip)]
    pub(crate) stamp: Option<crate::platform::files::FileStamp>,
    #[serde(default)]
    pub(crate) map_path: String,
    #[serde(default)]
    pub(crate) preview_file: String,
}

impl ModMeta {
    pub(crate) fn verify_scanned_file(&self, path: &Path) -> Result<(), String> {
        let current = crate::platform::files::FileStamp::at(path).map_err(|e| e.to_string())?;
        if self.stamp.as_ref() != Some(&current) {
            return Err(format!(
                "Archive changed since scan: {}; refresh before proceeding",
                self.filename
            ));
        }
        Ok(())
    }
}

fn clean_mod_name(filename: &str) -> String {
    let mut s = if crate::filesystem::deployment::is_zip_name(filename) {
        &filename[..filename.len() - 4]
    } else {
        filename
    };
    if let Some((prefix, suffix)) = s.rsplit_once('-') {
        if !prefix.is_empty() && suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
        {
            s = prefix;
        }
    }
    if s.starts_with('[') {
        if let Some(pos) = s.find(']') {
            s = s[pos + 1..].trim();
        }
    }
    s.replace('_', " ").trim().to_string()
}

pub(crate) fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    }
}

pub(crate) fn normalize_category(cat: &str) -> String {
    match cat {
        "Авто" | "Cars" | "Car" => "Cars".to_string(),
        "Карта" | "Maps" | "Map" | "Level" | "Track" => "Maps".to_string(),
        "Колёса" | "Wheels" | "Wheel" => "Wheels".to_string(),
        _ => "Other".to_string(),
    }
}

fn display_field(value: &str) -> String {
    value
        .chars()
        .take(256)
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}

pub(crate) fn parse_mod_zip(
    path: &Path,
    mtime: u64,
    size_bytes: u64,
    archive: &mut archive::Archive,
) -> Result<ModMeta, String> {
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let size_str = format_size(size_bytes);
    let mut title = String::new();
    let mut author = String::new();
    let mut version: Option<String> = None;
    let mut ambiguous_version = false;
    let mut category = String::new();
    let mut map_path = String::new();

    let name_lower = filename.to_lowercase();
    if name_lower.contains("[wheels]")
        || name_lower.contains("wheelpack")
        || name_lower.contains("wheels")
    {
        category = "Wheels".into();
    } else if name_lower.contains("[pack]") {
        category = "Other".into();
    }

    {
        {
            let mut is_level = false;
            let mut is_vehicle = false;
            let mut info_entries = Vec::new();

            for i in 0..archive.len() {
                if let Ok(file) = archive.by_index_data(i) {
                    if let Ok(name) = file.name() {
                        if name.ends_with("/info.json")
                            || name == "info.json"
                            || name == "mod_info.json"
                        {
                            let mod_metadata = name == "info.json"
                                || name == "mod_info.json"
                                || ((name.starts_with("levels/") || name.starts_with("vehicles/"))
                                    && name.matches('/').count() == 2);
                            if info_entries.len() < 64 {
                                info_entries.push((i, mod_metadata));
                            } else if mod_metadata {
                                ambiguous_version = true;
                            }
                        }
                        if name.starts_with("levels/") {
                            is_level = true;
                            // A texture/patch or a README under levels/ is not
                            // a selectable map. Only advertise a real level
                            // descriptor, regardless of archive entry order.
                            if map_path.is_empty()
                                && name.ends_with("/info.json")
                                && name.matches('/').count() == 2
                            {
                                map_path = format!("/{name}");
                            }
                        }
                        if name.starts_with("vehicles/") {
                            is_vehicle = true;
                        }
                    }
                }
            }

            if is_level {
                category = "Maps".into();
            } else if category.is_empty() && is_vehicle {
                category = "Cars".into();
            }

            for (i, mod_metadata) in info_entries {
                if let Ok(f) = archive.by_index(i) {
                    if f.size() > archive::MAX_METADATA_BYTES as u64 {
                        continue;
                    }
                    if let Ok(buf) = archive::read_limited(f, archive::MAX_METADATA_BYTES) {
                        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&buf) {
                            if let Some(obj) = val.as_object() {
                                if title.is_empty() {
                                    if let Some(t) = obj.get("title").and_then(|v| v.as_str()) {
                                        title = t.trim().to_string();
                                    } else if let Some(n) = obj.get("Name").and_then(|v| v.as_str())
                                    {
                                        let brand =
                                            obj.get("Brand").and_then(|v| v.as_str()).unwrap_or("");
                                        title = format!("{} {}", brand, n).trim().to_string();
                                    }
                                }
                                if mod_metadata {
                                    for key in ["version", "Version"] {
                                        if let Some(value) = obj.get(key) {
                                            let Some(v) = value.as_str() else {
                                                ambiguous_version = true;
                                                continue;
                                            };
                                            let v = v.trim();
                                            if version
                                                .as_deref()
                                                .is_some_and(|previous| previous != v)
                                            {
                                                ambiguous_version = true;
                                            } else if version.is_none() {
                                                version = Some(v.to_owned());
                                            }
                                        }
                                    }
                                }
                                if author.is_empty() {
                                    if let Some(a) = obj.get("Author").and_then(|v| v.as_str()) {
                                        author = a.trim().to_string();
                                    }
                                }
                            }
                        }
                        if title.is_empty() {
                            let text = String::from_utf8_lossy(&buf);
                            if let Some(pos) = text.find("\"title\"") {
                                if let Some(colon) = text[pos..].find(':') {
                                    let after = &text[pos + colon + 1..];
                                    if let Some(q1) = after.find('"') {
                                        if let Some(q2) = after[q1 + 1..].find('"') {
                                            let t = after[q1 + 1..q1 + 1 + q2].trim();
                                            if !t.is_empty() && !t.contains('\n') {
                                                title = t.to_string();
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if category.is_empty() {
        category = "Other".into();
    }
    if title.is_empty() {
        title = clean_mod_name(&filename);
    }

    // These strings are displayed in the UI; prevent metadata from inflating the catalog.
    let title = display_field(&title);
    let author = display_field(&author);
    Ok(ModMeta {
        filename,
        title,
        category: normalize_category(&category),
        author,
        version: if ambiguous_version {
            String::new()
        } else {
            display_field(version.as_deref().unwrap_or_default())
        },
        size_bytes,
        size_str,
        mtime,
        stamp: None,
        map_path,
        preview_file: String::new(),
    })
}

#[cfg(test)]
mod mod_name_tests {
    use super::{clean_mod_name, display_field};

    #[test]
    fn map_picker_uses_only_a_descriptor_present_in_the_archive() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        for (entries, expected) in [
            (
                vec!["levels/readme.txt", "levels/track/info.json"],
                "/levels/track/info.json",
            ),
            (vec!["levels/common/texture.png"], ""),
        ] {
            let path = root.path().join("map.zip");
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for name in entries {
                writer
                    .start_file(
                        name,
                        zip::write::SimpleFileOptions::default()
                            .compression_method(zip::CompressionMethod::Stored),
                    )
                    .unwrap();
                writer.write_all(b"{}").unwrap();
            }
            drop(writer.finish().unwrap());
            let mut archive = super::archive::open(&path).unwrap();
            let item = super::parse_mod_zip(&path, 0, 0, &mut archive).unwrap();
            assert_eq!(item.map_path, expected);
            assert_eq!(item.category, "Maps");
        }
    }

    #[test]
    fn versions_are_explicit_unambiguous_strings() {
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        for (entries, expected) in [
            (vec![("info.json", r#"{"version":"1.2"}"#)], "1.2"),
            (
                vec![("info.json", r#"{"version":"1.2","Version":"2.0"}"#)],
                "",
            ),
            (vec![("info.json", r#"{"version":"","Version":"2.0"}"#)], ""),
            (vec![("info.json", r#"{"version":1,"Version":"2.0"}"#)], ""),
            (
                vec![
                    ("mod_info.json", r#"{"Version":"1.2"}"#),
                    ("levels/track/info.json", r#"{"version":"1.3"}"#),
                ],
                "",
            ),
            (
                vec![("vehicles/model/skins/info.json", r#"{"version":"2"}"#)],
                "",
            ),
        ] {
            let path = temp.path().join("mod-v1.zip");
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for (name, text) in entries {
                writer
                    .start_file(
                        name,
                        zip::write::SimpleFileOptions::default()
                            .compression_method(zip::CompressionMethod::Stored),
                    )
                    .unwrap();
                writer.write_all(text.as_bytes()).unwrap();
            }
            drop(writer.finish().unwrap());
            let mut archive = super::archive::open(&path).unwrap();
            let parsed = super::parse_mod_zip(&path, 0, 0, &mut archive).unwrap();
            assert_eq!(parsed.version, expected);
        }
    }

    #[test]
    fn displayed_metadata_is_bounded_and_control_characters_replaced() {
        let value = format!("a\nb{}", "界".repeat(500));
        let output = display_field(&value);
        assert_eq!(output.chars().count(), 256);
        assert!(output.starts_with("a\u{fffd}b"));
        assert!(!output.chars().any(char::is_control));
    }
    #[test]
    fn preserves_unicode_without_hash() {
        assert_eq!(clean_mod_name("модмашина.zip"), "модмашина");
        assert_eq!(clean_mod_name("🚗🚙🚕.zip"), "🚗🚙🚕");
        assert_eq!(clean_mod_name("日本語の車.zip"), "日本語の車");
    }

    #[test]
    fn strips_only_valid_hash_suffix() {
        assert_eq!(
            clean_mod_name("[Cars] машина_спорт-deadBEEF.zip"),
            "машина спорт"
        );
        assert_eq!(clean_mod_name("car-1234567.zip"), "car-1234567");
        assert_eq!(clean_mod_name("car-1234567g.zip"), "car-1234567g");
        assert_eq!(clean_mod_name("-deadbeef.zip"), "-deadbeef");
        assert_eq!(clean_mod_name("car-123456789.zip"), "car-123456789");
    }
    #[cfg(target_os = "windows")]
    #[test]
    fn upper_case_zip_suffix_does_not_change_unicode_title() {
        assert_eq!(clean_mod_name("машина.ZIP"), "машина");
        assert_eq!(clean_mod_name("map.Zip"), "map");
    }
}
