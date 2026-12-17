//! AirPods ohne Treiber: Akku, Ladezustand und Ohrerkennung aus Apples BLE-Werbung.
//!
//! AirPods und Beats senden laufend eine „Proximity Pairing“-Nachricht (Hersteller 0x004C, Typ 0x07),
//! auch während sie verbunden sind. Normale Programme dürfen sie mitlesen. Alldock hört nur zu,
//! solange Apple-Kopfhörer verbunden sind, und nur passiv, ohne die Geräte anzufunken.
//!
//! Aufbau ab dem Typbyte (nach Earlo, MIT, und OpenPods):
//! ```text
//! [0] 0x07  [1] Länge  [2] Präfix  [3..5] Modell (PID wie in der Hardware-ID, little endian)
//! [5] Status  [6] Akku der Ohrhörer (je ein Halbbyte)  [7] Ladeflags (oben) und Etui-Akku (unten)
//! [8] Deckel  [9] Farbe  [10..] verschlüsselt
//! ```
//! Status-Bit 0x20: der linke Ohrhörer sendet; ist es aus, sind links und rechts vertauscht.
//! Akku-Halbbyte 0 bis 10 in Zehnerschritten, 15 heißt „nicht gemeldet“.
//!
//! Welcher Ohrhörer links ist, lässt sich aus der Werbung nicht sicher ablesen (die Quellen
//! widersprechen sich, sobald einer im Etui liegt). Alldock zählt deshalb nur, wie viele im Ohr
//! und im Etui sind.
//!
//! Fremde AirPods in der Nähe senden dieselbe Nachricht, oft vom selben Modell und in derselben
//! Farbe. Alldock trennt die Absender nach ihrer BLE-Adresse, nimmt nur das Modell der verbundenen
//! AirPods und davon das stärkste aktuelle Signal. Getestet: eigene AirPods im Ohr −56 bis −92 dBm,
//! ein zweites Paar im Haus −88 bis −99 dBm; eine feste Schwelle wie bei Earlo (−70) passt nicht.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEAdvertisementWatcherStatus, BluetoothLEScanningMode,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::DataReader;

use crate::aap::Pod;

/// Vorsprung des schon gewählten Absenders, damit die Anzeige an der Grenze nicht springt.
const KEEP: f64 = 8.0;
/// Liegt ein fremder Absender desselben Modells näher als das, pausiert Alldock nicht automatisch.
const CLEAR: f64 = 8.0;
/// Ein Absender gilt als aktuell, solange er so oft sendet (die eigenen AirPods etwa jede Sekunde).
const FRESH: Duration = Duration::from_secs(8);
/// So lange ohne Werbung gilt ein Absender als weg.
const TIMEOUT: Duration = Duration::from_secs(45);
/// Fehlende Werte (Ohrhörer außer Reichweite, Etui zu) bleiben so lange stehen.
const POD_HOLD: Duration = Duration::from_secs(120);
const CASE_HOLD: Duration = Duration::from_secs(1800);
const TICK: Duration = Duration::from_secs(5);

/// Eine ausgewertete Nachricht.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Reading {
    pub pid: u16,
    pub color: u8,
    pub left: Option<Pod>,
    pub right: Option<Pod>,
    pub case: Option<Pod>,
    /// Wie viele Ohrhörer im Ohr bzw. im Etui sind (0 bis 2).
    pub in_ear: u8,
    pub in_case: u8,
}

/// Halbbyte 0 bis 9 heißt 0 bis 9 %, 10 bis 19 % usw.; die Mitte liegt im Schnitt am nächsten.
fn percent(n: u8) -> Option<u8> {
    match n {
        0..=9 => Some(n * 10 + 5),
        10 => Some(100),
        _ => None,
    }
}

/// Wertet die Herstellerdaten (ohne die Firmenkennung) aus.
pub fn parse(d: &[u8]) -> Option<Reading> {
    if d.len() < 10 || d[0] != 0x07 {
        return None;
    }
    let status = d[5];
    let left_primary = status & 0x20 != 0;
    let (lo, hi) = (d[6] & 0x0F, d[6] >> 4);
    let charge = d[7] >> 4;
    let (l, r) = if left_primary { (lo, hi) } else { (hi, lo) };
    let (lc, rc) = if left_primary { (charge & 1, charge & 2) } else { (charge & 2, charge & 1) };
    let pod = |n: u8, c: u8| percent(n).map(|level| Pod { level, charging: c != 0 });

    // Bit 2: beide im Etui. Bit 6: der sendende liegt im Etui, Bit 4: einer liegt im Etui.
    // Bits 1 und 3: je ein Ohrhörer im Ohr.
    let in_case = if status & 0x04 != 0 { 2 } else if status & 0x50 != 0 { 1 } else { 0 };
    let in_ear = ((status & 0x02 != 0) as u8 + (status & 0x08 != 0) as u8).min(2 - in_case);

    Some(Reading {
        pid: u16::from_le_bytes([d[3], d[4]]),
        color: d[9],
        left: pod(l, lc),
        right: pod(r, rc),
        case: pod(d[7] & 0x0F, charge & 4),
        in_ear,
        in_case,
    })
}

// ---------------------------------------------------------------- Zustand

/// Was Alldock über ein verbundenes Paar AirPods weiß.
#[derive(Serialize, Clone, Copy, PartialEq, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub left: Option<Pod>,
    pub right: Option<Pod>,
    pub case: Option<Pod>,
    /// Ohrhörer im Ohr bzw. im Etui (0 bis 2).
    pub in_ear: u8,
    pub in_case: u8,
}

#[derive(Default, Clone, Copy)]
struct Held {
    val: Option<Pod>,
    at: Option<Instant>,
}

impl Held {
    fn set(&mut self, v: Option<Pod>, now: Instant) {
        if v.is_some() {
            self.val = v;
            self.at = Some(now);
        }
    }

    fn get(&self, now: Instant, hold: Duration) -> Option<Pod> {
        self.at.filter(|t| now.duration_since(*t) <= hold).and(self.val)
    }
}

struct Entry {
    pid: u16,
    rssi: f64,
    seen: Instant,
    left: Held,
    right: Held,
    case: Held,
    /// Ohrerkennung (im Ohr, im Etui). Gilt sofort: Windows fängt beim gleichzeitigen Musikhören
    /// nur etwa alle ein bis zwei Sekunden eine Nachricht auf (Lücken bis 7 s gemessen), eine
    /// Bestätigung durch eine zweite Nachricht würde die Pause spürbar verzögern. Der Status kam
    /// im Mitschnitt ohne Flackern.
    ears: (u8, u8),
}

impl Entry {
    fn state(&self, now: Instant) -> State {
        State {
            left: self.left.get(now, POD_HOLD),
            right: self.right.get(now, POD_HOLD),
            case: self.case.get(now, CASE_HOLD),
            in_ear: self.ears.0,
            in_case: self.ears.1,
        }
    }
}

struct Wanted {
    pid: Option<u16>,
    output: bool,
}

#[derive(Default)]
struct Inner {
    watcher: Option<BluetoothLEAdvertisementWatcher>,
    /// Zählt Watcher-Starts, damit ein alter Takt-Thread endet.
    gen: u64,
    /// Verbundene Apple-Kopfhörer nach Schlüssel.
    wanted: HashMap<String, Wanted>,
    /// Absender nach BLE-Adresse.
    entries: HashMap<u64, Entry>,
    chosen: HashMap<String, u64>,
    states: HashMap<String, State>,
}

struct EarChange {
    key: String,
    before: u8,
    after: u8,
    output: bool,
    /// Kein fremdes Paar desselben Modells in der Nähe.
    clear: bool,
}

#[derive(Default)]
pub struct Manager {
    inner: Mutex<Inner>,
    notify: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// Wiedergabe pausieren, wenn ein Ohrhörer herauskommt (Einstellung).
    pause: AtomicBool,
    /// Von Alldock pausiert: Schlüssel und Zahl der Ohrhörer, die vorher im Ohr waren.
    paused: Arc<Mutex<Option<(String, usize)>>>,
}

impl Manager {
    pub fn set_hook(&self, notify: impl Fn() + Send + Sync + 'static) {
        let _ = self.notify.set(Box::new(notify));
    }

    pub fn set_pause(&self, on: bool) {
        self.pause.store(on, Ordering::Relaxed);
        if !on {
            *self.paused.lock().unwrap() = None;
        }
    }

    pub fn states(&self) -> HashMap<String, State> {
        self.inner.lock().unwrap().states.clone()
    }

    fn changed(&self) {
        if let Some(f) = self.notify.get() {
            f();
        }
    }

    /// `connected`: verbundene Apple-Kopfhörer als (Schlüssel, Modell aus der Hardware-ID, ist Audioausgabe).
    /// Hört zu, solange mindestens einer verbunden ist.
    pub fn sync(self: &Arc<Self>, connected: &[(String, Option<u16>, bool)]) {
        let mut old = None;
        let changed = {
            let mut g = self.inner.lock().unwrap();
            g.wanted = connected
                .iter()
                .map(|(k, pid, output)| (k.clone(), Wanted { pid: *pid, output: *output }))
                .collect();
            if g.wanted.is_empty() {
                old = g.watcher.take();
                g.entries.clear();
                *self.paused.lock().unwrap() = None;
            } else {
                let running = g
                    .watcher
                    .as_ref()
                    .is_some_and(|w| w.Status().is_ok_and(|s| s == BluetoothLEAdvertisementWatcherStatus::Started));
                if !running {
                    old = g.watcher.take();
                    self.start(&mut g);
                }
            }
            recompute(&mut g, Instant::now()).0
        };
        // Außerhalb der Sperre anhalten: Stop wartet womöglich auf laufende Rückrufe.
        if let Some(w) = old {
            let _ = w.Stop();
        }
        if changed {
            self.changed();
        }
    }

    fn start(self: &Arc<Self>, g: &mut Inner) {
        let Ok(w) = BluetoothLEAdvertisementWatcher::new() else { return };
        let _ = w.SetScanningMode(BluetoothLEScanningMode::Passive);
        let me = Arc::downgrade(self);
        let handler = TypedEventHandler::new(
            move |_, args: windows::core::Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
                let (Some(m), Some(a)) = (me.upgrade(), args.as_ref()) else { return Ok(()) };
                let rssi = a.RawSignalStrengthInDBm().unwrap_or(-127) as f64;
                let addr = a.BluetoothAddress().unwrap_or(0);
                for md in a.Advertisement()?.GetManufacturerDataByCompanyId(0x004C)? {
                    let buf = md.Data()?;
                    let mut v = vec![0u8; buf.Length()? as usize];
                    DataReader::FromBuffer(&buf)?.ReadBytes(&mut v)?;
                    if let Some(r) = parse(&v) {
                        m.receive(addr, r, rssi);
                    }
                }
                Ok(())
            },
        );
        if w.Received(&handler).is_err() || w.Start().is_err() {
            return;
        }
        g.watcher = Some(w);
        g.gen += 1;
        let gen = g.gen;
        let me: Weak<Self> = Arc::downgrade(self);
        std::thread::spawn(move || loop {
            std::thread::sleep(TICK);
            let Some(m) = me.upgrade() else { return };
            if !m.tick(gen) {
                return;
            }
        });
    }

    /// Lässt verstummte Paare und alte Werte auslaufen. `false`: der Takt-Thread endet.
    fn tick(&self, gen: u64) -> bool {
        let changed = {
            let mut g = self.inner.lock().unwrap();
            if g.gen != gen || g.watcher.is_none() {
                return false;
            }
            recompute(&mut g, Instant::now()).0
        };
        if changed {
            self.changed();
        }
        true
    }

    fn receive(&self, addr: u64, r: Reading, rssi: f64) {
        let now = Instant::now();
        let (changed, events) = {
            let mut g = self.inner.lock().unwrap();
            if !g.wanted.values().any(|w| w.pid.is_none_or(|p| p == r.pid)) {
                return;
            }
            let e = g.entries.entry(addr).or_insert_with(|| Entry {
                pid: r.pid,
                rssi,
                seen: now,
                left: Held::default(),
                right: Held::default(),
                case: Held::default(),
                ears: (r.in_ear, r.in_case),
            });
            e.rssi = e.rssi * 0.7 + rssi * 0.3;
            e.seen = now;
            e.left.set(r.left, now);
            e.right.set(r.right, now);
            e.case.set(r.case, now);
            e.ears = (r.in_ear, r.in_case);
            recompute(&mut g, now)
        };
        if changed {
            self.changed();
        }
        for ev in events {
            self.on_ears(ev);
        }
    }

    /// Pausiert, wenn ein Ohrhörer aus dem Ohr kommt, und spielt weiter, wenn wieder so viele
    /// im Ohr sind wie vorher. Nur bei den AirPods, die gerade Audioausgabe sind, nur wenn kein
    /// fremdes Paar desselben Modells in der Nähe ist, und weiter nur, wenn Alldock pausiert hat.
    fn on_ears(&self, ev: EarChange) {
        if !self.pause.load(Ordering::Relaxed) || !ev.output {
            return;
        }
        let (before, after) = (ev.before as usize, ev.after as usize);
        let mut paused = self.paused.lock().unwrap();
        if after < before && paused.is_none() && ev.clear {
            let slot = self.paused.clone();
            let key = ev.key;
            std::thread::spawn(move || {
                if media::pause_if_playing() {
                    *slot.lock().unwrap() = Some((key, before));
                }
            });
        } else if after > before && paused.as_ref().is_some_and(|(k, n)| *k == ev.key && after >= *n) {
            *paused = None;
            std::thread::spawn(media::play);
        }
    }

    pub fn shutdown(&self) {
        let w = self.inner.lock().unwrap().watcher.take();
        if let Some(w) = w {
            let _ = w.Stop();
        }
    }
}

/// Wählt je verbundenem Gerät den passenden Absender und berechnet die Zustände neu.
/// Liefert, ob sich etwas Sichtbares geändert hat, und die Änderungen der Ohrerkennung.
fn recompute(g: &mut Inner, now: Instant) -> (bool, Vec<EarChange>) {
    g.entries.retain(|_, e| now.duration_since(e.seen) <= TIMEOUT);
    let fresh = |e: &Entry| now.duration_since(e.seen) <= FRESH;
    let mut chosen = HashMap::new();
    let mut states = HashMap::new();
    let mut clear = HashMap::new();
    for (key, w) in &g.wanted {
        let model = |e: &Entry| w.pid.is_none_or(|p| p == e.pid);
        // Aktuelle Absender zuerst: wechseln die AirPods den sendenden Ohrhörer oder die Adresse,
        // verstummt der alte Eintrag, bleibt aber noch eine Weile stehen.
        let best = g
            .entries
            .iter()
            .filter(|(_, e)| model(e))
            .max_by(|a, b| (fresh(a.1), a.1.rssi).partial_cmp(&(fresh(b.1), b.1.rssi)).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(id, e)| (*id, fresh(e), e.rssi));
        let current = g
            .chosen
            .get(key)
            .and_then(|id| g.entries.get(id).map(|e| (*id, fresh(e), e.rssi)));
        let pick = match (current, best) {
            (Some((c, true, cr)), Some((_, _, br))) if br <= cr + KEEP => Some(c),
            (Some((c, false, _)), Some((_, false, _))) => Some(c),
            (_, b) => b.map(|(id, _, _)| id),
        };
        if let Some(id) = pick {
            let rssi = g.entries[&id].rssi;
            let rival = g
                .entries
                .iter()
                .any(|(other, e)| *other != id && model(e) && fresh(e) && e.rssi > rssi - CLEAR);
            chosen.insert(key.clone(), id);
            states.insert(key.clone(), g.entries[&id].state(now));
            clear.insert(key.clone(), !rival);
        }
    }

    let mut events = Vec::new();
    for (key, s) in &states {
        let same_sender = g.chosen.get(key).is_some_and(|id| chosen.get(key) == Some(id));
        if let Some(old) = g.states.get(key).filter(|_| same_sender) {
            if old.in_ear != s.in_ear {
                events.push(EarChange {
                    key: key.clone(),
                    before: old.in_ear,
                    after: s.in_ear,
                    output: g.wanted.get(key).is_some_and(|w| w.output),
                    clear: clear.get(key).copied().unwrap_or(false),
                });
            }
        }
    }
    let changed = states != g.states;
    g.states = states;
    g.chosen = chosen;
    (changed, events)
}

/// Wiedergabe über die Mediensitzungen von Windows (wie die Medientasten).
mod media {
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager as Sessions,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };

    pub fn pause_if_playing() -> bool {
        let r = || -> windows::core::Result<bool> {
            let s = Sessions::RequestAsync()?.join()?.GetCurrentSession()?;
            if s.GetPlaybackInfo()?.PlaybackStatus()? != Status::Playing {
                return Ok(false);
            }
            s.TryPauseAsync()?.join()
        };
        r().unwrap_or(false)
    }

    pub fn play() {
        let r = || -> windows::core::Result<bool> {
            Sessions::RequestAsync()?.join()?.GetCurrentSession()?.TryPlayAsync()?.join()
        };
        let _ = r();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect()
    }

    #[test]
    fn left_primary_in_ears() {
        // Links sendet (0x20), beide im Ohr (0x02, 0x08); L 8, R 6, Etui 8, nichts lädt.
        let r = parse(&hex("07 19 01 27 20 2b 68 08 09 00 00")).unwrap();
        assert_eq!(r.pid, 0x2027);
        assert_eq!(r.left, Some(Pod { level: 85, charging: false }));
        assert_eq!(r.right, Some(Pod { level: 65, charging: false }));
        assert_eq!(r.case, Some(Pod { level: 85, charging: false }));
        assert_eq!((r.in_ear, r.in_case), (2, 0));
    }

    #[test]
    fn right_primary_swaps_sides() {
        // Rechts sendet (0x20 aus): oberes Halbbyte ist links. Einer im Ohr (0x02).
        // Ladeflags 0x5: der sendende (rechts) und das Etui laden; Etui-Wert fehlt.
        let r = parse(&hex("07 19 01 27 20 02 a3 5f 09 00 00")).unwrap();
        assert_eq!(r.left, Some(Pod { level: 100, charging: false }));
        assert_eq!(r.right, Some(Pod { level: 35, charging: true }));
        assert_eq!(r.case, None);
        assert_eq!((r.in_ear, r.in_case), (1, 0));
        // Mitschnitt der eigenen AirPods beim Musikhören: beide im Ohr, Etui nicht gemeldet.
        let r = parse(&hex("07 19 01 27 20 0b 85 8f 10 00 05")).unwrap();
        assert_eq!((r.left.unwrap().level, r.right.unwrap().level, r.case), (85, 55, None));
        assert_eq!((r.in_ear, r.in_case), (2, 0));
    }

    #[test]
    fn in_case() {
        let ears = |h: &str| parse(&hex(h)).map(|r| (r.in_ear, r.in_case)).unwrap();
        // Beide im Etui (0x04, dazu 0x40: der sendende liegt drin).
        assert_eq!(ears("07 19 01 27 20 64 99 49 01 00 00"), (0, 2));
        // Einer im Ohr, einer im Etui (0x10).
        assert_eq!(ears("07 19 01 27 20 12 99 49 01 00 00"), (1, 1));
        // Widersprüchliche Bits: nie mehr als zwei Ohrhörer.
        assert_eq!(ears("07 19 01 27 20 0e 99 49 01 00 00"), (0, 2));
        assert!(parse(&hex("07 19 01 27")).is_none());
        assert!(parse(&hex("10 19 01 27 20 12 99 49 01 00 00")).is_none());
    }
}
