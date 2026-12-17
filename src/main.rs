#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod aap;
mod pods;
mod audio;
mod bt;
mod media;
mod saver;
mod settings;
mod sound;
mod system;
mod trayicon;
mod wifi;
mod win;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow, WindowEvent, Wry};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
use windows::Devices::Radios::Radio;
use windows::Foundation::TypedEventHandler;

use bt::Device;
use settings::Settings;

const MARGIN: f64 = 12.0;

#[derive(Serialize, Clone, PartialEq, Default, Debug)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    /// Mindestens ein Scan ist gelaufen (vorher zeigt die Oberfläche Platzhalter).
    scanned: bool,
    /// Ein Bluetooth-Adapter ist vorhanden.
    adapter: bool,
    radio_on: bool,
    devices: Vec<Device>,
    /// Der AAP-Treiber ist installiert (Geräuschkontrolle für AirPods).
    aap_driver: bool,
}

/// Alles außer Bluetooth und Musik, was die Startseite zeigt.
#[derive(Serialize, Clone, PartialEq, Default, Debug)]
#[serde(rename_all = "camelCase")]
struct Dock {
    sound: sound::Sound,
    wifi: wifi::Wifi,
    /// `None`, wenn sich kein Bildschirm steuern lässt.
    brightness: Option<u8>,
    battery: Option<system::Battery>,
    night: Option<bool>,
    dark: bool,
    awake: bool,
    saver: saver::Saver,
}

impl Dock {
    fn read() -> Dock {
        Dock {
            sound: sound::read(),
            wifi: wifi::read(),
            brightness: system::brightness(),
            battery: system::battery(),
            night: system::night_light(),
            dark: system::dark_mode(),
            awake: system::awake(),
            saver: saver::read(),
        }
    }
}

/// Weckt die Hintergrundschleifen. Sie laufen nur im Takt, solange das Fenster offen ist.
#[derive(Default)]
struct Gate {
    state: Mutex<(bool, u64)>,
    cv: Condvar,
}

impl Gate {
    fn set_open(&self, open: bool) {
        let mut s = self.state.lock().unwrap();
        s.0 = open;
        s.1 += 1;
        self.cv.notify_all();
    }

    fn poke(&self) {
        self.state.lock().unwrap().1 += 1;
        self.cv.notify_all();
    }

    /// Wartet bis zum nächsten Takt, zum nächsten Öffnen oder bis jemand anstößt.
    fn wait(&self, seen: &mut u64, tick: Duration) {
        let s = self.state.lock().unwrap();
        let s = if s.1 != *seen {
            s
        } else if s.0 {
            self.cv.wait_timeout_while(s, tick, |s| s.1 == *seen).unwrap().0
        } else {
            self.cv.wait_while(s, |s| s.1 == *seen).unwrap()
        };
        *seen = s.1;
    }
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    use base64::Engine;
    format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
}

struct Core {
    gate: Gate,
    dock: Mutex<Dock>,
    media: media::Reader,
    playing: Mutex<Option<media::Media>>,
    app: OnceLock<AppHandle>,
    tx: Mutex<Sender<()>>,
    snap: Mutex<Snapshot>,
    audio: Mutex<audio::AudioScan>,
    tracker: Mutex<bt::Tracker>,
    radio: Mutex<Option<(Radio, i64)>>,
    settings: Mutex<Settings>,
    history: Mutex<HashMap<String, i64>>,
    prev_connected: Mutex<HashSet<String>>,
    warned: Mutex<HashSet<String>>,
    tray: Mutex<Option<TrayIcon>>,
    tray_state: Mutex<Option<(trayicon::IconState, String)>>,
    radio_item: Mutex<Option<MenuItem<Wry>>>,
    /// Inhaltshöhe der Oberfläche in CSS-Pixeln.
    height: Mutex<f64>,
    area: Mutex<Option<win::Area>>,
    last_hide: Mutex<Option<Instant>>,
    refreshing: Mutex<()>,
    nohide: bool,
    /// Hat Windows den Acrylic-Hintergrund angenommen?
    acrylic: std::sync::atomic::AtomicBool,
    /// Zuletzt ans Fenster gegebene Tönung (dunkel = true).
    dark: Mutex<Option<bool>>,
    /// AirPods-Steuerung über den AAP-Treiber.
    aap: Arc<aap::Manager>,
    /// AirPods ohne Treiber: Akku und Ohrerkennung aus der BLE-Werbung.
    pods: Arc<pods::Manager>,
}

/// Erscheinungsbild wie die Flyouts von Windows: folgt dem Windows-Modus (Taskleiste)
/// und der Akzentfarbe aus den Personalisierungseinstellungen.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Theme {
    light: bool,
    accent: String,
    accent_text: String,
    on_accent: String,
    acrylic: bool,
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl Core {
    fn app(&self) -> &AppHandle {
        self.app.get().expect("App gestartet")
    }

    fn window(&self) -> Option<WebviewWindow> {
        self.app().get_webview_window("main")
    }

    fn request_refresh(&self) {
        let _ = self.tx.lock().unwrap().send(());
    }

    fn display_name(&self, d: &Device) -> String {
        self.settings
            .lock()
            .unwrap()
            .devices
            .get(&d.key)
            .and_then(|p| p.alias.clone())
            .filter(|a| !a.trim().is_empty())
            .unwrap_or_else(|| d.name.clone())
    }

    fn radio_state(self: &Arc<Self>) -> (bool, bool) {
        let mut slot = self.radio.lock().unwrap();
        if slot.is_none() {
            if let Some(r) = win::bt_radio() {
                let me = self.clone();
                let token = r
                    .StateChanged(&TypedEventHandler::new(move |_, _| {
                        me.request_refresh();
                        Ok(())
                    }))
                    .unwrap_or_default();
                *slot = Some((r, token));
            }
        }
        match slot.as_ref() {
            Some((r, _)) => (true, win::radio_on(r)),
            None => (false, false),
        }
    }

    /// Liest alles neu ein und meldet Änderungen an Oberfläche und Taskleiste.
    fn refresh_now(self: &Arc<Self>) {
        let _guard = self.refreshing.lock().unwrap();
        let mut devs = bt::scan();
        let keys: Vec<String> = devs.iter().map(|d| d.key.clone()).collect();
        let audio_scan = audio::scan(&keys);
        {
            let mut tr = self.tracker.lock().unwrap();
            let me = self.clone();
            tr.sync(&devs, move || me.request_refresh());
            for d in &mut devs {
                if let Some(c) = tr.connected(&d.key) {
                    d.connected = c;
                }
            }
        }
        let (adapter, radio_on) = self.radio_state();
        let now = now_ms();
        {
            let mut hist = self.history.lock().unwrap();
            let mut prev = self.prev_connected.lock().unwrap();
            let mut dirty = false;
            for d in &mut devs {
                let was = prev.contains(&d.key);
                if d.connected || was {
                    // Beim Verbinden und beim Trennen den Zeitpunkt festhalten.
                    if d.connected != was {
                        hist.insert(d.key.clone(), now);
                        dirty = true;
                    }
                }
                if let Some(a) = audio_scan.devices.get(&d.key) {
                    d.audio = !a.filters.is_empty();
                    d.output = d.connected
                        && audio_scan.default_output.as_ref().is_some_and(|o| a.outputs.contains(o));
                }
                let mine = hist.get(&d.key).copied();
                d.last_connected = match (d.last_connected, mine) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                if d.connected {
                    d.last_connected = Some(now);
                }
                if !radio_on {
                    d.connected = false;
                    d.output = false;
                }
            }
            *prev = devs.iter().filter(|d| d.connected).map(|d| d.key.clone()).collect();
            if dirty {
                settings::save_history(&hist);
            }
        }
        devs.sort_by(|a, b| a.key.cmp(&b.key));
        *self.audio.lock().unwrap() = audio_scan;

        let apple: Vec<String> = devs.iter().filter(|d| d.apple && d.connected).map(|d| d.key.clone()).collect();
        self.aap.sync(&apple);
        let pods: Vec<(String, Option<u16>, bool)> = devs
            .iter()
            .filter(|d| d.apple && d.connected)
            .map(|d| (d.key.clone(), d.apple_pid, d.output))
            .collect();
        self.pods.sync(&pods);
        let aap_driver = self.aap.driver();

        let snap = Snapshot { scanned: true, adapter, radio_on, devices: devs, aap_driver };
        let changed = {
            let mut cur = self.snap.lock().unwrap();
            // Die Zeitangabe verbundener Geräte läuft mit, zählt aber nicht als Änderung.
            let strip = |s: &Snapshot| {
                let mut s = s.clone();
                for d in &mut s.devices {
                    if d.connected {
                        d.last_connected = None;
                    }
                }
                s
            };
            let changed = strip(&cur) != strip(&snap);
            *cur = snap.clone();
            changed
        };
        if changed {
            let _ = self.app().emit("snapshot", &snap);
        }
        self.update_tray(&snap);
        self.check_battery(&snap);
    }

    fn update_tray(&self, snap: &Snapshot) {
        let threshold = self.settings.lock().unwrap().low_battery;
        let connected: Vec<&Device> = snap.devices.iter().filter(|d| d.connected).collect();
        let low = threshold > 0
            && connected.iter().any(|d| d.battery.is_some_and(|b| (b as u32) <= threshold));
        let state = trayicon::IconState {
            low_battery: low,
            light_taskbar: win::taskbar_light(),
        };
        let tip = if !snap.adapter {
            "Kein Bluetooth-Adapter".to_string()
        } else if !snap.radio_on {
            "Bluetooth ist aus".to_string()
        } else if connected.is_empty() {
            "Bluetooth · nichts verbunden".to_string()
        } else {
            let mut lines: Vec<String> = connected
                .iter()
                .map(|d| match d.battery {
                    Some(b) => format!("{} · {} %", self.display_name(d), b),
                    None => self.display_name(d),
                })
                .collect();
            lines.sort();
            let mut t = lines.join("\n");
            if t.chars().count() > 120 {
                t = t.chars().take(117).collect::<String>() + "…";
            }
            t
        };
        let mut last = self.tray_state.lock().unwrap();
        if last.as_ref() == Some(&(state, tip.clone())) {
            return;
        }
        if let Some(tray) = self.tray.lock().unwrap().as_ref() {
            let size = tray_size();
            let _ = tray.set_icon(Some(Image::new_owned(trayicon::render(size, state), size, size)));
            let _ = tray.set_tooltip(Some(tip.as_str()));
        }
        if let Some(item) = self.radio_item.lock().unwrap().as_ref() {
            let _ = item.set_text(if snap.radio_on { "Bluetooth ausschalten" } else { "Bluetooth einschalten" });
            let _ = item.set_enabled(snap.adapter);
        }
        *last = Some((state, tip));
    }

    fn check_battery(&self, snap: &Snapshot) {
        let threshold = self.settings.lock().unwrap().low_battery;
        let mut warned = self.warned.lock().unwrap();
        for d in &snap.devices {
            let low = threshold > 0 && d.connected && d.battery.is_some_and(|b| (b as u32) <= threshold);
            if low && !warned.contains(&d.key) {
                warned.insert(d.key.clone());
                let _ = win::toast(&self.display_name(d), &format!("Akku bei {} %", d.battery.unwrap_or(0)));
            } else if !d.connected || d.battery.is_some_and(|b| (b as u32) > threshold + 5) {
                warned.remove(&d.key);
            }
        }
    }

    fn device(&self, key: &str) -> Option<Device> {
        self.snap.lock().unwrap().devices.iter().find(|d| d.key == key).cloned()
    }

    /// Schneller Statusblick ohne vollständigen Scan (für Warteschleifen).
    fn is_connected(&self, key: &str) -> bool {
        if let Some(c) = self.tracker.lock().unwrap().connected(key) {
            return c;
        }
        bt::scan().iter().any(|d| d.key == key && d.connected)
    }

    fn wait_for(&self, key: &str, want: bool, timeout: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.is_connected(key) == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        self.is_connected(key) == want
    }

    // ------------------------------------------------------------ Fenster

    fn scale(&self) -> f64 {
        self.window().and_then(|w| w.scale_factor().ok()).unwrap_or(1.0)
    }

    fn max_height(&self) -> f64 {
        let work = match self.area.lock().unwrap().as_ref() {
            Some(a) => a.work,
            None => {
                let (x, y) = win::cursor();
                win::area_at(x, y).work
            }
        };
        let h = (work.bottom - work.top) as f64 / self.scale();
        (h - 2.0 * MARGIN).min(760.0)
    }

    fn place(&self) {
        let Some(w) = self.window() else { return };
        let Ok(hwnd) = w.hwnd() else { return };
        let scale = self.scale();
        let max_h = self.max_height();
        let css_h = (*self.height.lock().unwrap()).clamp(120.0, max_h);
        let area = self.area.lock().unwrap();
        let Some(area) = area.as_ref() else { return };
        let pw = (360.0 * scale).round() as i32;
        // Windows zieht oben und unten einen unsichtbaren Rand ab; ohne Ausgleich fehlt der Fußzeile ein Streifen.
        let frame = match (w.outer_size(), w.inner_size()) {
            (Ok(o), Ok(i)) => o.height.saturating_sub(i.height) as i32,
            _ => 0,
        };
        let ph = (css_h * scale).round() as i32 + frame;
        let (x, y) = win::flyout_rect(area, pw, ph, (MARGIN * scale).round() as i32);
        win::place(windows::Win32::Foundation::HWND(hwnd.0 as _), x, y, pw, ph);
    }

    fn theme(&self) -> Theme {
        let light = win::taskbar_light();
        if let Some(w) = self.window() {
            let mut last = self.dark.lock().unwrap();
            if *last != Some(!light) {
                if let Ok(h) = w.hwnd() {
                    win::set_dark(windows::Win32::Foundation::HWND(h.0 as _), !light);
                }
                *last = Some(!light);
            }
        }
        // Wie WinUI: im dunklen Modus Akzent Hell 2 mit schwarzer Schrift, im hellen Akzent Dunkel 1 mit weißer.
        let pal = win::accent_palette();
        let (accent, text, fallback) = if light { (4, 5, ["#005fb8", "#003e92"]) } else { (1, 0, ["#60cdff", "#99ebff"]) };
        Theme {
            light,
            accent: pal.map(|p| hex(p[accent])).unwrap_or_else(|| fallback[0].into()),
            accent_text: pal.map(|p| hex(p[text])).unwrap_or_else(|| fallback[1].into()),
            on_accent: if light { "#ffffff".into() } else { "#000000".into() },
            // Sind die Transparenzeffekte aus, zeigt Windows auch seine Flyouts einfarbig.
            acrylic: self.acrylic.load(std::sync::atomic::Ordering::Relaxed) && win::transparency_enabled(),
        }
    }

    fn show(self: &Arc<Self>, anchor: Option<(i32, i32)>) {
        let Some(w) = self.window() else { return };
        let (x, y) = anchor.unwrap_or_else(win::cursor);
        *self.area.lock().unwrap() = Some(win::area_at(x, y));
        let theme = self.theme();
        self.place();
        let _ = w.emit("shown", serde_json::json!({ "maxHeight": self.max_height(), "theme": theme }));
        let _ = w.show();
        let _ = w.set_focus();
        self.gate.set_open(true);
        self.request_refresh();
    }

    fn hide(&self) {
        if let Some(w) = self.window() {
            if w.is_visible().unwrap_or(false) {
                let _ = w.hide();
                let _ = w.emit("hidden", ());
                self.gate.set_open(false);
            }
        }
        *self.last_hide.lock().unwrap() = Some(Instant::now());
    }

    fn toggle(self: &Arc<Self>, anchor: Option<(i32, i32)>) {
        let visible = self.window().and_then(|w| w.is_visible().ok()).unwrap_or(false);
        if visible {
            self.hide();
            return;
        }
        // Der Klick aufs Symbol nimmt dem offenen Fenster zuerst den Fokus und schließt es.
        // Dieser Klick soll es dann nicht gleich wieder öffnen.
        let just_hidden = self
            .last_hide
            .lock()
            .unwrap()
            .is_some_and(|t| t.elapsed() < Duration::from_millis(400));
        if !just_hidden {
            self.show(anchor);
        }
    }

    fn apply_hotkey(&self, on: bool) {
        let gs = self.app().global_shortcut();
        let sc = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyD);
        if on {
            if !gs.is_registered(sc) {
                let _ = gs.register(sc);
            }
        } else if gs.is_registered(sc) {
            let _ = gs.unregister(sc);
        }
    }
}

fn tray_size() -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
    let s = unsafe { GetSystemMetrics(SM_CXSMICON) };
    if s > 0 { s as u32 } else { 16 }
}

fn dock_loop(core: Arc<Core>) {
    audio::com_init();
    let mut seen = 0;
    loop {
        let now = Dock::read();
        let changed = {
            let mut cur = core.dock.lock().unwrap();
            let changed = *cur != now;
            *cur = now.clone();
            changed
        };
        if changed {
            let _ = core.app().emit("dock", &now);
        }
        core.gate.wait(&mut seen, Duration::from_millis(500));
    }
}

/// Eigene Schleife: Eine hängende Musik-App soll die Regler nicht mit anhalten.
fn media_loop(core: Arc<Core>) {
    audio::com_init();
    let mut seen = 0;
    loop {
        let now = core.media.read();
        let changed = {
            let mut cur = core.playing.lock().unwrap();
            let changed = *cur != now;
            *cur = now.clone();
            changed
        };
        if changed {
            let _ = core.app().emit("media", &now);
        }
        core.gate.wait(&mut seen, Duration::from_millis(600));
    }
}

fn refresh_loop(core: Arc<Core>, rx: Receiver<()>) {
    audio::com_init();
    while rx.recv().is_ok() {
        // Kurz sammeln: Windows meldet eine Verbindung oft in mehreren Schritten.
        std::thread::sleep(Duration::from_millis(150));
        while rx.try_recv().is_ok() {}
        core.refresh_now();
    }
}

// ---------------------------------------------------------------- Befehle

type CoreState<'a> = State<'a, Arc<Core>>;

#[tauri::command]
fn snapshot(core: CoreState) -> Snapshot {
    core.snap.lock().unwrap().clone()
}

// `async` heißt hier nur: nicht auf dem Oberflächen-Thread, die Windows-Aufrufe können kurz blockieren.

#[tauri::command]
fn dock_state(core: CoreState) -> Dock {
    core.dock.lock().unwrap().clone()
}

#[tauri::command]
fn media_state(core: CoreState) -> Option<media::Media> {
    core.playing.lock().unwrap().clone()
}

#[tauri::command]
fn cover(core: CoreState) -> String {
    core.media.cover()
}

#[tauri::command(async)]
fn media_command(core: CoreState, id: String, what: String, position: Option<i64>) -> Result<(), String> {
    audio::com_init();
    let r = core.media.command(&id, &what, position);
    core.gate.poke();
    r
}

#[tauri::command]
fn media_choose(core: CoreState, id: String) {
    core.media.choose(id);
    core.gate.poke();
}

#[tauri::command(async)]
fn set_volume(value: u8) -> Result<(), String> {
    sound::set_volume(value)
}

#[tauri::command(async)]
fn set_brightness(value: u8) -> Result<(), String> {
    system::set_brightness(value)
}

#[tauri::command(async)]
fn set_endpoint(core: CoreState, id: String) -> Result<(), String> {
    let r = audio::set_default_output(&id);
    core.gate.poke();
    core.request_refresh();
    r
}

#[tauri::command(async)]
fn app_volumes() -> Vec<sound::AppVolume> {
    sound::apps()
}

#[tauri::command(async)]
fn set_app_volume(key: String, volume: Option<u8>, muted: Option<bool>) -> Result<(), String> {
    sound::set_app(&key, volume, muted)
}

/// Schalter der Startseite.
#[tauri::command(async)]
fn set_switch(core: CoreState, what: String, on: bool) -> Result<(), String> {
    let r = match what.as_str() {
        "mute" => sound::set_mute(on),
        "mic" => sound::set_mic_mute(on),
        "night" => system::set_night_light(on),
        "dark" => system::set_dark_mode(on),
        "awake" => system::set_awake(on),
        "saver" => saver::set_enabled(on),
        "wifi" => win::set_radio(win::RadioKind::WiFi, on),
        _ => Err("Unbekannter Schalter".into()),
    };
    if what == "dark" && r.is_ok() {
        // Farben sofort nachziehen, nicht erst beim nächsten Öffnen.
        let _ = core.app().emit("theme", core.theme());
        *core.tray_state.lock().unwrap() = None;
        let snap = core.snap.lock().unwrap().clone();
        core.update_tray(&snap);
    }
    core.gate.poke();
    r
}

#[tauri::command(async)]
fn set_saver(core: CoreState, seconds: u32) -> Result<(), String> {
    saver::set_seconds(seconds)?;
    if !saver::read().enabled {
        saver::set_enabled(true)?;
    }
    core.gate.poke();
    Ok(())
}

#[tauri::command]
fn run(core: CoreState, what: String) {
    core.hide();
    std::thread::spawn(move || {
        // Das Fenster soll weg sein, bevor der Bildschirm fotografiert, gesperrt oder schwarz wird.
        std::thread::sleep(Duration::from_millis(if what == "saver" { 800 } else { 250 }));
        match what.as_str() {
            "saver" => saver::start_now(),
            "lock" => system::lock(),
            "screenshot" => win::shell_open("ms-screenclip:"),
            _ => {}
        }
    });
}

#[tauri::command(async)]
fn wifi_list() -> Result<Vec<wifi::Network>, String> {
    wifi::list()
}

#[tauri::command(async)]
fn wifi_scan() -> Result<(), String> {
    wifi::scan()
}

#[tauri::command]
async fn wifi_connect(core: CoreState<'_>, ssid: String, password: Option<String>) -> Result<(), String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let r = wifi::connect(&ssid, password.as_deref());
        core.gate.poke();
        r
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(async)]
fn wifi_disconnect(core: CoreState) -> Result<(), String> {
    let r = wifi::disconnect();
    core.gate.poke();
    r
}

#[tauri::command]
fn get_settings(core: CoreState) -> Settings {
    let mut s = core.settings.lock().unwrap().clone();
    s.autostart = win::autostart_enabled();
    s
}

#[tauri::command]
fn save_settings(core: CoreState, settings: Settings) -> Result<(), String> {
    let prev = core.settings.lock().unwrap().clone();
    if settings.autostart != win::autostart_enabled() {
        win::set_autostart(settings.autostart)?;
    }
    if settings.hotkey != prev.hotkey {
        core.apply_hotkey(settings.hotkey);
    }
    core.pods.set_pause(settings.pods_pause);
    settings::save(&settings)?;
    *core.settings.lock().unwrap() = settings;
    *core.tray_state.lock().unwrap() = None;
    let snap = core.snap.lock().unwrap().clone();
    core.update_tray(&snap);
    Ok(())
}

#[tauri::command]
async fn connect(core: CoreState<'_>, key: String) -> Result<(), String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        audio::com_init();
        if !core.snap.lock().unwrap().radio_on {
            win::set_radio(win::RadioKind::Bluetooth, true)?;
            let start = Instant::now();
            while !core.radio_state().1 && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(200));
            }
            std::thread::sleep(Duration::from_millis(600));
            core.refresh_now();
        }
        let dev = core.device(&key).ok_or("Gerät nicht gefunden")?;
        let audio_dev = core.audio.lock().unwrap().devices.get(&key).cloned();
        match audio_dev {
            Some(a) if !a.filters.is_empty() => {
                audio::set_connected(&a, true)?;
            }
            // Die Dienstabfrage blockiert bis zu 13 s, wenn das Gerät aus ist. Sie läuft nebenher,
            // damit die Oberfläche nach höchstens 12 s eine Antwort hat.
            _ => {
                let (le, addr) = (dev.le, dev.addr_u64());
                std::thread::spawn(move || {
                    let _ = if le { bt::page_le(addr) } else { bt::page_classic(addr) };
                });
            }
        }
        let ok = core.wait_for(&key, true, Duration::from_secs(12));
        core.request_refresh();
        if ok { Ok(()) } else { Err("Nicht erreichbar".into()) }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn disconnect(core: CoreState<'_>, key: String) -> Result<(), String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        audio::com_init();
        let dev = core.device(&key).ok_or("Gerät nicht gefunden")?;
        let audio_dev = core.audio.lock().unwrap().devices.get(&key).cloned();
        let mut done = false;
        if let Some(a) = audio_dev.filter(|a| !a.filters.is_empty()) {
            if audio::set_connected(&a, false).is_ok() {
                done = core.wait_for(&key, false, Duration::from_millis(2500));
            }
        }
        if !done && !dev.le {
            win::disconnect_classic(dev.addr_u64())?;
            done = core.wait_for(&key, false, Duration::from_secs(6));
        }
        core.request_refresh();
        if done { Ok(()) } else { Err("Verbindung besteht weiter".into()) }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_radio(core: CoreState<'_>, on: bool) -> Result<(), String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let r = win::set_radio(win::RadioKind::Bluetooth, on);
        core.request_refresh();
        r
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_output(core: CoreState<'_>, key: String) -> Result<(), String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let out = core
            .audio
            .lock()
            .unwrap()
            .devices
            .get(&key)
            .and_then(|a| a.outputs.first().cloned())
            .ok_or("Keine Audioausgabe")?;
        let r = audio::set_default_output(&out);
        core.request_refresh();
        r
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn unpair(core: CoreState<'_>, key: String) -> Result<(), String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let dev = core.device(&key).ok_or("Gerät nicht gefunden")?;
        let r = bt::unpair(&dev);
        std::thread::sleep(Duration::from_millis(400));
        core.request_refresh();
        r
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn refresh(core: CoreState) {
    core.request_refresh();
}

#[tauri::command]
fn fit(core: CoreState, height: f64) {
    *core.height.lock().unwrap() = height;
    if core.window().and_then(|w| w.is_visible().ok()).unwrap_or(false) {
        core.place();
    }
}

#[tauri::command]
fn limits(core: CoreState) -> f64 {
    core.max_height()
}

#[tauri::command]
fn theme(core: CoreState) -> Theme {
    core.theme()
}

#[tauri::command]
fn quit(core: CoreState) {
    core.aap.shutdown();
    core.pods.shutdown();
    core.app().exit(0);
}

#[tauri::command]
fn pods_state(core: CoreState) -> HashMap<String, pods::State> {
    core.pods.states()
}

#[tauri::command]
fn aap_state(core: CoreState) -> HashMap<String, aap::State> {
    core.aap.states()
}

#[tauri::command]
fn aap_noise(core: CoreState, key: String, mode: u8) -> Result<(), String> {
    core.aap.set_noise(&key, mode)
}

#[tauri::command]
fn aap_conversation(core: CoreState, key: String, on: bool) -> Result<(), String> {
    core.aap.set_conversation(&key, on)
}

#[tauri::command]
fn aap_adaptive(core: CoreState, key: String, level: u8) -> Result<(), String> {
    core.aap.set_adaptive(&key, level)
}

#[tauri::command]
fn hide(core: CoreState) {
    core.hide();
}

#[tauri::command]
fn open(core: CoreState, what: String) {
    let target = match what.as_str() {
        "add" => "ms-settings-connectabledevices:devicediscovery",
        "sound" => "ms-settings:sound",
        "wifi" => "ms-settings:network-wifi",
        "wifi-networks" => "ms-availablenetworks:",
        "location" => "ms-settings:privacy-location",
        "power" => "ms-settings:powersleep",
        "saver" => {
            core.hide();
            let _ = std::process::Command::new("control.exe").arg("desk.cpl,,@screensaver").spawn();
            return;
        }
        _ => "ms-settings:bluetooth",
    };
    core.hide();
    win::shell_open(target);
}

// ---------------------------------------------------------------- Start

fn dump() {
    audio::com_init();
    println!("{:#?}", Dock::read());
    println!("Musik: {:#?}", media::Reader::default().read());
    for a in sound::apps() {
        println!("App: {} {} % stumm={} aktiv={} Symbol={}", a.name, a.volume, a.muted, a.active, a.icon.is_some());
    }
    match wifi::list() {
        Ok(l) => l.iter().for_each(|n| println!("{n:?}")),
        Err(e) => println!("WLAN: {e}"),
    }
    let devs = bt::scan();
    let keys: Vec<String> = devs.iter().map(|d| d.key.clone()).collect();
    let a = audio::scan(&keys);
    let mut tr = bt::Tracker::default();
    tr.sync(&devs, || {});
    let radio = win::bt_radio().map(|r| win::radio_on(&r));
    let mut out = String::new();
    out += &format!("radio: {radio:?}\ndefault output: {:?}\n", a.default_output);
    let mut devs = devs;
    devs.sort_by(|x, y| x.name.cmp(&y.name));
    for d in &devs {
        let au = a.devices.get(&d.key);
        out += &format!(
            "{:<32} {} {:<10} le={} apple={} pnpConn={} winrtConn={:?} bat={:?} last={:?} cod={:?} aep={:?}\n   audio filters={} outputs={}\n",
            d.name,
            d.address,
            d.kind,
            d.le,
            d.apple,
            d.connected,
            tr.connected(&d.key),
            d.battery,
            d.last_connected,
            d.cod.map(|c| format!("{c:#x}")),
            d.aep_id,
            au.map(|x| x.filters.len()).unwrap_or(0),
            au.map(|x| x.outputs.len()).unwrap_or(0),
        );
        if let Some(x) = au {
            for f in &x.filters {
                out += &format!("      {f}\n");
            }
        }
    }
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--out") {
        let _ = std::fs::write(&args[i + 1], &out);
    } else {
        print!("{out}");
    }
}

/// Prüfbefehl: Taskleisten-Symbole in allen Zuständen als PNG ablegen.
fn write_icons(dir: &str) {
    let _ = std::fs::create_dir_all(dir);
    for light in [false, true] {
        for (name, low) in [("normal", false), ("low", true)] {
            for size in [16u32, 24, 32] {
                let st = trayicon::IconState { low_battery: low, light_taskbar: light };
                let rgba = trayicon::render(size, st);
                let mut pm = tiny_skia::Pixmap::new(size, size).unwrap();
                pm.data_mut().copy_from_slice(&rgba);
                let theme = if light { "light" } else { "dark" };
                let _ = pm.save_png(format!("{dir}/{theme}-{name}-{size}.png"));
            }
        }
    }
}

/// Prüfbefehl: Verbindungsversuch ohne Oberfläche, gibt das Ergebnis aus.
fn try_connect(key: &str) {
    audio::com_init();
    let devs = bt::scan();
    let Some(d) = devs.iter().find(|d| d.key == key) else {
        println!("unbekannt: {key}");
        return;
    };
    let keys: Vec<String> = devs.iter().map(|d| d.key.clone()).collect();
    let a = audio::scan(&keys);
    let start = Instant::now();
    let how = match a.devices.get(key) {
        Some(ad) if !ad.filters.is_empty() => format!("audio: {:?}", audio::set_connected(ad, true)),
        _ if d.le => format!("le: {:?}", bt::page_le(d.addr_u64()).map_err(|e| e.message().to_string())),
        _ => format!("classic: {:?}", bt::page_classic(d.addr_u64()).map_err(|e| e.message().to_string())),
    };
    println!("{} ({}) -> {how} nach {:?}", d.name, d.address, start.elapsed());
    let mut ok = false;
    while start.elapsed() < Duration::from_secs(12) {
        if bt::scan().iter().any(|x| x.key == key && x.connected) {
            ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    println!("verbunden: {ok} nach {:?}", start.elapsed());
}

/// Prüfbefehl: Trennen ohne Oberfläche, zeigt den Verbindungsstatus 15 s lang.
fn try_disconnect(key: &str) {
    let addr = u64::from_str_radix(key, 16).unwrap_or(0);
    let start = Instant::now();
    println!("ioctl: {:?}", win::disconnect_classic(addr));
    let mut last = None;
    while start.elapsed() < Duration::from_secs(15) {
        let c = bt::scan().iter().find(|d| d.key == key).map(|d| d.connected);
        if c != last {
            println!("{:>6} ms  verbunden={:?}", start.elapsed().as_millis(), c);
            last = c;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Prüfbefehl: Apple-Werbenachrichten (Proximity Pairing, Typ 0x07) mitlesen.
/// `mode`: "passive" (Vorgabe von Windows), "low" (kurze Latenz) oder "active".
fn scan_apple(secs: u64, mode: &str) {
    use windows::Devices::Bluetooth::Advertisement::{
        BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementScanParameters,
        BluetoothLEAdvertisementWatcher, BluetoothLEScanningMode,
    };
    use windows::Storage::Streams::DataReader;
    let w = BluetoothLEAdvertisementWatcher::new().expect("Watcher");
    let _ = w.SetScanningMode(if mode == "active" { BluetoothLEScanningMode::Active } else { BluetoothLEScanningMode::Passive });
    if mode == "low" {
        let p = BluetoothLEAdvertisementScanParameters::LowLatency().expect("LowLatency");
        println!("LowLatency verlangt: Fenster {:?} Intervall {:?}", p.ScanWindow(), p.ScanInterval());
        println!("Setzen: {:?}", w.SetScanParameters(&p));
    }
    if let Ok(p) = w.ScanParameters() {
        println!("Abtastung: Fenster {:?} Intervall {:?} (je 0,625 ms)", p.ScanWindow(), p.ScanInterval());
    }
    let start = Instant::now();
    let _ = w.Received(&TypedEventHandler::new(
        move |_, args: windows::core::Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
            let Some(a) = args.as_ref() else { return Ok(()) };
            let rssi = a.RawSignalStrengthInDBm().unwrap_or(0);
            let list = a.Advertisement()?.GetManufacturerDataByCompanyId(0x004C)?;
            for md in list {
                let buf = md.Data()?;
                let n = buf.Length()? as usize;
                let r = DataReader::FromBuffer(&buf)?;
                let mut v = vec![0u8; n];
                r.ReadBytes(&mut v)?;
                if let Some(p) = pods::parse(&v) {
                    let hex: Vec<String> = v.iter().take(11).map(|b| format!("{b:02x}")).collect();
                    let pod = |p: Option<aap::Pod>| match p {
                        Some(p) => format!("{}%{}", p.level, if p.charging { "+" } else { "" }),
                        None => "-".into(),
                    };
                    println!(
                        "{:>6} ms {:012x} rssi {:>4}  modell {:04x} farbe {:02x}  L {} R {} Etui {}  im Ohr {} im Etui {}  [{}]",
                        start.elapsed().as_millis(), a.BluetoothAddress().unwrap_or(0), rssi, p.pid, p.color, pod(p.left), pod(p.right), pod(p.case),
                        p.in_ear, p.in_case, hex.join(" ")
                    );
                }
            }
            Ok(())
        },
    ));
    let _ = w.Start();
    if let Ok(p) = w.ScanParameters() {
        println!("Nach dem Start: Fenster {:?} Intervall {:?}", p.ScanWindow(), p.ScanInterval());
    }
    std::thread::sleep(Duration::from_secs(secs));
    let _ = w.Stop();
    println!("Status Watcher: {:?}", w.Status());
}

/// Hört wie die App auf die Werbung der verbundenen AirPods und zeigt jede Änderung.
fn probe_pods(secs: u64) {
    let m = Arc::new(pods::Manager::default());
    let list: Vec<(String, Option<u16>, bool)> = bt::scan()
        .into_iter()
        .filter(|d| d.apple && d.connected)
        .map(|d| (d.key, d.apple_pid, false))
        .collect();
    println!("Verbundene Apple-Kopfhörer: {list:?}");
    m.sync(&list);
    let start = Instant::now();
    let mut last = None;
    while start.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_millis(250));
        let now = m.states();
        if last.as_ref() != Some(&now) {
            println!("{:>6} ms {now:?}", start.elapsed().as_millis());
            last = Some(now);
        }
    }
    m.shutdown();
}

fn installed() -> bool {
    let exe = std::env::current_exe().map(|p| p.display().to_string().to_lowercase()).unwrap_or_default();
    exe.contains(r"\appdata\local\programs\alldock\")
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--state") {
        audio::com_init();
        println!("{:#?}", Dock::read());
        return;
    }
    if args.iter().any(|a| a == "--dump") {
        dump();
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--icons") {
        write_icons(args.get(i + 1).map(String::as_str).unwrap_or("icons-out"));
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--pods") {
        probe_pods(args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(20));
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--scan-apple") {
        scan_apple(
            args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(15),
            args.get(i + 2).map(String::as_str).unwrap_or("passive"),
        );
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--aap") {
        aap::probe(
            args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(10),
            args.get(i + 2).and_then(|s| s.parse().ok()),
        );
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--try-disconnect") {
        try_disconnect(&args.get(i + 1).cloned().unwrap_or_default().to_lowercase());
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--try-connect") {
        try_connect(&args.get(i + 1).cloned().unwrap_or_default().to_lowercase());
        return;
    }
    let show_at_start = args.iter().any(|a| a == "--show");
    let nohide = args.iter().any(|a| a == "--nohide");

    win::set_app_id();
    let first_run = !settings::dir().join("settings.json").exists();
    let (tx, rx) = channel();
    let core = Arc::new(Core {
        app: OnceLock::new(),
        tx: Mutex::new(tx),
        snap: Mutex::new(Snapshot::default()),
        audio: Mutex::new(Default::default()),
        tracker: Mutex::new(Default::default()),
        radio: Mutex::new(None),
        gate: Gate::default(),
        dock: Mutex::new(Dock::default()),
        media: media::Reader::default(),
        playing: Mutex::new(None),
        settings: Mutex::new(settings::load()),
        history: Mutex::new(settings::load_history()),
        prev_connected: Mutex::new(HashSet::new()),
        warned: Mutex::new(HashSet::new()),
        tray: Mutex::new(None),
        tray_state: Mutex::new(None),
        radio_item: Mutex::new(None),
        height: Mutex::new(420.0),
        area: Mutex::new(None),
        last_hide: Mutex::new(None),
        refreshing: Mutex::new(()),
        nohide,
        acrylic: std::sync::atomic::AtomicBool::new(false),
        dark: Mutex::new(None),
        aap: Arc::new(aap::Manager::default()),
        pods: Arc::new(pods::Manager::default()),
    });

    let c_single = core.clone();
    let c_hotkey = core.clone();
    let c_setup = core.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(move |_app, _argv, _cwd| {
            c_single.show(None);
        }))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |_app, _sc, ev| {
                    if ev.state() == ShortcutState::Pressed {
                        c_hotkey.toggle(None);
                    }
                })
                .build(),
        )
        .manage(core.clone())
        .invoke_handler(tauri::generate_handler![
            snapshot,
            get_settings,
            save_settings,
            connect,
            disconnect,
            set_radio,
            set_output,
            unpair,
            refresh,
            fit,
            limits,
            theme,
            hide,
            quit,
            open,
            pods_state,
            aap_state,
            aap_noise,
            aap_conversation,
            aap_adaptive,
            dock_state,
            media_state,
            cover,
            media_command,
            media_choose,
            set_volume,
            set_brightness,
            set_endpoint,
            app_volumes,
            set_app_volume,
            set_switch,
            set_saver,
            run,
            wifi_list,
            wifi_scan,
            wifi_connect,
            wifi_disconnect
        ])
        .setup(move |app| {
            let core = c_setup;
            let _ = core.app.set(app.handle().clone());
            {
                let (c1, c2) = (core.clone(), core.clone());
                core.aap.set_hooks(
                    move || {
                        let _ = c1.app().emit("aap", c1.aap.states());
                    },
                    move || c2.request_refresh(),
                );
                let c3 = core.clone();
                core.pods.set_hook(move || {
                    let _ = c3.app().emit("pods", c3.pods.states());
                });
                core.pods.set_pause(core.settings.lock().unwrap().pods_pause);
            }

            let window = app.get_webview_window("main").expect("Hauptfenster");
            if let Ok(h) = window.hwnd() {
                let dark = !win::taskbar_light();
                let ok = win::style_flyout(windows::Win32::Foundation::HWND(h.0 as _), dark);
                core.acrylic.store(ok, std::sync::atomic::Ordering::Relaxed);
                *core.dark.lock().unwrap() = Some(dark);
            }
            let c = core.clone();
            window.on_window_event(move |e| {
                if let WindowEvent::Focused(false) = e {
                    if !c.nohide {
                        c.hide();
                    }
                }
            });

            // Kontextmenü am Taskleisten-Symbol
            let radio_item = MenuItem::with_id(app, "radio", "Bluetooth ausschalten", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[
                    &MenuItem::with_id(app, "open", "Alldock öffnen", true, None::<&str>)?,
                    &radio_item,
                    &MenuItem::with_id(app, "windows", "Bluetooth-Einstellungen von Windows", true, None::<&str>)?,
                    &PredefinedMenuItem::separator(app)?,
                    &MenuItem::with_id(app, "quit", "Beenden", true, None::<&str>)?,
                ],
            )?;
            *core.radio_item.lock().unwrap() = Some(radio_item);

            let size = tray_size();
            let initial = trayicon::IconState {
                low_battery: false,
                light_taskbar: win::taskbar_light(),
            };
            let c_tray = core.clone();
            let c_menu = core.clone();
            let tray = TrayIconBuilder::with_id("alldock")
                .icon(Image::new_owned(trayicon::render(size, initial), size, size))
                .tooltip("Alldock")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_tray_icon_event(move |_tray, ev| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        position,
                        ..
                    } = ev
                    {
                        c_tray.toggle(Some((position.x as i32, position.y as i32)));
                    }
                })
                .on_menu_event(move |_app, ev| match ev.id().as_ref() {
                    "open" => c_menu.show(None),
                    "radio" => {
                        let on = !c_menu.snap.lock().unwrap().radio_on;
                        let c = c_menu.clone();
                        std::thread::spawn(move || {
                            let _ = win::set_radio(win::RadioKind::Bluetooth, on);
                            c.request_refresh();
                        });
                    }
                    "windows" => win::shell_open("ms-settings:bluetooth"),
                    "quit" => c_menu.app().exit(0),
                    _ => {}
                })
                .build(app)?;
            *core.tray.lock().unwrap() = Some(tray);

            let settings_now = core.settings.lock().unwrap().clone();
            core.apply_hotkey(settings_now.hotkey);

            if installed() {
                let _ = win::ensure_start_menu_shortcut();
                if first_run {
                    let _ = win::set_autostart(true);
                    let _ = settings::save(&settings_now);
                }
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(4));
                    win::promote_tray_icon();
                });
            }

            // Hintergrund: Aktualisieren auf Zuruf, Akku jede Minute.
            let c = core.clone();
            std::thread::spawn(move || refresh_loop(c, rx));
            let c = core.clone();
            std::thread::spawn(move || dock_loop(c));
            // Wechselt die Taskleiste zwischen hell und dunkel, wechselt das Symbol mit.
            let c = core.clone();
            std::thread::spawn(move || saver::watch_theme(|| c.request_refresh()));
            let c = core.clone();
            std::thread::spawn(move || media_loop(c));
            let c = core.clone();
            std::thread::spawn(move || loop {
                c.request_refresh();
                std::thread::sleep(Duration::from_secs(60));
            });

            if show_at_start {
                let c = core.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(900));
                    c.show(None);
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Alldock konnte nicht starten");
}
