/* Mechrevo Next — tiny dashboard driven by the mmd daemon over Tauri invoke. */
(() => {
  const invoke = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
  const $ = (id) => document.getElementById(id);

  let lastState = null;
  let inflight = false;
  let pending = new Set();

  function setStatus(text, isErr) {
    const el = $('status');
    el.textContent = text;
    el.classList.toggle('err', !!isErr);
  }

  function fmtInt(v) {
    return typeof v === 'number' ? Math.round(v).toLocaleString('en-US') : null;
  }

  function put(id, html, unknown) {
    const el = $(id);
    if (html === null || html === undefined) {
      el.classList.add('unknown');
      el.innerHTML = '未知';
      return;
    }
    el.classList.remove('unknown');
    el.innerHTML = html;
  }

  function render(s) {
    lastState = s;

    // header pills
    const ac = $('pill-ac');
    ac.classList.toggle('ok', !!s.ac_online);
    ac.classList.toggle('bad', !s.ac_online);
    $('pill-ac-text').textContent = `${s.battery_pct ?? '—'}% · ${s.ac_online ? 'AC' : '电池'}`;

    const wmi = $('pill-wmi');
    const wmiOk = !!s.wmi_ver;
    wmi.classList.toggle('ok', wmiOk);
    wmi.classList.toggle('bad', !wmiOk);
    $('pill-wmi-text').textContent = wmiOk ? '固件接口在线' : '固件接口不可用';

    // stats
    const fans = Array.isArray(s.fans) ? s.fans : [];
    put('v-fan1', fans[0] != null ? `<strong>${fmtInt(fans[0])}</strong> <span class="unit">RPM</span>` : null);
    put('v-fan2', fans[1] != null ? `<strong>${fmtInt(fans[1])}</strong> <span class="unit">RPM</span>` : null);
    put('v-temp', s.thermal_c != null ? `<strong>${Number(s.thermal_c).toFixed(1)}</strong> <span class="unit">°C</span>` : null);
    put('v-cpu', s.cpu_pct != null ? `<strong>${Number(s.cpu_pct).toFixed(1)}</strong> <span class="unit">%</span>` : null);
    put('v-mem',
      s.mem_total_mb
        ? `<strong>${(s.mem_used_mb / 1024).toFixed(1)}</strong> <span class="unit">/ ${(s.mem_total_mb / 1024).toFixed(1)} GB · ${s.mem_load}%</span>`
        : null
    );
    put('v-disp',
      s.display && s.display.w
        ? `<strong>${s.display.w}×${s.display.h}</strong> <span class="unit">@ ${s.display.hz} Hz</span>`
        : null
    );
    put('v-power',
      `<strong>${s.battery_pct}%</strong> <span class="unit">${s.ac_online ? '充电器已接' : '电池供电'}</span>`
    );
    put('v-ver', wmiOk ? `<strong>0x${Number(s.wmi_ver).toString(16).padStart(8, '0')}</strong>` : null);

    // segmented mode
    const mode = s.perf_mode;
    document.querySelectorAll('#seg-mode button').forEach((b) => {
      b.setAttribute('aria-checked', String(Number(b.dataset.mode) === mode));
    });
    positionThumb();

    // switches
    document.querySelectorAll('.switch').forEach((sw) => {
      const t = sw.dataset.target;
      if (pending.has(t)) return;
      const key = { win_lock: 'win_lock', fn_lock: 'fn_lock', copilot_lock: 'copilot_lock', turbo: 'turbo' }[t];
      const v = s[key];
      sw.setAttribute('aria-checked', String(!!v));
      sw.classList.toggle('disabled', v == null);
    });
  }

  function positionThumb() {
    const seg = $('seg-mode');
    const active = seg.querySelector('button[aria-checked="true"]');
    const thumb = $('seg-thumb');
    if (!active) return;
    thumb.style.width = active.offsetWidth + 'px';
    thumb.style.transform = `translateX(${active.offsetLeft}px)`;
  }

  async function refresh() {
    if (inflight) return;
    inflight = true;
    try {
      const s = await invoke('get_state');
      if (s && s.ok) {
        render(s);
        setStatus(`已连接 · 守护进程 127.0.0.1:47321 · ${new Date().toLocaleTimeString('zh-CN', { hour12: false })}`);
      } else {
        setStatus('守护进程返回错误：' + ((s && s.error) || '未知'), true);
      }
    } catch (e) {
      setStatus('守护进程未响应：' + (e && e.message ? e.message : e), true);
    } finally {
      inflight = false;
    }
  }

  async function setTarget(target, value) {
    pending.add(target);
    document.querySelectorAll(`.switch[data-target="${target}"]`).forEach((sw) => sw.classList.add('busy'));
    try {
      const r = await invoke('set_target', { target, value });
      if (r && r.ok) {
        render(r);
        setStatus(`已写入 ${target} = ${value} · 已回读确认`);
      } else {
        setStatus(`写入失败：${(r && r.error) || '未知'}`, true);
      }
    } catch (e) {
      setStatus('写入失败：' + (e && e.message ? e.message : e), true);
    } finally {
      pending.delete(target);
      document.querySelectorAll(`.switch[data-target="${target}"]`).forEach((sw) => sw.classList.remove('busy'));
    }
  }

  // mode switch
  $('seg-mode').addEventListener('click', (ev) => {
    const b = ev.target.closest('button[data-mode]');
    if (!b) return;
    const v = Number(b.dataset.mode);
    if (lastState && lastState.perf_mode === v) return;
    setTarget('perf_mode', v);
  });

  // switches (click + keyboard)
  document.querySelectorAll('.switch').forEach((sw) => {
    const toggle = () => {
      const t = sw.dataset.target;
      if (sw.classList.contains('disabled') || pending.has(t)) return;
      const cur = sw.getAttribute('aria-checked') === 'true';
      setTarget(t, cur ? 0 : 1);
    };
    sw.addEventListener('click', toggle);
    sw.addEventListener('keydown', (e) => {
      if (e.key === ' ' || e.key === 'Enter') { e.preventDefault(); toggle(); }
    });
  });

  window.addEventListener('resize', positionThumb);

  refresh();
  setInterval(refresh, 1000);
})();
