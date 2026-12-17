//! Helligkeit, Akku und die kleinen Schalter: Nachtlicht, Dunkelmodus, Wach bleiben, Sperren.

use std::ffi::c_void;
use std::sync::Mutex;

use serde::Serialize;
use windows::core::{BSTR, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Power::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Threading::{REASON_CONTEXT, REASON_CONTEXT_0, POWER_REQUEST_CONTEXT_SIMPLE_STRING};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Wmi::*;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE};

fn msg(e: windows::core::Error) -> String {
    e.message().to_string()
}

// ---------------------------------------------------------------- Helligkeit (WMI, wie der Regler von Windows)

struct Wmi(IWbemServices);
// Die Verbindung entsteht und lebt im freien Threading-Modell (COINIT_MULTITHREADED).
unsafe impl Send for Wmi {}

static WMI: Mutex<Option<Wmi>> = Mutex::new(None);

fn with_wmi<T>(f: impl FnOnce(&IWbemServices) -> windows::core::Result<T>) -> Result<T, String> {
    crate::audio::com_init();
    let mut slot = WMI.lock().unwrap();
    let r = (|| unsafe {
        if slot.is_none() {
            let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
            let e = BSTR::new();
            let s = loc.ConnectServer(&BSTR::from(r"ROOT\WMI"), &e, &e, &e, 0, &e, None)?;
            CoSetProxyBlanket(
                &s,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                None,
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )?;
            *slot = Some(Wmi(s));
        }
        f(&slot.as_ref().unwrap().0)
    })();
    if r.is_err() {
        // Beim nächsten Mal neu verbinden (der WMI-Dienst startet gelegentlich neu).
        *slot = None;
    }
    r.map_err(msg)
}

/// Erstes Objekt einer Klasse, `None` ohne steuerbaren Bildschirm.
unsafe fn first(s: &IWbemServices, query: &str) -> windows::core::Result<Option<IWbemClassObject>> {
    let en = s.ExecQuery(
        &BSTR::from("WQL"),
        &BSTR::from(query),
        WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
        None,
    )?;
    let mut row = [None];
    let mut n = 0u32;
    en.Next(2000, &mut row, &mut n).ok()?;
    Ok(row[0].take())
}

unsafe fn get(o: &IWbemClassObject, name: &str) -> windows::core::Result<VARIANT> {
    let mut v = VARIANT::default();
    o.Get(&HSTRING::from(name), 0, &mut v, None, None)?;
    Ok(v)
}

pub fn brightness() -> Option<u8> {
    with_wmi(|s| unsafe {
        match first(s, "SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active=TRUE")? {
            Some(o) => Ok(u16::try_from(&get(&o, "CurrentBrightness")?).ok().map(|v| v.min(100) as u8)),
            None => Ok(None),
        }
    })
    .ok()
    .flatten()
}

pub fn set_brightness(value: u8) -> Result<(), String> {
    with_wmi(|s| unsafe {
        let Some(o) = first(s, "SELECT * FROM WmiMonitorBrightnessMethods WHERE Active=TRUE")? else {
            return Err(windows::core::Error::new(windows::core::HRESULT(-1), "Kein steuerbarer Bildschirm"));
        };
        let path = BSTR::try_from(&get(&o, "__PATH")?)?;
        let mut class = None;
        s.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None)?;
        let mut sig = None;
        class.unwrap().GetMethod(&HSTRING::from("WmiSetBrightness"), 0, &mut sig, std::ptr::null_mut())?;
        let args = sig.unwrap().SpawnInstance(0)?;
        // uint32 reist in WMI als I4, uint8 als UI1.
        args.Put(&HSTRING::from("Timeout"), 0, &VARIANT::from(0i32), 0)?;
        args.Put(&HSTRING::from("Brightness"), 0, &VARIANT::from(value.min(100)), 0)?;
        s.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), Default::default(), None, &args, None, None)
    })
}

// ---------------------------------------------------------------- Akku

#[derive(Serialize, Clone, PartialEq, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
    pub plugged: bool,
    /// Restlaufzeit in Minuten, sobald Windows sie abschätzen kann.
    pub minutes: Option<u32>,
}

pub fn battery() -> Option<Battery> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    if s.BatteryFlag & 128 != 0 || s.BatteryLifePercent > 100 {
        return None;
    }
    Some(Battery {
        percent: s.BatteryLifePercent,
        charging: s.BatteryFlag & 8 != 0,
        plugged: s.ACLineStatus == 1,
        minutes: (s.BatteryLifeTime != u32::MAX && s.ACLineStatus == 0).then_some(s.BatteryLifeTime / 60),
    })
}

// ---------------------------------------------------------------- Registry

fn reg_bytes(path: &str, value: &str) -> Option<Vec<u8>> {
    let (p, v) = (HSTRING::from(path), HSTRING::from(value));
    let mut buf = vec![0u8; 1024];
    let mut size = buf.len() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(p.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_ANY,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        )
    };
    buf.truncate(size as usize);
    (r == ERROR_SUCCESS).then_some(buf)
}

fn reg_set(path: &str, value: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> Result<(), String> {
    let (p, v) = (HSTRING::from(path), HSTRING::from(value));
    let r = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(p.as_ptr()),
            PCWSTR(v.as_ptr()),
            kind.0,
            Some(data.as_ptr() as *const c_void),
            data.len() as u32,
        )
    };
    if r == ERROR_SUCCESS { Ok(()) } else { Err(format!("Registry: {}", r.0)) }
}

// ---------------------------------------------------------------- Nachtlicht

// Dafür gibt es keine Schnittstelle; Windows legt den Zustand als kleinen Datensatz in der Registry ab
// und übernimmt Änderungen sofort. Passt der Aufbau nicht, bleibt der Schalter ausgeblendet.
const NIGHT: &str = r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.bluelightreduction.bluelightreductionstate\windows.data.bluelightreduction.bluelightreductionstate";

fn night_state(d: &[u8]) -> Option<bool> {
    match (d.len(), d.get(18)?) {
        (43, 0x15) => Some(true),
        (41, 0x13) => Some(false),
        _ => None,
    }
}

fn night_switch(d: &[u8], on: bool) -> Option<Vec<u8>> {
    if night_state(d)? == on {
        return Some(d.to_vec());
    }
    let mut n = d.to_vec();
    if on {
        n[18] = 0x15;
        n.splice(23..23, [0x10, 0x00]);
    } else {
        n[18] = 0x13;
        n.drain(23..25);
    }
    // Zeitstempel (Varint) weiterzählen, sonst hält Windows den Datensatz für alt.
    for b in &mut n[10..15] {
        if *b != 0xff {
            *b += 1;
            break;
        }
    }
    Some(n)
}

pub fn night_light() -> Option<bool> {
    night_state(&reg_bytes(NIGHT, "Data")?)
}

pub fn set_night_light(on: bool) -> Result<(), String> {
    let new = reg_bytes(NIGHT, "Data").and_then(|d| night_switch(&d, on)).ok_or("Nachtlicht ist hier nicht verfügbar")?;
    reg_set(NIGHT, "Data", REG_BINARY, &new)
}

// ---------------------------------------------------------------- Dunkelmodus

const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

pub fn dark_mode() -> bool {
    reg_bytes(PERSONALIZE, "AppsUseLightTheme").and_then(|b| b.first().copied()) == Some(0)
}

pub fn set_dark_mode(on: bool) -> Result<(), String> {
    let v = (!on as u32).to_le_bytes();
    reg_set(PERSONALIZE, "AppsUseLightTheme", REG_DWORD, &v)?;
    reg_set(PERSONALIZE, "SystemUsesLightTheme", REG_DWORD, &v)?;
    // Der Rundruf wartet auf jedes Fenster und dauert schon mal zwei Sekunden, also nebenher.
    std::thread::spawn(|| {
        let area = HSTRING::from("ImmersiveColorSet");
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                WPARAM(0),
                LPARAM(area.as_ptr() as isize),
                SMTO_ABORTIFHUNG,
                200,
                None,
            );
        }
    });
    Ok(())
}

// ---------------------------------------------------------------- Wach bleiben

struct Request(HANDLE);
unsafe impl Send for Request {}
static AWAKE: Mutex<Option<Request>> = Mutex::new(None);

pub fn awake() -> bool {
    AWAKE.lock().unwrap().is_some()
}

/// Hält Bildschirm und Rechner an, bis es wieder ausgeschaltet oder Alldock beendet wird.
pub fn set_awake(on: bool) -> Result<(), String> {
    let mut slot = AWAKE.lock().unwrap();
    unsafe {
        if on && slot.is_none() {
            let mut why: Vec<u16> = "Alldock: Wach bleiben\0".encode_utf16().collect();
            let ctx = REASON_CONTEXT {
                Version: 0,
                Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(why.as_mut_ptr()) },
            };
            let h = PowerCreateRequest(&ctx).map_err(msg)?;
            PowerSetRequest(h, PowerRequestDisplayRequired).map_err(msg)?;
            PowerSetRequest(h, PowerRequestSystemRequired).map_err(msg)?;
            *slot = Some(Request(h));
        } else if !on {
            if let Some(Request(h)) = slot.take() {
                // Mit dem Handle enden auch die Anforderungen.
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
    }
    Ok(())
}

pub fn lock() {
    unsafe {
        let _ = windows::Win32::System::Shutdown::LockWorkStation();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn night_light_roundtrip() {
        let off: Vec<u8> = "43 42 01 00 0a 02 01 00 2a 06 91 8a f2 ce 06 2a 2b 0e 13 43 42 01 00 d0 0a 02 c6 14 b4 83 ea b6 98 ef 93 ee 01 00 00 00 00"
            .split(' ')
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect();
        assert_eq!(night_state(&off), Some(false));
        let on = night_switch(&off, true).unwrap();
        assert_eq!((on.len(), night_state(&on)), (43, Some(true)));
        assert_eq!(on[10], 0x92);
        let back = night_switch(&on, false).unwrap();
        assert_eq!(night_state(&back), Some(false));
        assert_eq!(back[18..], off[18..]);
        assert_eq!(night_state(&off[..40]), None);
    }
}
