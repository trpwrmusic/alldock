'use strict';
// Nur im Browser aktiv (ohne Tauri): Testdaten für Bildschirmfotos und Zustände.
// ?state=off | noadapter | empty | loading   ?connected=keys,…   ?fail=key   ?view=settings
// AirPods-Steuerung: ?aap=ready (Standard) | opening | error | none (kein Treiber)   ?noise=1..4
// AirPods-Werbung: ?ears=imOhr,imEtui (Standard 2,0)   ?pods=none (noch nichts empfangen)   ?nocase
(function () {
  if (window.__TAURI__) return;
  const q = new URLSearchParams(location.search);
  const now = Date.now();
  const day = 864e5;
  const D = (key, name, kind, le, daysAgo, battery, audio) => ({
    key, address: key.match(/../g).join(':').toUpperCase(), name, kind, le,
    connected: false, battery, lastConnected: daysAgo == null ? null : now - daysAgo * day, audio, output: false,
  });
  const devices = [
    D('f506b40928b5', 'AirPods Pro', 'earbuds', false, 3, null, true),
    D('8f219e9cb0eb', 'AirPods Pro (2)', 'earbuds', false, 200, null, true),
    D('149d439536b3', 'JBL Flip 5', 'speaker', false, 200, null, true),
    D('6f5da2cec255', 'JBL Go 3', 'speaker', false, 50, null, true),
    D('a4c123b1612d', 'Jabra Evolve2 75', 'headset', false, 200, 6, true),
    D('dba41ecccc3f', 'Logi M196', 'mouse', true, 335, 92, false),
    D('43b026c48bbf', 'Logi M196', 'mouse', true, 54, 78, false),
    D('c1626e53a130', 'Logi M196', 'mouse', true, 106, 82, false),
    D('5ec84d8dbc74', 'Modern Mobile Mouse', 'mouse', true, 41, 100, false),
    D('b7a767c76fb0', 'Pro Controller', 'gamepad', false, 15, null, false),
    D('08f86bebb273', 'Galaxy S22 Ultra', 'phone', false, 64, null, false),
    D('33feff9243a8', 'Surface Arc Mouse', 'mouse', true, 279, 98, false),
    D('216fdaeeb975', 'TOZO-NC2', 'earbuds', false, 52, 10, true),
    D('53f16947ccf2', 'UGREEN BLE Mouse', 'mouse', true, 14, 100, false),
    D('254770f58904', 'UGREEN BLE Mouse', 'mouse', true, 40, 77, false),
    D('7f6a6f0fb23c', 'UGREEN KB 5.0', 'keyboard', true, 112, 99, false),
    D('729fae923d5a', 'WH-1000XM4', 'headphones', false, 64, 20, true),
    D('4fd12aabfe22', 'WH-1000XM4', 'headphones', false, 49, 10, true),
    D('d272d1371c17', 'XGIMI HORIZON', 'tv', false, 134, null, true),
    D('404e4fb44003', '[Samsung] MINI 4A7E21 J-Series', 'headset', false, 200, null, true),
  ];
  const connected = (q.get('connected') ?? 'f506b40928b5,7f6a6f0fb23c,53f16947ccf2').split(',').filter(Boolean);
  for (const d of devices) {
    if (connected.includes(d.key)) {
      d.connected = true;
      d.lastConnected = now;
    }
  }
  const out = devices.find((d) => d.connected && d.audio);
  if (out) out.output = true;
  const airpods = devices.find((d) => d.key === 'f506b40928b5');
  airpods.apple = true;
  if (airpods.connected && q.get('airbat')) airpods.battery = Number(q.get('airbat'));

  const state = q.get('state');
  const snap = {
    scanned: state !== 'loading',
    adapter: state !== 'noadapter',
    radioOn: state !== 'off' && state !== 'noadapter',
    devices: state === 'empty' || state === 'noadapter' ? [] : devices,
    aapDriver: q.get('aap') !== 'none',
  };
  const aapMode = q.get('aap') || 'ready';
  const aap = {};
  if (airpods.connected && snap.aapDriver) {
    aap[airpods.key] = {
      ready: aapMode === 'ready', opening: aapMode === 'opening',
      error: aapMode === 'error' ? 'Das Gerät ist nicht bereit.' : null,
      noise: aapMode === 'ready' ? Number(q.get('noise') || 4) : null,
      conversation: aapMode === 'ready' ? true : null,
      adaptive: 50,
      left: { level: q.has('full') ? 100 : 80, charging: q.has('charging') }, right: { level: q.has('full') ? 100 : 60, charging: q.has('charging') },
      case: { level: q.has('full') ? 100 : 80, charging: q.has('charging') },
    };
  }
  const pods = {};
  if (airpods.connected && q.get('pods') !== 'none') {
    const [inEar, inCase] = (q.get('ears') || '2,0').split(',').map(Number);
    const lvl = (n) => (q.has('full') ? 100 : n);
    pods[airpods.key] = {
      left: { level: lvl(85), charging: q.has('charging') }, right: { level: lvl(55), charging: q.has('charging') },
      case: q.has('nocase') ? null : { level: lvl(85), charging: q.has('charging') }, inEar, inCase,
    };
  }
  if (!snap.radioOn) for (const d of snap.devices) { d.connected = false; d.output = false; }
  const settings = {
    podsPause: q.has('pause'),
    sort: q.get('sort') || 'recent', staleDays: 90, lowBattery: 20, hotkey: true, autostart: true,
    devices: { '729fae923d5a': { alias: 'WH-1000XM4 Büro', favorite: true }, '404e4fb44003': { hidden: true } },
  };
  const listeners = {};
  const dock = {
    sound: {
      volume: Number(q.get('vol') ?? 46), muted: q.has('muted'), micMuted: q.has('mic'),
      outputs: [
        { id: 'a', name: 'AirPods Pro', sub: 'Kopfhörer', kind: 'headphones', current: true },
        { id: 'l', name: 'Lautsprecher', sub: 'Realtek(R) Audio', kind: 'speaker', current: false },
      ],
      inputs: [{ id: 'm', name: 'AMD Audio Device', sub: 'Microphone Array', kind: 'mic', current: true }],
    },
    wifi: { adapter: true, on: !q.has('nowifi'), ssid: q.has('nowifi') ? null : 'Heimnetz 5G', signal: 80 },
    brightness: 63, battery: { percent: Number(q.get('bat') ?? 76), charging: q.has('charging'), plugged: q.has('charging'), minutes: 182 },
    night: false, dark: !matchMedia('(prefers-color-scheme: light)').matches, awake: false,
    saver: { enabled: true, seconds: 600, chosen: true },
  };
  const nets = [
    { ssid: 'Heimnetz 5G', signal: 80, secured: true, connected: true, known: true },
    { ssid: 'Heimnetz', signal: 64, secured: true, connected: false, known: true },
    { ssid: 'Nachbarn oben', signal: 41, secured: true, connected: false, known: false },
    { ssid: 'eduroam', signal: 30, secured: true, connected: false, known: false, enterprise: true },
    { ssid: 'Gäste', signal: 18, secured: false, connected: false, known: false },
  ];
  const art = `data:image/svg+xml,${encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="g" x2="1" y2="1"><stop stop-color="#ff8a5c"/><stop offset="1" stop-color="#5b3cc4"/></linearGradient></defs><rect width="100" height="100" fill="url(#g)"/><circle cx="62" cy="42" r="22" fill="#ffe3b0"/></svg>')}`;
  const media = q.has('nomedia') ? null : {
    id: 's', app: 'Spotify', title: 'Ein Titel, der nicht ganz in die Zeile passt', artist: 'Beispielband', playing: true, canNext: true, canPrev: true, canSeek: true,
    position: 61000, positionAt: now, duration: 214000, cover: q.has('nocover') ? 0 : 7, others: [['c', 'Google Chrome']],
  };
  const sendDock = () => emit('dock', JSON.parse(JSON.stringify(dock)));
  const emit = (ev, payload) => (listeners[ev] || []).forEach((f) => f({ payload }));
  const clone = () => JSON.parse(JSON.stringify(snap));
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  window.__MOCK__ = {
    listen(ev, fn) { (listeners[ev] ||= []).push(fn); return Promise.resolve(() => {}); },
    async invoke(cmd, args = {}) {
      switch (cmd) {
        case 'snapshot': return clone();
        case 'get_settings': return JSON.parse(JSON.stringify(settings));
        case 'limits': return 720;
        case 'theme': {
          const light = matchMedia('(prefers-color-scheme: light)').matches;
          return light
            ? { light, accent: q.get('accent') || '#0067c0', accentText: '#003e92', onAccent: '#ffffff', acrylic: false }
            : { light, accent: q.get('accent') || '#4cc2ff', accentText: '#99ebff', onAccent: '#000000', acrylic: false };
        }
        case 'save_settings': Object.assign(settings, args.settings); return;
        case 'aap_state': return JSON.parse(JSON.stringify(aap));
        case 'pods_state': return JSON.parse(JSON.stringify(pods));
        case 'aap_noise': await sleep(150); aap[args.key].noise = args.mode; emit('aap', JSON.parse(JSON.stringify(aap))); return;
        case 'aap_conversation': aap[args.key].conversation = args.on; emit('aap', JSON.parse(JSON.stringify(aap))); return;
        case 'aap_adaptive': aap[args.key].adaptive = args.level; emit('aap', JSON.parse(JSON.stringify(aap))); return;
        case 'connect': {
          await sleep(1400);
          if (q.get('fail') === args.key) throw 'Nicht erreichbar';
          snap.radioOn = true;
          const d = snap.devices.find((x) => x.key === args.key);
          d.connected = true; d.lastConnected = Date.now();
          if (d.battery == null && !d.audio) d.battery = 64;
          emit('snapshot', clone());
          return;
        }
        case 'disconnect': {
          await sleep(700);
          const d = snap.devices.find((x) => x.key === args.key);
          d.connected = false; d.output = false;
          emit('snapshot', clone());
          return;
        }
        case 'set_radio': {
          await sleep(500);
          snap.radioOn = args.on;
          if (!args.on) for (const d of snap.devices) d.connected = false;
          emit('snapshot', clone());
          return;
        }
        case 'set_output': {
          for (const d of snap.devices) d.output = d.key === args.key;
          emit('snapshot', clone());
          return;
        }
        case 'unpair': {
          await sleep(400);
          snap.devices = snap.devices.filter((x) => x.key !== args.key);
          emit('snapshot', clone());
          return;
        }
        case 'dock_state': return JSON.parse(JSON.stringify(dock));
        case 'media_state': return media;
        case 'cover': return art;
        case 'app_volumes': return [
          { key: 'g', name: 'Google Chrome', icon: null, volume: 100, muted: false, active: false },
          { key: 'p', name: 'Spotify', icon: null, volume: 62, muted: false, active: true },
          { key: 'system', name: 'Systemtöne', icon: null, volume: 40, muted: true, active: false },
        ];
        case 'set_volume': dock.sound.volume = args.value; dock.sound.muted = false; sendDock(); return;
        case 'set_brightness': dock.brightness = args.value; sendDock(); return;
        case 'set_endpoint': for (const e of dock.sound.outputs) e.current = e.id === args.id; sendDock(); return;
        case 'set_saver': Object.assign(dock.saver, { seconds: args.seconds, enabled: true }); sendDock(); return;
        case 'set_switch': {
          await sleep(150);
          const { what, on } = args;
          if (what === 'mute') dock.sound.muted = on;
          else if (what === 'mic') dock.sound.micMuted = on;
          else if (what === 'wifi') dock.wifi = { ...dock.wifi, on, ssid: null };
          else if (what === 'saver') dock.saver.enabled = on;
          else dock[what] = on;
          sendDock();
          return;
        }
        case 'wifi_list': if (q.has('noloc')) throw 'location'; return nets.map((n) => ({ ...n }));
        case 'wifi_connect': {
          await sleep(1200);
          if (args.password === 'falsch123') throw 'Keine Verbindung. Stimmt das Kennwort?';
          for (const n of nets) n.connected = n.ssid === args.ssid;
          dock.wifi.ssid = args.ssid;
          sendDock();
          return;
        }
        default: return;
      }
    },
  };
  if (q.get('view')) setTimeout(() => showView(q.get('view')), 150);
})();
