//! Lautstärke, Ausgabe- und Eingabegeräte, Mikrofon und Lautstärke je App (Windows Core Audio).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;

use serde::Serialize;
use windows::core::{Interface, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_DeviceInterface_FriendlyName, PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName,
};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::audio::com_init;

#[derive(Serialize, Clone, PartialEq, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    pub id: String,
    pub name: String,
    pub sub: String,
    /// Symbol in der Oberfläche: headphones, headset, speaker, tv, mic
    pub kind: &'static str,
    pub current: bool,
}

#[derive(Serialize, Clone, PartialEq, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Sound {
    /// 0…100, `None` ohne Ausgabegerät.
    pub volume: Option<u8>,
    pub muted: bool,
    /// `None` ohne Mikrofon.
    pub mic_muted: Option<bool>,
    pub outputs: Vec<Endpoint>,
    pub inputs: Vec<Endpoint>,
}

#[derive(Serialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AppVolume {
    /// Programmpfad oder „system“; alle Tonsitzungen eines Programms gehören zusammen.
    pub key: String,
    pub name: String,
    pub icon: Option<String>,
    pub volume: u8,
    pub muted: bool,
    /// Gibt gerade Ton aus.
    pub active: bool,
}

type R<T> = windows::core::Result<T>;

fn msg(e: windows::core::Error) -> String {
    e.message().to_string()
}

fn enumerator() -> R<IMMDeviceEnumerator> {
    com_init();
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

unsafe fn take(p: PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const c_void));
    s
}

/// PKEY_AudioEndpoint_FormFactor
const FORM_FACTOR: windows::Win32::Foundation::PROPERTYKEY = windows::Win32::Foundation::PROPERTYKEY {
    fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e),
    pid: 0,
};

fn endpoints(en: &IMMDeviceEnumerator, flow: EDataFlow) -> Vec<Endpoint> {
    let run = || -> R<Vec<Endpoint>> {
        unsafe {
            let current =
                en.GetDefaultAudioEndpoint(flow, eMultimedia).and_then(|d| d.GetId()).map(|p| take(p)).unwrap_or_default();
            let col = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
            let mut out = Vec::new();
            for i in 0..col.GetCount()? {
                let dev = col.Item(i)?;
                let id = take(dev.GetId()?);
                let store = dev.OpenPropertyStore(STGM_READ)?;
                let text = |k| store.GetValue(k).map(|v| v.to_string()).unwrap_or_default();
                let (desc, iface) = (text(&PKEY_Device_DeviceDesc), text(&PKEY_DeviceInterface_FriendlyName));
                let form = store.GetValue(&FORM_FACTOR).ok().and_then(|v| u32::try_from(&v).ok()).unwrap_or(10);
                let kind = match (flow == eCapture, form) {
                    (true, _) => "mic",
                    (_, 3) => "headphones",
                    (_, 5) => "headset",
                    (_, 9) => "tv",
                    _ => "speaker",
                };
                // „Kopfhörer (AirPods Pro)“: da zählt das Gerät. „Lautsprecher (Realtek Audio)“: da die Art.
                let device_first = matches!(form, 3 | 5 | 9) || flow == eCapture;
                let (mut name, sub) = if device_first { (iface, desc) } else { (desc, iface) };
                if name.is_empty() {
                    name = text(&PKEY_Device_FriendlyName);
                }
                out.push(Endpoint { current: id == current, id, name, sub, kind });
            }
            out.sort_by_key(|e| e.name.to_lowercase());
            Ok(out)
        }
    };
    run().unwrap_or_default()
}

fn endpoint_volume(flow: EDataFlow) -> R<IAudioEndpointVolume> {
    unsafe { enumerator()?.GetDefaultAudioEndpoint(flow, eMultimedia)?.Activate(CLSCTX_ALL, None) }
}

fn percent(v: f32) -> u8 {
    (v * 100.0).round().clamp(0.0, 100.0) as u8
}

pub fn read() -> Sound {
    let Ok(en) = enumerator() else { return Sound::default() };
    let mut s = Sound { outputs: endpoints(&en, eRender), inputs: endpoints(&en, eCapture), ..Default::default() };
    unsafe {
        if let Ok(v) = endpoint_volume(eRender) {
            s.volume = v.GetMasterVolumeLevelScalar().ok().map(percent);
            s.muted = v.GetMute().map(|m| m.as_bool()).unwrap_or(false);
        }
        if let Ok(v) = endpoint_volume(eCapture) {
            s.mic_muted = v.GetMute().ok().map(|m| m.as_bool());
        }
    }
    s
}

/// Setzt die Lautstärke; wie bei den Lautstärketasten hebt das die Stummschaltung auf.
pub fn set_volume(value: u8) -> Result<(), String> {
    let run = || -> R<()> {
        let v = endpoint_volume(eRender)?;
        unsafe {
            v.SetMasterVolumeLevelScalar(value.min(100) as f32 / 100.0, std::ptr::null())?;
            if value > 0 && v.GetMute()?.as_bool() {
                v.SetMute(false, std::ptr::null())?;
            }
        }
        Ok(())
    };
    run().map_err(msg)
}

pub fn set_mute(on: bool) -> Result<(), String> {
    endpoint_volume(eRender).and_then(|v| unsafe { v.SetMute(on, std::ptr::null()) }).map_err(msg)
}

/// Schaltet alle aktiven Mikrofone, nicht nur das Standardgerät: Programme wählen oft ein eigenes.
pub fn set_mic_mute(on: bool) -> Result<(), String> {
    let run = || -> R<()> {
        unsafe {
            let col = enumerator()?.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
            for i in 0..col.GetCount()? {
                let v: IAudioEndpointVolume = col.Item(i)?.Activate(CLSCTX_ALL, None)?;
                v.SetMute(on, std::ptr::null())?;
            }
        }
        Ok(())
    };
    run().map_err(msg)
}

// ---------------------------------------------------------------- Lautstärke je App

struct Session {
    key: String,
    volume: ISimpleAudioVolume,
    active: bool,
}

fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn sessions() -> R<Vec<Session>> {
    unsafe {
        let dev = enumerator()?.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
        let list = mgr.GetSessionEnumerator()?;
        let mut out = Vec::new();
        for i in 0..list.GetCount()? {
            let Ok(c) = list.GetSession(i).and_then(|s| s.cast::<IAudioSessionControl2>()) else { continue };
            let state = c.GetState().unwrap_or(AudioSessionStateExpired);
            if state == AudioSessionStateExpired {
                continue;
            }
            // S_OK heißt ja, S_FALSE nein.
            let system = c.IsSystemSoundsSession().0 == 0;
            let key = if system {
                "system".to_string()
            } else {
                match c.GetProcessId().ok().and_then(process_path) {
                    Some(p) => p,
                    None => continue,
                }
            };
            let Ok(volume) = c.cast::<ISimpleAudioVolume>() else { continue };
            out.push(Session { key, volume, active: state == AudioSessionStateActive });
        }
        Ok(out)
    }
}

pub fn apps() -> Vec<AppVolume> {
    let mut out: Vec<AppVolume> = Vec::new();
    for s in sessions().unwrap_or_default() {
        let (volume, muted) = unsafe {
            (
                s.volume.GetMasterVolume().map(percent).unwrap_or(100),
                s.volume.GetMute().map(|m| m.as_bool()).unwrap_or(false),
            )
        };
        if let Some(a) = out.iter_mut().find(|a| a.key == s.key) {
            // Mehrere Sitzungen eines Programms: die klingende gibt den Wert vor.
            if s.active && !a.active {
                (a.volume, a.muted, a.active) = (volume, muted, true);
            }
            continue;
        }
        let (name, icon) = if s.key == "system" { ("Systemtöne".into(), None) } else { describe(&s.key) };
        out.push(AppVolume { key: s.key, name, icon, volume, muted, active: s.active });
    }
    // Systemtöne ans Ende, sonst nach Name, damit nichts springt.
    out.sort_by_key(|a| (a.key == "system", a.name.to_lowercase()));
    out
}

pub fn set_app(key: &str, volume: Option<u8>, muted: Option<bool>) -> Result<(), String> {
    for s in sessions().map_err(msg)?.iter().filter(|s| s.key == key) {
        unsafe {
            if let Some(v) = volume {
                s.volume.SetMasterVolume(v.min(100) as f32 / 100.0, std::ptr::null()).map_err(msg)?;
            }
            if let Some(m) = muted {
                s.volume.SetMute(m, std::ptr::null()).map_err(msg)?;
            }
        }
    }
    Ok(())
}

/// Name und Symbol eines Programms; beides ändert sich nicht, also nur einmal lesen.
fn describe(path: &str) -> (String, Option<String>) {
    static CACHE: Mutex<Option<HashMap<String, (String, Option<String>)>>> = Mutex::new(None);
    let mut slot = CACHE.lock().unwrap();
    let cache = slot.get_or_insert_with(HashMap::new);
    if let Some(v) = cache.get(path) {
        return v.clone();
    }
    let stem = std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let name = file_description(path).filter(|s| !s.trim().is_empty()).unwrap_or(stem);
    let v = (name, exe_icon(path));
    cache.insert(path.to_string(), v.clone());
    v
}

fn file_description(path: &str) -> Option<String> {
    let p = HSTRING::from(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(p.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(p.as_ptr()), None, size, data.as_mut_ptr() as *mut c_void).ok()?;
        let query = |q: &str| -> Option<(*mut c_void, u32)> {
            let q = HSTRING::from(q);
            let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
            (VerQueryValueW(data.as_ptr() as *const c_void, PCWSTR(q.as_ptr()), &mut ptr, &mut len).as_bool() && len > 0)
                .then_some((ptr, len))
        };
        let (lang, _) = query(r"\VarFileInfo\Translation")?;
        let (l, c) = (*(lang as *const u16), *(lang as *const u16).add(1));
        let (s, len) = query(&format!(r"\StringFileInfo\{l:04x}{c:04x}\FileDescription"))?;
        let text = std::slice::from_raw_parts(s as *const u16, len as usize);
        // Manche Programme geben eine zu große Länge an; es zählt nur der Text bis zur Null.
        let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
        Some(String::from_utf16_lossy(&text[..end]).trim().to_string())
    }
}

/// Programmsymbol als data-URL (PNG).
fn exe_icon(path: &str) -> Option<String> {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};
    let p = HSTRING::from(path);
    unsafe {
        let mut info = SHFILEINFOW::default();
        SHGetFileInfoW(
            PCWSTR(p.as_ptr()),
            Default::default(),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if info.hIcon.is_invalid() {
            return None;
        }
        let mut ii = ICONINFO::default();
        let got = GetIconInfo(info.hIcon, &mut ii);
        let _ = DestroyIcon(info.hIcon);
        got.ok()?;
        let mut bm = BITMAP::default();
        GetObjectW(ii.hbmColor.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void));
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        let mut px = vec![0u8; (w.max(0) * h.max(0) * 4) as usize];
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let dc = GetDC(None);
        let lines = GetDIBits(dc, ii.hbmColor, 0, h as u32, Some(px.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        let _ = DeleteObject(ii.hbmColor.into());
        let _ = DeleteObject(ii.hbmMask.into());
        if lines == 0 || px.is_empty() {
            return None;
        }
        // BGRA nach vormultipliziertem RGBA; sehr alte Symbole haben gar keinen Alphakanal.
        let opaque = px.chunks_exact(4).all(|c| c[3] == 0);
        for c in px.chunks_exact_mut(4) {
            c.swap(0, 2);
            if opaque {
                c[3] = 255;
            }
            let a = c[3] as u32;
            for v in &mut c[..3] {
                *v = (*v as u32 * a / 255) as u8;
            }
        }
        let mut pm = tiny_skia::Pixmap::new(w as u32, h as u32)?;
        pm.data_mut().copy_from_slice(&px);
        Some(crate::data_url("image/png", &pm.encode_png().ok()?))
    }
}
