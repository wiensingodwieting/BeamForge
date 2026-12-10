use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Serialize, Deserialize, Default, Clone)]
pub(crate) struct Config {
    pub(crate) storage_path: String,
    pub(crate) target_path: String,
    pub(crate) server_bin_path: String,
}

#[derive(Clone, Default, Debug)]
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

pub(crate) fn load_server_config_toml(path: &Path) -> ServerConfigData {
    let mut data = ServerConfigData {
        name: "BeamMP Server".into(),
        description: "BeamMP Server".into(),
        map: "/levels/west_coast_usa/info.json".into(),
        max_players: "8".into(),
        max_cars: "3".into(),
        port: "30814".into(),
        private: true,
        auth_key: String::new(),
    };

    if let Ok(content) = fs::read_to_string(path) {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') || trimmed.is_empty() {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                let val = v.trim().trim_matches('"');
                match key {
                    "Name" => data.name = val.to_string(),
                    "Description" => data.description = val.to_string(),
                    "Map" => data.map = val.to_string(),
                    "MaxPlayers" => data.max_players = val.to_string(),
                    "MaxCars" => data.max_cars = val.to_string(),
                    "Port" => data.port = val.to_string(),
                    "Private" => data.private = val.parse::<bool>().unwrap_or(true),
                    "AuthKey" => data.auth_key = val.to_string(),
                    _ => {}
                }
            }
        }
    }
    data
}

fn sanitize_toml_str(val: &str) -> String {
    val.replace('\r', "")
       .replace('\n', " ")
       .replace('\\', "\\\\")
       .replace('"', "\\\"")
}

pub(crate) fn save_server_config_toml(
    path: &Path,
    name: &str,
    description: &str,
    map: &str,
    max_players: &str,
    max_cars: &str,
    port: &str,
    private: bool,
    auth_key: &str,
) -> Result<(), String> {
    let s_name = sanitize_toml_str(name);
    let s_desc = sanitize_toml_str(description);
    let s_map = sanitize_toml_str(map);
    let s_auth = sanitize_toml_str(auth_key.trim());
    let u_players = max_players.trim().parse::<u32>().unwrap_or(8);
    let u_cars = max_cars.trim().parse::<u32>().unwrap_or(3);
    let u_port = port.trim().parse::<u32>().unwrap_or(30814);

    let content = fs::read_to_string(path).unwrap_or_default();
    let mut new_lines = Vec::new();
    let mut found_name = false;
    let mut found_desc = false;
    let mut found_map = false;
    let mut found_max_players = false;
    let mut found_max_cars = false;
    let mut found_port = false;
    let mut found_private = false;
    let mut found_auth = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Name ") || trimmed.starts_with("Name=") {
            new_lines.push(format!("Name = \"{}\"", s_name));
            found_name = true;
        } else if trimmed.starts_with("Description ") || trimmed.starts_with("Description=") {
            new_lines.push(format!("Description = \"{}\"", s_desc));
            found_desc = true;
        } else if trimmed.starts_with("Map ") || trimmed.starts_with("Map=") {
            new_lines.push(format!("Map = \"{}\"", s_map));
            found_map = true;
        } else if trimmed.starts_with("MaxPlayers ") || trimmed.starts_with("MaxPlayers=") {
            new_lines.push(format!("MaxPlayers = {}", u_players));
            found_max_players = true;
        } else if trimmed.starts_with("MaxCars ") || trimmed.starts_with("MaxCars=") {
            new_lines.push(format!("MaxCars = {}", u_cars));
            found_max_cars = true;
        } else if trimmed.starts_with("Port ") || trimmed.starts_with("Port=") {
            new_lines.push(format!("Port = {}", u_port));
            found_port = true;
        } else if trimmed.starts_with("Private ") || trimmed.starts_with("Private=") {
            new_lines.push(format!("Private = {}", private));
            found_private = true;
        } else if trimmed.starts_with("AuthKey ") || trimmed.starts_with("AuthKey=") {
            new_lines.push(format!("AuthKey = \"{}\"", s_auth));
            found_auth = true;
        } else {
            new_lines.push(line.to_string());
        }
    }

    if !found_name { new_lines.push(format!("Name = \"{}\"", s_name)); }
    if !found_desc { new_lines.push(format!("Description = \"{}\"", s_desc)); }
    if !found_map { new_lines.push(format!("Map = \"{}\"", s_map)); }
    if !found_max_players { new_lines.push(format!("MaxPlayers = {}", u_players)); }
    if !found_max_cars { new_lines.push(format!("MaxCars = {}", u_cars)); }
    if !found_port { new_lines.push(format!("Port = {}", u_port)); }
    if !found_private { new_lines.push(format!("Private = {}", private)); }
    if !found_auth { new_lines.push(format!("AuthKey = \"{}\"", s_auth)); }

    fs::write(path, new_lines.join("\n") + "\n").map_err(|e| e.to_string())
}
