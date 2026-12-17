# Alldock

Schnelleinstellungen für die Windows-11-Taskleiste, als Ersatz für das Flyout von Windows. Ein Klick aufs
Symbol (oder `Strg+Alt+D`) öffnet:

- **Musik**: Titelbild, Pause, vor, zurück, springen; bei mehreren Playern umschaltbar
- **WLAN**: ein/aus, Netze, verbinden mit Kennwort, trennen
- **Bluetooth**: alles aus Bluedock (Akku, verbinden, umbenennen, AirPods)
- **Bildschirmtimer** (aus Ruhedock), **Wach bleiben**, **Mikrofon**, **Nachtlicht**, **Dunkelmodus**, **Screenshot**
- **Helligkeit und Lautstärke** als breite Regler, auch per Mausrad
- **Ton**: Wiedergabegerät, Mikrofon und Lautstärke je App
- Akku mit Restzeit, Sperren, Einstellungen

Installieren: `powershell -ExecutionPolicy Bypass -File install.ps1`

## Aufbau

Tauri 2: Rust-Kern in `src/`, Oberfläche in `ui/` ohne Build-Schritt.

| Datei | Inhalt |
| --- | --- |
| `src/main.rs` | Fenster, Taskleiste, Befehle. `dock_loop` und `media_loop` laufen nur bei offenem Fenster |
| `src/sound.rs` | Core Audio: Lautstärke, Geräte, Apps |
| `src/media.rs` | Mediensitzungen von Windows |
| `src/wifi.rs` | wlanapi; Netzliste und Suche zählen für Windows als Standortzugriff, deshalb nur in der WLAN-Ansicht |
| `src/system.rs` | Helligkeit (WMI), Akku, Nachtlicht, Dunkelmodus, Wach bleiben |
| `src/saver.rs` | Bildschirmschoner, aus Ruhedock |
| `src/bt.rs`, `audio.rs`, `pods.rs`, `aap.rs`, `win.rs`, `settings.rs` | aus Bluedock |
| `ui/app.js`, `app.css` | Bluetooth, Einstellungen, Menü, Meldungen (Bluedock) |
| `ui/dock.js`, `dock.css` | Startseite und die übrigen Ansichten |

Das Nachtlicht hat keine offizielle Schnittstelle; `system.rs` ändert den Datensatz in der Registry und
blendet die Kachel aus, wenn dessen Aufbau nicht passt.

Beim ersten Start übernimmt Alldock Gerätenamen und Vorlieben aus `%APPDATA%\Bluedock\settings.json`.

## Prüfen

`alldock.exe --dump` gibt alles aus, was Alldock sieht, `--state` nur die Werte der Startseite (ohne Standortzugriff). `--show --nohide` öffnet das Fenster und lässt es offen.
`ui/index.html` im Browser zeigt Testdaten (`?view=wifi|sound|saver|main|settings`, `?nomedia`, `?nowifi`, `?muted`,
`?noloc`, dazu die Schalter aus Bluedock). Nach Änderungen an `ui/` vor dem Bauen `touch src/*.rs ui/*`.
