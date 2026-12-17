//! Was gerade läuft: Mediensitzungen von Windows (Spotify, Browser, Player), wie die Medientasten.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::core::HSTRING;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Sessions,
    GlobalSystemMediaTransportControlsSessionMediaProperties as Props,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::DataReader;

#[derive(Serialize, Clone, PartialEq, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Media {
    /// App-Kennung der Sitzung, für die Befehle.
    pub id: String,
    pub app: String,
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub can_next: bool,
    pub can_prev: bool,
    pub can_seek: bool,
    /// Stand in ms und der Zeitpunkt (Unix-ms), zu dem er galt. Die Oberfläche rechnet selbst weiter.
    pub position: i64,
    pub position_at: i64,
    pub duration: i64,
    /// Kennung des Titelbilds, 0 ohne Bild.
    pub cover: u64,
    /// Weitere Sitzungen, zwischen denen man umschalten kann: (Kennung, Name).
    pub others: Vec<(String, String)>,
}

#[derive(Default)]
struct Cover {
    track: u64,
    since: Option<Instant>,
    id: u64,
    url: String,
}

#[derive(Default)]
pub struct Reader {
    manager: Mutex<Option<Sessions>>,
    /// Von Hand gewählte Sitzung.
    chosen: Mutex<Option<String>>,
    cover: Mutex<Cover>,
}

type R<T> = windows::core::Result<T>;

impl Reader {
    fn sessions(&self) -> R<Vec<(String, Session)>> {
        let mut m = self.manager.lock().unwrap();
        if m.is_none() {
            *m = Some(Sessions::RequestAsync()?.join()?);
        }
        let list = m.as_ref().unwrap().GetSessions()?;
        Ok(list.into_iter().filter_map(|s| Some((s.SourceAppUserModelId().ok()?.to_string(), s))).collect())
    }

    fn find(&self, id: &str) -> R<Session> {
        self.sessions()?
            .into_iter()
            .find(|(i, _)| i == id)
            .map(|(_, s)| s)
            .ok_or_else(|| windows::core::Error::new(windows::core::HRESULT(-1), "Die Wiedergabe ist beendet"))
    }

    /// `None`, wenn nichts da ist, was sich steuern ließe.
    pub fn read(&self) -> Option<Media> {
        let list = self.sessions().ok()?;
        let playing = |s: &Session| {
            s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).map(|s| s == Status::Playing).unwrap_or(false)
        };
        let chosen = self.chosen.lock().unwrap().clone();
        let current = self
            .manager
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|m| m.GetCurrentSession().ok())
            .and_then(|s| s.SourceAppUserModelId().ok())
            .map(|s| s.to_string());
        // Reihenfolge: von Hand gewählt, spielt gerade, zuletzt benutzt, Rest. Sitzungen ohne Titel
        // (stille Seiten, Vorschauen) zählen nicht, sonst verdecken sie die richtige.
        let mut order: Vec<&(String, Session)> = list.iter().collect();
        order.sort_by_key(|(id, s)| {
            if chosen.as_ref() == Some(id) {
                0
            } else if playing(s) {
                1
            } else if current.as_ref() == Some(id) {
                2
            } else {
                3
            }
        });
        let text = |t: R<HSTRING>| t.map(|t| t.to_string().trim().to_string()).unwrap_or_default();
        let titled: Vec<(&String, &Session, Props, String)> = order
            .into_iter()
            .filter_map(|(id, s)| {
                let props = s.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
                let title = text(props.Title());
                (!title.is_empty()).then_some((id, s, props, title))
            })
            .collect();
        let (id, s, props, title) = titled.first()?;
        let (title, artist) = (title.clone(), text(props.Artist()));
        let mut m = Media { id: id.to_string(), app: app_name(id), playing: playing(s), title, artist, ..Default::default() };
        if let Ok(c) = s.GetPlaybackInfo().and_then(|p| p.Controls()) {
            m.can_next = c.IsNextEnabled().unwrap_or(false);
            m.can_prev = c.IsPreviousEnabled().unwrap_or(false);
            m.can_seek = c.IsPlaybackPositionEnabled().unwrap_or(false);
        }
        if let Ok(t) = s.GetTimelineProperties() {
            let ms = |d: R<windows::Foundation::TimeSpan>| d.map(|d| d.Duration / 10_000).unwrap_or(0);
            let start = ms(t.StartTime());
            m.duration = (ms(t.EndTime()) - start).max(0);
            m.position = (ms(t.Position()) - start).max(0);
            // Windows zählt ab 1601 in 100-ns-Schritten.
            m.position_at = t.LastUpdatedTime().map(|d| d.UniversalTime / 10_000 - 11_644_473_600_000).unwrap_or(0);
        }
        m.cover = self.cover_for(&m, props);
        m.others = titled[1..].iter().map(|(i, ..)| (i.to_string(), app_name(i))).collect();
        Some(m)
    }

    /// Das Bild kommt oft erst nach dem Titel, deshalb in den ersten Sekunden mehrmals nachsehen.
    fn cover_for(&self, m: &Media, props: &Props) -> u64 {
        let track = hash(&(&m.id, &m.title, &m.artist));
        let mut c = self.cover.lock().unwrap();
        if c.track != track {
            c.track = track;
            c.since = Some(Instant::now());
        } else if c.since.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            return c.id;
        }
        match read_cover(props) {
            Some(bytes) => {
                let id = (hash(&bytes) >> 12).max(1); // passt verlustfrei in eine JS-Zahl
                if id != c.id {
                    c.id = id;
                    c.url = crate::data_url(mime(&bytes), &bytes);
                }
            }
            // Beim Titelwechsel fehlt es kurz: das alte erst nach einer Sekunde fallen lassen.
            None if c.since.is_some_and(|t| t.elapsed() > Duration::from_secs(1)) => {
                c.id = 0;
                c.url.clear();
            }
            None => {}
        }
        c.id
    }

    pub fn cover(&self) -> String {
        self.cover.lock().unwrap().url.clone()
    }

    pub fn choose(&self, id: String) {
        *self.chosen.lock().unwrap() = Some(id);
    }

    pub fn command(&self, id: &str, what: &str, position: Option<i64>) -> Result<(), String> {
        let run = || -> R<bool> {
            let s = self.find(id)?;
            match what {
                "toggle" => s.TryTogglePlayPauseAsync()?.join(),
                "next" => s.TrySkipNextAsync()?.join(),
                "prev" => s.TrySkipPreviousAsync()?.join(),
                "seek" => {
                    let start = s.GetTimelineProperties()?.StartTime()?.Duration;
                    s.TryChangePlaybackPositionAsync(start + position.unwrap_or(0) * 10_000)?.join()
                }
                _ => Ok(false),
            }
        };
        match run() {
            Ok(true) => Ok(()),
            Ok(false) => Err("Die App nimmt den Befehl gerade nicht an".into()),
            Err(e) => Err(e.message().to_string()),
        }
    }
}

fn hash<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn mime(b: &[u8]) -> &'static str {
    if b.starts_with(&[0xff, 0xd8]) {
        "image/jpeg"
    } else if b.starts_with(b"BM") {
        "image/bmp"
    } else if b.starts_with(b"RIFF") {
        "image/webp"
    } else {
        "image/png"
    }
}

fn read_cover(props: &Props) -> Option<Vec<u8>> {
    let run = || -> R<Vec<u8>> {
        let stream = props.Thumbnail()?.OpenReadAsync()?.join()?;
        let size = stream.Size()?.min(8 << 20) as u32;
        let reader = DataReader::CreateDataReader(&stream)?;
        let n = reader.LoadAsync(size)?.join()?;
        let mut v = vec![0u8; n as usize];
        reader.ReadBytes(&mut v)?;
        Ok(v)
    };
    run().ok().filter(|v| !v.is_empty())
}

/// Lesbarer Name zur App-Kennung, so wie er im Startmenü steht.
fn app_name(id: &str) -> String {
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY};
    static CACHE: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
    let mut cache = CACHE.lock().unwrap();
    if let Some((_, n)) = cache.iter().find(|(i, _)| i == id) {
        return n.clone();
    }
    crate::audio::com_init();
    let shell = || -> R<String> {
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(format!(r"shell:AppsFolder\{id}")), None)?;
            let p = item.GetDisplayName(SIGDN_NORMALDISPLAY)?;
            let s = p.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            Ok(s)
        }
    };
    let name = shell().ok().filter(|s| !s.is_empty()).unwrap_or_else(|| {
        // „C:\…\Player.exe“ oder „Spotify.exe“
        let file = id.rsplit('\\').next().unwrap_or(id);
        file.strip_suffix(".exe").unwrap_or(file).to_string()
    });
    cache.push((id.to_string(), name.clone()));
    name
}
