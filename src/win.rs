//! Windows-Helfer: Fensterlage über der Taskleiste, Funkmodul, Autostart, Verknüpfung,
//! Benachrichtigungen und das direkte Trennen klassischer Geräte.

use std::ffi::c_void;

use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
pub use windows::Devices::Radios::RadioKind;
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioState};
use windows::Win32::Devices::Bluetooth::{
    BluetoothFindFirstRadio, BluetoothFindRadioClose, BLUETOOTH_FIND_RADIO_PARAMS,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::*;

// ---------------------------------------------------------------- Fenster

pub struct Area {
    pub work: RECT,
    pub monitor: RECT,
}

pub fn area_at(x: i32, y: i32) -> Area {
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        Area { work: mi.rcWork, monitor: mi.rcMonitor }
    }
}

pub fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

/// Rechnet die Lage des Flyouts aus: an der Taskleisten-Kante, rechts bündig wie die Windows-Flyouts.
pub fn flyout_rect(area: &Area, w: i32, h: i32, margin: i32) -> (i32, i32) {
    let (wk, mn) = (&area.work, &area.monitor);
    let x_right = wk.right - w - margin;
    if wk.top > mn.top {
        (x_right, wk.top + margin) // Taskleiste oben
    } else if wk.left > mn.left {
        (wk.left + margin, wk.bottom - h - margin) // links
    } else {
        (x_right, wk.bottom - h - margin) // unten oder rechts
    }
}

pub fn place(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
    }
}

/// Kein Eintrag in Alt+Tab, runde Ecken und Acrylic-Hintergrund wie bei den Flyouts von Windows 11.
/// Gibt zurück, ob Windows den Acrylic-Hintergrund angenommen hat.
pub fn style_flyout(hwnd: HWND, dark: bool) -> bool {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let ex = (ex | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const c_void,
            std::mem::size_of_val(&pref) as u32,
        );
        set_dark(hwnd, dark);
        // Rahmen über die ganze Fläche ziehen, sonst zeichnet Windows das Acrylic nur in den (hier fehlenden) Rahmen.
        let m = Margins { left: -1, right: -1, top: -1, bottom: -1 };
        DwmExtendFrameIntoClientArea(hwnd.0, &m);
        let backdrop = DWMSBT_TRANSIENTWINDOW;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as *const c_void,
            std::mem::size_of_val(&backdrop) as u32,
        )
        .is_ok()
    }
}

#[repr(C)]
struct Margins {
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    // Eigene Deklaration, damit nicht das ganze Win32_UI_Controls-Modul (MARGINS) gebaut werden muss.
    fn DwmExtendFrameIntoClientArea(hwnd: *mut c_void, margins: *const Margins) -> i32;
}

/// Dunkle oder helle Tönung für Acrylic und Rahmen.
pub fn set_dark(hwnd: HWND, dark: bool) {
    unsafe {
        let v: i32 = dark as i32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &v as *const _ as *const c_void,
            4,
        );
    }
}

/// Akzentfarben aus der Windows-Palette (Einstellungen > Personalisierung > Farben).
/// Reihenfolge in `AccentPalette`: Hell 3, Hell 2, Hell 1, Akzent, Dunkel 1, Dunkel 2, Dunkel 3.
pub fn accent_palette() -> Option<[[u8; 3]; 7]> {
    unsafe {
        let p = HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent");
        let v = HSTRING::from("AccentPalette");
        let mut data = [0u8; 32];
        let mut size = 32u32;
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(p.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(data.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        );
        if r != ERROR_SUCCESS || size < 28 {
            return None;
        }
        let mut out = [[0u8; 3]; 7];
        for (i, c) in out.iter_mut().enumerate() {
            *c = [data[i * 4], data[i * 4 + 1], data[i * 4 + 2]];
        }
        Some(out)
    }
}

// ---------------------------------------------------------------- Registry (HKCU)

fn hkcu_dword(path: &str, value: &str) -> Option<u32> {
    unsafe {
        let mut data = 0u32;
        let mut size = 4u32;
        let p = HSTRING::from(path);
        let v = HSTRING::from(value);
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(p.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut c_void),
            Some(&mut size),
        );
        (r == ERROR_SUCCESS).then_some(data)
    }
}

pub fn taskbar_light() -> bool {
    hkcu_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "SystemUsesLightTheme")
        == Some(1)
}

/// Einstellungen > Personalisierung > Farben > Transparenzeffekte
pub fn transparency_enabled() -> bool {
    hkcu_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "EnableTransparency") != Some(0)
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "Alldock";

pub fn autostart_enabled() -> bool {
    unsafe {
        let p = HSTRING::from(RUN_KEY);
        let v = HSTRING::from(RUN_NAME);
        let mut size = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_SZ, None, None, Some(&mut size))
            == ERROR_SUCCESS
    }
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    unsafe {
        let p = HSTRING::from(RUN_KEY);
        let v = HSTRING::from(RUN_NAME);
        if on {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let cmd = format!("\"{}\" --autostart\0", exe.display());
            let wide: Vec<u16> = cmd.encode_utf16().collect();
            let r = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(p.as_ptr()),
                PCWSTR(v.as_ptr()),
                REG_SZ.0,
                Some(wide.as_ptr() as *const c_void),
                (wide.len() * 2) as u32,
            );
            if r != ERROR_SUCCESS {
                return Err(format!("Registry: {}", r.0));
            }
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), PCWSTR(v.as_ptr()));
        }
    }
    Ok(())
}

/// Holt das Symbol aus dem Überlauf direkt in die Taskleiste (Windows 11 merkt sich das je Programm).
pub fn promote_tray_icon() {
    let exe = match std::env::current_exe() {
        Ok(p) => p.display().to_string().to_lowercase(),
        Err(_) => return,
    };
    unsafe {
        let base = HSTRING::from(r"Control Panel\NotifyIconSettings");
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(base.as_ptr()), Some(0), KEY_READ | KEY_WRITE, &mut key)
            != ERROR_SUCCESS
        {
            return;
        }
        let mut i = 0u32;
        loop {
            let mut name = [0u16; 64];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(key, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None)
                != ERROR_SUCCESS
            {
                break;
            }
            i += 1;
            let sub = String::from_utf16_lossy(&name[..len as usize]);
            let subh = HSTRING::from(sub.as_str());
            let val = HSTRING::from("ExecutablePath");
            let mut buf = [0u16; 520];
            let mut size = (buf.len() * 2) as u32;
            if RegGetValueW(
                key,
                PCWSTR(subh.as_ptr()),
                PCWSTR(val.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut c_void),
                Some(&mut size),
            ) != ERROR_SUCCESS
            {
                continue;
            }
            let path = String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]).to_lowercase();
            if path == exe {
                let promoted = HSTRING::from("IsPromoted");
                let mut cur = 0u32;
                let mut csize = 4u32;
                let has = RegGetValueW(
                    key,
                    PCWSTR(subh.as_ptr()),
                    PCWSTR(promoted.as_ptr()),
                    RRF_RT_REG_DWORD,
                    None,
                    Some(&mut cur as *mut u32 as *mut c_void),
                    Some(&mut csize),
                ) == ERROR_SUCCESS;
                // Nur beim ersten Mal setzen; wer es selbst verschoben hat, behält seine Wahl.
                if !has {
                    let one = 1u32;
                    let _ = RegSetKeyValueW(
                        key,
                        PCWSTR(subh.as_ptr()),
                        PCWSTR(promoted.as_ptr()),
                        REG_DWORD.0,
                        Some(&one as *const u32 as *const c_void),
                        4,
                    );
                }
            }
        }
        let _ = RegCloseKey(key);
    }
}

// ---------------------------------------------------------------- Shell

pub fn shell_open(target: &str) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    let t = HSTRING::from(target);
    let op = HSTRING::from("open");
    unsafe {
        ShellExecuteW(None, PCWSTR(op.as_ptr()), PCWSTR(t.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

// ---------------------------------------------------------------- Funkmodul

fn radio(kind: RadioKind) -> Option<Radio> {
    let radios = Radio::GetRadiosAsync().ok()?.join().ok()?;
    radios.into_iter().find(|r| r.Kind().map(|k| k == kind).unwrap_or(false))
}

pub fn bt_radio() -> Option<Radio> {
    radio(RadioKind::Bluetooth)
}

pub fn radio_on(r: &Radio) -> bool {
    r.State().map(|s| s == RadioState::On).unwrap_or(false)
}

pub fn set_radio(kind: RadioKind, on: bool) -> Result<(), String> {
    let _ = Radio::RequestAccessAsync().and_then(|op| op.join());
    let r = radio(kind).ok_or("Kein Funkadapter")?;
    let st = r
        .SetStateAsync(if on { RadioState::On } else { RadioState::Off })
        .and_then(|op| op.join())
        .map_err(|e| e.message().to_string())?;
    if st == RadioAccessStatus::Allowed {
        Ok(())
    } else {
        Err("Windows erlaubt das Umschalten gerade nicht".into())
    }
}

// ---------------------------------------------------------------- Klassisch trennen

const IOCTL_BTH_DISCONNECT_DEVICE: u32 = 0x0041_000c;

pub fn disconnect_classic(addr: u64) -> Result<(), String> {
    unsafe {
        let params = BLUETOOTH_FIND_RADIO_PARAMS { dwSize: std::mem::size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32 };
        let mut radio = HANDLE::default();
        let find = BluetoothFindFirstRadio(&params, &mut radio).map_err(|e| e.message().to_string())?;
        let mut ret = 0u32;
        let r = DeviceIoControl(
            radio,
            IOCTL_BTH_DISCONNECT_DEVICE,
            Some(&addr as *const u64 as *const c_void),
            8,
            None,
            0,
            Some(&mut ret),
            None,
        );
        let _ = CloseHandle(radio);
        let _ = BluetoothFindRadioClose(find);
        r.map_err(|e| e.message().to_string())
    }
}

// ---------------------------------------------------------------- Verknüpfung und Benachrichtigung

pub const AUMID: &str = "Alldock.App";

pub fn set_app_id() {
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    let id = HSTRING::from(AUMID);
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(PCWSTR(id.as_ptr()));
    }
}

/// Startmenü-Verknüpfung mit App-ID; ohne sie zeigt Windows keine Benachrichtigungen an.
pub fn ensure_start_menu_shortcut() -> Result<(), String> {
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    let appdata = std::env::var("APPDATA").map_err(|e| e.to_string())?;
    let lnk = format!(r"{appdata}\Microsoft\Windows\Start Menu\Programs\Alldock.lnk");
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    crate::audio::com_init();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.message().to_string())?;
        let exe_h = HSTRING::from(exe.as_os_str());
        link.SetPath(PCWSTR(exe_h.as_ptr())).map_err(|e| e.message().to_string())?;
        let desc = HSTRING::from("WLAN, Bluetooth, Musik, Ton und Helligkeit in der Taskleiste");
        let _ = link.SetDescription(PCWSTR(desc.as_ptr()));
        let store: IPropertyStore = link.cast().map_err(|e| e.message().to_string())?;
        let pv = PROPVARIANT::from(AUMID);
        store.SetValue(&PKEY_AppUserModel_ID, &pv).map_err(|e| e.message().to_string())?;
        store.Commit().map_err(|e| e.message().to_string())?;
        let file: IPersistFile = link.cast().map_err(|e| e.message().to_string())?;
        let lnk_h = HSTRING::from(lnk.as_str());
        file.Save(PCWSTR(lnk_h.as_ptr()), true).map_err(|e| e.message().to_string())?;
    }
    Ok(())
}

pub fn toast(title: &str, body: &str) -> Result<(), String> {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let xml = format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        esc(title),
        esc(body)
    );
    let run = || -> windows::core::Result<()> {
        let doc = XmlDocument::new()?;
        doc.LoadXml(&HSTRING::from(xml))?;
        let n = ToastNotification::CreateToastNotification(&doc)?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?.Show(&n)
    };
    run().map_err(|e| e.message().to_string())
}
