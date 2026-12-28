(() => {
  const send = (type, payload = {}) => {
    try { window.ipc.postMessage(JSON.stringify({ type, ...payload })); } catch (_) {}
  };
  const $ = (id) => document.getElementById(id);

  const S = {
    profile: 1,
    turbo: 1,
    maxFan: false,
    minFan: false,
    kbdOn: true,
    kbdSupported: true,
    i18n: {},
  };

  const tempCls = (t) => (t >= 85 ? 't-hot' : t >= 72 ? 't-warm' : 't-cool');

  function syncTurbo() {
    const names = [S.i18n.turbo_off || 'Off', S.i18n.turbo_efficient || 'Efficient', S.i18n.turbo_aggressive || 'Aggressive'];
    const btn = $('btn-turbo');
    btn.textContent = `${S.i18n.turbo_boost || 'CPU Turbo Boost'}: ${names[S.turbo] || 'Efficient'}`;
    btn.className = 'btn sm ' + (S.turbo === 2 ? 'primary' : S.turbo === 1 ? 'accent-outline' : '');
  }

  function syncFans() {
    $('btn-max-fan').className = 'btn ' + (S.maxFan ? 'danger-solid' : '');
    $('btn-min-fan').className = 'btn ' + (S.minFan ? 'active' : '');
  }

  function syncKbd() {
    const btn = $('btn-kbd');
    btn.disabled = !S.kbdSupported;
    btn.className = 'btn sm ' + (S.kbdSupported && S.kbdOn ? 'accent-outline' : '');
  }

  function syncProfile() {
    document.body.dataset.profile = String(S.profile);
    document.querySelectorAll('#pop-profiles [data-prof]').forEach((b) => {
      b.classList.toggle('active', Number(b.dataset.prof) === S.profile);
    });
  }

  $('btn-open-hub').onclick = () => send('open_main_window');
  $('btn-close').onclick = () => send('close_popup');
  $('btn-update').onclick = () => send('open_main_window');

  let popupLockUntil = 0;
  const lockPopupState = (ms = 650) => { popupLockUntil = performance.now() + ms; };
  const unlockPopupState = () => { popupLockUntil = 0; };

  document.querySelectorAll('#pop-profiles [data-prof]').forEach((b) => {
    b.onclick = () => {
      lockPopupState();
      S.profile = Number(b.dataset.prof);
      syncProfile();
      send('select_profile', { idx: S.profile });
    };
  });

  $('btn-max-fan').onclick = () => {
    lockPopupState();
    S.maxFan = !S.maxFan;
    if (S.maxFan) S.minFan = false;
    syncFans();
    send('toggle_max_fan', { enabled: S.maxFan });
  };
  $('btn-min-fan').onclick = () => {
    lockPopupState();
    S.minFan = !S.minFan;
    if (S.minFan) S.maxFan = false;
    syncFans();
    send('toggle_min_fan', { enabled: S.minFan });
  };
  $('btn-turbo').onclick = () => { lockPopupState(); send('cycle_turbo'); };
  $('btn-hz').onclick = () => send('toggle_refresh_rate');
  $('btn-kbd').onclick = () => {
    S.kbdOn = !S.kbdOn;
    syncKbd();
    send('toggle_kbd_light', { on: S.kbdOn });
  };

  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') send('close_popup');
  });

  let initialized = false;

  window.__omenwayPopup = {
    init(d) {
      initialized = true;
      document.body.classList.toggle('theme-light', !d.is_dark);
      S.i18n = d.i18n || {};
      document.querySelectorAll('[data-i18n]').forEach((el) => {
        const k = el.getAttribute('data-i18n');
        if (S.i18n[k]) el.textContent = S.i18n[k];
      });
      S.profile = d.active_profile;
      S.maxFan = !!d.max_fan_active;
      S.minFan = !!d.min_fan_active;
      S.turbo = d.turbo_mode;
      S.kbdOn = !!d.kbd_light_on;
      S.kbdSupported = !!d.kbd_supported;
      $('btn-hz').textContent = d.hz_label || '144 Hz';
      $('btn-update').style.display = d.update_available ? '' : 'none';
      syncProfile();
      syncTurbo();
      syncFans();
      syncKbd();
    },
    onShow(d) {
      this.init(d);
      const shell = document.querySelector('.popup-shell');
      if (shell) {
        shell.classList.remove('fly-in');
        void shell.offsetWidth;
        shell.classList.add('fly-in');
      }
    },
    syncState(d) {
      unlockPopupState();
      if (typeof d.active_profile === 'number') { S.profile = d.active_profile; syncProfile(); }
      if (typeof d.max_fan_active === 'boolean') S.maxFan = d.max_fan_active;
      if (typeof d.min_fan_active === 'boolean') S.minFan = d.min_fan_active;
      syncFans();
      if (typeof d.turbo_mode === 'number') { S.turbo = d.turbo_mode; syncTurbo(); }
    },
    telemetry(t) {
      if (performance.now() >= popupLockUntil) {
        if (typeof t.active_profile === 'number' && t.active_profile !== S.profile) {
          S.profile = t.active_profile;
          syncProfile();
        }
        if (typeof t.max_fan_active === 'boolean' && (t.max_fan_active !== S.maxFan || !!t.min_fan_active !== S.minFan)) {
          S.maxFan = t.max_fan_active;
          S.minFan = !!t.min_fan_active;
          syncFans();
        }
        if (typeof t.turbo_mode === 'number' && t.turbo_mode !== S.turbo) {
          S.turbo = t.turbo_mode;
          syncTurbo();
        }
      }
      const c = $('pop-cpu');
      if (c.textContent !== t.cpu_temp_text) c.textContent = t.cpu_temp_text;
      const cCls = 'tele-num tabular ' + tempCls(t.cpu_temp_num);
      if (c.className !== cCls) c.className = cCls;

      const g = $('pop-gpu');
      if (g.textContent !== t.gpu_temp_text) g.textContent = t.gpu_temp_text;
      const gCls = 'tele-num tabular ' + (t.gpu_asleep ? 't-sleep' : tempCls(t.gpu_temp_num));
      if (g.className !== gCls) g.className = gCls;

      const f = $('pop-fan');
      if (f.textContent !== t.fan_rpm_text) f.textContent = t.fan_rpm_text;
      const b = $('pop-bat');
      if (b.textContent !== t.battery_watt_text) b.textContent = t.battery_watt_text;
    },
    setTurbo(idx) { unlockPopupState(); S.turbo = idx; syncTurbo(); },
    setHz(lbl) { $('btn-hz').textContent = lbl; },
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
