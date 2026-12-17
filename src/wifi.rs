//! WLAN: Netze anzeigen, verbinden, trennen (wlanapi) und das Funkmodul schalten (WinRT).

use std::ffi::c_void;
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::core::{GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE};
use windows::Win32::NetworkManagement::WiFi::*;

#[derive(Serialize, Clone, PartialEq, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Wifi {
    pub adapter: bool,
    pub on: bool,
    pub ssid: Option<String>,
    /// 0…100
    pub signal: u8,
}

#[derive(Serialize, Clone, PartialEq, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    pub ssid: String,
    pub signal: u8,
    pub secured: bool,
    pub connected: bool,
    /// Windows kennt das Kennwort schon.
    pub known: bool,
    /// Firmen-WLAN mit Anmeldung: das übernimmt der Dialog von Windows.
    pub enterprise: bool,
    #[serde(skip)]
    profile: String,
    #[serde(skip)]
    sae: bool,
}

/// Fehlertext, an dem die Oberfläche die fehlende Standortfreigabe erkennt.
pub const NO_LOCATION: &str = "location";

struct Client {
    h: HANDLE,
    iface: GUID,
    connected: bool,
}

impl Drop for Client {
    fn drop(&mut self) {
        unsafe {
            WlanCloseHandle(self.h, None);
        }
    }
}

fn check(code: u32) -> Result<(), String> {
    match code {
        0 => Ok(()),
        c if c == ERROR_ACCESS_DENIED.0 => Err(NO_LOCATION.into()),
        c => Err(windows::core::Error::from_hresult(windows::core::HRESULT::from_win32(c)).message().to_string()),
    }
}

impl Client {
    fn open() -> Result<Client, String> {
        unsafe {
            let (mut ver, mut h) = (0u32, HANDLE::default());
            check(WlanOpenHandle(2, None, &mut ver, &mut h))?;
            let mut c = Client { h, iface: GUID::zeroed(), connected: false };
            let mut list = std::ptr::null_mut::<WLAN_INTERFACE_INFO_LIST>();
            check(WlanEnumInterfaces(h, None, &mut list))?;
            let n = (*list).dwNumberOfItems as usize;
            let items = std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), n);
            // Bei mehreren Karten zählt die verbundene.
            let best = items.iter().find(|i| i.isState == wlan_interface_state_connected).or(items.first());
            if let Some(i) = best {
                c.iface = i.InterfaceGuid;
                c.connected = i.isState == wlan_interface_state_connected;
            }
            WlanFreeMemory(list as *const c_void);
            if n == 0 { Err("Kein WLAN-Adapter".into()) } else { Ok(c) }
        }
    }

    /// Name und Signal des verbundenen Netzes.
    fn current(&self) -> Option<(String, u8)> {
        if !self.connected {
            return None;
        }
        unsafe {
            let (mut size, mut data) = (0u32, std::ptr::null_mut::<c_void>());
            check(WlanQueryInterface(
                self.h,
                &self.iface,
                wlan_intf_opcode_current_connection,
                None,
                &mut size,
                &mut data,
                None,
            ))
            .ok()?;
            let a = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
            let r = (ssid(&a.wlanAssociationAttributes.dot11Ssid), a.wlanAssociationAttributes.wlanSignalQuality.min(100) as u8);
            WlanFreeMemory(data);
            Some(r)
        }
    }

    fn networks(&self) -> Result<Vec<Network>, String> {
        let mut out: Vec<Network> = Vec::new();
        unsafe {
            let mut list = std::ptr::null_mut::<WLAN_AVAILABLE_NETWORK_LIST>();
            check(WlanGetAvailableNetworkList(self.h, &self.iface, 0, None, &mut list))?;
            let items = std::slice::from_raw_parts((*list).Network.as_ptr(), (*list).dwNumberOfItems as usize);
            for n in items {
                let name = ssid(&n.dot11Ssid);
                if name.is_empty() {
                    continue;
                }
                let auth = n.dot11DefaultAuthAlgorithm;
                let has = |f: u32| n.dwFlags & f != 0;
                let net = Network {
                    ssid: name,
                    signal: n.wlanSignalQuality.min(100) as u8,
                    secured: n.bSecurityEnabled.as_bool(),
                    connected: has(WLAN_AVAILABLE_NETWORK_CONNECTED),
                    known: has(WLAN_AVAILABLE_NETWORK_HAS_PROFILE),
                    enterprise: [DOT11_AUTH_ALGO_WPA, DOT11_AUTH_ALGO_RSNA, DOT11_AUTH_ALGO_WPA3, DOT11_AUTH_ALGO_WPA3_ENT]
                        .contains(&auth),
                    profile: wide(&n.strProfileName),
                    sae: auth == DOT11_AUTH_ALGO_WPA3_SAE,
                };
                // Windows führt dasselbe Netz doppelt, einmal mit und einmal ohne Profil.
                match out.iter_mut().find(|o| o.ssid == net.ssid) {
                    Some(o) if (net.connected, net.known, net.signal) > (o.connected, o.known, o.signal) => *o = net,
                    Some(_) => {}
                    None => out.push(net),
                }
            }
            WlanFreeMemory(list as *const c_void);
        }
        out.sort_by(|a, b| {
            (b.connected, b.known, b.signal).cmp(&(a.connected, a.known, a.signal)).then(a.ssid.cmp(&b.ssid))
        });
        Ok(out)
    }
}

fn ssid(s: &DOT11_SSID) -> String {
    String::from_utf8_lossy(&s.ucSSID[..(s.uSSIDLength as usize).min(32)]).trim_matches('\0').to_string()
}

fn wide(s: &[u16]) -> String {
    let n = s.iter().position(|c| *c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

/// Stand für die Startseite, läuft bei offenem Fenster im Takt. Bewusst ohne `Client::current`: Den
/// Netznamen über wlanapi zu lesen zählt für Windows als Standortzugriff, und dessen Symbol in der
/// Taskleiste verschiebt dann alle anderen.
pub fn read() -> Wifi {
    let Ok(c) = Client::open() else { return Wifi::default() };
    let cur = if c.connected { profile() } else { None };
    let on = c.connected || radio_on(&c);
    let (ssid, signal) = cur.map(|(s, q)| (Some(s), q)).unwrap_or((None, 0));
    Wifi { adapter: true, on, ssid, signal }
}

/// Name und Signal (in Fünfteln) des verbundenen WLANs aus der Netzwerkübersicht von Windows.
fn profile() -> Option<(String, u8)> {
    use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkInformation};
    NetworkInformation::GetConnectionProfiles().ok()?.into_iter().find_map(|p| {
        if !p.IsWlanConnectionProfile().ok()? || p.GetNetworkConnectivityLevel().ok()? == NetworkConnectivityLevel::None {
            return None;
        }
        let bars = p.GetSignalBars().and_then(|b| b.Value()).unwrap_or(5);
        Some((p.ProfileName().ok()?.to_string(), bars.min(5) * 20))
    })
}

fn radio_on(c: &Client) -> bool {
    unsafe {
        let (mut size, mut data) = (0u32, std::ptr::null_mut::<c_void>());
        if WlanQueryInterface(c.h, &c.iface, wlan_intf_opcode_radio_state, None, &mut size, &mut data, None) != 0 {
            return false;
        }
        let r = &*(data as *const WLAN_RADIO_STATE);
        let phys = &r.PhyRadioState[..(r.dwNumberOfPhys as usize).min(64)];
        let on = phys.iter().any(|p| {
            p.dot11SoftwareRadioState == dot11_radio_state_on && p.dot11HardwareRadioState == dot11_radio_state_on
        });
        WlanFreeMemory(data);
        on
    }
}

pub fn list() -> Result<Vec<Network>, String> {
    Client::open()?.networks()
}

/// Stößt eine neue Suche an; Ergebnisse stehen nach rund vier Sekunden in `list`.
pub fn scan() -> Result<(), String> {
    let c = Client::open()?;
    check(unsafe { WlanScan(c.h, &c.iface, None, None, None) })
}

pub fn disconnect() -> Result<(), String> {
    let c = Client::open()?;
    check(unsafe { WlanDisconnect(c.h, &c.iface, None) })
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn profile_xml(n: &Network, password: Option<&str>) -> String {
    let name = xml(&n.ssid);
    let hex: String = n.ssid.bytes().map(|b| format!("{b:02X}")).collect();
    let security = match password {
        None => "<authEncryption><authentication>open</authentication><encryption>none</encryption><useOneX>false</useOneX></authEncryption>".to_string(),
        Some(p) => format!(
            "<authEncryption><authentication>{}</authentication><encryption>AES</encryption><useOneX>false</useOneX></authEncryption>\
             <sharedKey><keyType>passPhrase</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>",
            if n.sae { "WPA3SAE" } else { "WPA2PSK" },
            xml(p)
        ),
    };
    format!(
        "<?xml version=\"1.0\"?><WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">\
         <name>{name}</name><SSIDConfig><SSID><hex>{hex}</hex><name>{name}</name></SSID></SSIDConfig>\
         <connectionType>ESS</connectionType><connectionMode>auto</connectionMode>\
         <MSM><security>{security}</security></MSM></WLANProfile>"
    )
}

/// Verbindet und wartet auf das Ergebnis. Ein neu angelegtes Profil verschwindet wieder, wenn es nicht klappt.
pub fn connect(name: &str, password: Option<&str>) -> Result<(), String> {
    let c = Client::open()?;
    let net = c.networks()?.into_iter().find(|n| n.ssid == name).ok_or("Netz nicht mehr in Reichweite")?;
    let fresh = !net.known || password.is_some();
    let profile = if fresh { net.ssid.clone() } else { net.profile.clone() };
    unsafe {
        if fresh {
            if net.secured && password.is_none_or(|p| p.len() < 8) {
                return Err("Das Kennwort hat mindestens 8 Zeichen".into());
            }
            let x = HSTRING::from(profile_xml(&net, password.filter(|_| net.secured)));
            let mut reason = 0u32;
            // 2 = nur für diesen Benutzer, braucht keine Adminrechte.
            check(WlanSetProfile(c.h, &c.iface, 2, &x, PCWSTR::null(), true, None, &mut reason))?;
        }
        let p = HSTRING::from(profile.as_str());
        let params = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: wlan_connection_mode_profile,
            strProfile: PCWSTR(p.as_ptr()),
            dot11BssType: dot11_BSS_type_infrastructure,
            ..Default::default()
        };
        check(WlanConnect(c.h, &c.iface, &params, None))?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(400));
            if Client::open().ok().and_then(|c| c.current()).is_some_and(|(s, _)| s == name) {
                return Ok(());
            }
        }
        if !net.known {
            WlanDeleteProfile(c.h, &c.iface, &p, None);
        }
    }
    Err(if password.is_some() { "Keine Verbindung. Stimmt das Kennwort?".into() } else { "Keine Verbindung".into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_escapes_names_and_keys() {
        let n = Network { ssid: "Müller & <Co>".into(), secured: true, ..Default::default() };
        let x = profile_xml(&n, Some("a&b\"<12345"));
        assert!(x.contains("<name>Müller &amp; &lt;Co&gt;</name>"));
        assert!(x.contains("<keyMaterial>a&amp;b&quot;&lt;12345</keyMaterial>"));
        assert!(x.contains("<hex>4DC3BC6C6C6572"));
        assert!(x.contains("WPA2PSK"));
        assert!(profile_xml(&n, None).contains("<authentication>open</authentication>"));
    }
}
