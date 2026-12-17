//! Einstellungen und Gerätevorlieben, als JSON in %APPDATA%\Alldock.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct DevicePref {
    pub alias: Option<String>,
    pub favorite: bool,
    pub hidden: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// "recent" | "name" | "type"
    pub sort: String,
    /// Nicht verbunden seit so vielen Tagen: eingeklappt. 0 = nie einklappen.
    pub stale_days: u32,
    /// Warnung bei Akku unter diesem Wert. 0 = aus.
    pub low_battery: u32,
    pub hotkey: bool,
    pub devices: HashMap<String, DevicePref>,
    /// Maßgeblich ist der Run-Eintrag in der Registry; der Wert hier ist nur die Übergabe von der Oberfläche.
    pub autostart: bool,
    /// AirPods: Wiedergabe pausieren, wenn ein Ohrhörer aus dem Ohr kommt.
    pub pods_pause: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            sort: "recent".into(),
            stale_days: 90,
            low_battery: 20,
            hotkey: true,
            devices: HashMap::new(),
            autostart: false,
            pods_pause: false,
        }
    }
}

pub fn dir() -> PathBuf {
    let base = std::env::var("APPDATA").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."));
    base.join("Alldock")
}

fn file() -> PathBuf {
    dir().join("settings.json")
}

pub fn load() -> Settings {
    std::fs::read_to_string(file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .or_else(from_bluedock)
        .unwrap_or_default()
}

/// Beim ersten Start: Gerätenamen, Reihenfolge und Grenzen aus Bluedock übernehmen. Das automatische
/// Pausieren bleibt aus, sonst reagieren beide Programme auf dieselben AirPods.
fn from_bluedock() -> Option<Settings> {
    let old = std::fs::read_to_string(dir().with_file_name("Bluedock").join("settings.json")).ok()?;
    let s: Settings = serde_json::from_str(&old).ok()?;
    Some(Settings { pods_pause: false, ..s })
}

pub fn save(s: &Settings) -> Result<(), String> {
    std::fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
    let tmp = dir().join("settings.json.tmp");
    let json = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, file()).map_err(|e| e.to_string())
}

/// Selbst beobachtete Verbindungszeiten (Unix-ms), ergänzt die Registry-Werte von Windows.
pub fn load_history() -> HashMap<String, i64> {
    std::fs::read_to_string(dir().join("history.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_history(h: &HashMap<String, i64>) {
    let _ = std::fs::create_dir_all(dir());
    if let Ok(json) = serde_json::to_string(h) {
        let _ = std::fs::write(dir().join("history.json"), json);
    }
}
