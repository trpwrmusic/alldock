//! AirPods-Steuerung über Apples Zubehörprotokoll (AAP) auf L2CAP PSM 0x1001.
//!
//! Windows lässt normale Programme nicht an L2CAP. Der AAP-Treiber (driver/) öffnet den
//! Kanal und reicht rohe Pakete per DeviceIoControl durch; die ganze Protokolllogik steckt hier.
//! Paketformate nach den öffentlichen Notizen des LibrePods-Projekts ("AAP Definitions.md") und
//! dem Earlo-Projekt (MIT), aus dem auch der Treiber stammt.
//!
//! Der Kanal wird nur geöffnet, solange Windows die AirPods als verbunden meldet: ein Öffnen bei
//! getrennten AirPods würde sie aktiv anfunken und womöglich vom Telefon wegholen.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::core::GUID;

/// Geräteschnittstelle des AAP-Treibers (driver/Public.h).
const GUID_AAP: GUID = GUID::from_u128(0x7dee959b_9541_46f6_8016_6afe949e94d1);
/// Earlos Treiber (gleiche Schnittstelle). Lässt Earlo ihn von Microsoft signieren, nutzt Alldock
/// ihn ohne Testmodus mit.
const GUID_EARLO: GUID = GUID::from_u128(0x1e9fa4ac_dd4c_4d83_a2a0_a5767809ccba);
/// Version der Schnittstelle, die Alldock spricht (PODPILOT_AAP_VERSION).
const DRIVER_VERSION: u32 = 1;

const fn ctl(function: u32, access: u32) -> u32 {
    // FILE_DEVICE_UNKNOWN, METHOD_BUFFERED
    (0x22 << 16) | (access << 14) | (function << 2)
}
const IOCTL_GET_INFO: u32 = ctl(0x800, 1);
const IOCTL_CONNECT: u32 = ctl(0x801, 3);
const IOCTL_DISCONNECT: u32 = ctl(0x802, 3);
const IOCTL_SEND: u32 = ctl(0x803, 2);
const IOCTL_RECEIVE: u32 = ctl(0x804, 1);
const MAX_PACKET: usize = 1024;

/// Nach einem gescheiterten Öffnen so lange warten, bevor es erneut versucht wird.
const RETRY: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------- Pakete

/// Geräuschkontrolle (Steuerbefehl 0x0D): 1 Aus, 2 Geräuschunterdrückung, 3 Transparenz, 4 Adaptiv.
const NOISE_OFF: u8 = 0x01;
const NOISE_ADAPTIVE: u8 = 0x04;

const CTRL_NOISE: u8 = 0x0D;
const CTRL_CONVERSATION: u8 = 0x28;
const CTRL_ADAPTIVE: u8 = 0x2E;

/// Muss als Erstes kommen, sonst ignorieren die AirPods alles.
const HANDSHAKE: [u8; 16] = [0x00, 0x00, 0x04, 0x00, 0x01, 0x00, 0x02, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];

fn message(opcode: u16, payload: &[u8]) -> Vec<u8> {
    let mut p = vec![0x04, 0x00, 0x04, 0x00, opcode as u8, (opcode >> 8) as u8];
    p.extend_from_slice(payload);
    p
}

/// Meldet Fähigkeiten des Hosts; schaltet Adaptiv und die Gesprächserkennung bei laufender Musik frei.
fn host_capabilities() -> Vec<u8> {
    message(0x004D, &[0xFF, 0, 0, 0, 0, 0, 0, 0])
}

/// Bittet um Meldungen zu Akku, Ohrerkennung, Geräuschkontrolle usw.
fn request_notifications() -> Vec<u8> {
    message(0x000F, &[0xFF, 0xFF, 0xFF, 0xFF])
}

fn control(id: u8, value: u8) -> Vec<u8> {
    message(0x0009, &[id, value, 0, 0, 0])
}

// ---------------------------------------------------------------- Zustand

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Pod {
    pub level: u8,
    pub charging: bool,
}

/// Was die AirPods über AAP gemeldet haben. Felder bleiben leer, bis die AirPods sie senden.
#[derive(Serialize, Clone, PartialEq, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct State {
    /// Der Kanal ist offen, Alldock kann steuern.
    pub ready: bool,
    /// Der Kanal wird gerade geöffnet.
    pub opening: bool,
    pub error: Option<String>,
    /// 1 Aus, 2 Geräuschunterdrückung, 3 Transparenz, 4 Adaptiv.
    pub noise: Option<u8>,
    pub conversation: Option<bool>,
    /// Stärke von Adaptiv, 0 (mehr Umgebung) bis 100 (weniger Umgebung).
    pub adaptive: Option<u8>,
    pub left: Option<Pod>,
    pub right: Option<Pod>,
    pub case: Option<Pod>,
    /// Ohrerkennung: Haupt- und Neben-Ohrhörer, je 0 im Ohr, 1 draußen, 2 im Etui.
    pub ears: Option<[u8; 2]>,
    pub model: Option<String>,
    pub firmware: Option<String>,
}

/// Wertet ein Paket der AirPods aus. Gibt true zurück, wenn sich der Zustand geändert hat.
fn apply(state: &mut State, p: &[u8]) -> bool {
    if p.len() < 6 || p[..4] != [0x04, 0x00, 0x04, 0x00] {
        return false;
    }
    let before = state.clone();
    let opcode = u16::from_le_bytes([p[4], p[5]]);
    let body = &p[6..];
    match opcode {
        // Akku: [Anzahl] ([Teil] 01 [Stand] [Status] 01)*
        0x0004 if !body.is_empty() => {
            let count = body[0] as usize;
            for e in body[1..].chunks_exact(5).take(count) {
                let (part, level, status) = (e[0], e[2], e[3]);
                // 4 = nicht verbunden (Ohrhörer außer Reichweite): letzten Stand behalten.
                if status == 4 || level > 100 {
                    continue;
                }
                let pod = Some(Pod { level, charging: status == 1 });
                match part {
                    0x04 => state.left = pod,
                    0x02 => state.right = pod,
                    0x08 => state.case = pod,
                    // Ein einzelner Akku (AirPods Max): als beide Seiten zeigen.
                    0x01 => {
                        state.left = pod;
                        state.right = pod;
                    }
                    _ => {}
                }
            }
        }
        0x0006 if body.len() >= 2 => state.ears = Some([body[0], body[1]]),
        0x0009 if body.len() >= 2 => match body[0] {
            CTRL_NOISE if (1..=4).contains(&body[1]) => state.noise = Some(body[1]),
            CTRL_CONVERSATION if body[1] == 1 || body[1] == 2 => state.conversation = Some(body[1] == 1),
            CTRL_ADAPTIVE if body[1] <= 100 => state.adaptive = Some(body[1]),
            _ => {}
        },
        // Geräteinfo: 5 Bytes, dann nullterminierte Texte (Name, Modellnummer, Hersteller,
        // Seriennummer, Firmware, ...).
        0x001D if body.len() > 5 => {
            let texts: Vec<String> = body[5..]
                .split(|&b| b == 0)
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect();
            let ok = |s: &String| !s.is_empty() && s.chars().all(|c| !c.is_control());
            state.model = texts.get(1).filter(|s| ok(s)).cloned();
            state.firmware = texts.get(4).filter(|s| ok(s)).cloned();
        }
        _ => {}
    }
    *state != before
}

// ---------------------------------------------------------------- Treiberzugriff

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const c_void, disposition: u32, flags: u32, template: *mut c_void) -> *mut c_void;
    fn DeviceIoControl(dev: *mut c_void, code: u32, inp: *const c_void, inlen: u32, out: *mut c_void, outlen: u32, ret: *mut u32, ov: *mut c_void) -> i32;
    fn CancelIoEx(dev: *mut c_void, ov: *mut c_void) -> i32;
    fn CloseHandle(h: *mut c_void) -> i32;
    fn GetLastError() -> u32;
}

#[link(name = "cfgmgr32")]
unsafe extern "system" {
    fn CM_Get_Device_Interface_List_SizeW(len: *mut u32, guid: *const GUID, devid: *const u16, flags: u32) -> u32;
    fn CM_Get_Device_Interface_ListW(guid: *const GUID, devid: *const u16, buf: *mut u16, len: u32, flags: u32) -> u32;
}

/// Geöffnete Treiberschnittstelle.
struct Dev(*mut c_void);

// Ein Datei-Handle darf zwischen Threads wandern; DeviceIoControl ist threadsicher.
unsafe impl Send for Dev {}
unsafe impl Sync for Dev {}

impl Dev {
    fn open(path: &[u16]) -> Result<Dev, String> {
        const GENERIC_READ: u32 = 0x8000_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        let h = unsafe { CreateFileW(path.as_ptr(), GENERIC_READ | GENERIC_WRITE, 3, std::ptr::null(), 3, 0, std::ptr::null_mut()) };
        if h.is_null() || h as isize == -1 {
            return Err(win_error(unsafe { GetLastError() }));
        }
        Ok(Dev(h))
    }

    fn ioctl(&self, code: u32, input: &[u8], output: &mut [u8]) -> Result<usize, u32> {
        let mut ret = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                input.as_ptr().cast(),
                input.len() as u32,
                output.as_mut_ptr().cast(),
                output.len() as u32,
                &mut ret,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 { Err(unsafe { GetLastError() }) } else { Ok(ret as usize) }
    }

    fn send(&self, packet: &[u8]) -> Result<(), String> {
        self.ioctl(IOCTL_SEND, packet, &mut []).map(|_| ()).map_err(win_error)
    }

    fn cancel(&self) {
        unsafe { CancelIoEx(self.0, std::ptr::null_mut()) };
    }

    /// Bluetooth-Adresse der AirPods, an denen diese Schnittstelle hängt.
    fn address(&self) -> Option<u64> {
        let mut info = [0u8; 24];
        let n = self.ioctl(IOCTL_GET_INFO, &[], &mut info).ok()?;
        let version = u32::from_le_bytes(info[0..4].try_into().unwrap());
        (n >= 16 && version == DRIVER_VERSION)
            .then(|| u64::from_le_bytes(info[8..16].try_into().unwrap()))
            .filter(|&a| a != 0)
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn win_error(code: u32) -> String {
    std::io::Error::from_raw_os_error(code as i32).to_string()
}

/// Pfade aller vorhandenen Schnittstellen des Treibers (nullterminiert).
fn interfaces() -> Vec<Vec<u16>> {
    [GUID_AAP, GUID_EARLO].iter().flat_map(interfaces_of).collect()
}

fn interfaces_of(guid: &GUID) -> Vec<Vec<u16>> {
    const PRESENT: u32 = 0;
    unsafe {
        let mut len = 0u32;
        if CM_Get_Device_Interface_List_SizeW(&mut len, guid, std::ptr::null(), PRESENT) != 0 || len <= 1 {
            return vec![];
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(guid, std::ptr::null(), buf.as_mut_ptr(), len, PRESENT) != 0 {
            return vec![];
        }
        buf.split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(|s| s.iter().copied().chain([0]).collect())
            .collect()
    }
}

/// Schnittstellen mit der Adresse der AirPods als Schlüssel ("f506b40928b5").
fn by_key(cache: &mut HashMap<Vec<u16>, u64>) -> HashMap<String, Vec<u16>> {
    let mut out = HashMap::new();
    for path in interfaces() {
        let addr = match cache.get(&path) {
            Some(&a) => Some(a),
            None => {
                let a = Dev::open(&path).ok().and_then(|d| d.address());
                if let Some(a) = a {
                    cache.insert(path.clone(), a);
                }
                a
            }
        };
        if let Some(a) = addr {
            out.insert(format!("{a:012x}"), path);
        }
    }
    out
}

// ---------------------------------------------------------------- Sitzungen

struct Session {
    state: Mutex<State>,
    /// Handle für Befehle; leer, solange der Kanal nicht offen ist.
    cmd: Mutex<Option<Arc<Dev>>>,
    /// Handle der Empfangsschleife, zum Abbrechen beim Beenden.
    rx: Mutex<Option<Arc<Dev>>>,
    stop: AtomicBool,
    /// Läuft noch (öffnet oder empfängt).
    alive: AtomicBool,
    started: Instant,
}

impl Session {
    fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(rx) = self.rx.lock().unwrap().take() {
            rx.cancel();
        }
        if let Some(cmd) = self.cmd.lock().unwrap().take() {
            let _ = cmd.ioctl(IOCTL_DISCONNECT, &[], &mut []);
        }
    }
}

type Notify = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
pub struct Manager {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    addresses: Mutex<HashMap<Vec<u16>, u64>>,
    driver: AtomicBool,
    notify: OnceLock<Notify>,
    /// Stößt einen neuen Abgleich an (nach einem gescheiterten Öffnen).
    resync: OnceLock<Notify>,
}

impl Manager {
    /// `notify`: der Zustand hat sich geändert. `resync`: bitte bald `sync` aufrufen.
    pub fn set_hooks(&self, notify: impl Fn() + Send + Sync + 'static, resync: impl Fn() + Send + Sync + 'static) {
        let _ = self.notify.set(Box::new(notify));
        let _ = self.resync.set(Box::new(resync));
    }

    fn changed(&self) {
        if let Some(f) = self.notify.get() {
            f();
        }
    }

    /// Ist der Treiber installiert und an mindestens einem Paar AirPods geladen?
    pub fn driver(&self) -> bool {
        self.driver.load(Ordering::SeqCst)
    }

    /// Zustand aller AirPods mit Treiber, nach Schlüssel.
    pub fn states(&self) -> HashMap<String, State> {
        self.sessions.lock().unwrap().iter().map(|(k, s)| (k.clone(), s.state.lock().unwrap().clone())).collect()
    }

    /// Gleicht die Sitzungen mit den verbundenen Geräten ab: öffnet den Kanal zu neu verbundenen
    /// AirPods und schließt ihn bei getrennten. Kehrt sofort zurück.
    pub fn sync(self: &Arc<Self>, connected: &[String]) {
        let found = by_key(&mut self.addresses.lock().unwrap());
        let driver = !found.is_empty();
        let mut dirty = self.driver.swap(driver, Ordering::SeqCst) != driver;
        let mut gone = Vec::new();
        {
            let mut sessions = self.sessions.lock().unwrap();
            sessions.retain(|key, s| {
                let keep = connected.contains(key) && found.contains_key(key);
                if !keep {
                    gone.push(s.clone());
                }
                keep
            });
            dirty |= !gone.is_empty();
            for (key, path) in found {
                if !connected.contains(&key) {
                    continue;
                }
                if let Some(s) = sessions.get(&key) {
                    if s.alive.load(Ordering::SeqCst) || s.started.elapsed() < RETRY {
                        continue;
                    }
                }
                let s = Arc::new(Session {
                    state: Mutex::new(State { opening: true, ..Default::default() }),
                    cmd: Mutex::new(None),
                    rx: Mutex::new(None),
                    stop: AtomicBool::new(false),
                    alive: AtomicBool::new(true),
                    started: Instant::now(),
                });
                // Die letzten Werte stehen lassen, bis neue kommen.
                if let Some(old) = sessions.insert(key, s.clone()) {
                    let prev = old.state.lock().unwrap().clone();
                    let mut st = s.state.lock().unwrap();
                    *st = State { opening: true, ready: false, error: None, ..prev };
                }
                let me = self.clone();
                std::thread::spawn(move || me.run(s, path));
                dirty = true;
            }
        }
        if !gone.is_empty() {
            // Das Schließen kann im Treiber einige Sekunden dauern.
            std::thread::spawn(move || gone.iter().for_each(|s| s.close()));
        }
        if dirty {
            self.changed();
        }
    }

    fn run(self: Arc<Self>, s: Arc<Session>, path: Vec<u16>) {
        let result = (|| -> Result<(), String> {
            let cmd = Arc::new(Dev::open(&path)?);
            cmd.ioctl(IOCTL_CONNECT, &[], &mut []).map_err(win_error)?;
            *s.cmd.lock().unwrap() = Some(cmd.clone());
            let rx = Arc::new(Dev::open(&path)?);
            *s.rx.lock().unwrap() = Some(rx.clone());
            if s.stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            cmd.send(&HANDSHAKE)?;
            cmd.send(&host_capabilities())?;
            cmd.send(&request_notifications())?;
            {
                let mut st = s.state.lock().unwrap();
                st.ready = true;
                st.opening = false;
                st.error = None;
            }
            self.changed();

            let mut buf = vec![0u8; MAX_PACKET];
            while !s.stop.load(Ordering::SeqCst) {
                let n = rx.ioctl(IOCTL_RECEIVE, &[], &mut buf).map_err(win_error)?;
                let changed = apply(&mut s.state.lock().unwrap(), &buf[..n]);
                if changed {
                    self.changed();
                }
            }
            Ok(())
        })();
        let stopped = s.stop.load(Ordering::SeqCst);
        {
            let mut st = s.state.lock().unwrap();
            st.ready = false;
            st.opening = false;
            if let Err(e) = result {
                if !stopped {
                    st.error = Some(e);
                }
            }
        }
        if let Some(cmd) = s.cmd.lock().unwrap().take() {
            let _ = cmd.ioctl(IOCTL_DISCONNECT, &[], &mut []);
        }
        s.rx.lock().unwrap().take();
        s.alive.store(false, Ordering::SeqCst);
        if !stopped {
            self.changed();
            std::thread::spawn(move || {
                std::thread::sleep(RETRY);
                if let Some(f) = self.resync.get() {
                    f();
                }
            });
        }
    }

    fn session(&self, key: &str) -> Result<(Arc<Session>, Arc<Dev>), String> {
        let s = self.sessions.lock().unwrap().get(key).cloned().ok_or("Die AirPods sind nicht verbunden.")?;
        let cmd = s.cmd.lock().unwrap().clone().ok_or("Die Verbindung zu den AirPods wird noch aufgebaut.")?;
        Ok((s, cmd))
    }

    /// Schickt einen Steuerbefehl und zeigt den neuen Wert sofort; die AirPods bestätigen ihn.
    fn set(&self, key: &str, id: u8, value: u8, update: impl FnOnce(&mut State)) -> Result<(), String> {
        let (s, cmd) = self.session(key)?;
        cmd.send(&control(id, value))?;
        update(&mut s.state.lock().unwrap());
        self.changed();
        Ok(())
    }

    pub fn set_noise(&self, key: &str, mode: u8) -> Result<(), String> {
        if !(NOISE_OFF..=NOISE_ADAPTIVE).contains(&mode) {
            return Err("Unbekannter Modus.".into());
        }
        self.set(key, CTRL_NOISE, mode, |st| st.noise = Some(mode))
    }

    pub fn set_conversation(&self, key: &str, on: bool) -> Result<(), String> {
        self.set(key, CTRL_CONVERSATION, if on { 1 } else { 2 }, |st| st.conversation = Some(on))
    }

    pub fn set_adaptive(&self, key: &str, level: u8) -> Result<(), String> {
        let level = level.min(100);
        self.set(key, CTRL_ADAPTIVE, level, |st| st.adaptive = Some(level))
    }

    pub fn shutdown(&self) {
        for s in self.sessions.lock().unwrap().values() {
            s.close();
        }
    }
}

// ---------------------------------------------------------------- Prüfbefehl

/// `--aap [Sekunden] [Modus]`: listet die Treiberschnittstellen, öffnet den Kanal zu verbundenen
/// AirPods, setzt auf Wunsch die Geräuschkontrolle (1 Aus, 2 ANC, 3 Transparenz, 4 Adaptiv) und
/// gibt alle Pakete und den Zustand aus.
pub fn probe(secs: u64, mode: Option<u8>) {
    let mut cache = HashMap::new();
    let found = by_key(&mut cache);
    println!("Treiberschnittstellen: {}", found.len());
    for (key, path) in found {
        println!("== {key}  {}", String::from_utf16_lossy(&path[..path.len() - 1]));
        let run = || -> Result<(), String> {
            let cmd = Dev::open(&path)?;
            let t = Instant::now();
            cmd.ioctl(IOCTL_CONNECT, &[], &mut []).map_err(win_error)?;
            println!("Kanal offen nach {} ms", t.elapsed().as_millis());
            let rx = Arc::new(Dev::open(&path)?);
            for p in [HANDSHAKE.to_vec(), host_capabilities(), request_notifications()] {
                cmd.send(&p)?;
            }
            if let Some(m) = mode {
                cmd.send(&control(CTRL_NOISE, m))?;
                println!("Geräuschkontrolle {m} gesendet");
            }
            let rx2 = rx.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(secs));
                rx2.cancel();
            });
            let mut state = State::default();
            let mut buf = vec![0u8; MAX_PACKET];
            while let Ok(n) = rx.ioctl(IOCTL_RECEIVE, &[], &mut buf) {
                let hex: Vec<String> = buf[..n].iter().take(40).map(|b| format!("{b:02x}")).collect();
                println!("{:>6} ms  <- {}{}", t.elapsed().as_millis(), hex.join(" "), if n > 40 { " …" } else { "" });
                if apply(&mut state, &buf[..n]) {
                    println!("         {state:?}");
                }
            }
            let _ = cmd.ioctl(IOCTL_DISCONNECT, &[], &mut []);
            Ok(())
        };
        if let Err(e) = run() {
            println!("Fehler: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery() {
        let mut s = State::default();
        let p = [4, 0, 4, 0, 4, 0, 3, 2, 1, 100, 2, 1, 4, 1, 99, 1, 1, 8, 1, 17, 2, 1];
        assert!(apply(&mut s, &p));
        assert_eq!(s.right, Some(Pod { level: 100, charging: false }));
        assert_eq!(s.left, Some(Pod { level: 99, charging: true }));
        assert_eq!(s.case, Some(Pod { level: 17, charging: false }));
    }

    #[test]
    fn controls() {
        let mut s = State::default();
        assert!(apply(&mut s, &control(CTRL_NOISE, NOISE_ADAPTIVE)));
        assert_eq!(s.noise, Some(4));
        assert!(apply(&mut s, &control(CTRL_CONVERSATION, 2)));
        assert_eq!(s.conversation, Some(false));
        assert!(!apply(&mut s, &control(CTRL_NOISE, NOISE_ADAPTIVE)));
        assert_eq!(control(CTRL_NOISE, 2), [4, 0, 4, 0, 9, 0, 0x0d, 2, 0, 0, 0]);
        assert_eq!(host_capabilities(), [4, 0, 4, 0, 0x4d, 0, 0xff, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn device_info() {
        let hex = "040004001d0002d5000400416972506f64732050726f004133303438004170706c6520496e632e00585858580036312e313836383034303030323030303030302e3237313300";
        let p: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        let mut s = State::default();
        apply(&mut s, &p);
        assert_eq!(s.model.as_deref(), Some("A3048"));
        assert_eq!(s.firmware.as_deref(), Some("61.1868040002000000.2713"));
    }
}
