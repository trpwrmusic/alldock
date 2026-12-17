//! Bluetooth-Audio über den Windows-Audiostapel.
//!
//! Jedes Bluetooth-Audiogerät hat KS-Filter (A2DP für Musik, HFP für Telefonie). Über die
//! Eigenschaft KSPROPSETID_BtAudio lässt sich das Gerät verbinden oder trennen, genau wie
//! „Verbinden“ in den Soundeinstellungen. Die Standardausgabe wird über IPolicyConfig gesetzt.

use std::collections::HashMap;
use std::ffi::c_void;

use windows::core::{interface, Interface, GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, PCWSTR};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{IKsControl, KSIDENTIFIER, KSPROPERTY_TYPE_GET};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const KSPROPSETID_BT_AUDIO: GUID = GUID::from_u128(0x7fa06c40_b8f6_4c7e_8556_e8c33a12e54d);
const ONESHOT_RECONNECT: u32 = 0;
const ONESHOT_DISCONNECT: u32 = 1;
const A2DP_SINK: &str = "0000110b";

#[derive(Default, Debug, Clone)]
pub struct AudioDevice {
    /// Geräte-IDs der KS-Filter (Gegenstück der Audio-Endpunkte).
    pub filters: Vec<String>,
    /// Wiedergabe-Endpunkte, A2DP zuerst.
    pub outputs: Vec<String>,
}

#[derive(Default, Debug, Clone)]
pub struct AudioScan {
    pub devices: HashMap<String, AudioDevice>,
    pub default_output: Option<String>,
}

pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    com_init();
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

unsafe fn take_pwstr(p: windows::core::PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const c_void));
    s
}

/// Ordnet Audio-Endpunkte den Bluetooth-Adressen zu.
pub fn scan(keys: &[String]) -> AudioScan {
    let mut out = AudioScan::default();
    let Ok(en) = enumerator() else { return out };
    unsafe {
        if let Ok(dev) = en.GetDefaultAudioEndpoint(eRender, eMultimedia) {
            if let Ok(id) = dev.GetId() {
                out.default_output = Some(take_pwstr(id));
            }
        }
        let Ok(col) = en.EnumAudioEndpoints(eAll, DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0)) else {
            return out;
        };
        let n = col.GetCount().unwrap_or(0);
        for i in 0..n {
            let Ok(dev) = col.Item(i) else { continue };
            let Ok(topo) = dev.Activate::<IDeviceTopology>(CLSCTX_ALL, None) else { continue };
            let Ok(conn) = topo.GetConnector(0) else { continue };
            let Ok(other) = conn.GetDeviceIdConnectedTo() else { continue };
            let filter = take_pwstr(other);
            let low = filter.to_lowercase();
            if !low.contains("bth") {
                continue;
            }
            let Some(key) = keys.iter().find(|k| low.contains(k.as_str())) else { continue };
            let entry = out.devices.entry(key.clone()).or_default();
            if !entry.filters.contains(&filter) {
                entry.filters.push(filter.clone());
            }
            let is_render = dev
                .cast::<IMMEndpoint>()
                .and_then(|e| e.GetDataFlow())
                .map(|f| f == eRender)
                .unwrap_or(false);
            if is_render {
                if let Ok(id) = dev.GetId() {
                    let id = take_pwstr(id);
                    if low.contains(A2DP_SINK) {
                        entry.outputs.insert(0, id);
                    } else {
                        entry.outputs.push(id);
                    }
                }
            }
        }
    }
    out
}

fn oneshot(filter: &str, id: u32) -> windows::core::Result<()> {
    let en = enumerator()?;
    unsafe {
        let dev = en.GetDevice(&HSTRING::from(filter))?;
        let ks: IKsControl = dev.Activate(CLSCTX_ALL, None)?;
        let mut prop = KSIDENTIFIER::default();
        prop.Anonymous.Anonymous.Set = KSPROPSETID_BT_AUDIO;
        prop.Anonymous.Anonymous.Id = id;
        prop.Anonymous.Anonymous.Flags = KSPROPERTY_TYPE_GET;
        let mut ret = 0u32;
        ks.KsProperty(
            &prop,
            std::mem::size_of::<KSIDENTIFIER>() as u32,
            std::ptr::null_mut(),
            0,
            &mut ret,
        )
    }
}

/// Verbindet (oder trennt) alle Audio-Profile eines Geräts. Erfolg, wenn eines klappt.
pub fn set_connected(dev: &AudioDevice, connect: bool) -> Result<(), String> {
    let id = if connect { ONESHOT_RECONNECT } else { ONESHOT_DISCONNECT };
    let mut last_err = None;
    let mut ok = false;
    for f in &dev.filters {
        match oneshot(f, id) {
            Ok(()) => ok = true,
            Err(e) => last_err = Some(e),
        }
    }
    if ok {
        Ok(())
    } else {
        Err(last_err.map(|e| e.message().to_string()).unwrap_or_else(|| "Kein Audiotreiber".into()))
    }
}

// ---------------------------------------------------------------- Standardausgabe

// IPolicyConfig ist nicht dokumentiert, aber seit Windows 7 unverändert (EarTrumpet, SoundSwitch).
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn get_mix_format(&self) -> HRESULT;
    fn get_device_format(&self) -> HRESULT;
    fn reset_device_format(&self) -> HRESULT;
    fn set_device_format(&self) -> HRESULT;
    fn get_processing_period(&self) -> HRESULT;
    fn set_processing_period(&self) -> HRESULT;
    fn get_share_mode(&self) -> HRESULT;
    fn set_share_mode(&self) -> HRESULT;
    fn get_property_value(&self) -> HRESULT;
    fn set_property_value(&self) -> HRESULT;
    fn set_default_endpoint(&self, device_id: PCWSTR, role: ERole) -> HRESULT;
    fn set_endpoint_visibility(&self) -> HRESULT;
}

const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

pub fn set_default_output(endpoint: &str) -> Result<(), String> {
    com_init();
    unsafe {
        let pc: IPolicyConfig = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)
            .map_err(|e| e.message().to_string())?;
        let id = HSTRING::from(endpoint);
        for role in [eConsole, eMultimedia, eCommunications] {
            pc.set_default_endpoint(PCWSTR(id.as_ptr()), role)
                .ok()
                .map_err(|e| e.message().to_string())?;
        }
    }
    Ok(())
}
