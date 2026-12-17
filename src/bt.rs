//! Gekoppelte Bluetooth-Geräte: Liste, Typ, Akku, letzte Verbindung, Verbindungsstatus.
//!
//! Die Liste kommt aus dem PnP-Gerätebaum (cfgmgr32) und der Registry. Das löst keine
//! Gerätesuche über Funk aus, stört also laufende Audioverbindungen nicht. Den
//! Verbindungsstatus liefern WinRT-Objekte, die bei Änderungen sofort melden.

use std::collections::HashMap;
use std::ffi::c_void;

use serde::Serialize;
use windows::core::{GUID, HSTRING, PCWSTR};
use windows::Devices::Bluetooth::{
    BluetoothCacheMode, BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice,
};
use windows::Foundation::TypedEventHandler;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::Properties::DEVPROPTYPE;
use windows::Win32::Foundation::DEVPROPKEY;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_ANY};

const fn pkey(g: u128, pid: u32) -> DEVPROPKEY {
    DEVPROPKEY { fmtid: GUID::from_u128(g), pid }
}
const PK_FRIENDLY: DEVPROPKEY = pkey(0xa45c254e_df1c_4efd_8020_67d146a850e0, 14);
const PK_BT_ADDR: DEVPROPKEY = pkey(0x2bd67d8b_8beb_48d5_87e0_6cda3428040a, 1);
const PK_BT_COD_OLD: DEVPROPKEY = pkey(0x2bd67d8b_8beb_48d5_87e0_6cda3428040a, 4);
const PK_BT_COD: DEVPROPKEY = pkey(0x2bd67d8b_8beb_48d5_87e0_6cda3428040a, 10);
const PK_BATTERY: DEVPROPKEY = pkey(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5, 2);
const PK_CONNECTED: DEVPROPKEY = pkey(0x83da6326_97a6_4088_9453_a1923f573b29, 15);
const PK_AEP_ID: DEVPROPKEY = pkey(0x3b2ce006_5e61_4fde_bab8_9b8aac9b26df, 8);

const BTHPORT_DEVICES: &str = r"SYSTEM\CurrentControlSet\Services\BTHPORT\Parameters\Devices";

/// Ein gekoppeltes Gerät, so wie es die Oberfläche bekommt.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    /// Adresse klein ohne Doppelpunkte, dient als Schlüssel ("729fae923d5a").
    pub key: String,
    /// Adresse zum Anzeigen ("72:9F:AE:92:3D:5A").
    pub address: String,
    pub name: String,
    pub kind: &'static str,
    pub le: bool,
    pub connected: bool,
    pub battery: Option<u8>,
    /// Letzte Verbindung laut Windows, Unix-Millisekunden.
    pub last_connected: Option<i64>,
    /// Hat einen Bluetooth-Audiotreiber (Verbinden/Trennen über Audio möglich).
    pub audio: bool,
    /// Ist gerade die Standard-Audioausgabe.
    pub output: bool,
    /// Hat Apples Zubehördienst (AirPods, Beats): steuerbar über den AAP-Treiber.
    pub apple: bool,
    /// Modellkennung der Apple-Kopfhörer aus der Hardware-ID (`PID&2027`), passt zur BLE-Werbung.
    #[serde(skip)]
    pub apple_pid: Option<u16>,
    #[serde(skip)]
    pub aep_id: Option<String>,
    #[serde(skip)]
    pub cod: Option<u32>,
}

impl Device {
    pub fn addr_u64(&self) -> u64 {
        u64::from_str_radix(&self.key, 16).unwrap_or(0)
    }
}

// ---------------------------------------------------------------- cfgmgr32

fn list_ids(enumerator: &str) -> Vec<String> {
    unsafe {
        let filter = HSTRING::from(enumerator);
        let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
        let mut len = 0u32;
        if CM_Get_Device_ID_List_SizeW(&mut len, PCWSTR(filter.as_ptr()), flags) != CR_SUCCESS
            || len == 0
        {
            return vec![];
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_ID_ListW(PCWSTR(filter.as_ptr()), &mut buf, flags) != CR_SUCCESS {
            return vec![];
        }
        buf.split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect()
    }
}

struct Node(u32);

impl Node {
    fn open(id: &str) -> Option<Node> {
        let mut inst = 0u32;
        let w = HSTRING::from(id);
        let r = unsafe { CM_Locate_DevNodeW(&mut inst, PCWSTR(w.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) };
        (r == CR_SUCCESS).then_some(Node(inst))
    }

    fn raw(&self, key: &DEVPROPKEY) -> Option<Vec<u8>> {
        unsafe {
            let mut ty = DEVPROPTYPE(0);
            let mut size = 0u32;
            let r = CM_Get_DevNode_PropertyW(self.0, key, &mut ty, None, &mut size, 0);
            if r != CR_BUFFER_SMALL || size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            let r = CM_Get_DevNode_PropertyW(self.0, key, &mut ty, Some(buf.as_mut_ptr()), &mut size, 0);
            (r == CR_SUCCESS).then_some(buf)
        }
    }

    fn string(&self, key: &DEVPROPKEY) -> Option<String> {
        let b = self.raw(key)?;
        let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let s = String::from_utf16_lossy(&w).trim_end_matches('\0').trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    fn uint(&self, key: &DEVPROPKEY) -> Option<u32> {
        let b = self.raw(key)?;
        match b.len() {
            1 => Some(b[0] as u32),
            2 => Some(u16::from_le_bytes([b[0], b[1]]) as u32),
            4.. => Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            _ => None,
        }
    }

    fn flag(&self, key: &DEVPROPKEY) -> Option<bool> {
        self.raw(key)?.first().map(|&v| v != 0)
    }
}

// ---------------------------------------------------------------- Registry

fn reg_raw(subkey: &str, value: &str) -> Option<Vec<u8>> {
    unsafe {
        let sk = HSTRING::from(subkey);
        let v = HSTRING::from(value);
        let mut size = 0u32;
        let r = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(sk.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_ANY,
            None,
            None,
            Some(&mut size),
        );
        if r != ERROR_SUCCESS || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let r = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(sk.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_ANY,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        );
        (r == ERROR_SUCCESS).then(|| {
            buf.truncate(size as usize);
            buf
        })
    }
}

fn last_connected(key: &str) -> Option<i64> {
    let b = reg_raw(&format!("{BTHPORT_DEVICES}\\{key}"), "LastConnected")?;
    if b.len() < 8 {
        return None;
    }
    let ft = i64::from_le_bytes(b[..8].try_into().ok()?);
    if ft <= 116_444_736_000_000_000 {
        return None;
    }
    Some((ft - 116_444_736_000_000_000) / 10_000)
}

fn le_appearance(key: &str) -> Option<u16> {
    let b = reg_raw(&format!("{BTHPORT_DEVICES}\\{key}"), "LEAppearance")?;
    (b.len() >= 2).then(|| u16::from_le_bytes([b[0], b[1]]))
}

// ---------------------------------------------------------------- Typ

fn kind_from_cod(cod: u32) -> Option<&'static str> {
    let major = (cod >> 8) & 0x1f;
    let minor = (cod >> 2) & 0x3f;
    Some(match major {
        1 => "computer",
        2 => "phone",
        4 => match minor {
            1 | 2 | 4 => "headset",
            6 => "headphones",
            5 | 7 | 10 => "speaker",
            8 => "car",
            11..=16 => "tv",
            18 => "gamepad",
            _ => "speaker",
        },
        5 => {
            let kb = minor & 0x10 != 0;
            let pt = minor & 0x20 != 0;
            match minor & 0x0f {
                1 | 2 => "gamepad",
                _ if kb => "keyboard",
                _ if pt => "mouse",
                _ => return None,
            }
        }
        6 => "printer",
        7 => "watch",
        8 => "gamepad",
        _ => return None,
    })
}

fn kind_from_appearance(a: u16) -> Option<&'static str> {
    let cat = a >> 6;
    let sub = a & 0x3f;
    Some(match cat {
        1 => "phone",
        2 => "computer",
        3 => "watch",
        15 => match sub {
            1 => "keyboard",
            2 => "mouse",
            3 | 4 => "gamepad",
            _ => return None,
        },
        0x21 => "speaker",
        0x25 => match sub {
            1 => "earbuds",
            2 => "headset",
            3 => "headphones",
            _ => "headphones",
        },
        _ => return None,
    })
}

fn kind_from_name(name: &str) -> Option<&'static str> {
    let n = name.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| n.contains(x));
    Some(if has(&["airpods", "buds", "tozo", "earbud", "pods", "wf-"]) {
        "earbuds"
    } else if has(&["wh-", "headphone", "kopfh", "qc", "momentum"]) {
        "headphones"
    } else if has(&["headset", "evolve", "jabra"]) {
        "headset"
    } else if has(&["mouse", "maus", "m196", "mx master", "arc"]) {
        "mouse"
    } else if has(&["keyboard", "tastatur", " kb", "kb "]) {
        "keyboard"
    } else if has(&["controller", "gamepad", "xbox", "dualsense", "joy-con"]) {
        "gamepad"
    } else if has(&["jbl", "speaker", "boom", "soundlink", "flip", "charge"]) {
        "speaker"
    } else if has(&["galaxy", "iphone", "pixel", "s22", "s23", "s24", "s25"]) {
        "phone"
    } else if has(&["xgimi", "tv", "projector", "beamer"]) {
        "tv"
    } else {
        return None;
    })
}

fn classify(name: &str, cod: Option<u32>, appearance: Option<u16>) -> &'static str {
    // Der Name ist bei Ohrhörern und Kopfhörern oft genauer als die Geräteklasse.
    let by_name = kind_from_name(name);
    let by_class = cod.and_then(kind_from_cod).or_else(|| appearance.and_then(kind_from_appearance));
    match (by_class, by_name) {
        (Some("headphones" | "headset" | "speaker"), Some(n @ ("earbuds" | "headphones" | "headset" | "speaker"))) => n,
        (Some(c), _) => c,
        (None, Some(n)) => n,
        (None, None) => "other",
    }
}

fn pretty_address(key: &str) -> String {
    key.as_bytes()
        .chunks(2)
        .map(|c| String::from_utf8_lossy(c).to_uppercase())
        .collect::<Vec<_>>()
        .join(":")
}

// ---------------------------------------------------------------- Liste

/// Liest alle gekoppelten Geräte. Audio-Zuordnung und WinRT-Status kommen später dazu.
pub fn scan() -> Vec<Device> {
    let mut map: HashMap<String, Device> = HashMap::new();
    let mut extra_ids: Vec<String> = Vec::new();

    for (enumr, le) in [("BTHENUM", false), ("BTHLE", true)] {
        let prefix = format!("{enumr}\\DEV_");
        for id in list_ids(enumr) {
            if !id.to_uppercase().starts_with(&prefix) {
                extra_ids.push(id);
                continue;
            }
            let Some(node) = Node::open(&id) else { continue };
            let key = match node.string(&PK_BT_ADDR) {
                Some(a) => a.to_lowercase(),
                None => id[prefix.len()..].chars().take(12).collect::<String>().to_lowercase(),
            };
            if key.len() != 12 {
                continue;
            }
            let name = node.string(&PK_FRIENDLY).unwrap_or_else(|| pretty_address(&key));
            let cod = node.uint(&PK_BT_COD).or_else(|| node.uint(&PK_BT_COD_OLD)).filter(|&c| c != 0);
            let appearance = if le { le_appearance(&key) } else { None };
            let connected = node.flag(&PK_CONNECTED).unwrap_or(false);
            let battery = node.uint(&PK_BATTERY).filter(|&b| b <= 100).map(|b| b as u8);
            let aep_id = node.string(&PK_AEP_ID);

            match map.get_mut(&key) {
                // Dual-Mode-Gerät (klassisch und LE unter derselben Adresse): zusammenführen.
                Some(d) => {
                    d.connected |= connected;
                    d.battery = d.battery.or(battery);
                    if !le {
                        d.le = false;
                        d.aep_id = aep_id.or(d.aep_id.take());
                        d.cod = cod.or(d.cod);
                    }
                }
                None => {
                    map.insert(
                        key.clone(),
                        Device {
                            address: pretty_address(&key),
                            kind: classify(&name, cod, appearance),
                            name,
                            le,
                            connected,
                            battery,
                            last_connected: last_connected(&key),
                            audio: false,
                            output: false,
                            apple: false,
                            apple_pid: None,
                            aep_id,
                            cod,
                            key,
                        },
                    );
                }
            }
        }
    }

    // Apples Zubehördienst (AAP) erscheint als eigener BTHENUM-Knoten der AirPods.
    for id in &extra_ids {
        let up = id.to_uppercase();
        if up.contains("{4715650B-5E9D-4AC2-B898-A4FC0AA5DF78}") {
            let low = up.to_lowercase();
            if let Some(d) = map.values_mut().find(|d| low.contains(d.key.as_str())) {
                d.apple = true;
                d.apple_pid = up.split("PID&").nth(1).and_then(|s| u16::from_str_radix(s.get(..4)?, 16).ok());
            }
        }
    }

    // Akkustand hängt bei klassischen Geräten oft am Freisprech-Dienst, bei LE an Unterknoten.
    extra_ids.extend(list_ids("BTHLEDEVICE"));
    if map.values().any(|d| d.battery.is_none()) {
        for id in &extra_ids {
            let up = id.to_lowercase();
            let Some(key) = map.keys().find(|k| up.contains(k.as_str())).cloned() else { continue };
            if map[&key].battery.is_some() {
                continue;
            }
            if let Some(node) = Node::open(id) {
                if let Some(b) = node.uint(&PK_BATTERY).filter(|&b| b <= 100) {
                    map.get_mut(&key).unwrap().battery = Some(b as u8);
                }
            }
        }
    }

    map.into_values().collect()
}

// ---------------------------------------------------------------- WinRT-Status

enum Handle {
    Classic(BluetoothDevice, i64),
    Le(BluetoothLEDevice, i64),
}

/// Hält je Gerät ein WinRT-Objekt, das Verbindungsänderungen sofort meldet.
#[derive(Default)]
pub struct Tracker {
    handles: HashMap<String, Handle>,
}

impl Tracker {
    pub fn sync<F>(&mut self, devices: &[Device], on_change: F)
    where
        F: Fn() + Send + Sync + Clone + 'static,
    {
        let wanted: Vec<&str> = devices.iter().map(|d| d.key.as_str()).collect();
        self.handles.retain(|k, h| {
            let keep = wanted.contains(&k.as_str());
            if !keep {
                match h {
                    Handle::Classic(d, t) => {
                        let _ = d.RemoveConnectionStatusChanged(*t);
                    }
                    Handle::Le(d, t) => {
                        let _ = d.RemoveConnectionStatusChanged(*t);
                    }
                }
            }
            keep
        });
        for d in devices {
            if self.handles.contains_key(&d.key) {
                continue;
            }
            if let Some(h) = open_handle(d, on_change.clone()) {
                self.handles.insert(d.key.clone(), h);
            }
        }
    }

    pub fn connected(&self, key: &str) -> Option<bool> {
        let st = match self.handles.get(key)? {
            Handle::Classic(d, _) => d.ConnectionStatus().ok()?,
            Handle::Le(d, _) => d.ConnectionStatus().ok()?,
        };
        Some(st == BluetoothConnectionStatus::Connected)
    }
}

fn open_handle<F>(d: &Device, on_change: F) -> Option<Handle>
where
    F: Fn() + Send + Sync + Clone + 'static,
{
    let id = d.aep_id.as_ref().map(HSTRING::from);
    if d.le {
        let dev = match &id {
            Some(id) => BluetoothLEDevice::FromIdAsync(id).ok()?.join().ok(),
            None => None,
        }
        .or_else(|| BluetoothLEDevice::FromBluetoothAddressAsync(d.addr_u64()).ok()?.join().ok())?;
        let f = on_change.clone();
        let token = dev
            .ConnectionStatusChanged(&TypedEventHandler::new(move |_, _| {
                f();
                Ok(())
            }))
            .ok()?;
        Some(Handle::Le(dev, token))
    } else {
        let dev = match &id {
            Some(id) => BluetoothDevice::FromIdAsync(id).ok()?.join().ok(),
            None => None,
        }
        .or_else(|| BluetoothDevice::FromBluetoothAddressAsync(d.addr_u64()).ok()?.join().ok())?;
        let f = on_change.clone();
        let token = dev
            .ConnectionStatusChanged(&TypedEventHandler::new(move |_, _| {
                f();
                Ok(())
            }))
            .ok()?;
        Some(Handle::Classic(dev, token))
    }
}

// ---------------------------------------------------------------- Aktionen

/// Weckt ein klassisches Gerät per Dienstabfrage (baut die Verbindung auf, wenn es erreichbar ist).
pub fn page_classic(addr: u64) -> windows::core::Result<()> {
    let dev = BluetoothDevice::FromBluetoothAddressAsync(addr)?.join()?;
    let _ = dev.GetRfcommServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)?.join()?;
    Ok(())
}

/// Fragt die GATT-Dienste eines LE-Geräts ab; Windows verbindet dafür, wenn es sendet.
pub fn page_le(addr: u64) -> windows::core::Result<()> {
    let dev = BluetoothLEDevice::FromBluetoothAddressAsync(addr)?.join()?;
    let _ = dev.GetGattServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)?.join()?;
    Ok(())
}

/// Entkoppelt ein Gerät (nicht umkehrbar).
pub fn unpair(d: &Device) -> Result<(), String> {
    use windows::Devices::Enumeration::{DeviceInformation, DeviceUnpairingResultStatus};
    let id = d.aep_id.clone().ok_or("Keine Geräte-ID")?;
    let info = DeviceInformation::CreateFromIdAsync(&HSTRING::from(id))
        .and_then(|op| op.join())
        .map_err(|e| e.message().to_string())?;
    let res = info
        .Pairing()
        .and_then(|p| p.UnpairAsync())
        .and_then(|op| op.join())
        .and_then(|r| r.Status())
        .map_err(|e| e.message().to_string())?;
    match res {
        DeviceUnpairingResultStatus::Unpaired | DeviceUnpairingResultStatus::AlreadyUnpaired => Ok(()),
        DeviceUnpairingResultStatus::AccessDenied => Err("Zugriff verweigert".into()),
        _ => Err("Windows hat das Entkoppeln abgelehnt".into()),
    }
}
