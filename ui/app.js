'use strict';

const TAURI = window.__TAURI__;
const api = TAURI
  ? { invoke: (cmd, args) => TAURI.core.invoke(cmd, args), listen: (ev, fn) => TAURI.event.listen(ev, fn) }
  : window.__MOCK__;

const $ = (sel, el = document) => el.querySelector(sel);
const $$ = (sel, el = document) => [...el.querySelectorAll(sel)];
const esc = (s) =>
  String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
const NNBSP = ' ';
const pct = (n) => `${n}${NNBSP}%`;

// Typ: Bezeichnung und Gruppe (für Sortierung „Gerätetyp“)
const KINDS = {
  headphones: ['Kopfhörer', 0], earbuds: ['Ohrhörer', 0], headset: ['Headset', 0], speaker: ['Lautsprecher', 0],
  tv: ['Bildschirm', 0], car: ['Auto', 0],
  mouse: ['Maus', 1], keyboard: ['Tastatur', 1], gamepad: ['Controller', 1],
  phone: ['Telefon', 2], computer: ['Computer', 2], watch: ['Uhr', 2],
  printer: ['Drucker', 3], other: ['Gerät', 3],
};
const GROUPS = ['Audio', 'Eingabe', 'Telefone und Computer', 'Weitere'];
const SORTS = [['recent', 'Zuletzt verwendet'], ['name', 'Name'], ['type', 'Gerätetyp']];

const st = {
  snap: null,
  settings: null,
  busy: new Map(), // Schlüssel → 'connect' | 'disconnect'
  errors: new Map(), // Schlüssel → Text am Gerät
  radioBusy: false,
  radioError: null,
  staleOpen: false,
  view: 'home',
  visible: !TAURI,
  editing: null,
  menu: null, // { key } oder { sort: true }
  confirmUnpair: false,
  pendingRender: false,
  aap: {}, // Schlüssel → Zustand der AirPods-Steuerung (Treiber)
  pods: {}, // Schlüssel → Akku und Ohrerkennung der AirPods aus der BLE-Werbung
  sliding: false, // Regler wird gerade gezogen: nicht neu zeichnen
};

// Geräuschkontrolle der AirPods, Reihenfolge wie bei Apple: von offen bis abgeschirmt.
const NOISE = [[1, 'Aus'], [3, 'Transparenz'], [4, 'Adaptiv'], [2, 'Geräuschunterdrückung']];
const aapOf = (d) => (d.apple && st.snap?.aapDriver ? st.aap[d.key] : null);

// Wie viele AirPods im Ohr und im Etui sind. Welcher links ist, verrät die Werbung nicht sicher.
function earText(p) {
  if (!p) return '';
  const { inEar: e, inCase: c } = p;
  if (e === 2) return 'Beide im Ohr';
  if (e === 1) return c === 1 ? 'Einer im Ohr, einer im Etui' : 'Einer im Ohr';
  if (c === 2) return 'Beide im Etui';
  return c === 1 ? 'Einer im Etui' : 'Nicht im Ohr';
}

// ---------------------------------------------------------------- Ableitungen

const kindOf = (d) => KINDS[d.kind] || KINDS.other;
const pref = (key) => st.settings?.devices?.[key] || {};
const nameOf = (d) => {
  const a = pref(d.key).alias;
  return a && a.trim() ? a.trim() : d.name;
};
const canDisconnect = (d) => d.audio || !d.le;
const byName = (a, b) => nameOf(a).localeCompare(nameOf(b), 'de', { numeric: true, sensitivity: 'base' });
const dev = (key) => st.snap?.devices.find((d) => d.key === key);

const dayMs = 864e5;
const fmtDay = new Intl.DateTimeFormat('de-DE', { day: 'numeric', month: 'short' });
const fmtMonth = new Intl.DateTimeFormat('de-DE', { month: 'short', year: 'numeric' });
function when(ms) {
  if (!ms) return '';
  const now = new Date();
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  if (ms >= today) return 'heute';
  if (ms >= today - dayMs) return 'gestern';
  if (ms >= today - 6 * dayMs) return `vor ${Math.ceil((today - ms) / dayMs)} Tagen`;
  const d = new Date(ms);
  return d.getFullYear() === now.getFullYear() ? fmtDay.format(d) : fmtMonth.format(d);
}

function model() {
  const s = st.snap;
  const now = Date.now();
  const visible = s.devices.filter((d) => !pref(d.key).hidden || d.connected);
  const connected = visible
    .filter((d) => d.connected)
    .sort((a, b) => kindOf(a)[1] - kindOf(b)[1] || byName(a, b));
  const rest = visible.filter((d) => !d.connected);
  const days = st.settings.staleDays;
  const isStale = (d) =>
    days > 0 &&
    !pref(d.key).favorite &&
    !st.busy.has(d.key) &&
    !st.errors.has(d.key) &&
    (!d.lastConnected || now - d.lastConnected > days * dayMs);
  const sort = st.settings.sort;
  const cmp =
    sort === 'name'
      ? byName
      : sort === 'type'
        ? (a, b) => kindOf(a)[1] - kindOf(b)[1] || byName(a, b)
        : (a, b) => (b.lastConnected || 0) - (a.lastConnected || 0) || byName(a, b);
  const favFirst = (a, b) => (pref(b.key).favorite ? 1 : 0) - (pref(a.key).favorite ? 1 : 0);
  const recent = rest
    .filter((d) => !isStale(d))
    .sort((a, b) => (sort === 'type' ? 0 : favFirst(a, b)) || cmp(a, b));
  const stale = rest.filter(isStale).sort(cmp);
  const hidden = s.devices.filter((d) => pref(d.key).hidden && !d.connected).sort(byName);
  return { connected, recent, stale, hidden };
}

// ---------------------------------------------------------------- Bausteine

function tileMeta(d) {
  const busy = st.busy.get(d.key);
  if (busy === 'disconnect') return `<div class="tile-meta">Wird getrennt …</div>`;
  const b = d.battery;
  const cls = b == null ? '' : b <= 10 ? 'crit' : b <= 20 ? 'low' : '';
  const bat = b == null ? '<span>Verbunden</span>' : `${I.battery(b)}<span class="num">${pct(b)}</span>`;
  const out = d.output ? `<span title="Audioausgabe" aria-label="Audioausgabe">${I.volume}</span>` : '';
  return `<div class="tile-meta ${cls}">${bat}${out}</div>`;
}

function nameField(d) {
  if (st.editing === d.key) {
    return `<input class="rename" id="rename" value="${esc(nameOf(d))}" maxlength="48" spellcheck="false" aria-label="Name">`;
  }
  return '';
}

function tile(d, isNew, single) {
  const label = `${nameOf(d)}, verbunden${d.battery != null ? `, Akku ${d.battery} Prozent` : ''}`;
  const name = st.editing === d.key ? nameField(d) : `<div class="tile-name" title="${esc(nameOf(d))}">${esc(nameOf(d))}</div>`;
  let actions = '';
  if (single) {
    actions = (canDisconnect(d) ? `<button class="btn sm" data-act="disconnect" tabindex="-1">Trennen</button>` : '') +
      `<button class="icon-btn" data-act="menu" tabindex="-1" aria-label="Mehr" title="Mehr">${I.more}</button>`;
  } else if (canDisconnect(d)) {
    actions = `<button class="icon-btn" data-act="disconnect" tabindex="-1" aria-label="Trennen" title="Trennen">${I.unlink}</button>`;
  }
  return `<div class="tile ${isNew ? 'pop' : ''} ${st.busy.has(d.key) ? 'busy' : ''}" data-key="${d.key}" data-nav
      role="listitem" tabindex="0" aria-label="${esc(label)}">
      ${I.device(d.kind).replace('class="i', 'class="i tile-glyph')}
      <div class="tile-text">${name}${tileMeta(d)}</div>
      <div class="tile-actions">${actions}</div>
    </div>`;
}

// AirPods: breite Karte mit Akku je Ohrhörer und Ohrerkennung (aus der BLE-Werbung), mit dem
// Treiber dazu Geräuschkontrolle und Gesprächserkennung.
function podsMeta(d, a) {
  if (st.busy.get(d.key) === 'disconnect') return `<div class="tile-meta">Wird getrennt …</div>`;
  if (!a) return tileMeta(d);
  const parts = [['L', a.left, 'Links'], ['R', a.right, 'Rechts'], ['Etui', a.case, 'Etui']].filter(([, p]) => p);
  if (!parts.length) return tileMeta(d);
  const pods = [a.left, a.right].filter(Boolean);
  const low = Math.min(...(pods.length ? pods : [a.case]).map((p) => p.level));
  const charging = pods.length > 0 && pods.every((p) => p.charging);
  const cls = low <= 10 ? 'crit' : low <= 20 ? 'low' : '';
  const txt = parts
    // Laden der Ohrhörer zeigt das Batteriesymbol, beim Etui ein Blitz.
    .map(([l, p, long]) => `<span class="pod" title="${long}: ${p.level} %${p.charging ? ', lädt' : ''}">${l}${NNBSP}${pct(p.level)}${p.charging && l === 'Etui' ? I.bolt : ''}</span>`)
    .join('');
  return `<div class="tile-meta ${cls}">${charging ? I.batteryCharging(low) : I.battery(low)}${txt}</div>`;
}

function podCard(d, isNew) {
  const a = aapOf(d);
  const p = st.pods[d.key];
  // Akku: genau über den Treiber, sonst in Zehnerschritten aus der Werbung.
  const bat = a && (a.left || a.right || a.case) ? a : p;
  const ears = earText(p);
  const name = st.editing === d.key
    ? nameField(d)
    : `<div class="pods-name"><div class="tile-name" title="${esc(nameOf(d))}">${esc(nameOf(d))}</div>${
      d.output ? `<span class="pods-out" title="Audioausgabe" aria-label="Audioausgabe">${I.volume}</span>` : ''}</div>`;
  return `<div class="tile pods ${isNew ? 'pop' : ''} ${st.busy.has(d.key) ? 'busy' : ''}" data-key="${d.key}" data-nav
      role="listitem" tabindex="0" aria-label="${esc(`${nameOf(d)}, verbunden${ears ? `, ${ears}` : ''}`)}">
      <div class="pods-head">
        ${I.device(d.kind).replace('class="i', 'class="i tile-glyph')}
        <div class="tile-text">${name}${podsMeta(d, bat)}${ears ? `<div class="pods-ears">${ears}</div>` : ''}</div>
        <div class="tile-actions">
          <button class="icon-btn" data-act="disconnect" tabindex="-1" aria-label="Trennen" title="Trennen">${I.unlink}</button>
          <button class="icon-btn" data-act="menu" tabindex="-1" aria-label="Mehr" title="Mehr">${I.more}</button>
        </div>
      </div>
      ${a ? podControls(d, a) : ''}
    </div>`;
}

// Geräuschkontrolle und Gesprächserkennung über den AAP-Treiber.
function podControls(d, a) {
  const ready = a.ready;
  const mode = a.noise;
  const modeName = NOISE.find(([m]) => m === mode)?.[1];
  let status = modeName ? esc(modeName) : '';
  if (a.opening) status = 'Verbinde …';
  else if (!ready && a.error) status = `<span class="err" title="${esc(a.error)}">Nicht erreichbar</span>`;
  const dis = ready ? '' : ' disabled';
  const seg = NOISE.map(([m, label]) =>
    `<button class="seg-btn" role="radio" aria-checked="${m === mode}" aria-label="${label}" title="${label}"
      data-act="noise" data-mode="${m}" data-fid="${d.key}-n${m}" tabindex="${m === (mode || 1) ? 0 : -1}"${dis}>${I.noise[m]}</button>`).join('');
  const slider = mode === 4 && ready
    ? `<div class="pods-slider"><input type="range" min="0" max="100" step="1" value="${a.adaptive ?? 50}" style="--p:${a.adaptive ?? 50}%"
        data-adaptive aria-label="Adaptiv: Umgebungsgeräusche" data-fid="${d.key}-a">
        <div class="pods-ends"><span>Mehr Geräusche</span><span>Weniger Geräusche</span></div></div>`
    : '';
  const conv = a.conversation;
  return `<div class="pod-ctl">
        <div class="pods-label"><span>Geräuschkontrolle</span><span class="pods-mode">${status}</span></div>
        <div class="seg" role="radiogroup" aria-label="Geräuschkontrolle">${seg}</div>
        ${slider}
        <div class="pods-row"><span>Gesprächserkennung</span>
          <div class="toggle-wrap"><span>${conv == null ? '' : conv ? 'Ein' : 'Aus'}</span>
          <button class="switch" role="switch" aria-checked="${!!conv}" data-act="conv" data-fid="${d.key}-c"
            aria-label="Gesprächserkennung" title="Senkt die Lautstärke, sobald du sprichst"${ready && conv != null ? '' : ' disabled'}></button></div>
        </div>
      </div>`;
}

function row(d) {
  const busy = st.busy.get(d.key);
  const err = st.errors.get(d.key);
  const p = pref(d.key);
  const name = nameOf(d);
  // In der schmalen Karte zählt das Datum mehr als der Windows-Name; der steht im Tooltip und im Menü.
  let sub = esc(kindOf(d)[0]);
  const w = when(d.lastConnected);
  if (w) sub += ` · ${w}`;
  if (busy === 'connect') sub = 'Verbinde …';
  if (err) sub = esc(err);
  const nameHtml =
    st.editing === d.key
      ? nameField(d)
      : `<span title="${esc(p.alias && p.alias.trim() ? `${name} (${d.name})` : name)}">${esc(name)}</span>${p.favorite ? `<span title="Angeheftet">${I.pin}</span>` : ''}`;
  return `<div class="row ${busy ? 'busy' : ''} ${err ? 'has-err' : ''}" data-key="${d.key}" data-nav role="listitem"
      tabindex="0" title="${err ? 'Erneut verbinden' : 'Verbinden'}"
      aria-label="${esc(name)}, ${esc(kindOf(d)[0])}, ${esc(err || 'nicht verbunden')}">
      ${I.device(d.kind).replace('class="i', 'class="i row-icon')}
      <span class="row-text"><span class="row-name">${nameHtml}</span><span class="row-sub ${err ? 'err' : ''}">${sub}</span></span>
      ${busy === 'connect' ? I.progress : ''}
      <button class="icon-btn row-more" data-act="menu" tabindex="-1" aria-label="Mehr" title="Mehr">${I.more}</button>
    </div>`;
}

function rows(list) {
  if (st.settings.sort !== 'type') return list.map(row).join('');
  let out = '';
  let g = -1;
  for (const d of list) {
    const k = kindOf(d)[1];
    if (k !== g) {
      out += `<div class="group-head">${GROUPS[k]}</div>`;
      g = k;
    }
    out += row(d);
  }
  return out;
}

// ---------------------------------------------------------------- Zeichnen

function render() {
  if (!st.snap || !st.settings) return;
  if (st.dock) renderBig();
  // Während der Eingabe eines Namens oder beim Ziehen eines Reglers nicht neu zeichnen.
  if ((st.editing && document.activeElement?.id === 'rename') || st.sliding) {
    st.pendingRender = true;
    return;
  }
  st.pendingRender = false;
  const focusKey = document.activeElement?.dataset?.key;
  const focusFid = document.activeElement?.dataset?.fid;
  const before = new Map($$('#main [data-key]').map((el) => [el.dataset.key + el.className.split(' ')[0], el.getBoundingClientRect()]));

  renderMain();
  if (st.view === 'settings') renderSettings();
  if (st.menu) renderMenu();

  // Weiche Umsortierung: Zeilen gleiten an ihren neuen Platz.
  for (const el of $$('#main [data-key]')) {
    const old = before.get(el.dataset.key + el.className.split(' ')[0]);
    if (!old) continue;
    const now = el.getBoundingClientRect();
    const dy = old.top - now.top;
    if (Math.abs(dy) > 1) {
      el.animate([{ transform: `translateY(${dy}px)` }, { transform: 'none' }], { duration: 260, easing: 'cubic-bezier(.2,.8,.2,1)' });
    }
  }

  if (focusFid) $(`#main [data-fid="${focusFid}"]`)?.focus({ preventScroll: true });
  else if (focusKey) $(`#main [data-key="${focusKey}"]`)?.focus({ preventScroll: true });
  const input = $('#rename');
  if (input && document.activeElement !== input) {
    input.focus();
    input.select();
  }
}

function renderMain() {
  const s = st.snap;
  const radio = $('#radio');
  const radioOn = st.radioBusy ? radio.getAttribute('aria-checked') === 'true' : s.radioOn;
  radio.setAttribute('aria-checked', String(!!radioOn));
  radio.classList.toggle('busy', st.radioBusy);
  radio.hidden = s.scanned && !s.adapter;

  if (!s.scanned) {
    $('#notice').innerHTML = '';
    $('#tiles').innerHTML = '';
    $('#lists').innerHTML = `<div class="ph-grid">${Array.from({ length: 4 }, (_, i) =>
      `<div class="ph-card"><span class="ph" style="display:block;width:20px;height:20px;margin-bottom:14px"></span>
        <span class="ph" style="display:block;width:${[66, 54, 72, 48][i]}%;height:12px;margin-bottom:6px"></span>
        <span class="ph" style="display:block;width:${[44, 50, 38, 46][i]}%;height:10px"></span></div>`).join('')}</div>`;
    return;
  }

  const m = model();
  const count = m.connected.length;
  // Hinweise
  let notice = '';
  if (!s.adapter) {
    notice = `<div class="notice">${I.bluetooth}<div class="notice-text"><div>Kein Bluetooth-Adapter</div>
      <div class="notice-sub">Windows meldet gerade keinen Adapter.</div></div>
      <button class="btn" data-act="windows">Einstellungen</button></div>`;
  } else if (!s.radioOn) {
    notice = `<div class="notice">${I.bluetooth}<div class="notice-text"><div>Bluetooth ist aus</div>
      ${st.radioError ? `<div class="notice-sub">${esc(st.radioError)}</div>` : ''}</div>
      <button class="btn accent" data-act="radio-on">Einschalten</button></div>`;
  }
  $('#notice').innerHTML = notice;

  // Verbundene Geräte
  const tilesEl = $('#tiles');
  const previous = new Set($$('.tile', tilesEl).map((el) => el.dataset.key));
  const isNew = (d) => (previous.size > 0 || st.everRendered ? !previous.has(d.key) : false);
  // AirPods zuerst und über die ganze Breite, die übrigen Kacheln darunter.
  const pods = m.connected.filter((d) => d.apple);
  const others = m.connected.filter((d) => !d.apple);
  const n = others.length;
  tilesEl.className = 'tiles' + (n === 1 ? ' one' : '');
  tilesEl.style.setProperty('--cols', String(n === 4 ? 2 : Math.min(Math.max(n, 1), 3)));
  tilesEl.innerHTML =
    pods.map((d) => podCard(d, isNew(d))).join('') +
    others.map((d) => tile(d, isNew(d), n === 1)).join('');
  st.everRendered = true;

  // Übrige Geräte
  const dim = s.adapter && !s.radioOn ? ' dim' : '';
  let html = '';
  if (s.devices.length === 0 && s.adapter) {
    html = `<div class="empty">${I.bluetooth}
      <div class="empty-title">Noch keine Geräte gekoppelt</div>
      <div class="empty-sub">Gekoppelte Geräte erscheinen hier, verbundene oben mit Akkustand.</div>
      <button class="btn accent" data-act="add">Gerät hinzufügen</button></div>`;
  } else if (m.recent.length || m.stale.length) {
    const label = SORTS.find(([k]) => k === st.settings.sort)?.[1] || 'Zuletzt verwendet';
    html += `<div class="list-head${dim}"><h2>${count ? 'Weitere Geräte' : 'Geräte'}</h2>
      <button class="sort-btn" data-act="sort" aria-haspopup="menu" title="Sortierung">${esc(label)}${I.chevronDown}</button></div>`;
    html += `<div class="list${dim}" role="list">${rows(m.recent)}</div>`;
    if (m.stale.length) {
      const n = m.stale.length;
      html += `<button class="more-toggle${dim}" data-act="stale" data-nav aria-expanded="${st.staleOpen}">
        <span>${n === 1 ? '1 Gerät länger nicht verwendet' : `${n} Geräte länger nicht verwendet`}</span>${I.chevronDown}</button>`;
      if (st.staleOpen) html += `<div class="list stale open${dim}" role="list">${rows(m.stale)}</div>`;
    }
  } else if (m.hidden.length && !count) {
    const n = m.hidden.length;
    html = `<div class="empty">${I.hide}
      <div class="empty-title">${n === 1 ? '1 Gerät ausgeblendet' : `${n} Geräte ausgeblendet`}</div>
      <button class="btn" data-act="settings">Einblenden</button></div>`;
  }
  $('#lists').innerHTML = html;
}

// ---------------------------------------------------------------- Einstellungen

// Auswahlfelder wie ComboBox in den Windows-Einstellungen
const CHOICES = {
  staleDays: [[30, 'Nach 30 Tagen'], [90, 'Nach 90 Tagen'], [0, 'Nie']],
  lowBattery: [[0, 'Aus'], [10, pct(10)], [20, pct(20)]],
};
function combo(key) {
  const cur = CHOICES[key].find(([v]) => v === st.settings[key]) || CHOICES[key][0];
  return `<button class="combo" data-combo="${key}" aria-haspopup="listbox"><span>${cur[1]}</span>${I.chevronDown}</button>`;
}
function toggle(key, label, sub) {
  const on = !!st.settings[key];
  return `<div class="set"><div class="set-text"><div>${label}</div>${sub ? `<div class="set-sub">${sub}</div>` : ''}</div>
    <div class="toggle-wrap"><span>${on ? 'Ein' : 'Aus'}</span>
    <button class="switch" role="switch" aria-checked="${on}" data-toggle="${key}" aria-label="${esc(label)}"></button></div></div>`;
}

function renderSettings() {
  const m = model();
  const hidden = m.hidden.length
    ? `<div class="group"><div class="group-title">Ausgeblendet</div>${m.hidden
        .map((d) => `<div class="set hidden-row">${I.device(d.kind)}<span class="name">${esc(nameOf(d))}</span>
          <button class="btn" data-unhide="${d.key}">Einblenden</button></div>`)
        .join('')}</div>`
    : '';
  $('#settings-body').innerHTML = `
    <div class="group"><div class="group-title">Bluetooth</div>
      <div class="set wrap"><div class="set-text">Ältere Geräte einklappen</div>${combo('staleDays')}</div>
      <div class="set wrap"><div class="set-text"><div>Warnung bei niedrigem Akku</div>
        <div class="set-sub">Benachrichtigung und Punkt am Symbol</div></div>${combo('lowBattery')}</div>
    </div>
    ${st.snap.devices.some((d) => d.apple) ? `<div class="group"><div class="group-title">AirPods</div>
      ${toggle('podsPause', 'Automatisch pausieren', 'Wenn du einen AirPod herausnimmst')}
    </div>` : ''}
    <div class="group"><div class="group-title">Start</div>
      ${toggle('autostart', 'Mit Windows starten')}
      ${toggle('hotkey', 'Tastenkürzel', 'Strg + Alt + D')}
    </div>
    ${hidden}
    <div class="group"><div class="group-title">Info</div>
      <div class="set">${I.dock}<div class="set-text"><div>Alldock</div><div class="set-sub">Version 0.1.0</div></div>
        <button class="btn" data-act="quit">Beenden</button></div>
    </div>`;
}

async function saveSettings() {
  try {
    await api.invoke('save_settings', { settings: st.settings });
  } catch (e) {
    toast(`Speichern fehlgeschlagen: ${errText(e)}`, null, null, { sticky: true });
  }
}

function setPref(key, patch) {
  st.settings.devices[key] = { ...pref(key), ...patch };
  saveSettings();
  render();
}

function showView(v) {
  if (st.view === v) return;
  closeMenu();
  const from = st.view;
  st.view = v;
  for (const el of $$('.view')) el.hidden = el.id !== v;
  const el = $('#' + v);
  el.classList.remove('slide-in', 'slide-back');
  void el.offsetWidth;
  el.classList.add(v === 'home' ? 'slide-back' : 'slide-in');
  if (v === 'settings') renderSettings();
  else render();
  enterView(v);
  // Zurück auf der Startseite landet der Fokus wieder auf der Kachel, von der man kam.
  const target = v === 'home' ? $(`#home [data-view="${from}"]`) : $('[data-back]', el);
  target?.focus({ preventScroll: true });
}

// ---------------------------------------------------------------- Aktionen

const errText = (e) => (typeof e === 'string' ? e : e?.message || String(e));

async function connect(key) {
  if (st.busy.has(key)) return;
  st.errors.delete(key);
  st.busy.set(key, 'connect');
  render();
  try {
    await api.invoke('connect', { key });
  } catch (e) {
    st.errors.set(key, errText(e));
  }
  st.busy.delete(key);
  render();
}

async function disconnect(key) {
  const d = dev(key);
  if (!d || st.busy.has(key)) return;
  st.busy.set(key, 'disconnect');
  render();
  try {
    await api.invoke('disconnect', { key });
    st.busy.delete(key);
    render();
    toast(`${nameOf(d)} getrennt`, 'Rückgängig', () => connect(key));
  } catch (e) {
    st.busy.delete(key);
    render();
    toast(`${nameOf(d)}: ${errText(e)}`, 'Erneut', () => disconnect(key), { sticky: true });
  }
}

// ---------------------------------------------------------------- AirPods

async function aapCall(key, cmd, args, patch) {
  const a = st.aap[key];
  if (!a) return;
  const before = { ...a };
  Object.assign(a, patch);
  render();
  try {
    await api.invoke(cmd, { key, ...args });
  } catch (e) {
    st.aap[key] = before;
    render();
    toast(errText(e), null, null, { sticky: true });
  }
}

const setNoise = (key, mode) => {
  if (st.aap[key]?.noise === mode) return;
  aapCall(key, 'aap_noise', { mode }, { noise: mode });
};
const setConversation = (key, on) => aapCall(key, 'aap_conversation', { on }, { conversation: on });

let adaptiveTimer = null;
document.addEventListener('input', (e) => {
  const r = e.target.closest('[data-adaptive]');
  if (!r) return;
  const key = r.closest('[data-key]').dataset.key;
  const level = Number(r.value);
  r.style.setProperty('--p', level + '%');
  if (st.aap[key]) st.aap[key].adaptive = level;
  clearTimeout(adaptiveTimer);
  adaptiveTimer = setTimeout(() => api.invoke('aap_adaptive', { key, level }).catch(() => {}), 120);
});
document.addEventListener('pointerdown', (e) => {
  if (e.target.closest('[data-adaptive]')) st.sliding = true;
});
document.addEventListener('pointerup', () => {
  if (!st.sliding) return;
  st.sliding = false;
  if (st.pendingRender) render();
});

async function setRadio(on) {
  if (st.radioBusy) return;
  st.radioBusy = true;
  st.radioError = null;
  $('#radio').setAttribute('aria-checked', String(on));
  render();
  try {
    await api.invoke('set_radio', { on });
  } catch (e) {
    st.radioError = errText(e);
    toast(on ? 'Bluetooth ließ sich nicht einschalten' : 'Bluetooth ließ sich nicht ausschalten', null, null, { sticky: true });
  }
  st.radioBusy = false;
  render();
}

async function setOutput(key) {
  const d = dev(key);
  try {
    await api.invoke('set_output', { key });
  } catch (e) {
    toast(`${nameOf(d)}: ${errText(e)}`, null, null, { sticky: true });
  }
}

async function unpair(key) {
  const d = dev(key);
  const name = nameOf(d);
  st.busy.set(key, 'disconnect');
  render();
  try {
    await api.invoke('unpair', { key });
    toast(`${name} entkoppelt`);
  } catch (e) {
    toast(`${name}: ${errText(e)}`, null, null, { sticky: true });
  }
  st.busy.delete(key);
  render();
}

function hideDevice(key) {
  const d = dev(key);
  setPref(key, { hidden: true });
  toast(`${nameOf(d)} ausgeblendet`, 'Rückgängig', () => setPref(key, { hidden: false }));
}

function startRename(key) {
  closeMenu();
  st.editing = key;
  render();
}
function finishRename(save) {
  const key = st.editing;
  if (!key) return;
  const input = $('#rename');
  const value = input ? input.value.trim() : '';
  st.editing = null;
  const d = dev(key);
  if (save && d) {
    setPref(key, { alias: value && value !== d.name ? value : null });
  } else {
    render();
  }
  $(`#main [data-key="${key}"]`)?.focus({ preventScroll: true });
}

// ---------------------------------------------------------------- Menü

function openMenu(target, at) {
  st.menu = target;
  st.confirmUnpair = false;
  st.menuAt = at;
  renderMenu();
  requestAnimationFrame(() => $('#menu .mi')?.focus({ preventScroll: true }));
}

function closeMenu() {
  if (!st.menu) return;
  const key = st.menu.key;
  st.menu = null;
  $('#menu').hidden = true;
  if (key) $(`#main [data-key="${key}"]`)?.focus({ preventScroll: true });
}

function mi(act, icon, label, cls = '') {
  return `<button class="mi ${cls}" role="menuitem" data-mact="${act}">${icon}<span>${label}</span></button>`;
}
function radioItems(list, cur, prefix) {
  return list
    .map(([v, label]) => `<button class="mi" role="menuitemradio" aria-checked="${cur === v}" data-mact="${prefix}${v}">
        ${cur === v ? I.check.replace('class="i', 'class="i tick') : '<span class="i tick"></span>'}<span>${label}</span></button>`)
    .join('');
}

function renderMenu() {
  const menu = $('#menu');
  let html = '';
  if (st.menu.items) {
    html = st.menu.items
      .map(([label, checked], i) => `<button class="mi" role="menuitemradio" aria-checked="${checked}" data-mact="item:${i}">
        ${checked ? I.check.replace('class="i', 'class="i tick') : '<span class="i tick"></span>'}<span>${esc(label)}</span></button>`)
      .join('');
  } else if (st.menu.sort) {
    html = radioItems(SORTS, st.settings.sort, 'sort:');
  } else if (st.menu.combo) {
    const key = st.menu.combo;
    html = radioItems(CHOICES[key], st.settings[key], `set:${key}:`);
  } else {
    const d = dev(st.menu.key);
    if (!d) return closeMenu();
    const p = pref(d.key);
    html = `<div class="menu-head"><div class="menu-title">${esc(nameOf(d))}</div>
      <div class="menu-sub">${d.address}${d.le ? ' · LE' : ''}</div></div>`;
    if (d.connected) {
      if (canDisconnect(d)) html += mi('disconnect', I.unlink, 'Trennen');
      if (d.audio && !d.output) html += mi('output', I.volume, 'Als Audioausgabe verwenden');
    } else {
      html += mi('connect', I.link, 'Verbinden');
    }
    html += mi('favorite', p.favorite ? I.unpin : I.pin, p.favorite ? 'Nicht mehr anheften' : 'Oben anheften');
    html += mi('rename', I.rename, 'Umbenennen');
    html += mi('hide', I.hide, 'Ausblenden');
    html += '<div class="menu-gap"></div>';
    html += st.confirmUnpair
      ? mi('unpair-confirm', I.trash, 'Wirklich entkoppeln?', 'danger confirm')
      : mi('unpair', I.trash, 'Entkoppeln', 'danger');
  }
  menu.innerHTML = html;
  menu.hidden = false;
  placeMenu();
}

function placeMenu() {
  const menu = $('#menu');
  menu.classList.remove('sheet', 'up');
  menu.style.left = menu.style.top = '';
  const W = window.innerWidth;
  const H = window.innerHeight;
  const mw = menu.offsetWidth;
  const mh = menu.offsetHeight;
  if (mh > H - 16) {
    menu.classList.add('sheet');
    return;
  }
  let x;
  let y;
  let origin = 'top left';
  const at = st.menuAt;
  if (at?.el) {
    const r = at.el.getBoundingClientRect();
    x = r.right - mw;
    y = r.bottom + 4;
    origin = 'top right';
    if (y + mh > H - 8) {
      y = r.top - mh - 4;
      origin = 'bottom right';
    }
  } else {
    x = (at?.x ?? 20) + 2;
    y = (at?.y ?? 20) + 2;
    if (y + mh > H - 8) {
      y = at.y - mh - 2;
      origin = 'bottom left';
    }
  }
  x = Math.max(8, Math.min(x, W - mw - 8));
  y = Math.max(8, Math.min(y, H - mh - 8));
  menu.style.left = `${x}px`;
  menu.style.top = `${y}px`;
  menu.classList.toggle('up', origin.startsWith('bottom'));
}

async function menuAction(act) {
  if (act.startsWith('item:')) {
    const run = st.menu.items[Number(act.slice(5))][2];
    closeMenu();
    run?.();
    return;
  }
  if (act.startsWith('set:')) {
    const [, key, value] = act.split(':');
    st.settings[key] = Number(value);
    closeMenu();
    $(`[data-combo="${key}"]`)?.focus({ preventScroll: true });
    saveSettings();
    render();
    return;
  }
  if (act.startsWith('sort:')) {
    st.settings.sort = act.slice(5);
    closeMenu();
    saveSettings();
    render();
    return;
  }
  const key = st.menu?.key;
  const d = dev(key);
  if (!d) return closeMenu();
  switch (act) {
    case 'connect': closeMenu(); connect(key); break;
    case 'disconnect': closeMenu(); disconnect(key); break;
    case 'output': closeMenu(); setOutput(key); break;
    case 'favorite': closeMenu(); setPref(key, { favorite: !pref(key).favorite }); break;
    case 'rename': startRename(key); break;
    case 'hide': closeMenu(); hideDevice(key); break;
    case 'unpair':
      st.confirmUnpair = true;
      renderMenu();
      $('#menu [data-mact="unpair-confirm"]')?.focus();
      break;
    case 'unpair-confirm': closeMenu(); unpair(key); break;
  }
}

// ---------------------------------------------------------------- Meldung

let toastTimer = null;
function toast(text, actionLabel, action, opts = {}) {
  const el = $('#toast');
  clearTimeout(toastTimer);
  el.classList.toggle('warn', !!opts.sticky);
  el.innerHTML = `${opts.sticky ? I.alert : I.check}<span class="toast-text">${esc(text)}</span>${
    actionLabel ? `<button class="btn sm toast-btn">${esc(actionLabel)}</button>` : ''}`;
  el.hidden = false;
  el.style.animation = 'none';
  void el.offsetWidth;
  el.style.animation = '';
  const btn = $('.toast-btn', el);
  if (btn) {
    btn.onclick = () => {
      el.hidden = true;
      action?.();
    };
  }
  if (!opts.sticky) toastTimer = setTimeout(() => (el.hidden = true), 5000);
  else toastTimer = setTimeout(() => (el.hidden = true), 12000);
}

// ---------------------------------------------------------------- Eingaben

document.addEventListener('contextmenu', (e) => {
  e.preventDefault();
  const item = e.target.closest('[data-key]');
  if (item && !st.editing) openMenu({ key: item.dataset.key }, { x: e.clientX, y: e.clientY });
});

document.addEventListener('mousedown', (e) => {
  if (st.menu && !e.target.closest('#menu')) closeMenu();
  if (st.editing && !e.target.closest('#rename')) finishRename(true);
});

document.addEventListener('click', (e) => {
  const t = e.target;
  const mact = t.closest('[data-mact]');
  if (mact) return menuAction(mact.dataset.mact);

  const act = t.closest('[data-act]');
  const item = t.closest('[data-key]');
  if (act) {
    const key = item?.dataset.key;
    switch (act.dataset.act) {
      case 'connect': return connect(key);
      case 'disconnect': return disconnect(key);
      case 'menu': return openMenu({ key }, { el: act });
      case 'sort': return openMenu({ sort: true }, { el: act });
      case 'stale':
        st.staleOpen = !st.staleOpen;
        return render();
      case 'radio-on': return setRadio(true);
      case 'noise': return setNoise(key, Number(act.dataset.mode));
      case 'conv': return setConversation(key, act.getAttribute('aria-checked') !== 'true');
      case 'settings': return showView('settings');
      case 'add': return api.invoke('open', { what: 'add' });
      case 'windows': return api.invoke('open', { what: 'bluetooth' });
      case 'quit': return api.invoke('quit').catch(() => {});
    }
  }
  if (item && !t.closest('#rename') && !t.closest('.pod-ctl')) {
    const d = dev(item.dataset.key);
    if (!d) return;
    if (item.classList.contains('row')) connect(d.key);
    else openMenu({ key: d.key }, { el: item });
  }

  const cb = t.closest('[data-combo]');
  if (cb) return openMenu({ combo: cb.dataset.combo }, { el: cb });
  const tg = t.closest('[data-toggle]');
  if (tg) {
    const k = tg.dataset.toggle;
    st.settings[k] = !st.settings[k];
    saveSettings();
    render();
  }
  const un = t.closest('[data-unhide]');
  if (un) setPref(un.dataset.unhide, { hidden: false });
});

$('#radio').addEventListener('click', () => setRadio($('#radio').getAttribute('aria-checked') !== 'true'));
$('#add').addEventListener('click', () => api.invoke('open', { what: 'add' }));
$('#windows').addEventListener('click', () => api.invoke('open', { what: 'bluetooth' }));

document.addEventListener('keydown', (e) => {
  const k = e.key;
  // Browser-Kürzel abfangen, die in einem Flyout nichts verloren haben.
  if ((e.ctrlKey && ['r', 'f', 'p', 'g', 'u', 'j', 'h'].includes(k.toLowerCase())) || ['F3', 'F7', 'F12'].includes(k)) {
    e.preventDefault();
    return;
  }
  if (st.editing) {
    if (k === 'Enter') { e.preventDefault(); finishRename(true); }
    if (k === 'Escape') { e.preventDefault(); finishRename(false); }
    return;
  }
  if (k === 'Escape') {
    e.preventDefault();
    if (st.menu) closeMenu();
    else if (st.view !== 'home') showView('home');
    else api.invoke('hide');
    return;
  }
  if (e.ctrlKey && k === ',') {
    e.preventDefault();
    showView(st.view === 'settings' ? 'home' : 'settings');
    return;
  }
  if (k === 'F5') {
    e.preventDefault();
    api.invoke('refresh');
    return;
  }
  if (st.menu) {
    const items = $$('#menu .mi');
    const i = items.indexOf(document.activeElement);
    if (k === 'ArrowDown' || k === 'ArrowUp') {
      e.preventDefault();
      const n = items.length;
      items[(i + (k === 'ArrowDown' ? 1 : -1) + n) % n]?.focus();
    }
    return;
  }
  const cur = document.activeElement;
  if (cur?.matches('.field')) return;
  if (cur?.matches('input[type="range"]') && (k === 'ArrowLeft' || k === 'ArrowRight')) return;
  // Geräuschkontrolle: Pfeile links/rechts wählen den Modus wie bei Optionsfeldern.
  if (cur?.classList.contains('seg-btn') && (k === 'ArrowLeft' || k === 'ArrowRight')) {
    e.preventDefault();
    const btns = $$('.seg-btn', cur.parentElement);
    const next = btns[(btns.indexOf(cur) + (k === 'ArrowRight' ? 1 : -1) + btns.length) % btns.length];
    next.focus();
    next.click();
    return;
  }
  if (cur?.matches('[data-adaptive]') && (k === 'ArrowLeft' || k === 'ArrowRight')) return;
  const dir = { ArrowDown: 'down', ArrowUp: 'up', ArrowLeft: 'left', ArrowRight: 'right' }[k];
  if (dir) {
    e.preventDefault();
    const next = neighbor(cur, dir);
    next?.focus();
    next?.scrollIntoView({ block: 'nearest' });
    return;
  }
  const key = cur?.dataset?.key;
  if (!key) return;
  if (k === 'Enter' || k === ' ') {
    e.preventDefault();
    cur.click();
  } else if (k === 'ContextMenu' || (e.shiftKey && k === 'F10')) {
    e.preventDefault();
    openMenu({ key }, { el: cur });
  } else if (k === 'F2') {
    e.preventDefault();
    startRename(key);
  } else if (k === 'Delete') {
    e.preventDefault();
    hideDevice(key);
  }
});

// Pfeiltasten im Raster: nach Lage auf dem Bildschirm, nicht nach Reihenfolge im Code.
function neighbor(cur, dir) {
  const nav = st.view === 'main' ? $$('#main [data-nav]') : $$(`#${st.view} button, #${st.view} input`).filter((b) => !b.disabled && b.offsetParent);
  if (!cur || !nav.includes(cur)) return nav[0];
  const r = cur.getBoundingClientRect();
  const cx = r.left + r.width / 2;
  const cy = r.top + r.height / 2;
  let best = null;
  let score = Infinity;
  for (const el of nav) {
    if (el === cur) continue;
    const q = el.getBoundingClientRect();
    const dx = q.left + q.width / 2 - cx;
    const dy = q.top + q.height / 2 - cy;
    const sameRow = Math.abs(dy) < Math.min(r.height, q.height) / 2;
    let d;
    if (dir === 'down') d = dy > 4 ? dy * 1000 + Math.abs(dx) : Infinity;
    else if (dir === 'up') d = dy < -4 ? -dy * 1000 + Math.abs(dx) : Infinity;
    else if (dir === 'right') d = sameRow && dx > 4 ? dx : Infinity;
    else d = sameRow && dx < -4 ? -dx : Infinity;
    if (d < score) {
      score = d;
      best = el;
    }
  }
  return best;
}

// ---------------------------------------------------------------- Fenstergröße

let fitQueued = false;
function fit() {
  if (fitQueued) return;
  fitQueued = true;
  requestAnimationFrame(() => {
    fitQueued = false;
    const h = Math.ceil($('#app').getBoundingClientRect().height);
    api.invoke('fit', { height: h }).catch(() => {});
  });
}
new ResizeObserver(fit).observe($('#app'));

function setMaxHeight(h) {
  if (h > 200) document.documentElement.style.setProperty('--maxh', `${Math.floor(h)}px`);
}

// ---------------------------------------------------------------- Erscheinungsbild von Windows

function applyTheme(t) {
  if (!t) return;
  const root = document.documentElement;
  root.dataset.theme = t.light ? 'light' : 'dark';
  root.style.setProperty('--accent', t.accent);
  root.style.setProperty('--accent-text', t.accentText);
  root.style.setProperty('--on-accent', t.onAccent);
  root.classList.toggle('acrylic', !!t.acrylic);
}

// ---------------------------------------------------------------- Start

(async function start() {
  $('#add').innerHTML = `${I.add}<span>Gerät hinzufügen</span>`;
  $('#windows').innerHTML = `<span>Windows-Einstellungen</span>${I.external}`;

  const [snap, settings, maxH, theme, aap, pods] = await Promise.all([
    api.invoke('snapshot'),
    api.invoke('get_settings'),
    api.invoke('limits').catch(() => 640),
    api.invoke('theme').catch(() => null),
    api.invoke('aap_state').catch(() => ({})),
    api.invoke('pods_state').catch(() => ({})),
  ]);
  applyTheme(theme);
  st.aap = aap || {};
  st.pods = pods || {};
  st.snap = snap;
  st.settings = settings;
  st.settings.devices = st.settings.devices || {};
  setMaxHeight(maxH);
  render();

  api.listen('snapshot', (e) => {
    st.snap = e.payload;
    // Verbunden gemeldet: Fehler und Wartezustand am Gerät auflösen.
    for (const d of st.snap.devices) if (d.connected) st.errors.delete(d.key);
    render();
  });
  api.listen('aap', (e) => {
    st.aap = e.payload || {};
    render();
  });
  api.listen('pods', (e) => {
    st.pods = e.payload || {};
    render();
  });
  api.listen('shown', (e) => {
    setMaxHeight(e.payload.maxHeight);
    applyTheme(e.payload.theme);
    const app = $('#app');
    app.classList.remove('enter');
    void app.offsetWidth;
    app.classList.add('enter');
    app.focus({ preventScroll: true });
  });
  api.listen('hidden', () => {
    closeMenu();
    if (st.editing) finishRename(true);
    $('#toast').hidden = true;
    st.errors.clear();
    st.staleOpen = false;
    st.view = 'home';
    for (const el of $$('.view')) el.hidden = el.id !== 'home';
    $('#scroll').scrollTop = 0;
    render();
  });
})();
