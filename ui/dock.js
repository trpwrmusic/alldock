'use strict';
// Startseite, WLAN, Ton und Bildschirmtimer. Teilt sich Zustand, Menü und Meldungen mit app.js (Bluetooth).

st.dock = null;
st.media = null;
st.cover = { id: 0, url: '' };
st.apps = [];
st.wifi = { list: null, error: null, scanning: false, open: null, busy: null, errors: new Map(), draft: '' };
st.pendingSwitch = new Map(); // Schalter → Sollwert, bis Windows ihn meldet

const setHtml = (el, html) => {
  if (el.__html === html) return false;
  // Fokus über das Neuzeichnen retten.
  const fid = el.contains(document.activeElement) ? document.activeElement.dataset.fid : null;
  el.innerHTML = html;
  el.__html = html;
  if (fid) $(`[data-fid="${CSS.escape(fid)}"]`, el)?.focus({ preventScroll: true });
  return true;
};
const fail = (what) => (e) => toast(`${what}: ${errText(e)}`, null, null, { sticky: true });

// ---------------------------------------------------------------- Regler

// Schnelle Folgen von Werten: immer nur einen Aufruf unterwegs, danach gleich den neuesten.
function latest(send) {
  let running = false;
  let next = null;
  return async function push(v) {
    next = v;
    if (running) return;
    running = true;
    while (next !== null) {
      const now = next;
      next = null;
      try {
        await send(now);
      } catch (e) {
        next = null;
        fail('Nicht übernommen')(e);
      }
    }
    running = false;
  };
}

const LEVELS = {
  brightness: {
    label: 'Helligkeit',
    read: (d) => d.brightness,
    write: (d, v) => (d.brightness = v),
    send: latest((value) => api.invoke('set_brightness', { value })),
    icon: () => I.brightness,
  },
  volume: {
    label: 'Lautstärke',
    read: (d) => d.sound.volume,
    write: (d, v) => {
      d.sound.volume = v;
      if (v > 0) d.sound.muted = false;
    },
    send: latest((value) => api.invoke('set_volume', { value })),
    icon: (d) => volumeIcon(d.sound.volume, d.sound.muted),
    mute: true,
  },
};
// Nach dem Ziehen kurz nicht auf (noch alte) Werte von Windows hören.
const held = { brightness: 0, volume: 0 };
const volumeIcon = (v, muted) => (muted ? I.mute : v === 0 ? I.vol0 : v < 34 ? I.vol1 : v < 67 ? I.vol2 : I.vol3);

function renderLevel(el) {
  const key = el.dataset.level;
  const L = LEVELS[key];
  const v = L.read(st.dock);
  el.hidden = v == null;
  if (v == null) return;
  if (!el.firstChild) {
    el.innerHTML = `<div class="level-fill"></div>
      <${L.mute ? 'button data-switch="mute"' : 'div'} class="level-icon"></${L.mute ? 'button' : 'div'}>
      <div class="level-val"></div><input type="range" min="0" max="100" step="1" aria-label="${L.label}">`;
  }
  const muted = !!L.mute && st.dock.sound.muted;
  el.style.setProperty('--p', v);
  el.classList.toggle('over', v > 78);
  el.classList.toggle('muted', muted);
  const ic = $('.level-icon', el);
  setHtml(ic, L.icon(st.dock));
  if (L.mute) {
    ic.setAttribute('aria-pressed', String(muted));
    ic.setAttribute('aria-label', 'Stumm');
    ic.title = muted ? 'Ton einschalten' : 'Stummschalten';
  }
  $('.level-val', el).textContent = muted ? 'Stumm' : pct(v);
  const input = $('input', el);
  if (Number(input.value) !== v) input.value = v;
}
const renderLevels = () => $$('.level').forEach(renderLevel);

function setLevel(key, v) {
  const L = LEVELS[key];
  v = Math.max(0, Math.min(100, Math.round(v)));
  if (!st.dock || L.read(st.dock) == null) return;
  held[key] = Date.now() + 900;
  L.write(st.dock, v);
  renderLevels();
  L.send(v);
}

document.addEventListener('input', (e) => {
  const lv = e.target.closest('.level');
  if (lv) return setLevel(lv.dataset.level, Number(e.target.value));
  if (e.target.matches('.seek')) {
    st.seeking = Number(e.target.value);
    tickMedia();
  }
  if (e.target.matches('[data-app]')) setApp(e.target.dataset.app, { volume: Number(e.target.value) });
});
document.addEventListener('change', (e) => {
  if (!e.target.matches('.seek') || st.seeking == null) return;
  const position = Math.round(st.seeking);
  // Bis der Player den neuen Stand meldet, mit dem gewählten weiterrechnen.
  Object.assign(st.media, { position, positionAt: Date.now() });
  st.sought = { title: st.media.title, position, at: Date.now() };
  st.seeking = null;
  mediaCommand('seek', position);
});
document.addEventListener(
  'wheel',
  (e) => {
    const lv = e.target.closest('.level');
    if (!lv) return;
    e.preventDefault();
    const now = LEVELS[lv.dataset.level].read(st.dock);
    setLevel(lv.dataset.level, now + (e.deltaY < 0 ? 2 : -2));
  },
  { passive: false },
);

// ---------------------------------------------------------------- Startseite

const SAVER_TIMES = [30, 60, 120, 300, 600, 900, 1800, 3600];
const shortTime = (s) => (s < 60 ? [s, 'Sek.'] : s % 3600 === 0 ? [s / 3600, 'Std.'] : s % 60 === 0 ? [s / 60, 'Min.'] : [s, 'Sek.']);

const switchOn = (key) => {
  if (key === 'mic-on') return !switchOn('mic'); // in der Ton-Ansicht: ein statt stumm
  if (st.pendingSwitch.has(key)) return st.pendingSwitch.get(key);
  const d = st.dock;
  return { wifi: d.wifi.on, mute: d.sound.muted, mic: !!d.sound.micMuted, night: !!d.night, dark: d.dark, awake: d.awake, saver: d.saver.enabled }[key];
};

function bigTile({ key, on, icon, title, sub, view, act }) {
  return `<div class="big-tile ${on ? 'on' : ''}">
    <button class="dot ${on ? 'on' : ''}" ${act} role="switch" aria-checked="${on}" aria-label="${title} ein oder aus" title="${on ? 'Ausschalten' : 'Einschalten'}" data-fid="dot-${key}">${icon}</button>
    <button class="big-open" data-view="${view}" data-fid="open-${key}" aria-label="${title} öffnen">
      <span class="big-text"><div>${title}</div><div class="sub">${sub}</div></span>${I.chevronRight}</button></div>`;
}

function renderBig() {
  const { wifi } = st.dock;
  let html = '';
  if (wifi.adapter) {
    const on = switchOn('wifi');
    html += bigTile({
      key: 'wifi', on, icon: on && wifi.ssid ? signalIcon(wifi.signal) : I.wifi, title: 'WLAN', view: 'wifi', act: 'data-switch="wifi"',
      sub: esc(!on ? 'Aus' : wifi.ssid || 'Nicht verbunden'),
    });
  }
  const s = st.snap;
  if (s?.adapter || !s?.scanned) {
    const on = st.radioBusy ? $('#radio').getAttribute('aria-checked') === 'true' : !!s?.radioOn;
    const con = s?.scanned && on ? model().connected : [];
    let sub = on ? 'Nicht verbunden' : 'Aus';
    if (!s?.scanned) sub = '';
    else if (con.length === 1) {
      const p = st.pods[con[0].key];
      const b = con[0].battery ?? (p ? Math.min(...[p.left, p.right].filter(Boolean).map((x) => x.level)) : null);
      sub = `${b != null && Number.isFinite(b) ? I.battery(b) : ''}<span style="overflow:hidden;text-overflow:ellipsis">${esc(nameOf(con[0]))}</span>`;
    } else if (con.length) sub = `${con.length} Geräte`;
    html += bigTile({ key: 'bt', on, icon: I.bluetooth, title: 'Bluetooth', view: 'main', act: 'data-radio', sub });
  }
  setHtml($('#big'), html);
}

function smTile({ key, on, icon, label, attr, toggle = true, val = '', title = '' }) {
  return `<button class="sm-tile ${on ? 'on' : ''}" ${attr} data-fid="sm-${key}" ${toggle ? `aria-pressed="${on}"` : ''} title="${title}">
    <span class="dot">${icon}</span><span>${label}</span><span class="val">${val || (toggle ? (on ? 'Ein' : 'Aus') : '&nbsp;')}</span></button>`;
}

function renderSmall() {
  const d = st.dock;
  const sw = (key) => `data-switch="${key}"`;
  const saverOn = d.saver.enabled && d.saver.chosen;
  const tiles = [
    smTile({ key: 'saver', on: saverOn, icon: I.timer, label: 'Bildschirmtimer', attr: 'data-view="saver"', toggle: false, val: saverOn ? shortTime(d.saver.seconds).join(NNBSP) : 'Aus', title: 'Wann der Bildschirmschoner startet' }),
    smTile({ key: 'awake', on: switchOn('awake'), icon: I.awake, label: 'Wach bleiben', attr: sw('awake'), title: 'Bildschirm und Laptop bleiben an' }),
  ];
  if (d.sound.micMuted != null) {
    const muted = switchOn('mic');
    tiles.push(smTile({ key: 'mic', on: !muted, icon: muted ? I.micOff : I.mic, label: 'Mikrofon', attr: sw('mic'), val: muted ? 'Stumm' : 'Ein', title: muted ? 'Mikrofon einschalten' : 'Mikrofon stummschalten' }));
  }
  if (d.night != null) tiles.push(smTile({ key: 'night', on: switchOn('night'), icon: I.night, label: 'Nachtlicht', attr: sw('night') }));
  tiles.push(
    smTile({ key: 'dark', on: switchOn('dark'), icon: I.dark, label: 'Dunkelmodus', attr: sw('dark') }),
    smTile({ key: 'shot', on: false, icon: I.screenshot, label: 'Screenshot', attr: 'data-run="screenshot"', toggle: false, val: 'Ausschnitt' }),
  );
  setHtml($('#small'), tiles.join(''));
}

function renderOutput() {
  const cur = st.dock.sound.outputs.find((o) => o.current);
  setHtml($('#output'), `${cur ? I.device(cur.kind) : I.mute}<span class="name">${esc(cur ? cur.name : 'Kein Ausgabegerät')}</span>${I.chevronRight}`);
  $('#output').title = 'Wiedergabegerät wählen';
}

function renderBattery() {
  const b = st.dock.battery;
  const el = $('#battery');
  el.style.visibility = b ? '' : 'hidden';
  if (!b) return;
  el.className = 'foot-btn' + (b.plugged ? '' : b.percent <= 10 ? ' crit' : b.percent <= 20 ? ' low' : '');
  let rest = '';
  if (b.charging) rest = 'lädt';
  else if (b.minutes != null) rest = `noch ${Math.floor(b.minutes / 60)}:${String(b.minutes % 60).padStart(2, '0')}${NNBSP}Std.`;
  setHtml(el, `${b.plugged ? I.batteryCharging(b.percent) : I.battery(b.percent)}<span class="num">${pct(b.percent)}</span><span class="sub num">${rest}</span>`);
}

function renderDock() {
  if (!st.dock || !st.settings) return;
  renderBig();
  renderSmall();
  renderLevels();
  renderOutput();
  renderBattery();
  for (const b of $$('.switch[data-switch]')) b.setAttribute('aria-checked', String(!!switchOn(b.dataset.switch)));
  if (st.view === 'sound') renderSound();
  if (st.view === 'wifi') renderWifi();
  renderSaver();
}

async function flip(key) {
  if (st.pendingSwitch.has(key)) return;
  const on = !switchOn(key);
  st.pendingSwitch.set(key, on);
  if (key === 'mute') st.dock.sound.muted = on;
  renderDock();
  try {
    await api.invoke('set_switch', { what: key, on });
  } catch (e) {
    st.pendingSwitch.delete(key);
    fail('Nicht umgeschaltet')(e);
    renderDock();
    return;
  }
  // Windows meldet den neuen Stand gleich; länger als zwei Sekunden wird nicht gehofft.
  const start = Date.now();
  const done = () => {
    st.pendingSwitch.delete(key);
    const ok = switchOn(key) === on;
    if (!ok && Date.now() - start < 2000) {
      st.pendingSwitch.set(key, on);
      setTimeout(done, 100);
    } else renderDock();
  };
  done();
  if (key === 'wifi' && on) setTimeout(scanWifi, 1500);
}

// ---------------------------------------------------------------- Musik

const clock = (ms) => {
  const s = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(s / 3600);
  const mm = String(Math.floor((s % 3600) / 60)).padStart(h ? 2 : 1, '0');
  return `${h ? h + ':' : ''}${mm}:${String(s % 60).padStart(2, '0')}`;
};
function mediaPosition() {
  const m = st.media;
  if (st.seeking != null) return st.seeking;
  const run = m.playing && m.positionAt ? Date.now() - m.positionAt : 0;
  return Math.max(0, Math.min(m.duration || Infinity, m.position + run));
}

function renderMedia() {
  const m = st.media;
  const el = $('#media');
  if (!m) return setHtml(el, '');
  const img = st.cover.id && st.cover.id === m.cover ? st.cover.url : '';
  const app = m.others.length
    ? `<button class="media-app" data-media-apps data-fid="m-app" title="Andere Wiedergabe wählen">${esc(m.app)}${I.chevronDown}</button>`
    : `<div class="media-app">${esc(m.app)}</div>`;
  const btn = (what, icon, label, ok, cls = '') =>
    `<button class="media-btn ${cls}" data-media="${what}" data-fid="m-${what}" aria-label="${label}" title="${label}"${ok ? '' : ' disabled'}>${icon}</button>`;
  const changed = setHtml(el, `<div class="media">
    ${img ? '<div class="media-bg"></div>' : ''}
    <div class="media-top">
      <div class="media-cover">${img ? '' : I.music}</div>
      <div class="media-text">${app}
        <div class="media-title" title="${esc(m.title)}">${esc(m.title)}</div>
        ${m.artist ? `<div class="media-artist">${esc(m.artist)}</div>` : ''}</div>
    </div>
    <div class="media-ctl">
      ${btn('prev', I.prev, 'Zurück', m.canPrev)}${btn('toggle', m.playing ? I.pause : I.play, m.playing ? 'Pause' : 'Wiedergabe', true, 'play')}${btn('next', I.next, 'Weiter', m.canNext)}
      ${m.duration ? `<div class="media-time"><span id="m-pos"></span><input class="seek" type="range" min="0" max="${m.duration}" step="1000" aria-label="Position"${m.canSeek ? '' : ' disabled'}><span>${clock(m.duration)}</span></div>` : ''}
    </div></div>`);
  // Das Bild kommt als Stil dazu, damit die lange Adresse nicht bei jedem Vergleich mitläuft.
  if (img && (changed || el.__img !== st.cover.id)) {
    for (const s of ['.media-bg', '.media-cover']) $(s, el).style.backgroundImage = `url("${img}")`;
  }
  el.__img = img ? st.cover.id : 0;
  tickMedia();
}

function tickMedia() {
  const seek = $('.seek');
  if (!seek || !st.media) return;
  const p = mediaPosition();
  $('#m-pos').textContent = clock(p);
  if (st.seeking == null) seek.value = p;
  seek.style.setProperty('--p', `${(p / st.media.duration) * 100}%`);
}
setInterval(() => st.visible !== false && tickMedia(), 500);

async function onMedia(m) {
  // Manche Player melden einen Sprung erst nach Sekunden; bis dahin gilt die gewählte Stelle.
  const s = st.sought;
  if (m && s && m.title === s.title && m.positionAt < s.at && Date.now() - s.at < 8000) {
    Object.assign(m, { position: s.position, positionAt: s.at });
  }
  st.media = m;
  if (m && m.cover && m.cover !== st.cover.id) {
    const url = await api.invoke('cover').catch(() => '');
    st.cover = { id: m.cover, url };
  }
  renderMedia();
}

function mediaCommand(what, position = null) {
  const m = st.media;
  if (!m) return;
  if (what === 'toggle') {
    const position = mediaPosition();
    Object.assign(m, { playing: !m.playing, position, positionAt: Date.now() });
    renderMedia();
  }
  api.invoke('media_command', { id: m.id, what, position }).catch(fail(m.app));
}

// ---------------------------------------------------------------- Ton

const endpointRow = (e) =>
  `<button class="item ${e.current ? 'cur' : ''}" role="radio" aria-checked="${e.current}" data-endpoint="${esc(e.id)}" data-fid="ep-${esc(e.id)}">
    ${e.kind === 'mic' ? I.mic : I.device(e.kind)}<span class="item-text"><div>${esc(e.name)}</div><div class="sub">${esc(e.sub)}</div></span>${e.current ? I.check : ''}</button>`;

function renderSound() {
  const s = st.dock.sound;
  setHtml($('#outputs'), s.outputs.length
    ? `<div class="lhead">Ausgabe</div><div class="items" role="radiogroup" aria-label="Ausgabe">${s.outputs.map(endpointRow).join('')}</div>` : '');
  setHtml($('#inputs'), s.inputs.length
    ? `<div class="lhead"><span>Mikrofon</span><button class="switch" data-switch="mic-on" role="switch" aria-checked="${!switchOn('mic')}" aria-label="Mikrofon" title="Mikrofon ein oder stumm"></button></div>
       <div class="items" role="radiogroup" aria-label="Mikrofon">${s.inputs.map(endpointRow).join('')}</div>` : '');
  renderApps();
}

function renderApps() {
  if (document.activeElement?.matches('[data-app]') && st.sliding) return;
  // Die Reglerstände stehen nicht im HTML, sonst würde jeder Schritt alles neu zeichnen.
  setHtml($('#apps'), st.apps.length
    ? `<div class="lhead">Apps</div><div class="items">${st.apps.map((a, i) => `<div class="mix" data-mix="${i}">
        <button class="mix-icon" data-app-mute="${esc(a.key)}" data-fid="am-${i}">${a.icon ? `<img src="${a.icon}" alt="">${I.mute}` : I.sounds}</button>
        <div class="mix-body"><div class="mix-name"><span>${esc(a.name)}</span><span class="num"></span></div>
        <input class="thin" type="range" min="0" max="100" data-app="${esc(a.key)}" data-fid="av-${i}" aria-label="Lautstärke ${esc(a.name)}"></div></div>`).join('')}</div>` : '');
  st.apps.forEach((a, i) => {
    const el = $(`[data-mix="${i}"]`);
    el.classList.toggle('muted', a.muted);
    $('.num', el).textContent = a.muted ? 'Stumm' : pct(a.volume);
    const r = $('.thin', el);
    r.value = a.volume;
    r.style.setProperty('--p', `${a.volume}%`);
    $('.mix-icon', el).title = a.muted ? 'Ton einschalten' : 'Stummschalten';
    $('.mix-icon', el).setAttribute('aria-label', `${a.name} ${a.muted ? 'einschalten' : 'stummschalten'}`);
  });
}

const appSenders = new Map();
function setApp(key, patch) {
  const a = st.apps.find((x) => x.key === key);
  if (!a) return;
  if (patch.volume > 0 && a.muted) patch.muted = false;
  Object.assign(a, patch);
  st.appsHeld = Date.now() + 900;
  renderApps();
  if (!appSenders.has(key)) appSenders.set(key, latest((p) => api.invoke('set_app_volume', { key, volume: p.volume ?? null, muted: p.muted ?? null })));
  appSenders.get(key)({ volume: a.volume, muted: a.muted });
}

async function loadApps() {
  const apps = await api.invoke('app_volumes').catch(() => []);
  if (Date.now() < (st.appsHeld || 0)) return;
  st.apps = apps;
  if (st.view === 'sound') renderApps();
}

// ---------------------------------------------------------------- WLAN

const signalIcon = (s) => `<span class="i sig">${s >= 75 ? '&#xe701;' : s >= 50 ? '&#xe874;' : s >= 25 ? '&#xe873;' : '&#xe872;'}</span>`;

function renderWifi() {
  const w = st.wifi;
  const body = $('#wifi-body');
  $('#wifi-scan').innerHTML = `${w.scanning ? I.progress : I.refresh}<span>${w.scanning ? 'Suche …' : 'Aktualisieren'}</span>`;
  if (!switchOn('wifi')) {
    $('#wifi-scan').style.visibility = 'hidden';
    return setHtml(body, `<div class="empty">${I.wifi}<div class="empty-title">WLAN ist aus</div></div>`);
  }
  $('#wifi-scan').style.visibility = '';
  if (w.error) {
    const loc = w.error === 'location';
    return setHtml(body, `<div class="empty">${I.wifi}<div class="empty-title">${loc ? 'Windows zeigt die Netze nicht' : 'Netze nicht lesbar'}</div>
      <div class="empty-sub">${loc ? 'Dafür muss der Standortzugriff für Desktop-Apps erlaubt sein.' : esc(w.error)}</div>
      ${loc ? '<button class="btn accent" data-open="location">Einstellung öffnen</button>' : ''}</div>`);
  }
  if (!w.list) return setHtml(body, '');
  const draft = $('#net-pass')?.value ?? '';
  const html = w.list.map((n) => {
    const busy = w.busy === n.ssid;
    const err = w.errors.get(n.ssid);
    const open = w.open === n.ssid;
    const sub = busy ? 'Verbinde …' : err ? err : n.connected ? 'Verbunden' : n.known ? 'Gespeichert' : n.enterprise ? 'Anmeldung nötig' : n.secured ? 'Kennwort nötig' : 'Offen';
    const right = busy ? I.progress : n.connected ? `<button class="btn sm" data-net-off data-fid="off">Trennen</button>` : n.secured && !n.known ? I.lock : '';
    const line = `${signalIcon(n.signal)}<span class="item-text"><div>${esc(n.ssid)}</div><div class="sub ${err && !busy ? 'err' : ''}">${esc(sub)}</div></span>${right}`;
    return n.connected
      ? `<div class="item cur">${line}</div>`
      : `<div class="net ${open ? 'open' : ''}"><button class="item" data-net="${esc(n.ssid)}" data-fid="net-${esc(n.ssid)}">${line}</button>
          ${open ? `<form class="net-form" id="net-form"><input class="field" id="net-pass" type="password" placeholder="Kennwort" aria-label="Kennwort" autocomplete="off" data-fid="pass"${busy ? ' disabled' : ''}>
            <button class="btn accent"${busy ? ' disabled' : ''}>Verbinden</button></form>` : ''}</div>`;
  }).join('');
  if (setHtml(body, `<div class="items">${html || `<div class="empty">${I.wifi}<div class="empty-title">Keine Netze in Reichweite</div></div>`}</div>`)) {
    const f = $('#net-pass');
    if (f) f.value = draft;
  }
}

async function loadWifi() {
  try {
    st.wifi.list = await api.invoke('wifi_list');
    st.wifi.error = null;
  } catch (e) {
    st.wifi.error = errText(e);
  }
  if (st.view === 'wifi') renderWifi();
}

async function scanWifi() {
  if (st.wifi.scanning) return;
  st.wifi.scanning = true;
  if (st.view === 'wifi') renderWifi();
  await api.invoke('wifi_scan').catch(() => {});
  // Die Suche dauert laut Windows bis zu vier Sekunden, Treffer kommen nach und nach.
  for (let i = 0; i < 4 && st.view === 'wifi'; i++) {
    await new Promise((r) => setTimeout(r, 1000));
    await loadWifi();
  }
  st.wifi.scanning = false;
  if (st.view === 'wifi') renderWifi();
}

async function connectWifi(ssid, password = null) {
  const w = st.wifi;
  if (w.busy) return;
  w.busy = ssid;
  w.errors.delete(ssid);
  renderWifi();
  try {
    await api.invoke('wifi_connect', { ssid, password });
    w.open = null;
  } catch (e) {
    w.errors.set(ssid, errText(e));
  }
  w.busy = null;
  await loadWifi();
}

function clickNet(ssid) {
  const n = st.wifi.list.find((x) => x.ssid === ssid);
  if (!n || st.wifi.busy) return;
  // Firmennetze brauchen Zertifikat oder Benutzernamen, das kann nur der Dialog von Windows.
  if (n.enterprise && !n.known) return api.invoke('open', { what: 'wifi-networks' });
  if (n.known || !n.secured) return connectWifi(ssid);
  st.wifi.open = st.wifi.open === ssid ? null : ssid;
  renderWifi();
  $('#net-pass')?.focus();
}

document.addEventListener('submit', (e) => {
  e.preventDefault();
  if (e.target.id === 'net-form') connectWifi(st.wifi.open, $('#net-pass').value);
});

// ---------------------------------------------------------------- Bildschirmtimer (aus Ruhedock)

let unit = 60; // Einheit im Feld „Eigene Zeit“
let dirty = false;
const field = $('#value');

$('#times').innerHTML = SAVER_TIMES.map((s) => {
  const [n, u] = shortTime(s);
  return `<button class="time" role="radio" data-s="${s}"><b>${n}</b><span>${u}</span></button>`;
}).join('');

function saverError(text) {
  $('#err').textContent = text || '';
  $('#err').hidden = !text;
}

function renderUnit() {
  for (const b of $$('#unit button')) b.setAttribute('aria-checked', String(Number(b.dataset.unit) === unit));
}

function renderSaver() {
  const { enabled, seconds, chosen } = st.dock.saver;
  $('#saver-body').classList.toggle('off', !enabled);
  $('#none').hidden = chosen;
  const checked = enabled ? seconds : null;
  for (const b of $$('.time')) b.setAttribute('aria-checked', String(Number(b.dataset.s) === checked));
  // Das Feld zeigt immer die geltende Zeit, außer es wird gerade getippt.
  if (document.activeElement !== field) {
    unit = seconds % 60 ? 1 : 60;
    field.value = seconds / unit;
  }
  renderUnit();
}

async function setSaver(seconds) {
  saverError('');
  const before = { ...st.dock.saver };
  Object.assign(st.dock.saver, { seconds, enabled: true });
  renderDock();
  try {
    await api.invoke('set_saver', { seconds });
  } catch (e) {
    st.dock.saver = before;
    renderDock();
    saverError(`Windows hat die Änderung nicht angenommen: ${errText(e)}`);
  }
}

function applyCustom() {
  const text = field.value.trim();
  const seconds = Number(text) * unit;
  if (!/^\d+$/.test(text) || seconds < 10 || seconds > 999 * 60) {
    saverError('Möglich sind 10 Sekunden bis 999 Minuten.');
    return false;
  }
  saverError('');
  if (seconds !== st.dock.saver.seconds || !st.dock.saver.enabled) setSaver(seconds);
  return true;
}

field.addEventListener('focus', () => field.select());
field.addEventListener('input', () => {
  field.value = field.value.replace(/\D/g, '');
  dirty = true;
});
field.addEventListener('keydown', (e) => {
  if (e.key !== 'Enter') return;
  e.preventDefault();
  dirty = false;
  if (applyCustom()) field.select();
});
field.addEventListener('blur', (e) => {
  // Wechsel zur Einheit gehört noch zur Eingabe, dort wird übernommen.
  if (e.relatedTarget?.closest('#unit')) return;
  if (!dirty) return st.dock && renderSaver();
  dirty = false;
  // Klick auf eine feste Zeit gewinnt gegen das halb ausgefüllte Feld.
  if (e.relatedTarget?.closest('.time')) return;
  applyCustom();
});
$('#unit').addEventListener('click', (e) => {
  const b = e.target.closest('button');
  if (!b) return;
  const next = Number(b.dataset.unit);
  // Nichts getippt und glatt umrechenbar (2 Min. = 120 Sek.): nur umrechnen, die Zeit bleibt gleich.
  const same = !dirty && st.dock.saver.seconds % next === 0;
  dirty = false;
  unit = next;
  renderUnit();
  if (!same) return applyCustom();
  saverError('');
  field.value = st.dock.saver.seconds / unit;
  field.focus();
  field.select();
});

// ---------------------------------------------------------------- Klicks, Takt, Ereignisse

document.addEventListener('click', (e) => {
  const t = e.target.closest('button');
  if (!t) return;
  const d = t.dataset;
  if (d.view) return showView(d.view);
  if ('back' in d) return showView('home');
  if (d.switch === 'mic-on') return flip('mic');
  if (d.switch) return flip(d.switch);
  if ('radio' in d) return setRadio($('#radio').getAttribute('aria-checked') !== 'true');
  if (d.run) return api.invoke('run', { what: d.run });
  if (d.open) return api.invoke('open', { what: d.open });
  if (d.media) return mediaCommand(d.media);
  if ('mediaApps' in d) {
    return openMenu({ items: [[st.media.app, true], ...st.media.others.map(([id, name]) => [name, false, () => api.invoke('media_choose', { id })])] }, { el: t });
  }
  if (d.endpoint) return api.invoke('set_endpoint', { id: d.endpoint }).catch(fail('Nicht umgeschaltet'));
  if (d.appMute) return setApp(d.appMute, { muted: !st.apps.find((a) => a.key === d.appMute)?.muted });
  if (d.net) return clickNet(d.net);
  if ('netOff' in d) return api.invoke('wifi_disconnect').then(loadWifi, fail('Nicht getrennt'));
  if (d.s) return setSaver(Number(d.s));
  if (t.id === 'wifi-scan') return scanWifi();
});

// Beim Öffnen einer Ansicht: aus app.js aufgerufen.
function enterView(v) {
  if (!st.dock) return;
  saverError('');
  dirty = false;
  if (v === 'wifi') {
    st.wifi.open = null;
    st.wifi.errors.clear();
    renderWifi();
    loadWifi();
    scanWifi();
  }
  if (v === 'sound') loadApps();
  renderDock();
}

setInterval(() => {
  if (st.visible === false) return;
  if (st.view === 'sound' && !st.sliding) loadApps();
}, 1000);
setInterval(() => {
  if (st.visible !== false && st.view === 'wifi' && !st.wifi.scanning && !st.wifi.busy) loadWifi();
}, 5000);

document.addEventListener('pointerdown', (e) => {
  if (e.target.matches('.thin')) st.sliding = true;
});

(async function startDock() {
  for (const b of $$('[data-back]')) b.innerHTML = I.chevronLeft;
  $('#lock').innerHTML = I.lock;
  $('#open-settings').innerHTML = I.settings;
  const onDock = (d) => {
    const old = st.dock;
    // Während des Ziehens gilt der Finger, nicht der letzte Messwert.
    if (old) for (const k of Object.keys(held)) if (Date.now() < held[k]) LEVELS[k].write(d, LEVELS[k].read(old));
    st.dock = d;
    renderDock();
  };
  api.listen('dock', (e) => onDock(e.payload));
  api.listen('media', (e) => onMedia(e.payload));
  api.listen('theme', (e) => applyTheme(e.payload));
  api.listen('shown', () => (st.visible = true));
  api.listen('hidden', () => {
    st.visible = false;
    st.wifi.open = null;
  });
  onDock(await api.invoke('dock_state'));
  onMedia(await api.invoke('media_state'));
})();
