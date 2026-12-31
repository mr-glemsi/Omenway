(() => {
  const send = (type, payload = {}) => {
    try { window.ipc.postMessage(JSON.stringify({ type, ...payload })); } catch (_) {}
  };

  const $ = (id) => document.getElementById(id);
  const setText = (el, v) => { if (el && el.textContent !== v) el.textContent = v; };
  const setClass = (el, c) => { if (el && el.className !== c) el.className = c; };
  const CIRC = 2 * Math.PI * 41;

  const S = {
    tab: 0,
    profile: 1,
    turbo: 1,
    maxFan: false,
    minFan: false,
    curveActive: false,
    curveEnabled: false,
    curveDirty: false,
    curve: [[45,30],[60,45],[75,65],[85,85],[92,100]],
    liveTemp: 45,
    liveFanPct: 30,
    liveFanRpm: 1700,
    maxRpmEst: 5500,
    currentHz: 144,
    lowHz: 60,
    maxHz: 144,
    muxSupported: false,
    muxMode: 0,
    kbdEnabled: true,
    kbdZone: 0,
    kbdFourZone: false,
    kbdRgb: [16, 185, 129],
    kbdZoneColors: [[16, 185, 129], [16, 185, 129], [16, 185, 129], [16, 185, 129]],
    kbdBrightness: 100,
    kbdEffect: 0,
    kbdDebounceTimer: null,
    auto: { ac_dc: true, dc_60hz: true, dc_kbd: true, game_detect: true, omen_key: true, osd: true },
    newRuleProfile: 2,
    quickAddProfile: 2,
    adv: { unlocked: false, fs: 95, hu: 5, hd: 7, delay: 3, wd: 45, max: 55 },
    i18n: {},
    toastTimer: null,
  };

  const profNames = () => [
    S.i18n.profile_silent || 'Silent',
    S.i18n.profile_balanced || 'Balanced',
    S.i18n.profile_performance || 'Performance',
    S.i18n.profile_custom || 'Custom',
  ];
  const turboNames = () => [
    S.i18n.turbo_off || 'Off',
    S.i18n.turbo_efficient || 'Efficient',
    S.i18n.turbo_aggressive || 'Aggressive',
  ];

  const tempCls = (t) => (t >= 85 ? 't-hot' : t >= 72 ? 't-warm' : 't-cool');

  function showToast(msg) {
    if (!msg) return;
    const el = $('toast');
    el.textContent = msg;
    el.classList.add('show');
    clearTimeout(S.toastTimer);
    S.toastTimer = setTimeout(() => el.classList.remove('show'), 3600);
  }

  function applyI18n(tr) {
    S.i18n = tr || {};
    document.querySelectorAll('[data-i18n]').forEach((el) => {
      const k = el.getAttribute('data-i18n');
      if (S.i18n[k]) el.textContent = S.i18n[k];
    });
    updatePageTitle();
    syncProfileUI();
    syncTurboUI();
    $('rule-prof-btn').textContent = profNames()[S.newRuleProfile];
    $('games-prof-btn').textContent = profNames()[S.quickAddProfile];
  }

  function updatePageTitle() {
    const map = [
      S.i18n.nav_overview || 'Overview',
      S.i18n.nav_fan_power || 'Fan & Power',
      S.i18n.nav_gpu_display || 'GPU & Display',
      S.i18n.nav_keyboard || 'Keyboard RGB',
      S.i18n.nav_automation || 'Automations',
      S.i18n.nav_settings || 'Settings',
      S.i18n.nav_advanced || 'Advanced',
    ];
    $('page-title').textContent = map[S.tab] || 'Overview';
  }

  function setTab(idx) {
    S.tab = idx;
    document.querySelectorAll('.nav-item').forEach((b) => {
      b.classList.toggle('active', Number(b.dataset.tab) === idx);
    });
    document.querySelectorAll('.page').forEach((p, i) => {
      p.classList.toggle('active', i === idx);
    });
    updatePageTitle();
    send('set_tab', { tab: idx });
    if (idx === 1) renderCurveSvg();
  }

  function syncProfileUI() {
    document.body.dataset.profile = String(S.profile);
    const name = profNames()[S.profile] || 'Balanced';
    ($('hdr-profile-lbl') || $('hdr-profile')).textContent = name;
    $('qc-profile-pill').textContent = name;
    document.querySelectorAll('[data-prof]').forEach((b) => {
      b.classList.toggle('active', Number(b.dataset.prof) === S.profile);
    });
  }

  function syncTurboUI() {
    const lbl = turboNames()[S.turbo] || 'Efficient';
    $('ov-turbo-btn').textContent = lbl;
    const p = $('ov-turbo-pill');
    p.textContent = lbl;
    p.className = 'pill ' + (S.turbo === 2 ? 'danger' : S.turbo === 1 ? 'ok' : '');
    document.querySelectorAll('#fp-turbo-seg button').forEach((b) => {
      b.classList.toggle('active', Number(b.dataset.turbo) === S.turbo);
    });
  }

  function syncThermalUI() {
    const mode = S.maxFan ? 'max' : S.minFan ? 'min' : S.curveActive ? 'manual' : 'auto';
    document.querySelectorAll('#fp-thermal-seg button').forEach((b) => {
      const active = b.dataset.th === mode;
      b.classList.toggle('active', active);
      b.classList.toggle('danger', active && mode === 'max');
    });
    $('hdr-max-fan').classList.toggle('danger-solid', S.maxFan);
    $('sw-curve').classList.toggle('on', S.curveEnabled);
    $('fp-curve-mode-lbl').textContent = S.curveActive
      ? 'CUSTOM CURVE ACTIVE'
      : S.maxFan
      ? 'MAX FAN OVERRIDE'
      : S.minFan
      ? 'MIN FAN OVERRIDE'
      : 'AUTO PROFILE ACTIVE';
    $('fp-curve-mode-lbl').style.color = S.maxFan
      ? 'var(--danger)'
      : S.minFan
      ? 'var(--text-3)'
      : 'var(--accent)';
    $('btn-curve-apply').disabled = !S.curveEnabled;
    $('btn-curve-reset').disabled = !S.curveEnabled;
    $('fp-dirty').style.display = S.curveDirty ? '' : 'none';
  }

  function syncHzUI() {
    const label = `${S.currentHz} Hz`;
    $('hdr-hz').textContent = label;
    $('ov-hz-btn').textContent = label;
    $('gpu-hz-pill').textContent = `${S.currentHz} Hz Active`;
    const lowLbl = $('hz-60').querySelector('.mode-tile-title');
    if (lowLbl) lowLbl.textContent = `${S.lowHz} Hz`;
    $('hz-max-lbl').textContent = `${S.maxHz} Hz`;
    $('hz-60').classList.toggle('active', S.currentHz <= S.lowHz + 2);
    $('hz-max').classList.toggle('active', S.currentHz >= S.maxHz - 2);
  }

  function syncMuxUI() {
    $('mux-hybrid').classList.toggle('active', S.muxMode === 0);
    $('mux-discrete').classList.toggle('active', S.muxMode === 1);
  }

  function setGauge(id, pct, asleep = false) {
    const el = $(id);
    const clamped = Math.max(0, Math.min(100, pct));
    el.style.strokeDasharray = CIRC.toFixed(1);
    el.style.strokeDashoffset = (asleep ? 0 : CIRC * (1 - clamped / 100)).toFixed(1);
    if (id === 'arc-gpu') {
      el.setAttribute('stroke', asleep ? 'url(#g-sleep)' : 'url(#g-gpu)');
      el.style.opacity = asleep ? '0.42' : '1';
    }
  }

  const ICON_CACHE = Object.create(null);
  const lastWakeSig = {};
  const FALLBACK_APP_SVG = `<span class="wake-ico-fallback"><svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 9h18"/></svg></span>`;

  function renderWakeList(targetId, countId, apps) {
    const box = $(targetId);
    const cnt = $(countId);
    if (!apps || apps.length === 0) {
      if (lastWakeSig[targetId] === '__empty__') return;
      lastWakeSig[targetId] = '__empty__';
      cnt.style.display = 'none';
      box.innerHTML = `<div class="empty-state">${esc(S.i18n.dgpu_no_wake_apps || 'No active dGPU processes (idle-safe).')}</div>`;
      return;
    }
    for (const a of apps) {
      if (a.icon) ICON_CACHE[a.exe_name] = a.icon;
    }
    const sig = apps.map((a) => `${a.pid}:${a.vram_mb}:${a.exe_name}:${ICON_CACHE[a.exe_name] ? 1 : 0}`).join('|');
    if (lastWakeSig[targetId] === sig) return;
    lastWakeSig[targetId] = sig;

    cnt.style.display = '';
    setText(cnt, String(apps.length));
    box.innerHTML = apps.map((a) => {
      const ico = ICON_CACHE[a.exe_name];
      return `
      <div class="wake-row">
        <div class="wake-proc">
          ${ico ? `<img class="wake-ico" src="${ico}" alt="" decoding="async"/>` : FALLBACK_APP_SVG}
          <span class="wake-exe" title="${esc(a.exe_name)}">${esc(a.exe_name)}</span>
        </div>
        <span class="tabular" style="color:var(--text-3)">${a.pid}</span>
        <span class="tabular right" style="color:${a.vram_mb > 0 ? 'var(--text-1)' : 'var(--text-3)'}">${a.vram_mb > 0 ? a.vram_mb + ' MB' : '—'}</span>
        <button class="btn-end" data-kill-pid="${a.pid}" title="End ${esc(a.exe_name)}">End</button>
      </div>
    `;
    }).join('');
    box.querySelectorAll('[data-kill-pid]').forEach((btn) => {
      btn.onclick = () => {
        btn.disabled = true;
        btn.textContent = '...';
        send('kill_dgpu_process', { pid: Number(btn.dataset.killPid) });
      };
    });
  }

  function renderRules(rules) {
    const box = $('rules-list');
    const cnt = $('rules-cnt');
    if (!rules || rules.length === 0) {
      cnt.style.display = 'none';
      box.innerHTML = '<div class="empty-state">No rules yet — add from Detected Games or type any .exe above.</div>';
      return;
    }
    cnt.style.display = '';
    cnt.textContent = String(rules.length);
    box.innerHTML = rules.map((r) => `
      <div class="rule-row">
        <div style="display:flex;align-items:center;gap:8px;min-width:0">
          <strong style="font-size:12.5px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis">${esc(r.exe_name)}</strong>
          <span class="pill accent">${esc(r.profile_name)}</span>
        </div>
        <button class="btn xs danger" data-del-rule="${esc(r.exe_name)}">Del</button>
      </div>
    `).join('');
    box.querySelectorAll('[data-del-rule]').forEach((btn) => {
      btn.onclick = () => send('remove_app_rule', { exe: btn.dataset.delRule });
    });
  }

  function renderGames(games, scanning) {
    const box = $('games-list');
    const cnt = $('games-cnt');
    const scanBtn = $('games-scan-btn');
    scanBtn.disabled = !!scanning;
    scanBtn.textContent = scanning ? '...' : 'Scan';

    if (!games || games.length === 0) {
      cnt.style.display = 'none';
      box.innerHTML = `<div class="empty-state">${scanning ? 'Scanning Steam, Epic, Xbox, Battle.net, Riot, GOG, Ubisoft, EA...' : 'No installed games found. Click Scan or add manually on the left.'}</div>`;
      return;
    }
    cnt.style.display = '';
    cnt.textContent = String(games.length);
    box.innerHTML = games.map((g) => `
      <div class="game-row">
        <div class="game-info">
          <div class="game-head">
            <span class="game-name" title="${esc(g.display_name)}">${esc(g.display_name)}</span>
            <span class="pill">${esc(g.launcher)}</span>
          </div>
          <div class="game-exe">${esc(g.exe_name)}</div>
        </div>
        <button class="btn xs ${g.added ? 'ok-active' : ''}" data-game-exe="${esc(g.exe_name)}" data-added="${g.added ? '1' : '0'}">${g.added ? 'Added' : '+ Add'}</button>
      </div>
    `).join('');
    box.querySelectorAll('[data-game-exe]').forEach((btn) => {
      btn.onclick = () => {
        if (btn.dataset.added === '1') send('remove_app_rule', { exe: btn.dataset.gameExe });
        else send('add_app_rule', { exe: btn.dataset.gameExe, profile: S.quickAddProfile });
      };
    });
  }

  // ── Interactive SVG Fan Curve ─────────────────────────────────────────────
  const W = 560, H = 220, PAD = { l: 34, r: 14, t: 14, b: 14 };
  const pw = W - PAD.l - PAD.r;
  const ph = H - PAD.t - PAD.b;
  const xOf = (t) => PAD.l + (Math.max(30, Math.min(100, t)) - 30) / 70 * pw;
  const yOf = (p) => PAD.t + (1 - Math.max(0, Math.min(100, p)) / 100) * ph;

  let dragIdx = -1;
  let lastCurveSig = '';

  function renderCurveSvg(force = false) {
    const svg = $('curve-svg');
    const pts = S.curve;
    const sig = `${pts.map((p) => `${p[0]}:${p[1]}`).join(',')}|${S.liveTemp}|${S.liveFanPct}|${S.curveEnabled ? 1 : 0}|${dragIdx}|${S.profile}`;
    if (!force && sig === lastCurveSig) return;
    lastCurveSig = sig;
    $('fp-curve-summary').textContent = pts.map(([t, s]) => `${t}°:${s}%`).join('  |  ');

    let grid = '';
    for (let i = 0; i <= 4; i++) {
      const y = PAD.t + (ph * i) / 4;
      const pct = 100 - i * 25;
      grid += `<line x1="${PAD.l}" y1="${y}" x2="${W - PAD.r}" y2="${y}" stroke="var(--divider)" stroke-width="1"/>`;
      grid += `<text x="${PAD.l - 6}" y="${y + 3.5}" text-anchor="end" fill="var(--text-3)" font-size="9.5">${pct}%</text>`;
    }
    for (let t = 30; t <= 100; t += 10) {
      const x = xOf(t);
      grid += `<line x1="${x}" y1="${PAD.t}" x2="${x}" y2="${H - PAD.b}" stroke="var(--divider)" stroke-width="1"/>`;
    }

    const linePts = [[30, pts[0][1]], ...pts, [100, pts[pts.length - 1][1]]];
    const dLine = linePts.map(([t, s], i) => `${i === 0 ? 'M' : 'L'}${xOf(t).toFixed(1)},${yOf(s).toFixed(1)}`).join(' ');
    const dArea = `${dLine} L${xOf(100).toFixed(1)},${yOf(0).toFixed(1)} L${xOf(30).toFixed(1)},${yOf(0).toFixed(1)} Z`;

    const lx = xOf(S.liveTemp);
    const ly = yOf(S.liveFanPct);

    const nodes = pts.map(([t, s], i) => {
      const cx = xOf(t).toFixed(1), cy = yOf(s).toFixed(1);
      return `
        <circle cx="${cx}" cy="${cy}" r="12" fill="var(--accent-soft)" opacity="${S.curveEnabled ? 0.9 : 0.35}"/>
        <circle class="curve-node ${dragIdx === i ? 'dragging' : ''}" data-node="${i}" cx="${cx}" cy="${cy}" r="6"
          fill="${dragIdx === i ? '#fff' : 'var(--accent)'}" stroke="#fff" stroke-width="2"/>
      `;
    }).join('');

    svg.innerHTML = `
      <defs>
        <linearGradient id="cg-fill" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stop-color="var(--accent)" stop-opacity="0.34"/>
          <stop offset="100%" stop-color="var(--accent)" stop-opacity="0.02"/>
        </linearGradient>
      </defs>
      ${grid}
      <line x1="${lx.toFixed(1)}" y1="${PAD.t}" x2="${lx.toFixed(1)}" y2="${H - PAD.b}" stroke="var(--ok)" stroke-width="1.2" stroke-dasharray="3 3" opacity="0.7"/>
      <path d="${dArea}" fill="url(#cg-fill)"/>
      <path d="${dLine}" fill="none" stroke="var(--accent)" stroke-width="2.8" stroke-linecap="round" stroke-linejoin="round"/>
      <circle cx="${lx.toFixed(1)}" cy="${ly.toFixed(1)}" r="9" fill="var(--ok-soft)"/>
      <circle cx="${lx.toFixed(1)}" cy="${ly.toFixed(1)}" r="4.5" fill="var(--ok)" stroke="#fff" stroke-width="1.8"/>
      ${nodes}
    `;

    svg.querySelectorAll('[data-node]').forEach((el) => {
      el.onpointerdown = (e) => {
        if (!S.curveEnabled) return;
        dragIdx = Number(el.dataset.node);
        svg.setPointerCapture(e.pointerId);
        updateCurveTooltip(dragIdx);
        renderCurveSvg();
      };
    });
  }

  function updateCurveTooltip(idx) {
    const tip = $('curve-tip');
    if (idx < 0) { tip.classList.remove('show'); return; }
    const [t, s] = S.curve[idx];
    const rpm = Math.round((s / 100) * S.maxRpmEst);
    const svg = $('curve-svg');
    const r = svg.getBoundingClientRect();
    const px = (xOf(t) / W) * r.width + svg.offsetLeft;
    const py = (yOf(s) / H) * r.height + svg.offsetTop;
    tip.style.left = px + 'px';
    tip.style.top = py + 'px';
    tip.textContent = `${t}°C → ${s}% (~${rpm} RPM)`;
    tip.classList.add('show');
  }

  $('curve-svg').onpointermove = (e) => {
    if (dragIdx < 0) return;
    const r = $('curve-svg').getBoundingClientRect();
    const relY = ((e.clientY - r.top) / r.height) * H;
    const pct = Math.round(Math.max(15, Math.min(100, (1 - (relY - PAD.t) / ph) * 100)));
    S.curve[dragIdx][1] = pct;
    S.curveDirty = true;
    $('fp-dirty').style.display = '';
    renderCurveSvg();
    updateCurveTooltip(dragIdx);
  };
  $('curve-svg').onpointerup = () => { dragIdx = -1; updateCurveTooltip(-1); renderCurveSvg(); };
  $('curve-svg').onpointercancel = () => { dragIdx = -1; updateCurveTooltip(-1); renderCurveSvg(); };

  // ── Keyboard RGB Preview ──────────────────────────────────────────────────
  function syncKeyboardUI() {
    const [r, g, b] = S.kbdRgb;
    const hex = '#' + [r, g, b].map((v) => v.toString(16).padStart(2, '0')).join('').toUpperCase();
    const alpha = S.kbdEnabled ? Math.max(0.22, S.kbdBrightness / 100) : 0;
    const col = `rgb(${r},${g},${b})`;
    const glow = `rgba(${r},${g},${b},${(alpha * 0.45).toFixed(2)})`;

    $('kbd-status-pill').textContent = S.kbdEnabled ? `${S.kbdBrightness}% • ${hex}` : 'OFF';
    const pbtn = $('kbd-power-btn');
    pbtn.textContent = S.kbdEnabled ? 'Power: ON' : 'Power: OFF';
    pbtn.classList.toggle('ok-active', S.kbdEnabled);

    $('kbd-color-native').value = hex.toLowerCase();
    $('sl-r').value = r; $('out-r').textContent = r;
    $('sl-g').value = g; $('out-g').textContent = g;
    $('sl-b').value = b; $('out-b').textContent = b;
    $('sl-br').value = S.kbdBrightness; $('out-br').textContent = S.kbdBrightness + '%';
    $('sl-br').style.setProperty('--slider-c', col);

    const deck = $('kbd-deck');
    deck.style.borderColor = S.kbdEnabled ? `rgba(${r},${g},${b},0.5)` : 'var(--border-strong)';
    deck.style.boxShadow = S.kbdEnabled ? `inset 0 -18px 28px -14px ${glow}` : 'none';

    deck.querySelectorAll('.kbd-zone').forEach((z) => {
      const zi = Number(z.dataset.zone);
      z.classList.toggle('clickable', S.kbdFourZone);
      z.classList.toggle('selected', S.kbdFourZone && zi === S.kbdZone);
      z.querySelectorAll('.keycap').forEach((k) => {
        k.style.borderColor = S.kbdEnabled ? `rgba(${r},${g},${b},${(alpha * 0.85).toFixed(2)})` : 'var(--border)';
        k.style.color = S.kbdEnabled ? col : 'var(--text-3)';
        k.style.boxShadow = S.kbdEnabled ? `0 0 8px ${glow}` : 'none';
      });
    });

    document.querySelectorAll('#kbd-swatches .swatch').forEach((sw) => {
      sw.classList.toggle('active', sw.dataset.rgb === `${r},${g},${b}`);
    });
    document.querySelectorAll('#kbd-effects .mode-tile').forEach((m) => {
      m.classList.toggle('active', Number(m.dataset.eff) === S.kbdEffect);
    });
    $('kbd-zone-bar').style.display = S.kbdFourZone ? 'flex' : 'none';
    document.querySelectorAll('[data-zbtn]').forEach((b) => {
      b.classList.toggle('active', Number(b.dataset.zbtn) === S.kbdZone);
    });
  }

  function emitKbd(delayMs = 0) {
    if (S.kbdFourZone) {
      S.kbdZoneColors[S.kbdZone] = [...S.kbdRgb];
    } else {
      S.kbdZoneColors = [[...S.kbdRgb], [...S.kbdRgb], [...S.kbdRgb], [...S.kbdRgb]];
    }
    syncKeyboardUI();
    clearTimeout(S.kbdDebounceTimer);
    const dispatch = () => send('apply_keyboard_rgb', {
      enabled: S.kbdEnabled,
      zone: S.kbdZone,
      r: S.kbdRgb[0], g: S.kbdRgb[1], b: S.kbdRgb[2],
      brightness: S.kbdBrightness,
      effect: S.kbdEffect,
    });
    if (delayMs > 0) S.kbdDebounceTimer = setTimeout(dispatch, delayMs);
    else dispatch();
  }

  function syncAdvUI() {
    $('adv-lock-dot').style.display = S.adv.unlocked ? 'none' : '';
    $('adv-locked').style.display = S.adv.unlocked ? 'none' : '';
    $('adv-unlocked').style.display = S.adv.unlocked ? '' : 'none';
    $('adv-v-fs').textContent = S.adv.fs + '°C';
    $('adv-v-hyst').textContent = `+${S.adv.hu}°C / -${S.adv.hd}°C`;
    $('adv-v-delay').textContent = S.adv.delay + ' s';
    $('adv-v-wd').textContent = S.adv.wd + ' s';
    $('adv-v-max').textContent = String(S.adv.max);
  }

  function esc(s) {
    return String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  }

  // ── Wire Static Event Listeners ───────────────────────────────────────────
  document.querySelectorAll('.nav-item').forEach((b) => {
    b.onclick = () => setTab(Number(b.dataset.tab));
  });

  $('hdr-profile').onclick = () => setTab(1);
  $('hdr-hz').onclick = () => send('set_refresh_rate', { hz: S.currentHz <= S.lowHz + 2 ? S.maxHz : S.lowHz });
  $('ov-hz-btn').onclick = () => send('set_refresh_rate', { hz: S.currentHz <= S.lowHz + 2 ? S.maxHz : S.lowHz });
  // Prevents stale in-flight 1Hz telemetry packets from momentarily reverting optimistic user clicks.
  let stateLockUntil = 0;
  const lockUiState = (ms = 650) => { stateLockUntil = performance.now() + ms; };
  const unlockUiState = () => { stateLockUntil = 0; };

  $('hdr-max-fan').onclick = () => {
    lockUiState();
    const next = !S.maxFan;
    S.maxFan = next;
    if (next) { S.minFan = false; S.curveActive = false; }
    else { S.curveActive = S.curveEnabled; }
    syncThermalUI();
    send('toggle_max_fan', { enabled: next });
  };
  $('hdr-update').onclick = () => send('install_update');
  $('btn-install-update').onclick = () => send('install_update');

  document.querySelectorAll('[data-prof]').forEach((b) => {
    b.onclick = () => {
      lockUiState();
      S.profile = Number(b.dataset.prof);
      syncProfileUI();
      send('select_profile', { idx: S.profile });
    };
  });

  $('ov-turbo-btn').onclick = () => {
    lockUiState();
    S.turbo = (S.turbo + 1) % 3;
    syncTurboUI();
    send('select_turbo', { idx: S.turbo });
  };
  document.querySelectorAll('#fp-turbo-seg button').forEach((b) => {
    b.onclick = () => {
      lockUiState();
      S.turbo = Number(b.dataset.turbo);
      syncTurboUI();
      send('select_turbo', { idx: S.turbo });
    };
  });

  $('ov-plan-btn').onclick = () => send('cycle_power_plan');
  $('fp-plan-btn').onclick = () => send('cycle_power_plan');

  document.querySelectorAll('#fp-thermal-seg button').forEach((b) => {
    b.onclick = () => {
      lockUiState();
      const th = b.dataset.th;
      if (th === 'max') { S.maxFan = true; S.minFan = false; S.curveActive = false; send('toggle_max_fan', { enabled: true }); }
      else if (th === 'min') { S.minFan = true; S.maxFan = false; S.curveActive = false; send('toggle_min_fan', { enabled: true }); }
      else if (th === 'auto') { S.maxFan = false; S.minFan = false; S.curveActive = false; S.curveEnabled = false; send('set_fan_auto'); }
      else if (th === 'manual') { S.maxFan = false; S.minFan = false; S.curveActive = true; S.curveEnabled = true; send('toggle_curve_enabled', { enabled: true }); }
      syncThermalUI();
      renderCurveSvg();
    };
  });

  $('fp-curve-toggle').onclick = () => {
    lockUiState();
    S.curveEnabled = !S.curveEnabled;
    S.curveActive = S.curveEnabled;
    if (S.curveEnabled) { S.maxFan = false; S.minFan = false; }
    syncThermalUI();
    renderCurveSvg();
    send('toggle_curve_enabled', { enabled: S.curveEnabled });
  };

  $('btn-curve-apply').onclick = () => {
    S.curveDirty = false;
    syncThermalUI();
    send('apply_fan_curve', { points: S.curve });
  };
  $('btn-curve-reset').onclick = () => {
    S.curveDirty = false;
    syncThermalUI();
    send('reset_fan_curve');
  };

  $('mux-hybrid').onclick = () => { S.muxMode = 0; syncMuxUI(); send('select_mux_mode', { idx: 0 }); };
  $('mux-discrete').onclick = () => { S.muxMode = 1; syncMuxUI(); send('select_mux_mode', { idx: 1 }); };
  $('hz-60').onclick = () => send('set_refresh_rate', { hz: S.lowHz });
  $('hz-max').onclick = () => send('set_refresh_rate', { hz: S.maxHz });

  // Keyboard RGB listeners
  $('kbd-power-btn').onclick = () => { S.kbdEnabled = !S.kbdEnabled; emitKbd(0); };
  $('kbd-color-native').oninput = (e) => {
    const h = e.target.value;
    S.kbdEnabled = true;
    S.kbdRgb = [parseInt(h.slice(1,3),16), parseInt(h.slice(3,5),16), parseInt(h.slice(5,7),16)];
    emitKbd(100);
  };
  document.querySelectorAll('#kbd-swatches .swatch').forEach((sw) => {
    sw.onclick = () => { S.kbdEnabled = true; S.kbdRgb = sw.dataset.rgb.split(',').map(Number); emitKbd(0); };
  });
  ['r','g','b'].forEach((ch, idx) => {
    $('sl-' + ch).oninput = (e) => { S.kbdEnabled = true; S.kbdRgb[idx] = Number(e.target.value); emitKbd(100); };
  });
  $('sl-br').oninput = (e) => { S.kbdBrightness = Number(e.target.value); S.kbdEnabled = S.kbdBrightness > 0; emitKbd(100); };
  document.querySelectorAll('[data-br]').forEach((b) => {
    b.onclick = () => {
      const v = Number(b.dataset.br);
      if (v === 0) S.kbdEnabled = false; else { S.kbdEnabled = true; S.kbdBrightness = v; }
      emitKbd(0);
    };
  });
  document.querySelectorAll('#kbd-effects .mode-tile').forEach((m) => {
    m.onclick = () => { S.kbdEffect = Number(m.dataset.eff); emitKbd(0); };
  });
  document.querySelectorAll('#kbd-deck .kbd-zone, [data-zbtn]').forEach((el) => {
    el.onclick = () => {
      if (!S.kbdFourZone) return;
      S.kbdZone = Number(el.dataset.zone ?? el.dataset.zbtn);
      S.kbdRgb = [...(S.kbdZoneColors[S.kbdZone] || S.kbdRgb)];
      syncKeyboardUI();
    };
  });

  // Automations listeners (synced across Automations & Settings tabs)
  document.querySelectorAll('[data-auto]').forEach((row) => {
    row.onclick = () => {
      const k = row.dataset.auto;
      S.auto[k] = !S.auto[k];
      document.querySelectorAll(`[data-auto="${k}"] .switch`).forEach((sw) => sw.classList.toggle('on', S.auto[k]));
      send('save_automations', S.auto);
    };
  });
  $('rule-prof-btn').onclick = () => { S.newRuleProfile = (S.newRuleProfile + 1) % 4; $('rule-prof-btn').textContent = profNames()[S.newRuleProfile]; };
  $('games-prof-btn').onclick = () => { S.quickAddProfile = (S.quickAddProfile + 1) % 4; $('games-prof-btn').textContent = profNames()[S.quickAddProfile]; };
  const addRule = () => {
    const val = $('rule-exe-input').value.trim();
    if (!val) return;
    send('add_app_rule', { exe: val, profile: S.newRuleProfile });
    $('rule-exe-input').value = '';
  };
  $('rule-add-btn').onclick = addRule;
  $('rule-exe-input').onkeydown = (e) => { if (e.key === 'Enter') addRule(); };
  $('games-scan-btn').onclick = () => send('scan_installed_games');

  // Settings listeners
  document.querySelectorAll('#set-theme-seg button').forEach((b) => {
    b.onclick = () => {
      document.querySelectorAll('#set-theme-seg button').forEach((x) => x.classList.toggle('active', x === b));
      send('select_theme_mode', { idx: Number(b.dataset.theme) });
    };
  });
  document.querySelectorAll('#set-lang-seg button').forEach((b) => {
    b.onclick = () => {
      document.querySelectorAll('#set-lang-seg button').forEach((x) => x.classList.toggle('active', x === b));
      send('select_language', { idx: Number(b.dataset.lang) });
    };
  });
  document.querySelectorAll('#set-tray-seg button').forEach((b) => {
    b.onclick = () => {
      document.querySelectorAll('#set-tray-seg button').forEach((x) => x.classList.toggle('active', x === b));
      send('select_tray_temp', { idx: Number(b.dataset.tray) });
    };
  });
  $('set-startup-row').onclick = () => {
    const on = !$('sw-startup').classList.contains('on');
    $('sw-startup').classList.toggle('on', on);
    send('toggle_startup_task', { enabled: on });
  };
  $('btn-hp-stop').onclick = () => send('stop_hp_services');
  $('btn-hp-restore').onclick = () => send('restore_hp_services');
  $('btn-check-upd').onclick = () => send('check_updates');
  $('btn-save-diag').onclick = () => send('save_diagnostic_dump');

  // Advanced listeners
  $('btn-adv-unlock').onclick = () => { S.adv.unlocked = true; syncAdvUI(); send('unlock_advanced'); };
  document.querySelectorAll('[data-step]').forEach((b) => {
    b.onclick = () => {
      const [k, d] = b.dataset.step.split(',');
      const delta = Number(d);
      const lim = { fs: [80, 105], hu: [1, 15], hd: [1, 20], delay: [0, 30], wd: [15, 90], max: [30, 100] }[k];
      S.adv[k] = Math.max(lim[0], Math.min(lim[1], S.adv[k] + delta));
      syncAdvUI();
    };
  });
  $('btn-adv-save').onclick = () => send('save_advanced', S.adv);

  // ── Inbound State Updates from Rust ───────────────────────────────────────
  let initialized = false;

  window.__omenway = {
    init(d) {
      initialized = true;
      document.body.classList.toggle('theme-light', !d.is_dark);
      if (d.i18n) applyI18n(d.i18n);

      $('device-short').textContent = d.device_short_name;
      $('hw-summary').textContent = d.hardware_summary;
      $('app-ver').textContent = d.app_version;
      $('set-ver-info').textContent = `Current build: ${d.app_version}`;
      $('wmi-dot').className = d.wmi_available ? 'dot-live' : 'dot-warn';
      $('wmi-label').textContent = d.wmi_available ? 'WMI Ready' : 'WMI Offline';
      $('nav-kbd').style.display = d.kbd_supported ? '' : 'none';

      S.profile = d.active_profile;
      S.turbo = d.turbo_mode;
      S.maxFan = !!d.max_fan_active;
      S.minFan = !!d.min_fan_active;
      S.curveActive = !!d.curve_active;
      S.curveEnabled = !!d.profile_curve_enabled;
      S.curve = d.fan_curve || S.curve;
      S.maxRpmEst = d.max_rpm_est || 5500;
      S.currentHz = d.current_hz || 144;
      S.lowHz = d.low_hz || 60;
      S.maxHz = d.max_hz || 144;
      S.muxSupported = !!d.mux_supported;
      S.muxMode = Number(d.mux_mode || 0);
      S.kbdFourZone = !!d.kbd_four_zone;
      S.kbdEnabled = !!d.kbd_enabled;
      if (typeof d.kbd_brightness === 'number') S.kbdBrightness = d.kbd_brightness;
      if (typeof d.kbd_effect === 'number') S.kbdEffect = d.kbd_effect;
      if (Array.isArray(d.kbd_zone_colors) && d.kbd_zone_colors.length === 4) {
        S.kbdZoneColors = d.kbd_zone_colors.map((c) => [...c]);
        S.kbdRgb = [...S.kbdZoneColors[S.kbdZone]];
      }
      S.auto = d.auto || S.auto;
      S.adv = d.adv || S.adv;

      $('gpu-panel-lbl').textContent = `Internal Display: ${d.panel_summary}`;
      $('mux-hybrid').disabled = !S.muxSupported;
      $('mux-discrete').disabled = !S.muxSupported;
      $('gpu-mux-pill').textContent = S.muxSupported ? 'Restart Required' : 'BIOS N/A';
      $('gpu-mux-pill').className = 'pill ' + (S.muxSupported ? 'warn' : '');
      $('gpu-mux-note').textContent = S.muxSupported ? (S.i18n.mux_reboot_note || 'Changing GPU mode requires a system restart.') : (S.i18n.mux_unsupported || 'Not supported by this motherboard BIOS.');

      $('ov-plan-btn').textContent = d.active_power_plan_name;
      $('fp-plan-btn').textContent = `Plan: ${d.active_power_plan_name}`;
      $('set-hp-status').textContent = d.hp_services_status;
      $('sw-startup').classList.toggle('on', !!d.startup_task_enabled);

      document.querySelectorAll('#set-theme-seg button').forEach((b) => b.classList.toggle('active', Number(b.dataset.theme) === d.theme_mode));
      document.querySelectorAll('#set-lang-seg button').forEach((b) => b.classList.toggle('active', Number(b.dataset.lang) === d.lang_index));
      document.querySelectorAll('#set-tray-seg button').forEach((b) => b.classList.toggle('active', Number(b.dataset.tray) === d.tray_temp_mode));
      document.querySelectorAll('[data-auto]').forEach((r) => r.querySelector('.switch').classList.toggle('on', !!S.auto[r.dataset.auto]));

      this.setUpdate(d.update_available, d.update_version);
      renderRules(d.app_rules);
      renderGames(d.detected_games, d.games_scanning);
      syncProfileUI();
      syncTurboUI();
      syncThermalUI();
      syncHzUI();
      syncMuxUI();
      syncKeyboardUI();
      syncAdvUI();
      renderCurveSvg();
    },

    telemetry(t) {
      if (performance.now() >= stateLockUntil) {
        if (typeof t.active_profile === 'number' && t.active_profile !== S.profile) {
          S.profile = t.active_profile;
          if (Array.isArray(t.fan_curve) && !S.curveDirty) {
            S.curve = t.fan_curve;
          }
          syncProfileUI();
          renderCurveSvg();
        }
        if (typeof t.turbo_mode === 'number' && t.turbo_mode !== S.turbo) {
          S.turbo = t.turbo_mode;
          syncTurboUI();
        }
        if (
          typeof t.max_fan_active === 'boolean' &&
          (t.max_fan_active !== S.maxFan ||
            !!t.min_fan_active !== S.minFan ||
            (typeof t.curve_active === 'boolean' && t.curve_active !== S.curveActive) ||
            (typeof t.profile_curve_enabled === 'boolean' && t.profile_curve_enabled !== S.curveEnabled))
        ) {
          S.maxFan = t.max_fan_active;
          S.minFan = !!t.min_fan_active;
          if (typeof t.curve_active === 'boolean') S.curveActive = t.curve_active;
          if (typeof t.profile_curve_enabled === 'boolean') S.curveEnabled = t.profile_curve_enabled;
          syncThermalUI();
        }
      }
      // GPU
      setGauge('arc-gpu', t.gpu_pct, t.gpu_asleep);
      setText($('ov-gpu-val'), t.gpu_value);
      setText($('ov-gpu-sub'), t.gpu_asleep ? 'Idle-Safe' : 'GPU Load');
      const gp = $('ov-gpu-pill');
      setText(gp, t.gpu_asleep ? 'D3 Sleep' : 'Active');
      setClass(gp, 'pill ' + (t.gpu_asleep ? 'cool' : 'warn'));
      const gt = $('ov-gpu-temp');
      setText(gt, t.gpu_asleep ? (S.i18n.dgpu_asleep || 'Asleep (D3)') : t.gpu_detail);
      setClass(gt, 'metric-big tabular ' + (t.gpu_asleep ? 't-sleep' : tempCls(t.gpu_temp_num)));

      // CPU
      setGauge('arc-cpu', t.cpu_pct, false);
      setText($('ov-cpu-val'), t.cpu_value);
      const ct = $('ov-cpu-temp');
      setText(ct, t.cpu_detail);
      setClass(ct, 'metric-big tabular ' + tempCls(t.cpu_temp_num));

      // RAM
      setGauge('arc-ram', t.ram_pct, false);
      setText($('ov-ram-val'), t.ram_value);
      setText($('ov-ram-detail'), t.ram_detail);

      // Power & Fans
      setText($('ov-pwr-pill'), t.power_source_label);
      setText($('ov-bat-val'), t.battery_value);
      setText($('ov-bat-detail'), t.battery_detail);
      const bb = $('bar-bat');
      bb.style.width = `${Math.max(0, Math.min(100, t.bat_pct))}%`;
      bb.style.background = t.bat_pct <= 20 ? 'var(--danger)' : t.bat_pct <= 40 ? 'var(--warn)' : 'linear-gradient(90deg,#10b981,#38bdf8)';

      setText($('ov-fan1'), t.fan1_text);
      setText($('ov-fan2'), t.fan2_text);
      $('bar-fan1').style.width = `${t.fan1_pct}%`;
      $('bar-fan2').style.width = `${t.fan2_pct}%`;
      $('ov-failsafe').style.display = t.failsafe_active ? '' : 'none';

      // Fan & Power live readouts (only mutate DOM when Fan tab is active to avoid wasted software paints)
      S.liveTemp = t.live_temp_c;
      S.liveFanPct = t.live_fan_pct;
      S.liveFanRpm = t.live_fan_rpm;
      if (S.tab === 1) {
        setText($('fp-rpm-hero'), t.fan_rpm_hero);
        setText($('fp-fans-sub'), `${t.fan1_text}  •  ${t.fan2_text}`);
        setText($('fp-sysfan-lbl'), `System Fan (${t.live_fan_rpm} RPM)`);
        setText($('fp-sysfan-pct'), `${t.live_fan_pct}%`);
        $('fp-sysfan-bar').style.width = `${t.live_fan_pct}%`;
        setText($('fp-trigger-lbl'), `Trigger Max(CPU, GPU): ${t.live_temp_c}°C`);
        setText($('fp-live-lbl'), `Live: ${t.live_fan_pct}% (${t.live_fan_rpm} RPM)`);

        const fpc = $('fp-cpu-t');
        setText(fpc, t.cpu_detail);
        setClass(fpc, 'thermal-val tabular ' + tempCls(t.cpu_temp_num));
        const fpg = $('fp-gpu-t');
        setText(fpg, t.gpu_asleep ? 'D3' : t.gpu_detail);
        setClass(fpg, 'thermal-val tabular ' + (t.gpu_asleep ? 't-sleep' : tempCls(t.gpu_temp_num)));
        setText($('fp-cpu-load'), t.cpu_value);

        if (dragIdx < 0) renderCurveSvg();
      }

      // Wake apps (only render for the currently visible tab)
      const stTxt = t.gpu_asleep ? (S.i18n.dgpu_asleep || 'Asleep (D3)') : (S.i18n.dgpu_awake || 'Awake (D0)');
      const stCls = 'pill ' + (t.gpu_asleep ? 'ok' : 'warn');
      if (S.tab === 0) {
        setText($('ov-dgpu-state'), stTxt); setClass($('ov-dgpu-state'), stCls);
        if (t.wake_apps !== undefined) renderWakeList('ov-wake-list', 'ov-wake-cnt', t.wake_apps);
      } else if (S.tab === 2) {
        setText($('gpu-dgpu-state'), stTxt); setClass($('gpu-dgpu-state'), stCls);
        if (t.wake_apps !== undefined) renderWakeList('gpu-wake-list', 'gpu-wake-cnt', t.wake_apps);
      }
    },

    profileLoaded(p) {
      unlockUiState();
      S.profile = p.active_profile;
      S.turbo = p.turbo_mode;
      S.maxFan = !!p.max_fan_active;
      S.minFan = !!p.min_fan_active;
      S.curveActive = !!p.curve_active;
      S.curveEnabled = !!p.profile_curve_enabled;
      S.curve = p.fan_curve;
      S.curveDirty = false;
      if (p.power_plan_name) this.setPowerPlan(p.power_plan_name);
      syncProfileUI();
      syncTurboUI();
      syncThermalUI();
      renderCurveSvg(true);
    },

    syncThermal(th) {
      unlockUiState();
      if (typeof th.max_fan_active === 'boolean') S.maxFan = th.max_fan_active;
      if (typeof th.min_fan_active === 'boolean') S.minFan = th.min_fan_active;
      if (typeof th.curve_active === 'boolean') S.curveActive = th.curve_active;
      if (typeof th.profile_curve_enabled === 'boolean') S.curveEnabled = th.profile_curve_enabled;
      syncThermalUI();
      renderCurveSvg();
    },

    setMaxRpm(rpm) { S.maxRpmEst = Number(rpm || 5500); },

    setTheme(isDark) { document.body.classList.toggle('theme-light', !isDark); },
    setI18n(tr) { applyI18n(tr); },
    setMuxMode(idx) { S.muxMode = Number(idx || 0); syncMuxUI(); },
    setHz(hz, summary) { S.currentHz = hz; syncHzUI(); if (summary) $('gpu-panel-lbl').textContent = `Internal Display: ${summary}`; },
    setPowerPlan(name) { $('ov-plan-btn').textContent = name; $('fp-plan-btn').textContent = `Plan: ${name}`; },
    setRulesAndGames(rules, games, scanning) { renderRules(rules); renderGames(games, scanning); },
    setHpStatus(txt) { $('set-hp-status').textContent = txt; },
    setStartup(on) { $('sw-startup').classList.toggle('on', !!on); },
    setUpdate(avail, ver) {
      $('hdr-update').style.display = avail ? '' : 'none';
      $('hdr-update').textContent = `Update ${ver || ''}`;
      $('update-strip').style.display = avail ? 'flex' : 'none';
      $('update-strip-text').textContent = `${S.i18n.updates_banner || 'New version available'} (${ver || ''})`;
    },
    toast(msg) { showToast(msg); },
  };

  let readyTries = 0;
  const pingReady = () => {
    if (initialized || readyTries >= 15) return;
    readyTries++;
    send('ready');
    setTimeout(pingReady, 120);
  };
  pingReady();
})();
