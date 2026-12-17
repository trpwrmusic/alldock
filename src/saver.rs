//! Bildschirmschoner von Windows lesen und einstellen.

use std::ffi::c_void;

use serde::Serialize;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, LPARAM, WPARAM};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Befehl „Bildschirmschoner starten“ (winuser.h), fehlt in windows-rs.
const SC_SCREENSAVE: usize = 0xF140;
const DESKTOP: &str = r"Control Panel\Desktop";

/// Unter 10 s ginge der Bildschirm schon beim Lesen aus; mehr als 999 min nimmt auch der Windows-Dialog nicht.
pub const MIN: u32 = 10;
pub const MAX: u32 = 999 * 60;

#[derive(Serialize, Clone, PartialEq, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Saver {
    pub enabled: bool,
    pub seconds: u32,
    /// In Windows ist ein Bildschirmschoner ausgewählt (sonst startet auch mit Zeit keiner).
    pub chosen: bool,
}

fn reg_string(value: &str) -> Option<String> {
    let (p, v) = (HSTRING::from(DESKTOP), HSTRING::from(value));
    let mut buf = [0u16; 520];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(p.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        )
    };
    (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

pub fn read() -> Saver {
    let mut seconds = 0u32;
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETSCREENSAVETIMEOUT,
            0,
            Some(&mut seconds as *mut u32 as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    Saver {
        // SPI_GETSCREENSAVEACTIVE meldet je nach Windows-Version immer „an“, die Registry stimmt.
        enabled: reg_string("ScreenSaveActive").as_deref() == Some("1"),
        seconds,
        chosen: reg_string("SCRNSAVE.EXE").is_some_and(|s| !s.trim().is_empty()),
    }
}

fn set(action: SYSTEM_PARAMETERS_INFO_ACTION, value: u32) -> Result<(), String> {
    unsafe { SystemParametersInfoW(action, value, None, SPIF_UPDATEINIFILE | SPIF_SENDCHANGE) }
        .map_err(|e| e.message().to_string())
}

pub fn set_seconds(seconds: u32) -> Result<(), String> {
    set(SPI_SETSCREENSAVETIMEOUT, seconds.clamp(MIN, MAX))
}

pub fn set_enabled(on: bool) -> Result<(), String> {
    set(SPI_SETSCREENSAVEACTIVE, on as u32)
}

/// Startet den Bildschirmschoner sofort.
pub fn start_now() {
    if read().enabled {
        // Der Weg von Windows selbst, damit auch die Sperre nach dem Aufwachen greift.
        unsafe {
            let _ = PostMessageW(
                Some(GetDesktopWindow()),
                WM_SYSCOMMAND,
                WPARAM(SC_SCREENSAVE),
                LPARAM(0),
            );
        }
    } else if let Some(scr) = reg_string("SCRNSAVE.EXE") {
        let _ = std::process::Command::new(scr).arg("/s").spawn();
    }
}

/// Ruft `changed` auf, sobald sich etwas in diesem Registry-Schlüssel ändert (blockiert, eigener Thread).
pub fn watch(path: &str, changed: impl Fn()) {
    unsafe {
        let p = HSTRING::from(path);
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), Some(0), KEY_NOTIFY, &mut key) != ERROR_SUCCESS {
            return;
        }
        while RegNotifyChangeKeyValue(key, false, REG_NOTIFY_CHANGE_LAST_SET, None, false) == ERROR_SUCCESS {
            // Windows schreibt oft mehrere Werte hintereinander.
            std::thread::sleep(std::time::Duration::from_millis(80));
            changed();
        }
        let _ = RegCloseKey(key);
    }
}

pub fn watch_theme(changed: impl Fn()) {
    watch(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", changed)
}
