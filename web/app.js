// Revenue Estimator: phone + desktop UI.
// All pay and tax math runs in Rust (compiled to WebAssembly). This file only
// stores shifts, draws the screen, and syncs with the PC.
import init, { compute, default_settings, merge } from '/pkg/wage_wasm.js';

const $ = s => document.querySelector(s);
const IS_DESKTOP = ['localhost', '127.0.0.1'].includes(location.hostname);
if (IS_DESKTOP) document.body.classList.add('desktop');

// ------------------------------------------------------------ storage
const LS = {
  get: (k, d) => { try { const v = localStorage.getItem('re.' + k); return v == null ? d : JSON.parse(v); } catch { return d; } },
  set: (k, v) => localStorage.setItem('re.' + k, JSON.stringify(v)),
};
let shifts = LS.get('shifts', []);
let settings = null;
let settingsUpdatedAt = LS.get('settings_updated_at', 0);
let report = null;

function saveShifts() { LS.set('shifts', shifts); }
function saveSettings(touch = true) {
  if (touch) settingsUpdatedAt = Date.now();
  LS.set('settings', settings); LS.set('settings_updated_at', settingsUpdatedAt);
}

// ------------------------------------------------------------ time helpers
const pad = n => String(n).padStart(2, '0');
function localISO(d = new Date()) {
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}
const toInput = iso => iso ? iso.slice(0, 16) : '';
const fromInput = v => v ? (v.length === 16 ? v + ':00' : v) : null;
const parseLocal = iso => new Date(iso); // "YYYY-MM-DDTHH:MM:SS" is parsed as local time
const fmtTime = iso => parseLocal(iso).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
const fmtDate = (d, o = { weekday: 'short', month: 'short', day: 'numeric' }) =>
  new Date(d + 'T12:00:00').toLocaleDateString([], o);
const money = n => (n < 0 ? '-$' : '$') + Math.abs(n).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
function hm(h) { const m = Math.round(h * 60); return `${Math.floor(m / 60)}:${pad(m % 60)}`; }
const uuid = () => (crypto.randomUUID ? crypto.randomUUID() : 'id-' + Date.now() + '-' + Math.random().toString(36).slice(2));
const esc = s => String(s).replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));

// ------------------------------------------------------------ engine
function recompute() {
  try {
    report = JSON.parse(compute(JSON.stringify(settings), JSON.stringify(shifts), localISO()));
  } catch (e) {
    console.error(e);
    $('#notices').innerHTML = `<div class="flag">Calculation error: ${esc(e)}</div>`;
  }
}
const openShift = () => shifts.find(s => !s.deleted && !s.clock_out);

function touch(s) { s.updated_at = Date.now(); }
function changed() { saveShifts(); render(); scheduleSync(); }

// ------------------------------------------------------------ actions
function clockIn() {
  if (openShift()) return;
  shifts.push({ id: uuid(), clock_in: localISO(), clock_out: null, breaks: [], tips: 0, premium_hours: 0,
    note: '', updated_at: Date.now(), deleted: false });
  changed();
}
function startBreak() {
  const s = openShift(); if (!s || s.breaks.some(b => !b.end)) return;
  s.breaks.push({ start: localISO(), end: null }); touch(s); changed();
}
function endBreak() {
  const s = openShift(); const b = s && s.breaks.find(b => !b.end); if (!b) return;
  b.end = localISO(); touch(s); changed();
}
function clockOut() {
  const s = openShift(); if (!s) return;
  const now = localISO();
  s.breaks.forEach(b => { if (!b.end) b.end = now; });
  s.clock_out = now; touch(s); changed();
  const d = $('#tipsDlg'); $('#tipsIn').value = '';
  d.onclose = () => {
    const v = parseFloat($('#tipsIn').value);
    if (d.returnValue === 'ok' && v > 0) { s.tips = Math.round(v * 100) / 100; touch(s); changed(); }
  };
  d.showModal();
}

// ------------------------------------------------------------ render
function render() {
  recompute(); if (!report) return;
  renderToday(); renderShifts(); renderPay(); renderSync();
}

function sumCard(sm, extra = '') {
  const m = sm.money;
  return `<div class="card sum"><div class="h">${sm.label}</div><div class="v">${money(m.gross)}</div>
    <div class="s">${hm(m.hours)} h · take-home ${money(m.take_home)}</div>
    ${m.overtime_hours + m.double_time_hours > 0 ? `<div class="s">OT ${hm(m.overtime_hours)}${m.double_time_hours ? ` · DT ${hm(m.double_time_hours)}` : ''}</div>` : ''}
    ${extra}</div>`;
}

function renderToday() {
  const r = report, t = r.today.money;
  $('#nowLabel').textContent = new Date().toLocaleDateString([], { weekday: 'long', month: 'long', day: 'numeric' });
  $('#heroLabel').innerHTML = r.clocked_in ? `<span class="live"></span>${r.on_break ? 'On meal break (unpaid)' : 'On the clock: earned today'}` : 'Earned today';
  $('#heroGross').textContent = money(t.gross);
  $('#heroTake').textContent = money(t.take_home);
  $('#heroHours').textContent = hm(t.hours);
  $('#heroTax').textContent = money(t.taxes);
  const parts = [];
  if (t.regular_hours) parts.push(`${hm(t.regular_hours)} reg @ $${settings.base_rate.toFixed(2)}`);
  if (t.overtime_hours) parts.push(`${hm(t.overtime_hours)} OT @ $${(settings.base_rate * 1.5).toFixed(2)}`);
  if (t.double_time_hours) parts.push(`${hm(t.double_time_hours)} DT @ $${(settings.base_rate * 2).toFixed(2)}`);
  if (t.tips) parts.push(`${money(t.tips)} tips`);
  const s = openShift();
  if (s) parts.unshift(`In at ${fmtTime(s.clock_in)}`);
  $('#heroBreakdown').textContent = parts.join(' · ');

  const onBreak = s && s.breaks.some(b => !b.end);
  $('#actions').innerHTML = !s
    ? `<button class="go full" data-act="in">Clock in</button>`
    : onBreak
      ? `<button class="brk full" data-act="endbrk">End meal break</button>`
      : `<button class="brk" data-act="brk">Start meal break</button><button class="stop" data-act="out">Clock out</button>`;

  const today = r.days.find(d => d.date === r.today.start);
  const flags = today ? today.flags : [];
  let live = '';
  if (s && !onBreak) { // heads-up before the 5th / 10th hour meal deadline
    const worked = t.hours, meals = s.breaks.filter(b => b.end).length;
    if (meals === 0 && worked >= 4.5 && worked < 5) live = `Meal break must start within ${Math.round((5 - worked) * 60)} min (before the end of your 5th hour).`;
    if (meals === 1 && worked >= 9.5 && worked < 10) live = `Second meal break due within ${Math.round((10 - worked) * 60)} min.`;
  }
  $('#todayFlags').innerHTML = (live ? `<div class="flag">⏰ ${live}</div>` : '') +
    (s ? '' : flags.map(f => `<div class="flag">${esc(f)}</div>`).join('')) +
    (today && today.rest_breaks_owed ? `<div class="muted">You're due ${today.rest_breaks_owed} paid 10-min rest break${today.rest_breaks_owed > 1 ? 's' : ''} today.</div>` : '');

  $('#summaries').innerHTML =
    sumCard(r.week) +
    sumCard({ ...r.period, label: 'This pay period' }, `<div class="s">Check ≈ <b>${money(r.period.money.net_check)}</b> on ${fmtDate(r.period_pay_date, { month: 'short', day: 'numeric' })}</div>`) +
    sumCard(r.month) +
    sumCard({ ...r.year, label: 'This year (logged)' });

  const w = r.ytd_withholding;
  $('#ytdCard').innerHTML = `<div class="h muted">Year to date (last paystub + logged shifts)</div>
    <table>
      <tr><td>Gross pay</td><td>${money(r.ytd_gross)}</td></tr>
      <tr><td>Federal</td><td>${money(w.federal)}</td></tr>
      <tr><td>Social Security</td><td>${money(w.social_security)}</td></tr>
      <tr><td>Medicare</td><td>${money(w.medicare)}</td></tr>
      <tr><td>California</td><td>${money(w.california)}</td></tr>
      <tr><td>CA SDI</td><td>${money(w.ca_sdi)}</td></tr>
      <tr><td>Declared tips</td><td>${money(r.ytd_tips)}</td></tr>
      <tr class="total"><td>Net pay (checks)</td><td>${money(r.ytd_net_check)}</td></tr>
      <tr><td>Paid sick leave available</td><td>${r.sick_hours_available.toFixed(2)} h</td></tr>
    </table>`;
  $('#notices').innerHTML = r.notices.map(n => `<div class="notice">${esc(n)}</div>`).join('');
}

function renderShifts() {
  const byDay = {};
  shifts.filter(s => !s.deleted).forEach(s => (byDay[s.clock_in.slice(0, 10)] ||= []).push(s));
  const dayInfo = Object.fromEntries(report.days.map(d => [d.date, d]));
  const dates = Object.keys(byDay).sort().reverse();
  $('#shiftList').innerHTML = dates.length ? dates.map(d => {
    const info = dayInfo[d];
    return `<div class="day"><span>${fmtDate(d)}${info && info.seventh_day ? ' · 7th day' : ''}</span><span>${info ? money(info.money.gross) : ''}</span></div>` +
      byDay[d].sort((a, b) => a.clock_in < b.clock_in ? -1 : 1).map(s => {
        const brk = s.breaks.length ? ` · ${s.breaks.length} meal` : '';
        return `<button class="card shift" data-edit="${s.id}"><span><span class="t">${fmtTime(s.clock_in)} – ${s.clock_out ? fmtTime(s.clock_out) : 'now'}</span>
          <div class="m">${info ? hm(info.money.hours) + ' h' : ''}${brk}${s.tips ? ' · ' + money(s.tips) + ' tips' : ''}${s.premium_hours ? ' · ' + s.premium_hours + ' premium h' : ''}${s.note ? ' · ' + esc(s.note) : ''}</div></span><span>›</span></button>`;
      }).join('') + (info && info.flags.length ? info.flags.map(f => `<div class="flag">${esc(f)}</div>`).join('') : '');
  }).join('') : `<p class="muted">No shifts yet. Clock in on the Today tab, or add past shifts here. Tip: add your shifts since your last paystub (${settings.baseline ? fmtDate(settings.baseline.as_of) : ''}) so the pay period total is right.</p>`;
}

function renderPay() {
  $('#payList').innerHTML = report.periods.map(p => {
    const m = p.money, w = m.withholding;
    return `<div class="card"><div class="toolbar"><b>Pay date ${fmtDate(p.pay_date, { month: 'short', day: 'numeric', year: 'numeric' })}</b>
      <span class="muted">${fmtDate(p.start, { month: 'numeric', day: 'numeric' })}–${fmtDate(p.end, { month: 'numeric', day: 'numeric' })}</span></div>
      <table>
        <tr><td>Regular ${m.regular_hours.toFixed(2)} h × $${settings.base_rate.toFixed(2)}</td><td>${money(m.regular_hours * settings.base_rate)}</td></tr>
        ${m.overtime_hours ? `<tr><td>Overtime ${m.overtime_hours.toFixed(2)} h × $${(settings.base_rate * 1.5).toFixed(2)}</td><td>${money(m.overtime_hours * settings.base_rate * 1.5)}</td></tr>` : ''}
        ${m.double_time_hours ? `<tr><td>Double time ${m.double_time_hours.toFixed(2)} h × $${(settings.base_rate * 2).toFixed(2)}</td><td>${money(m.double_time_hours * settings.base_rate * 2)}</td></tr>` : ''}
        ${m.premiums ? `<tr><td>Meal/rest premiums</td><td>${money(m.premiums)}</td></tr>` : ''}
        ${m.tips ? `<tr><td>Declared tips</td><td>${money(m.tips)}</td></tr>` : ''}
        <tr class="total"><td>Gross pay (${m.hours.toFixed(2)} h)</td><td>${money(m.gross)}</td></tr>
        <tr><td>Federal W/H (S)</td><td>-${money(w.federal)}</td></tr>
        <tr><td>Medicare</td><td>-${money(w.medicare)}</td></tr>
        <tr><td>Social Security</td><td>-${money(w.social_security)}</td></tr>
        <tr><td>California W/H (S/${settings.ca_allowances})</td><td>-${money(w.california)}</td></tr>
        <tr><td>CA SDI</td><td>-${money(w.ca_sdi)}</td></tr>
        ${m.tips ? `<tr><td>Tips already received</td><td>-${money(m.tips)}</td></tr>` : ''}
        <tr class="total"><td>Net pay (direct deposit)</td><td>${money(m.net_check)}</td></tr>
        <tr><td class="muted">Sick leave earned</td><td class="muted">${m.sick_hours_accrued.toFixed(2)} h</td></tr>
        ${m.fed_qualified_ot_premium ? `<tr><td class="muted">Federal OT-premium deduction (at filing)</td><td class="muted">${money(m.fed_qualified_ot_premium)}</td></tr>` : ''}
      </table></div>`;
  }).join('') || '<p class="muted">No paychecks yet.</p>';
}

// ------------------------------------------------------------ edit dialog
function breakRow(b = { start: '', end: '' }) {
  const div = document.createElement('div');
  div.className = 'brkrow';
  div.innerHTML = `<label>Meal start <input type="datetime-local" step="60" class="bs" value="${toInput(b.start)}"></label>
    <label>Meal end <input type="datetime-local" step="60" class="be" value="${toInput(b.end)}"></label>
    <button type="button" class="small danger">✕</button>`;
  div.querySelector('button').onclick = () => div.remove();
  return div;
}

function editShift(id) {
  const existing = shifts.find(s => s.id === id);
  const s = existing ? structuredClone(existing) : {
    id: uuid(), clock_in: localISO().slice(0, 11) + '09:00:00', clock_out: localISO().slice(0, 11) + '17:30:00',
    breaks: [], tips: 0, premium_hours: 0, note: '', deleted: false,
  };
  const f = $('#dlgForm'), d = $('#dlg');
  $('#dlgTitle').textContent = existing ? 'Edit shift' : 'Add shift';
  f.clock_in.value = toInput(s.clock_in); f.clock_out.value = toInput(s.clock_out);
  f.tips.value = s.tips || ''; f.premium_hours.value = s.premium_hours || ''; f.note.value = s.note || '';
  const box = $('#dlgBreaks'); box.innerHTML = '';
  s.breaks.forEach(b => box.appendChild(breakRow(b)));
  if (!existing) {
    // Default unpaid meal break for added shifts
    box.appendChild(breakRow({ start: s.clock_in.slice(0, 11) + '13:00:00', end: s.clock_in.slice(0, 11) + '13:30:00' }));
  }
  $('#dlgAddBreak').onclick = () => {
    const base = fromInput(f.clock_in.value) || localISO();
    box.appendChild(breakRow({ start: base.slice(0, 11) + '12:00:00', end: base.slice(0, 11) + '12:30:00' }));
  };
  $('#dlgDelete').style.display = existing ? '' : 'none';
  $('#dlgDelete').onclick = () => {
    if (!confirm('Delete this shift?')) return;
    existing.deleted = true; touch(existing); d.close('cancel'); changed();
  };
  d.onclose = () => {
    if (d.returnValue !== 'save') return;
    const cin = fromInput(f.clock_in.value), cout = fromInput(f.clock_out.value);
    if (!cin) return;
    if (cout && cout <= cin) { alert('Clock out must be after clock in.'); return; }
    s.clock_in = cin; s.clock_out = cout;
    s.breaks = [...box.querySelectorAll('.brkrow')].map(r => ({ start: fromInput(r.querySelector('.bs').value), end: fromInput(r.querySelector('.be').value) }))
      .filter(b => b.start);
    s.tips = Math.max(0, parseFloat(f.tips.value) || 0);
    s.premium_hours = Math.max(0, parseFloat(f.premium_hours.value) || 0);
    s.note = f.note.value.trim();
    if (!s.clock_out && shifts.some(x => !x.deleted && !x.clock_out && x.id !== s.id)) { alert('Another shift is still clocked in.'); return; }
    touch(s);
    if (existing) Object.assign(existing, s); else shifts.push(s);
    changed();
  };
  d.returnValue = '';
  d.showModal();
}

// ------------------------------------------------------------ settings form
const NUM = ['base_rate', 'period_days', 'pay_date_offset_days', 'ca_allowances', 'fed_extra_per_period', 'ca_extra_per_period'];
const BASE = ['ytd_gross', 'ytd_federal', 'ytd_social_security', 'ytd_medicare', 'ytd_california', 'ytd_ca_sdi', 'ytd_tips', 'ytd_net', 'sick_hours_available'];
function fillSettings() {
  const f = $('#settingsForm');
  NUM.forEach(k => f[k].value = settings[k]);
  f.period_anchor.value = settings.period_anchor;
  const b = settings.baseline || {};
  f.b_as_of.value = b.as_of || '';
  BASE.forEach(k => f['b_' + k].value = b[k] ?? '');
  $('#code').value = LS.get('code', '');
}
function readSettings(e) {
  e.preventDefault();
  const f = $('#settingsForm');
  NUM.forEach(k => settings[k] = Number(f[k].value) || 0);
  settings.period_days = Math.max(1, Math.round(settings.period_days));
  settings.ca_allowances = Math.max(0, Math.round(settings.ca_allowances));
  settings.pay_date_offset_days = Math.round(settings.pay_date_offset_days);
  if (f.period_anchor.value) settings.period_anchor = f.period_anchor.value;
  if (f.b_as_of.value) {
    settings.baseline = { as_of: f.b_as_of.value };
    BASE.forEach(k => settings.baseline[k] = Number(f['b_' + k].value) || 0);
  } else settings.baseline = null;
  saveSettings(); render(); scheduleSync();
  const btn = f.querySelector('button[type=submit]'); btn.textContent = 'Saved ✓'; setTimeout(() => btn.textContent = 'Save settings', 1500);
}

// ------------------------------------------------------------ sync
let syncState = { cls: '', text: 'Not synced', detail: '' };
let syncTimer = null;
function scheduleSync() { clearTimeout(syncTimer); syncTimer = setTimeout(sync, 800); }
function renderSync() {
  const b = $('#syncBtn'); b.className = 'sync ' + syncState.cls; $('#syncText').textContent = syncState.text;
  $('#syncDetail').textContent = syncState.detail;
}
async function sync() {
  const code = LS.get('code', '');
  if (!IS_DESKTOP && !code) {
    syncState = { cls: 'warn', text: 'Not paired', detail: 'Enter the pairing code from your PC (open http://localhost:8080/setup on the PC).' };
    return renderSync();
  }
  const ctl = new AbortController(); const to = setTimeout(() => ctl.abort(), 6000);
  try {
    const r = await fetch('/api/sync', {
      method: 'POST', signal: ctl.signal, cache: 'no-store',
      headers: { 'content-type': 'application/json', 'x-pair-code': code },
      body: JSON.stringify({ settings, settings_updated_at: settingsUpdatedAt, shifts }),
    });
    if (r.status === 401) { syncState = { cls: 'bad', text: 'Wrong code', detail: 'The PC rejected the pairing code. Check it on the PC setup page.' }; return renderSync(); }
    if (!r.ok) throw new Error('HTTP ' + r.status);
    const data = await r.json();
    // Newest edit wins (also keeps anything changed while the request was in flight)
    shifts = JSON.parse(merge(JSON.stringify(data.shifts), JSON.stringify(shifts)));
    if (data.settings_updated_at >= settingsUpdatedAt) { settings = data.settings; settingsUpdatedAt = data.settings_updated_at; saveSettings(false); fillSettings(); }
    saveShifts();
    LS.set('last_sync', Date.now());
    const t = new Date().toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
    syncState = { cls: 'ok', text: IS_DESKTOP ? 'Saved on PC' : 'Synced ' + t, detail: `Last synced with your PC at ${t}. ${shifts.filter(s => !s.deleted).length} shifts stored on both devices.` };
    render();
  } catch (e) {
    const last = LS.get('last_sync', 0);
    syncState = { cls: 'warn', text: 'Offline', detail: `Can't reach your PC right now. That's normal away from home; everything is saved on this phone and syncs when you open the app on home Wi-Fi with the PC app running.${last ? ' Last sync: ' + new Date(last).toLocaleString() : ''}` };
    renderSync();
  } finally { clearTimeout(to); }
}

// ------------------------------------------------------------ install hint
// Shown only on iPhone when the app is open in a browser tab, not from the Home Screen.
function installHint() {
  const ua = navigator.userAgent;
  const ios = /iPhone|iPad|iPod/.test(ua);
  const standalone = navigator.standalone || matchMedia('(display-mode: standalone)').matches;
  if (!ios || standalone || IS_DESKTOP || LS.get('hide_install_hint', false)) return;
  const chrome = /CriOS/.test(ua);
  const how = chrome
    ? 'In Chrome, tap <b>Share</b> (square with arrow, right side of the address bar) › <b>Add to Home Screen</b>.'
    : 'Tap <b>Share</b> (square with arrow) › <b>Add to Home Screen</b>.';
  $('#installHint').innerHTML = `<div class="notice">Add this to your Home Screen. It opens full screen, works offline at work, and iOS is less likely to clear its saved data. ${how}
    <div class="btnrow"><button class="small" id="hideHint">Got it</button></div></div>`;
  $('#hideHint').onclick = () => { LS.set('hide_install_hint', true); $('#installHint').innerHTML = ''; };
}

// ------------------------------------------------------------ boot
async function boot() {
  await init();
  settings = LS.get('settings', null) || JSON.parse(default_settings());
  if (!LS.get('settings', null)) saveSettings(false);
  fillSettings();

  document.querySelectorAll('nav button').forEach(b => b.onclick = () => {
    document.querySelectorAll('nav button, .tab').forEach(x => x.classList.remove('active'));
    b.classList.add('active'); $('#tab-' + b.dataset.tab).classList.add('active'); window.scrollTo(0, 0);
  });
  $('#actions').onclick = e => {
    const a = e.target.closest('button')?.dataset.act;
    ({ in: clockIn, out: clockOut, brk: startBreak, endbrk: endBreak })[a]?.();
  };
  $('#shiftList').onclick = e => { const id = e.target.closest('[data-edit]')?.dataset.edit; if (id) editShift(id); };
  $('#addShift').onclick = () => editShift(null);
  $('#settingsForm').onsubmit = readSettings;
  $('#saveCode').onclick = () => { LS.set('code', $('#code').value.trim().toUpperCase()); sync(); };
  $('#syncBtn').onclick = sync;

  installHint();
  render();
  sync();
  // live ticker: every second while clocked in, otherwise every 30 s
  let n = 0;
  setInterval(() => { n++; if (openShift() || n % 30 === 0) { recompute(); renderToday(); } }, 1000);
  setInterval(() => { if (document.visibilityState === 'visible') sync(); }, IS_DESKTOP ? 15000 : 60000);
  document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') { render(); sync(); } });

  if ('serviceWorker' in navigator && !IS_DESKTOP) navigator.serviceWorker.register('/sw.js').catch(console.warn);
  if (navigator.storage?.persist) navigator.storage.persist().catch(() => {});
}
boot();
