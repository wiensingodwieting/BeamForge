pub(crate) mod app_config;
pub(crate) mod data_dir;

use crate::platform::files;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use toml_edit::{value, DocumentMut, Item, Table};

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize, Default, Clone)]
pub(crate) struct Config {
    pub(crate) storage_path: String,
    pub(crate) target_path: String,
    pub(crate) server_bin_path: String,
}

// No Debug: this model contains an authentication secret.
#[derive(Clone)]
pub(crate) struct ServerConfigData {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) map: String,
    pub(crate) max_players: String,
    pub(crate) max_cars: String,
    pub(crate) port: String,
    pub(crate) private: bool,
    pub(crate) auth_key: String,
}
impl Default for ServerConfigData {
    fn default() -> Self {
        Self {
            name: "BeamMP Server".into(),
            description: "BeamMP Server".into(),
            map: "/levels/west_coast_usa/info.json".into(),
            max_players: "8".into(),
            max_cars: "3".into(),
            port: "30814".into(),
            private: true,
            auth_key: String::new(),
        }
    }
}

pub(crate) struct ServerConfigEdit {
    path: PathBuf,
    original: Option<Vec<u8>>,
}

impl ServerConfigEdit {
    pub(crate) fn launch_settings(&self) -> Result<(&[u8], String), String> {
        let bytes = self
            .original
            .as_deref()
            .ok_or("Save ServerConfig.toml in the editor before starting")?;
        let doc = parse_document(Some(bytes))?;
        let folder = match doc.get("General").and_then(Item::as_table) {
            Some(table) => string_field(table, "ResourceFolder", "Resources".into())?,
            None => "Resources".into(),
        };
        if folder.is_empty() || folder.contains('\0') {
            return Err("Invalid ResourceFolder".into());
        }
        Ok((bytes, folder))
    }

    pub(crate) fn is_for(&self, path: &Path) -> bool {
        self.path.as_path() == path
    }
}

pub(crate) fn server_config_path(bin: &Path) -> Result<PathBuf, String> {
    #[cfg(target_os = "windows")]
    {
        if !bin
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Err("Select a native BeamMP Server .exe".into());
        }
        files::check_trusted_file(bin)?;
    }
    let bin = bin
        .canonicalize()
        .map_err(|_| "Select an existing server executable first")?;
    if !bin.is_file() {
        return Err("Select a server executable, not a directory".into());
    }
    Ok(bin
        .parent()
        .ok_or("Missing server directory")?
        .join("ServerConfig.toml"))
}

fn read_config(path: &Path) -> Result<Option<Vec<u8>>, String> {
    #[cfg(target_os = "windows")]
    files::check_trusted_directory_tree(path.parent().ok_or("Missing server directory")?)?;
    match fs::symlink_metadata(path) {
        Ok(m) if !files::is_plain_file(&m) => {
            return Err("Server config is not a regular file".into())
        }
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Cannot inspect server config".into()),
    }
    #[cfg(target_os = "windows")]
    files::check_private_file(path)?;
    let mut bytes = Vec::new();
    files::open_plain_file(path)
        .map_err(|_| "Cannot open server config")?
        .take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read server config")?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err("Server config exceeds 1 MiB".into());
    }
    Ok(Some(bytes))
}

fn parse_document(bytes: Option<&[u8]>) -> Result<DocumentMut, String> {
    let text =
        std::str::from_utf8(bytes.unwrap_or_default()).map_err(|_| "Server config is not UTF-8")?;
    // Parser diagnostics may include the AuthKey. Do not propagate them to GUI/logs.
    let doc = text
        .parse::<DocumentMut>()
        .map_err(|_| "Invalid TOML; original config was not modified")?;
    for key in [
        "Name",
        "Description",
        "Map",
        "MaxPlayers",
        "MaxCars",
        "Port",
        "Private",
        "AuthKey",
    ] {
        if doc.get(key).is_some() {
            return Err(
                "Legacy root-level server settings require manual migration to [General]".into(),
            );
        }
    }
    if doc.get("General").is_some_and(|item| !item.is_table()) {
        return Err("[General] must be a TOML table".into());
    }
    Ok(doc)
}

fn string_field(table: &Table, key: &str, default: String) -> Result<String, String> {
    match table.get(key) {
        None => Ok(default),
        Some(item) => item
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("[General].{key} must be a string")),
    }
}
fn integer_field(table: &Table, key: &str, default: String) -> Result<String, String> {
    match table.get(key) {
        None => Ok(default),
        Some(item) => item
            .as_integer()
            .map(|v| v.to_string())
            .ok_or_else(|| format!("[General].{key} must be an integer")),
    }
}

pub(crate) fn load_server_config_toml(
    path: &Path,
) -> Result<(ServerConfigEdit, ServerConfigData), String> {
    let original = read_config(path)?;
    let doc = parse_document(original.as_deref())?;
    let mut data = ServerConfigData::default();
    if let Some(g) = doc.get("General").and_then(Item::as_table) {
        data.name = string_field(g, "Name", data.name)?;
        data.description = string_field(g, "Description", data.description)?;
        data.map = string_field(g, "Map", data.map)?;
        data.max_players = integer_field(g, "MaxPlayers", data.max_players)?;
        data.max_cars = integer_field(g, "MaxCars", data.max_cars)?;
        data.port = integer_field(g, "Port", data.port)?;
        data.auth_key = string_field(g, "AuthKey", data.auth_key)?;
        if let Some(item) = g.get("Private") {
            data.private = item
                .as_bool()
                .ok_or("[General].Private must be a boolean")?;
        }
    }
    Ok((
        ServerConfigEdit {
            path: path.to_owned(),
            original,
        },
        data,
    ))
}

pub(crate) fn validate_auth_key(key: &str) -> Result<(), String> {
    // stdout/stderr are line-oriented. A multi-line key cannot be reliably
    // removed from an individual line; do not launch with one or persist it.
    if key.chars().any(char::is_control) {
        return Err("AuthKey must be a single line without control characters".into());
    }
    Ok(())
}

fn positive(value: &str, label: &str) -> Result<i64, String> {
    value
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|v| *v > 0)
        .map(i64::from)
        .ok_or_else(|| format!("{label} must be a positive integer"))
}

fn set(table: &mut Table, key: &str, mut new: Item) {
    if let (Some(old), Some(next)) = (table.get(key).and_then(Item::as_value), new.as_value_mut()) {
        *next.decor_mut() = old.decor().clone();
    }
    table.insert(key, new);
}

pub(crate) fn save_server_config_toml(
    edit: &ServerConfigEdit,
    data: &ServerConfigData,
) -> Result<(), String> {
    validate_auth_key(&data.auth_key)?;
    let players = positive(&data.max_players, "MaxPlayers")?;
    let cars = positive(&data.max_cars, "MaxCars")?;
    let port = positive(&data.port, "Port")?;
    if !(1024..=65535).contains(&port) {
        return Err("Port must be between 1024 and 65535".into());
    }
    let mut doc = parse_document(edit.original.as_deref())?;
    if doc.get("General").is_none() {
        doc["General"] = Item::Table(Table::new());
    }
    let general = doc["General"]
        .as_table_mut()
        .ok_or("Invalid [General] table")?;
    set(general, "Name", value(data.name.as_str()));
    set(general, "Description", value(data.description.as_str()));
    set(general, "Map", value(data.map.as_str()));
    set(general, "MaxPlayers", value(players));
    set(general, "MaxCars", value(cars));
    set(general, "Port", value(port));
    set(general, "Private", value(data.private));
    set(general, "AuthKey", value(data.auth_key.as_str()));
    let bytes = doc.to_string().into_bytes();
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err("Server config exceeds 1 MiB".into());
    }
    parse_document(Some(&bytes))?;
    let parent = edit.path.parent().ok_or("Missing server directory")?;
    if !fs::symlink_metadata(parent).is_ok_and(|m| files::is_plain_dir(&m)) {
        return Err("Server directory must be a regular directory".into());
    }
    #[cfg(target_os = "windows")]
    files::check_trusted_directory_tree(parent)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".beamforge-config-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(target_os = "windows"))]
    let mut temp = builder
        .tempfile_in(parent)
        .map_err(|_| "Cannot stage server config")?;
    #[cfg(target_os = "windows")]
    let mut temp = builder
        .make_in(parent, files::create_private_file)
        .map_err(|_| "Cannot stage private server config")?;
    #[cfg(target_os = "windows")]
    files::check_private_file(temp.path())?;
    temp.write_all(&bytes)
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|_| "Cannot write staged server config")?;
    if read_config(&edit.path)? != edit.original {
        return Err("Server config changed externally; reopen the editor".into());
    }
    // The same-directory replacement avoids truncating the original on a write failure.
    // Not a cross-process lock; external editors can race after the comparison.
    if edit.original.is_some() {
        temp.persist(&edit.path)
            .map_err(|_| "Cannot replace server config")?;
    } else {
        temp.persist_noclobber(&edit.path)
            .map_err(|_| "Cannot create server config; file may already exist")?;
    }
    files::sync_directory(parent).map_err(|e| {
        format!("Server config published, but directory sync failed; reopen and inspect it: {e}")
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_auth_key_is_not_echoed_or_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ServerConfig.toml");
        let (edit, mut data) = load_server_config_toml(&path).unwrap();
        data.auth_key = "fixture-only\nsecond".into();
        let error = save_server_config_toml(&edit, &data).unwrap_err();
        assert!(!error.contains("fixture-only"));
        assert!(!path.exists());
        assert!(validate_auth_key("").is_ok());
        assert!(validate_auth_key("test-key").is_ok());
    }

    #[test]
    fn preserves_sections_comments_and_escaped_values() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ServerConfig.toml");
        fs::write(
            &p,
            "[General]\nName = \"old\" # keep me\nUnknown = 42\n[Misc]\nName = \"different\"\n",
        )
        .unwrap();
        let (edit, mut data) = load_server_config_toml(&p).unwrap();
        data.name = "машина \\\"\nsecond".into();
        data.auth_key = "fixture-only".into();
        save_server_config_toml(&edit, &data).unwrap();
        let (_, loaded) = load_server_config_toml(&p).unwrap();
        assert_eq!(loaded.name, data.name);
        assert_eq!(loaded.auth_key, data.auth_key);
        let text = fs::read_to_string(p).unwrap();
        assert!(text.contains("# keep me"));
        let doc = text.parse::<DocumentMut>().unwrap();
        assert_eq!(doc["Misc"]["Name"].as_str(), Some("different"));
        assert_eq!(doc["General"]["Unknown"].as_integer(), Some(42));
    }
    #[test]
    fn invalid_config_never_opens_and_invalid_values_do_not_write() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ServerConfig.toml");
        fs::write(&p, b"[General").unwrap();
        assert!(load_server_config_toml(&p).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"[General");
        fs::write(&p, b"[General]\nPort = 30814\n").unwrap();
        let (edit, mut data) = load_server_config_toml(&p).unwrap();
        data.port = "99999".into();
        assert!(save_server_config_toml(&edit, &data).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"[General]\nPort = 30814\n");
    }
    #[test]
    fn refuses_external_changes_and_creates_missing_config() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ServerConfig.toml");
        let (edit, data) = load_server_config_toml(&p).unwrap();
        save_server_config_toml(&edit, &data).unwrap();
        let (edit, data) = load_server_config_toml(&p).unwrap();
        fs::write(&p, b"[General]\nName = 'external'\n").unwrap();
        assert!(save_server_config_toml(&edit, &data).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"[General]\nName = 'external'\n");
    }
    #[cfg(unix)]
    #[test]
    fn rejects_symlink_and_creates_private_config() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ServerConfig.toml");
        let other = dir.path().join("other");
        fs::write(&other, b"keep").unwrap();
        symlink(&other, &p).unwrap();
        assert!(load_server_config_toml(&p).is_err());
        fs::remove_file(&p).unwrap();
        let (edit, data) = load_server_config_toml(&p).unwrap();
        save_server_config_toml(&edit, &data).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(fs::read(other).unwrap(), b"keep");
    }
}
