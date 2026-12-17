'use strict';
// Symbole aus der Systemschrift von Windows 11 (Segoe Fluent Icons), damit sie exakt wie in Windows aussehen.
(function () {
  const G = {
    headphones: 0xe7f6, earbuds: 0xe7f6, headset: 0xe95b, speaker: 0xe7f5, tv: 0xe7f4, car: 0xe804,
    mouse: 0xe962, keyboard: 0xe765, gamepad: 0xe7fc, phone: 0xe8ea, computer: 0xe7f8, watch: 0xe702,
    printer: 0xe749, other: 0xe702,
    bluetooth: 0xe702, settings: 0xe713, add: 0xe710, more: 0xe712, pin: 0xe718, unpin: 0xe77a,
    rename: 0xe8ac, trash: 0xe74d, hide: 0xed1a, view: 0xe890, link: 0xe71b, unlink: 0xe711,
    external: 0xe8a7, power: 0xe7e8, alert: 0xe783, check: 0xe73e, volume: 0xe767,
    chevronDown: 0xe70d, chevronUp: 0xe70e, chevronLeft: 0xe76b, chevronRight: 0xe76c,
    wifi: 0xe701, lock: 0xe72e, refresh: 0xe72c, brightness: 0xe706, music: 0xe8d6, dock: 0xe9e9,
    mute: 0xe74f, vol0: 0xe992, vol1: 0xe993, vol2: 0xe994, vol3: 0xe995, mic: 0xe720, micOff: 0xf781, sounds: 0xea8f,
    timer: 0xe916, awake: 0xec32, night: 0xf08c, dark: 0xe708, screenshot: 0xf407,
    play: 0xf5b0, pause: 0xf8ae, prev: 0xf8ac, next: 0xf8ad,
  };
  const span = (cp, cls = '') => `<span class="i ${cls}" aria-hidden="true">&#x${cp.toString(16)};</span>`;
  const I = {};
  for (const [k, v] of Object.entries(G)) I[k] = span(v, 'i-' + k);
  I.device = (kind) => I[kind] || I.other;
  // Akku wie in Windows: liegende Batterie, 11 Füllstufen.
  I.battery = (pct) => span(0xeba0 + Math.max(0, Math.min(10, Math.round(pct / 10))), 'i-battery');
  I.batteryCharging = (pct) => span(0xebab + Math.max(0, Math.min(10, Math.round(pct / 10))), 'i-battery');
  I.bolt = span(0xe945, 'i-bolt');
  // Geräuschkontrolle der AirPods: eigene Zeichnungen im Strich der Fluent-Symbole.
  // Person = du; Wellen = Umgebung, die durchkommt; Ring = abgeschirmt; Funke = passt sich an.
  const person = '<circle cx="10" cy="7.1" r="2.9"/><path d="M5.5 15.7c0-2.7 2-4.5 4.5-4.5s4.5 1.8 4.5 4.5"/>';
  const inner = '<path d="M3.6 6c-1.1 2.6-1.1 5.4 0 8M16.4 6c1.1 2.6 1.1 5.4 0 8"/>';
  const outer = '<path d="M1.5 4.2c-1.6 3.9-1.6 7.7 0 11.6M18.5 4.2c1.6 3.9 1.6 7.7 0 11.6"/>';
  const svg = (body) => `<svg class="nc" viewBox="0 0 20 20" aria-hidden="true">${body}</svg>`;
  I.noise = {
    1: svg(person),
    2: svg(person + '<circle cx="10" cy="10" r="8.6"/>'),
    3: svg(person + inner + outer),
    4: svg(person + inner + '<path class="fill" d="M17.2.9l.6 1.5 1.5.6-1.5.6-.6 1.5-.6-1.5-1.5-.6 1.5-.6z"/>'),
  };
  // Fortschrittsring wie WinUI ProgressRing (unbestimmt)
  I.progress = '<svg class="progress" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="7"/></svg>';
  window.I = I;
})();
