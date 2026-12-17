// Revenue Estimator: phone + desktop UI.
// All pay and tax math runs in Rust (compiled to WebAssembly). This file only
// stores shifts, draws the screen, and syncs with the PC (or, in phone-only mode,
// keeps everything on the phone with file backups).
import init, { compute, default_settings, merge, parse_paystub, review_paystub, merge_paystubs, compare_paystub, report_pdf, report_csv, report_file_name, days_csv } from './pkg/wage_wasm.js';

const $ = s => document.querySelector(s);
// Phone-only build (served from the web, e.g. GitHub Pages): no PC, data stays on the phone.
const STANDALONE = document.querySelector('meta[name="revest-mode"]')?.content === 'standalone';
const IS_DESKTOP = !STANDALONE && ['localhost', '127.0.0.1'].includes(location.hostname);
if (STANDALONE) document.documentElement.classList.add('standalone');
if (IS_DESKTOP) document.body.classList.add('desktop');

// ------------------------------------------------------------ storage
const LS = {
  get: (k, d) => { try { const v = localStorage.getItem('re.' + k); return v == null ? d : JSON.parse(v); } catch { return d; } },
  set: (k, v) => localStorage.setItem('re.' + k, JSON.stringify(v)),
};
let shifts = LS.get('shifts', []);
let paystubs = LS.get('paystubs', []);
let settings = null;
let settingsUpdatedAt = LS.get('settings_updated_at', 0);
let report = null;

function saveShifts() { LS.set('shifts', shifts); }
function savePaystubs() { LS.set('paystubs', paystubs); }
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
  const d = $('#tipsDlg'); $('#tipsIn').value = ''; $('#cardTipsIn').value = '';
  d.onclose = () => {
    const v = parseFloat($('#tipsIn').value), c = parseFloat($('#cardTipsIn').value);
    if (d.returnValue !== 'ok') return;
    if (v > 0) s.tips = Math.round(v * 100) / 100;
    if (c > 0) s.card_tips = Math.round(c * 100) / 100;
    if (v > 0 || c > 0) { touch(s); changed(); }
  };
  d.showModal();
}


// ------------------------------------------------------------ slip photos
// Images live in the phone's IndexedDB (too big for localStorage). The shift only
// carries {id, kind, added_at}; the image is uploaded to the PC on sync.
const KIND = { checkout: 'Checkout slip', clockout: 'Clock-out slip' };
let dbP = null;
function db() {
  return dbP ||= new Promise((ok, bad) => {
    const r = indexedDB.open('revenue-estimator', 1);
    r.onupgradeneeded = () => r.result.createObjectStore('photos', { keyPath: 'id' });
    r.onsuccess = () => ok(r.result); r.onerror = () => bad(r.error);
  });
}
async function idb(mode, fn) {
  const d = await db();
  return new Promise((ok, bad) => {
    const tx = d.transaction('photos', mode); const req = fn(tx.objectStore('photos'));
    tx.oncomplete = () => ok(req && req.result); tx.onerror = () => bad(tx.error);
  });
}
const photoGet = id => idb('readonly', st => st.get(id));
const photoPut = rec => idb('readwrite', st => st.put(rec));
const photoDel = id => idb('readwrite', st => st.delete(id));

// Shrink to ~1800 px on the long side as JPEG: slips stay readable at ~200-400 KB.
function compressImage(file) {
  return new Promise((ok, bad) => {
    const url = URL.createObjectURL(file); const img = new Image();
    img.onload = () => {
      const scale = Math.min(1, 1800 / Math.max(img.naturalWidth, img.naturalHeight));
      const c = document.createElement('canvas');
      c.width = Math.round(img.naturalWidth * scale); c.height = Math.round(img.naturalHeight * scale);
      c.getContext('2d').drawImage(img, 0, 0, c.width, c.height);
      URL.revokeObjectURL(url);
      c.toBlob(b => b ? ok(b) : bad(new Error('Could not read that photo')), 'image/jpeg', 0.72);
    };
    img.onerror = () => { URL.revokeObjectURL(url); bad(new Error('Could not read that photo')); };
    img.src = url;
  });
}

function pickPhoto() {
  return new Promise(ok => {
    const inp = $('#photoInput'); inp.value = '';
    inp.onchange = () => ok(inp.files[0] || null);
    inp.click();
  });
}

// Take/choose a photo and attach it to shift `s` (mutates s.photos). Returns true if added.
async function attachPhoto(s, kind) {
  const file = await pickPhoto(); if (!file) return false;
  try {
    const blob = await compressImage(file);
    const id = uuid();
    await photoPut({ id, blob, uploaded: false });
    (s.photos ||= []).push({ id, kind, added_at: Date.now() });
    return true;
  } catch (e) { alert(e.message || e); return false; }
}

const urlCache = new Map();
async function photoBlob(id) {
  let rec = await photoGet(id).catch(() => null);
  if (!rec) { // taken on the other device: fetch from the PC and keep a copy
    if (STANDALONE) return null;
    try {
      const r = await fetch('/api/photos/' + id, { headers: { 'x-pair-code': LS.get('code', '') } });
      if (!r.ok) return null;
      rec = { id, blob: await r.blob(), uploaded: true };
      await photoPut(rec).catch(() => {});
    } catch { return null; }
  }
  return rec.blob;
}
async function photoURL(id) {
  if (urlCache.has(id)) return urlCache.get(id);
  const blob = await photoBlob(id); if (!blob) return null;
  const u = URL.createObjectURL(blob); urlCache.set(id, u); return u;
}

// After a sync: send the PC any photos it doesn't have yet.
async function uploadPhotos() {
  const code = LS.get('code', '');
  const r = await fetch('/api/photos', { headers: { 'x-pair-code': code }, cache: 'no-store' });
  if (!r.ok) return 0;
  const have = new Set(await r.json());
  let sent = 0;
  for (const s of shifts.filter(x => !x.deleted)) {
    for (const p of s.photos || []) {
      if (have.has(p.id)) continue;
      const rec = await photoGet(p.id).catch(() => null);
      if (!rec) continue;
      const q = `?date=${encodeURIComponent(s.clock_in.slice(0, 10))}&kind=${encodeURIComponent(p.kind)}`;
      const up = await fetch('/api/photos/' + p.id + q, { method: 'PUT', headers: { 'x-pair-code': code, 'content-type': 'image/jpeg' }, body: rec.blob });
      if (up.ok) { rec.uploaded = true; await photoPut(rec); sent++; }
    }
  }
  for (const ps of paystubs.filter(x => !x.deleted && x.file_id && !have.has(x.file_id))) {
    const rec = await photoGet(ps.file_id).catch(() => null);
    if (!rec) continue;
    const date = ps.stub.pay_date || localISO().slice(0, 10);
    const ext = (ps.file_name.split('.').pop() || '').replace(/[^a-z0-9]/gi, '').slice(0, 5);
    const up = await fetch(`/api/photos/${ps.file_id}?date=${date}&kind=paystub&ext=${ext}`, { method: 'PUT', headers: { 'x-pair-code': code, 'content-type': ps.mime || 'application/octet-stream' }, body: rec.blob });
    if (up.ok) { rec.uploaded = true; await photoPut(rec); sent++; }
  }
  return sent;
}

function thumbs(s, opts = {}) {
  return (s.photos || []).map(p => `<button type="button" class="thumb" data-photo="${esc(p.id)}" data-shift="${esc(s.id)}">
    <img alt="${KIND[p.kind] || 'Photo'}" data-src="${esc(p.id)}"><span>${KIND[p.kind] || 'Photo'}</span></button>`).join('');
}
async function fillThumbs(root) {
  for (const img of root.querySelectorAll('img[data-src]')) {
    const u = await photoURL(img.dataset.src);
    if (u) img.src = u; else img.closest('.thumb')?.classList.add('missing');
  }
}

function viewPhoto(shiftId, photoId, onDelete) {
  const s = shifts.find(x => x.id === shiftId); const p = s && (s.photos || []).find(x => x.id === photoId);
  const v = $('#viewer'); const kind = p ? KIND[p.kind] : 'Photo';
  $('#viewerTitle').textContent = `${kind}${s ? ' · ' + fmtDate(s.clock_in.slice(0, 10)) : ''}`;
  $('#viewerImg').removeAttribute('src');
  photoURL(photoId).then(u => { if (u) $('#viewerImg').src = u; else $('#viewerTitle').textContent += ' (not on this device yet: sync first)'; });
  $('#viewerDelete').onclick = async () => {
    if (!confirm(`Remove this ${kind.toLowerCase()} photo from the shift?`)) return;
    if (onDelete) onDelete(photoId);
    else if (s) { s.photos = s.photos.filter(x => x.id !== photoId); touch(s); changed(); }
    v.close();
  };
  v.showModal();
}

// "Today's slips": quick add for the most recent shift today.
function renderSlips() {
  const today = localISO().slice(0, 10);
  const s = shifts.filter(x => !x.deleted && x.clock_in.startsWith(today)).sort((a, b) => a.clock_in < b.clock_in ? 1 : -1)[0];
  const box = $('#slips');
  if (!s) { box.innerHTML = ''; return; }
  const has = k => (s.photos || []).some(p => p.kind === k);
  box.innerHTML = `<div class="card"><div class="toolbar"><b>Today's slips</b><span class="muted">${(s.photos || []).length} photo${(s.photos || []).length === 1 ? '' : 's'}</span></div>
    <div class="thumbs">${thumbs(s)}
      ${has('checkout') ? '' : `<button type="button" class="thumb add" data-add="checkout" data-shift="${esc(s.id)}">📷<span>Add checkout slip</span></button>`}
      ${has('clockout') ? '' : `<button type="button" class="thumb add" data-add="clockout" data-shift="${esc(s.id)}">📷<span>Add clock-out slip</span></button>`}
    </div></div>`;
  fillThumbs(box);
}

// ------------------------------------------------------------ paystubs
// Upload a paystub (PDF, photo or any file). PDFs are read automatically with
// pdf.js; for anything else you type in the numbers. The Rust engine reviews it.
let pdfjsP = null;
function loadPdfJs() {
  return pdfjsP ||= new Promise((ok, bad) => {
    const sc = document.createElement('script'); sc.src = 'vendor/pdfjs/pdf.min.js';
    sc.onload = () => { window.pdfjsLib.GlobalWorkerOptions.workerSrc = new URL('vendor/pdfjs/pdf.worker.min.js', document.baseURI).href; ok(window.pdfjsLib); };
    sc.onerror = () => { pdfjsP = null; bad(new Error('Could not load the PDF reader')); };
    document.head.appendChild(sc);
  });
}

// PDF -> printed text rows, top to bottom, left to right.
async function pdfLines(blob) {
  const lib = await loadPdfJs();
  const doc = await lib.getDocument({ data: new Uint8Array(await blob.arrayBuffer()), isEvalSupported: false }).promise;
  const out = [];
  for (let n = 1; n <= Math.min(doc.numPages, 4); n++) {
    const page = await doc.getPage(n);
    const tc = await page.getTextContent();
    const rows = [];
    for (const it of tc.items) {
      if (!it.str || !it.str.trim()) continue;
      const x = it.transform[4], y = it.transform[5];
      let row = rows.find(r => Math.abs(r.y - y) < 2.5);
      if (!row) rows.push(row = { y, items: [] });
      row.items.push({ x, s: it.str.trim() });
    }
    rows.sort((a, b) => b.y - a.y);
    for (const r of rows) out.push(r.items.sort((a, b) => a.x - b.x).map(i => i.s).join(' ').replace(/\s+/g, ' '));
  }
  return out;
}

const emptyStub = () => ({ source: 'manual', earnings: [], other_taxes: [], deductions: [], employer: '', employee: '', employee_id: '', fed_status: '', ca_status: '', employer_address: false, tips_in_out: false });

function reviewOf(rec) {
  try {
    const others = paystubs.filter(x => x.id !== rec.id && !x.deleted);
    return JSON.parse(review_paystub(JSON.stringify(rec.stub), JSON.stringify(settings), JSON.stringify(shifts), JSON.stringify(others)));
  } catch (e) { console.error(e); return null; }
}

async function uploadPaystub() {
  const inp = $('#stubInput'); inp.value = '';
  const file = await new Promise(ok => { inp.onchange = () => ok(inp.files[0] || null); inp.click(); });
  if (!file) return;
  if (file.size > 25 * 1024 * 1024) { alert('That file is over 25 MB.'); return; }
  const isPdf = file.type === 'application/pdf' || /\.pdf$/i.test(file.name);
  const isImg = file.type.startsWith('image/');
  let blob = file, mime = file.type || 'application/octet-stream', name = file.name || 'paystub';
  if (isImg && !/heic|heif/i.test(file.type)) {
    try { blob = await compressImage(file); mime = 'image/jpeg'; name = name.replace(/\.[^.]+$/, '') + '.jpg'; } catch {}
  }
  let stub = emptyStub(), readOk = false;
  if (isPdf) {
    try {
      $('#stubStatus').textContent = 'Reading PDF…';
      stub = JSON.parse(parse_paystub(JSON.stringify(await pdfLines(file))));
      readOk = stub.gross != null || stub.net != null;
    } catch (e) { console.warn(e); }
    $('#stubStatus').textContent = '';
  }
  // duplicate?
  if (readOk) {
    const dup = paystubs.find(x => !x.deleted && x.stub.pay_date === stub.pay_date && x.stub.net === stub.net);
    if (dup && !confirm(`You already uploaded the paystub dated ${stub.pay_date}. Add it again?`)) { openStub(dup.id); return; }
  }
  const fileId = uuid();
  await photoPut({ id: fileId, blob, uploaded: false, kind: 'paystub' });
  const rec = { id: uuid(), file_id: fileId, file_name: name, mime, stub, added_at: Date.now(), updated_at: Date.now(), deleted: false };
  paystubs.push(rec); savePaystubs(); renderStubs(); scheduleSync();
  if (readOk) {
    const hasLog = shifts.some(x => !x.deleted && stub.period_start && x.clock_in.slice(0, 10) >= stub.period_start && x.clock_in.slice(0, 10) <= stub.period_end);
    hasLog ? openCompare(rec.id) : openStub(rec.id);
  }
  else {
    if (isPdf) alert("Couldn't read the numbers from this PDF (it may be a scan). Type in the main numbers from the stub.");
    editStub(rec.id);
  }
}

const ICON = { ok: '✓', info: 'ℹ', warn: '!', issue: '✕' };
function renderStubs() {
  const list = paystubs.filter(x => !x.deleted).sort((a, b) => (b.stub.pay_date || '').localeCompare(a.stub.pay_date || ''));
  $('#stubList').innerHTML = list.map(rec => {
    const rv = reviewOf(rec), st = rec.stub;
    const cls = !rv ? '' : rv.issues ? 'issue' : rv.warnings ? 'warn' : 'ok';
    return `<button class="card shift" data-stub="${esc(rec.id)}"><span>
      <span class="t"><b>${st.pay_date ? 'Pay date ' + fmtDate(st.pay_date, { month: 'short', day: 'numeric', year: 'numeric' }) : 'Paystub (no date yet)'}</b></span>
      <div class="m">${st.net != null ? 'Net ' + money(st.net) : ''}${st.gross != null ? ' · gross ' + money(st.gross) : ''}${rec.file_name ? ' · ' + esc(rec.file_name) : ''}</div>
      ${rv ? `<div class="badge ${cls}">${ICON[cls] || ''} ${esc(rv.headline)}</div>` : ''}</span><span>›</span></button>`;
  }).join('') || '<p class="muted">No paystubs uploaded yet.</p>';
  renderCompare();
}

function openStub(id) {
  const rec = paystubs.find(x => x.id === id); if (!rec) return;
  const rv = reviewOf(rec), st = rec.stub;
  const d = $('#stubDlg');
  $('#stubTitle').textContent = st.pay_date ? 'Paystub · ' + fmtDate(st.pay_date, { month: 'short', day: 'numeric', year: 'numeric' }) : 'Paystub';
  const period = st.period_start && st.period_end ? `${fmtDate(st.period_start, { month: 'numeric', day: 'numeric' })}–${fmtDate(st.period_end, { month: 'numeric', day: 'numeric' })}` : '';
  const cls = !rv ? '' : rv.issues ? 'issue' : rv.warnings ? 'warn' : 'ok';
  $('#stubBody').innerHTML = !rv ? '<p class="flag">Could not review this stub.</p>' : `
    <p class="muted">${period ? 'Period ' + period + ' · ' : ''}${st.source === 'pdf' ? 'Read from PDF' : 'Typed in'} · ${rv.ok} checks passed</p>
    <div class="badge big ${cls}">${ICON[cls]} ${esc(rv.headline)}</div>
    ${rv.checks.map(c => `<div class="check ${c.status}"><span class="ic">${ICON[c.status]}</span><div>
      <div class="ct"><span class="area">${esc(c.area)}</span> ${esc(c.title)}</div>
      ${c.detail ? `<div class="cd">${esc(c.detail)}</div>` : ''}</div></div>`).join('')}
    <p class="muted small-text" style="margin-top:14px">This is an automated checklist using California law and the IRS/EDD tables. It isn't a lawyer or CPA. If something is flagged, ask payroll first. The California Labor Commissioner (DLSE) handles unpaid-wage claims, and a tax professional can help with withholding.</p>`;
  $('#stubView').style.display = rec.file_id ? '' : 'none';
  $('#stubView').onclick = async () => {
    let r = await photoGet(rec.file_id).catch(() => null);
    let blob = r && r.blob;
    if (!blob) {
      if (!STANDALONE) try { const resp = await fetch('/api/photos/' + rec.file_id, { headers: { 'x-pair-code': LS.get('code', '') } }); if (resp.ok) { blob = await resp.blob(); await photoPut({ id: rec.file_id, blob, uploaded: true, kind: 'paystub' }); } } catch {}
    }
    if (!blob) { alert("The file isn't on this device yet. Sync with your PC first."); return; }
    const url = URL.createObjectURL(blob.type ? blob : new Blob([blob], { type: rec.mime }));
    if (blob.type.startsWith('image/') || rec.mime.startsWith('image/')) {
      $('#viewerTitle').textContent = rec.file_name; $('#viewerImg').src = url; $('#viewerDelete').style.display = 'none';
      $('#viewer').addEventListener('close', () => { $('#viewerDelete').style.display = ''; }, { once: true });
      $('#viewer').showModal();
    } else {
      const a = document.createElement('a'); a.href = url; a.target = '_blank'; a.rel = 'noopener'; a.download = rec.file_name; a.click();
    }
  };
  $('#stubEdit').onclick = () => { d.close(); editStub(id); };
  $('#stubCompare').onclick = () => { d.close(); openCompare(id); };
  const latest = paystubs.filter(x => !x.deleted && x.stub.pay_date).sort((a, b) => b.stub.pay_date.localeCompare(a.stub.pay_date))[0];
  $('#stubBaseline').style.display = latest && latest.id === id && st.period_end && st.gross_ytd != null ? '' : 'none';
  $('#stubBaseline').onclick = () => {
    if (!confirm(`Update your year-to-date numbers and sick leave from this stub (as of ${st.period_end})? Shifts on or before that date then won't be counted twice.`)) return;
    const tipsYtd = st.earnings.filter(e => /tip/i.test(e.label)).reduce((a, e) => a + (e.ytd || 0), 0);
    settings.baseline = {
      as_of: st.period_end, ytd_gross: st.gross_ytd || 0, ytd_federal: st.federal_ytd || 0, ytd_social_security: st.social_security_ytd || 0,
      ytd_medicare: st.medicare_ytd || 0, ytd_california: st.california_ytd || 0, ytd_ca_sdi: st.ca_sdi_ytd || 0,
      ytd_tips: Math.round(tipsYtd * 100) / 100, ytd_net: st.net_ytd || 0, sick_hours_available: st.sick_available || 0,
    };
    saveSettings(); fillSettings(); render(); scheduleSync();
    $('#stubBaseline').textContent = 'Updated ✓'; setTimeout(() => $('#stubBaseline').textContent = 'Use for year-to-date', 1500);
  };
  $('#stubDelete').onclick = () => {
    if (!confirm('Delete this paystub from the app? (The file on your PC is kept.)')) return;
    rec.deleted = true; rec.updated_at = Date.now(); savePaystubs(); renderStubs(); scheduleSync(); d.close();
  };
  d.showModal();
}

// Edit form: every value, plus earnings lines.
const STUB_FIELDS = [
  ['pay_date', 'Pay date', 'date'], ['period_start', 'Period start', 'date'], ['period_end', 'Period end', 'date'],
  ['hours_total', 'Total hours'], ['gross', 'Gross pay'], ['gross_ytd', 'Gross YTD'],
  ['federal', 'Federal W/H'], ['federal_ytd', 'Federal YTD'], ['social_security', 'Social Security'], ['social_security_ytd', 'Social Security YTD'],
  ['medicare', 'Medicare'], ['medicare_ytd', 'Medicare YTD'], ['california', 'California W/H'], ['california_ytd', 'California YTD'],
  ['ca_sdi', 'CA SDI'], ['ca_sdi_ytd', 'CA SDI YTD'], ['net', 'Net pay'], ['net_ytd', 'Net pay YTD'],
  ['sick_accrued', 'Sick leave earned (h)'], ['sick_ytd', 'Sick leave YTD (h)'], ['sick_available', 'Sick leave available (h)'],
];
function earnRow(e = {}) {
  const div = document.createElement('div'); div.className = 'earnrow';
  const v = x => x == null ? '' : x;
  div.innerHTML = `<input class="el" placeholder="Regular" value="${esc(e.label || '')}"><input class="er" type="number" step="0.01" inputmode="decimal" placeholder="rate" value="${v(e.rate)}">
    <input class="eh" type="number" step="0.01" inputmode="decimal" placeholder="hours" value="${v(e.hours)}"><input class="ec" type="number" step="0.01" inputmode="decimal" placeholder="current" value="${v(e.current)}">
    <input class="ey" type="number" step="0.01" inputmode="decimal" placeholder="YTD" value="${v(e.ytd)}"><button type="button" class="small danger">✕</button>`;
  div.querySelector('button').onclick = () => div.remove();
  return div;
}
function editStub(id) {
  const rec = paystubs.find(x => x.id === id); if (!rec) return;
  const st = rec.stub, f = $('#stubForm'), d = $('#stubFormDlg');
  $('#stubFields').innerHTML = STUB_FIELDS.map(([k, label, type]) =>
    `<label>${label} <input name="${k}" type="${type || 'number'}" ${type ? '' : 'step="0.01" inputmode="decimal"'} value="${st[k] == null ? '' : st[k]}"></label>`).join('');
  const box = $('#earnRows'); box.innerHTML = '';
  (st.earnings.length ? st.earnings : [{ label: 'Regular', rate: settings.base_rate }, { label: 'Overtime', rate: settings.base_rate * 1.5 }]).forEach(e => box.appendChild(earnRow(e)));
  $('#addEarn').onclick = () => box.appendChild(earnRow());
  f.tips_in_out.checked = !!st.tips_in_out;
  f.fed_status.value = st.fed_status || 'S'; f.ca_status.value = st.ca_status || 'S/0';
  f.deductions_total.value = st.deductions.reduce((a, x) => a + x.current, 0) || '';
  d.onclose = () => {
    if (d.returnValue !== 'save') return;
    const n = v => v === '' || v == null ? null : Number(v);
    for (const [k, , type] of STUB_FIELDS) st[k] = type === 'date' ? (f[k].value || null) : n(f[k].value);
    st.earnings = [...box.querySelectorAll('.earnrow')].map(r => ({
      label: r.querySelector('.el').value.trim() || 'Earnings', rate: n(r.querySelector('.er').value), hours: n(r.querySelector('.eh').value),
      current: n(r.querySelector('.ec').value) ?? Math.round((n(r.querySelector('.er').value) || 0) * (n(r.querySelector('.eh').value) || 0) * 100) / 100,
      ytd: n(r.querySelector('.ey').value),
    })).filter(e => e.current || e.hours || e.ytd);
    st.tips_in_out = f.tips_in_out.checked; st.fed_status = f.fed_status.value.trim(); st.ca_status = f.ca_status.value.trim();
    const dt = n(f.deductions_total.value);
    st.deductions = dt ? [{ label: 'Deductions', current: dt, ytd: null }] : [];
    if (st.source !== 'pdf') st.source = 'manual';
    rec.updated_at = Date.now(); savePaystubs(); renderStubs(); scheduleSync(); openStub(id);
  };
  d.returnValue = ''; d.showModal();
}

// ------------------------------------------------------------ estimate vs actual
// Your logged days for a pay period, added up, vs the paystub you uploaded for it.
function compareOf(rec) {
  try { return JSON.parse(compare_paystub(JSON.stringify(rec.stub), JSON.stringify(settings), JSON.stringify(shifts))); }
  catch (e) { console.error(e); return null; }
}
const DOT = { match: 'ok', minor: 'warn', major: 'issue', info: 'info' };
const signed = (v, unit) => v == null ? '—' : '<span class="nw">' + (v > 0 ? '+' : v < 0 ? '−' : '') + (unit === 'hours' ? Math.abs(v).toFixed(2) + ' h' : money(Math.abs(v))) + '</span>';
const fmtV = (v, unit) => v == null ? '—' : unit === 'hours' ? v.toFixed(2) + ' h' : money(v);

function renderCompare() {
  const stubs = paystubs.filter(x => !x.deleted && x.stub.period_start && x.stub.period_end)
    .sort((a, b) => (b.stub.pay_date || '').localeCompare(a.stub.pay_date || ''));
  // the period you're in now (no stub yet)
  const r = report;
  const cur = `<div class="card cmpcard pending"><div class="toolbar"><b>Current period ${fmtDate(r.period.start, { month: 'numeric', day: 'numeric' })}–${fmtDate(r.period.end, { month: 'numeric', day: 'numeric' })}</b><span class="muted">payday ${fmtDate(r.period_pay_date, { month: 'short', day: 'numeric' })}</span></div>
    <div class="vs"><div><span class="k">Estimated so far</span><b>${money(r.period.money.net_check)}</b></div><div><span class="k">Actual</span><b class="muted">upload stub on payday</b></div></div>
    <div class="m muted">${hm(r.period.money.hours)} h logged · gross ${money(r.period.money.gross)}</div></div>`;
  $('#cmpList').innerHTML = cur + stubs.map(rec => {
    const c = compareOf(rec); if (!c) return '';
    const cls = DOT[c.status];
    const d = c.actual_net != null ? c.actual_net - c.estimate_net : null;
    return `<button class="card cmpcard shift" data-cmp="${esc(rec.id)}"><span style="flex:1">
      <div class="toolbar"><b>${fmtDate(c.period_start, { month: 'numeric', day: 'numeric' })}–${fmtDate(c.period_end, { month: 'numeric', day: 'numeric' })}</b><span class="muted">paid ${c.pay_date ? fmtDate(c.pay_date, { month: 'short', day: 'numeric' }) : '?'}</span></div>
      <div class="vs"><div><span class="k">Estimated</span><b>${money(c.estimate_net)}</b></div><div><span class="k">Actual</span><b>${c.actual_net != null ? money(c.actual_net) : '—'}</b></div><div><span class="k">Difference</span><b class="d ${cls}">${d == null ? '—' : signed(Math.round(d * 100) / 100, 'money')}</b></div></div>
      <div class="badge ${cls}">${{ ok: '✓', warn: '!', issue: '✕', info: 'ℹ' }[cls]} ${esc(c.headline)}${c.red ? ` · ${c.red} red` : ''}${c.yellow ? ` · ${c.yellow} yellow` : ''}</div>
      </span><span>›</span></button>`;
  }).join('');
}

function openCompare(id) {
  const rec = paystubs.find(x => x.id === id); if (!rec) return;
  const c = compareOf(rec); if (!c) return;
  const cls = DOT[c.status];
  $('#cmpTitle').textContent = `Estimate vs actual · ${fmtDate(c.period_start, { month: 'numeric', day: 'numeric' })}–${fmtDate(c.period_end, { month: 'numeric', day: 'numeric' })}`;
  const d = c.actual_net != null ? Math.round((c.actual_net - c.estimate_net) * 100) / 100 : null;
  const sections = [];
  sections.push(`<div class="badge big ${cls}">${{ ok: '✓', warn: '!', issue: '✕', info: 'ℹ' }[cls]} ${esc(c.headline)}</div>
    <div class="vs big"><div><span class="k">Your estimate (${c.logged_days} day${c.logged_days === 1 ? '' : 's'} logged)</span><b>${money(c.estimate_net)}</b><span class="k">gross ${money(c.estimate_gross)}</span></div>
    <div><span class="k">Actual paystub</span><b>${c.actual_net != null ? money(c.actual_net) : '—'}</b><span class="k">gross ${c.actual_gross != null ? money(c.actual_gross) : '—'}</span></div>
    <div><span class="k">Difference</span><b class="d ${cls}">${signed(d, 'money')}</b></div></div>
    ${c.owed_total > 0 ? `<div class="owed">Estimated amount owed to you: <b>${money(c.owed_total)}</b><span class="muted"> (red items, priced without double counting)</span></div>` : ''}`);
  if (c.net_explained.length) sections.push(`<div class="explain"><b>What makes up the difference</b><ul>${c.net_explained.map(x => `<li>${esc(x)}</li>`).join('')}</ul></div>`);
  sections.push(`<h3>Flags a payroll auditor would notice</h3>` + (c.flags.length ? c.flags.map(f => `<div class="check ${f.status}"><span class="ic">${ICON[f.status]}</span><div>
      <div class="ct"><span class="area">${esc(f.area)}</span> ${esc(f.title)}${f.amount ? ` <span class="amt">${money(f.amount)}</span>` : ''}</div>${f.detail ? `<div class="cd">${esc(f.detail)}</div>` : ''}</div></div>`).join('') : '<p class="muted">None.</p>'));
  sections.push(`<h3>Segment by segment</h3><div class="tablewrap"><table class="cmp"><thead><tr><th></th><th>Estimate</th><th>Actual</th><th>Diff</th></tr></thead><tbody>
    ${c.rows.map(r => `<tr class="${r.segment === 'Gross pay' || r.segment.startsWith('Net pay') ? 'total' : ''}"><td><span class="dot ${DOT[r.status]}"></span>${esc(r.segment)}${r.note ? `<div class="cd">${esc(r.note)}</div>` : ''}</td>
      <td>${fmtV(r.estimate, r.unit)}</td><td>${fmtV(r.actual, r.unit)}</td><td class="d ${DOT[r.status]}">${r.status === 'match' ? '✓' : signed(r.diff, r.unit)}</td></tr>`).join('')}
    </tbody></table></div><p class="muted small-text">Green = matches · yellow = small (rounding-size) difference · red = worth checking.</p>`);
  sections.push(`<h3>Items accounted for</h3><table class="cmp acc"><thead><tr><th></th><th>Your log</th><th>Stub</th></tr></thead><tbody>
    ${c.accounted.map(a => `<tr><td><span class="dot ${a.status}"></span>${esc(a.item)}</td><td>${esc(a.in_log)}</td><td>${esc(a.on_stub)}</td></tr>`).join('')}</tbody></table>`);
  sections.push(`<h3>Your daily estimates (they add up to the estimate)</h3>` + (c.days.length ? `<div class="tablewrap"><table class="cmp days"><thead><tr><th>Day</th><th>Hours</th><th>OT/DT</th><th>Tips</th><th>Gross</th><th>Slips</th></tr></thead><tbody>
    ${c.days.map(x => `<tr><td>${fmtDate(x.date, { weekday: 'short', month: 'numeric', day: 'numeric' })}${x.flags.length ? ' <span class="dot warn" title="' + esc(x.flags.join(' ')) + '"></span>' : ''}</td><td>${x.hours.toFixed(2)}</td>
      <td>${x.overtime_hours || x.double_time_hours ? x.overtime_hours.toFixed(2) + (x.double_time_hours ? ' / ' + x.double_time_hours.toFixed(2) : '') : '—'}</td>
      <td>${x.cash_tips + x.card_tips ? money(x.cash_tips + x.card_tips) : '—'}</td><td>${money(x.gross)}</td>
      <td>${x.checkout_slip ? '🧾' : '<span class="muted">–</span>'}${x.clockout_slip ? '⏱' : '<span class="muted">–</span>'}</td></tr>`).join('')}
    <tr class="total"><td>Total</td><td>${c.days.reduce((a, x) => a + x.hours, 0).toFixed(2)}</td><td></td><td>${money(c.days.reduce((a, x) => a + x.cash_tips + x.card_tips, 0))}</td><td>${money(c.estimate_gross)}</td><td></td></tr>
    </tbody></table></div><p class="muted small-text">🧾 checkout slip · ⏱ clock-out slip photo attached. Keep both for every day: they're your proof if hours or tips are short.</p>` : '<p class="muted">No shifts logged in this period.</p>'));
  sections.push(`<p class="muted small-text">Automated comparison using California law (Labor Code, IWC Wage Order 5 for restaurants) and the IRS/EDD tables. It isn't legal or tax advice. For red flags, ask payroll first and bring your slips. The California Labor Commissioner handles unpaid-wage claims.</p>`);
  $('#cmpBody').innerHTML = sections.join('');
  $('#cmpReview').onclick = () => { $('#cmpDlg').close(); openStub(id); };
  $('#cmpExport').onclick = () => openExport(rec, c);
  $('#cmpDlg').showModal();
}

// Close buttons in dialogs (no inline handlers: the Content-Security-Policy forbids them).
document.addEventListener('click', e => { const b = e.target.closest('[data-close]'); if (b) b.closest('dialog')?.close(); });

// ------------------------------------------------------------ export report
// Slip photos attached to shifts in the comparison's pay period.
function periodPhotos(c) {
  const out = [];
  for (const s of shifts) {
    if (s.deleted) continue;
    const d = s.clock_in.slice(0, 10);
    if (d < c.period_start || d > c.period_end) continue;
    for (const p of s.photos || []) if (p.kind === 'checkout' || p.kind === 'clockout') out.push({ id: p.id, date: d, kind: p.kind });
  }
  return out;
}

async function buildReport(rec, c, kind, withPhotos) {
  const args = [JSON.stringify(rec.stub), JSON.stringify(settings), JSON.stringify(shifts), localISO()];
  const name = report_file_name(JSON.stringify(rec.stub), kind);
  if (kind === 'csv') return new File([report_csv(...args)], name, { type: 'text/csv' });
  const meta = [], parts = [];
  let missing = 0;
  if (withPhotos) for (const p of periodPhotos(c)) {
    const blob = await photoBlob(p.id);
    if (!blob) { missing++; continue; }
    const buf = new Uint8Array(await blob.arrayBuffer());
    meta.push({ date: p.date, kind: p.kind, len: buf.length }); parts.push(buf);
  }
  const all = new Uint8Array(parts.reduce((a, b) => a + b.length, 0));
  let off = 0; for (const b of parts) { all.set(b, off); off += b.length; }
  const bytes = report_pdf(...args, JSON.stringify(meta), all);
  const f = new File([bytes], name, { type: 'application/pdf' });
  f.missing = missing;
  return f;
}

let exportFile = null, exportURL = null;
function openExport(rec, c) {
  const n = periodPhotos(c).length;
  $('#exportWhat').textContent = `Pay period ${fmtDate(c.period_start, { month: 'numeric', day: 'numeric' })}–${fmtDate(c.period_end, { month: 'numeric', day: 'numeric', year: 'numeric' })}, ${c.logged_days} day${c.logged_days === 1 ? '' : 's'} logged.`;
  $('#exportPhotosLabel').textContent = n ? `Include slip photos (${n}) as an appendix` : 'Include slip photos (none attached this period)';
  $('#exportPhotos').disabled = !n; $('#exportPhotos').checked = !!n;
  $('#exportReady').hidden = true;
  document.querySelectorAll('#exportDlg [data-export]').forEach(b => b.onclick = async () => {
    const kind = b.dataset.export, label = b.textContent;
    b.disabled = true; b.textContent = 'Preparing…';
    try {
      exportFile = await buildReport(rec, c, kind, kind === 'pdf' && $('#exportPhotos').checked);
      if (exportURL) URL.revokeObjectURL(exportURL);
      exportURL = URL.createObjectURL(exportFile);
      $('#exportName').textContent = exportFile.name;
      const kb = exportFile.size / 1024;
      $('#exportSize').textContent = (kb > 1024 ? (kb / 1024).toFixed(1) + ' MB' : Math.max(1, Math.round(kb)) + ' KB') + (exportFile.missing ? ` · ${exportFile.missing} photo(s) not on this device, sync and try again` : '');
      const canShare = navigator.canShare && navigator.canShare({ files: [exportFile] });
      $('#exportShare').hidden = !canShare;
      $('#exportOpen').hidden = kind !== 'pdf';
      $('#exportReady').hidden = false;
      $('#exportReady').scrollIntoView({ block: 'nearest' });
    } catch (e) { console.error(e); alert('Could not build the report: ' + (e.message || e)); }
    finally { b.disabled = false; b.textContent = label; }
  });
  $('#exportShare').onclick = async () => {
    try { await navigator.share({ files: [exportFile], title: exportFile.name }); }
    catch (e) { if (e.name !== 'AbortError') alert('Sharing failed: ' + (e.message || e)); }
  };
  $('#exportDownload').onclick = () => {
    const a = document.createElement('a'); a.href = exportURL; a.download = exportFile.name;
    document.body.append(a); a.click(); a.remove();
  };
  $('#exportOpen').onclick = () => window.open(exportURL, '_blank');
  $('#exportDlg').showModal();
}

// ------------------------------------------------------------ render
function render() {
  recompute(); if (!report) return;
  renderToday(); renderSlips(); renderShifts(); renderPay(); renderStubs(); renderSync();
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
  if (t.tips) parts.push(`${money(t.tips)} cash tips`);
  if (t.card_tips) parts.push(`${money(t.card_tips)} card tips`);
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
  $('#notices').innerHTML = r.notices.map(n => `<div class="notice">${esc(n)}</div>`).join('') + backupReminder();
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
        return `<button class="card shift" data-edit="${esc(s.id)}"><span><span class="t">${fmtTime(s.clock_in)} – ${s.clock_out ? fmtTime(s.clock_out) : 'now'}</span>
          <div class="m">${info ? hm(info.money.hours) + ' h' : ''}${brk}${s.tips ? ' · ' + money(s.tips) + ' cash tips' : ''}${s.card_tips ? ' · ' + money(s.card_tips) + ' card tips' : ''}${s.premium_hours ? ' · ' + s.premium_hours + ' premium h' : ''}${s.note ? ' · ' + esc(s.note) : ''}${(s.photos || []).length ? ' · 📷 ' + s.photos.length : ''}</div></span><span>›</span></button>`;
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
  f.tips.value = s.tips || ''; f.card_tips.value = s.card_tips || ''; f.premium_hours.value = s.premium_hours || ''; f.note.value = s.note || '';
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
  if (!s.photos) s.photos = [];
  const drawPhotos = () => { const g = $('#dlgPhotos'); g.innerHTML = thumbs(s); fillThumbs(g); };
  drawPhotos();
  // Photos are saved right away for existing shifts (even if you then tap Cancel).
  const commitPhotos = () => { if (existing) { existing.photos = structuredClone(s.photos); touch(existing); changed(); } };
  document.querySelectorAll('#dlg [data-addphoto]').forEach(b => b.onclick = async () => {
    if (await attachPhoto(s, b.dataset.addphoto)) { drawPhotos(); commitPhotos(); }
  });
  $('#dlgPhotos').onclick = e => {
    const t = e.target.closest('[data-photo]'); if (!t) return;
    const pid = t.dataset.photo;
    const kind = KIND[(s.photos.find(p => p.id === pid) || {}).kind] || 'Photo';
    // viewer for an unsaved/edited copy: remove from the dialog copy
    $('#viewerTitle').textContent = kind; $('#viewerImg').removeAttribute('src');
    photoURL(pid).then(u => u && ($('#viewerImg').src = u));
    $('#viewerDelete').onclick = () => {
      if (!confirm(`Remove this ${kind.toLowerCase()} photo?`)) return;
      s.photos = s.photos.filter(p => p.id !== pid); drawPhotos(); commitPhotos(); $('#viewer').close();
    };
    $('#viewer').showModal();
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
    s.card_tips = Math.max(0, parseFloat(f.card_tips.value) || 0);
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
  if (STANDALONE) {
    const last = LS.get('last_backup', 0);
    syncState = { cls: last && Date.now() - last < 8 * DAY_MS ? 'ok' : 'warn', text: 'On this phone',
      detail: last ? 'Last backup: ' + new Date(last).toLocaleString() : 'Not backed up yet.' };
    return renderSync();
  }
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
      body: JSON.stringify({ settings, settings_updated_at: settingsUpdatedAt, shifts, paystubs }),
    });
    if (r.status === 401) { syncState = { cls: 'bad', text: 'Wrong code', detail: 'The PC rejected the pairing code. Check it on the PC setup page.' }; return renderSync(); }
    if (r.status === 429) { syncState = { cls: 'bad', text: 'Locked 10 min', detail: 'Too many wrong pairing codes were tried from this phone, so the PC is ignoring it for 10 minutes. Check the code on the PC setup page, wait, and it will sync again on its own.' }; return renderSync(); }
    if (r.status === 500) { syncState = { cls: 'bad', text: 'PC save failed', detail: 'The PC received your data but could not save it (disk full or no permission). Everything is still on this phone; check the PC window for details.' }; return renderSync(); }
    if (!r.ok) throw new Error('HTTP ' + r.status);
    const data = await r.json();
    // Newest edit wins (also keeps anything changed while the request was in flight)
    shifts = JSON.parse(merge(JSON.stringify(data.shifts), JSON.stringify(shifts)));
    paystubs = JSON.parse(merge_paystubs(JSON.stringify(data.paystubs || []), JSON.stringify(paystubs)));
    savePaystubs();
    if (data.settings_updated_at >= settingsUpdatedAt) { settings = data.settings; settingsUpdatedAt = data.settings_updated_at; saveSettings(false); fillSettings(); }
    saveShifts();
    LS.set('last_sync', Date.now());
    const t = new Date().toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
    let sent = 0; try { sent = await uploadPhotos(); } catch (e) { console.warn('photo upload', e); }
    const nPhotos = shifts.filter(s => !s.deleted).reduce((a, s) => a + (s.photos || []).length, 0);
    syncState = { cls: 'ok', text: IS_DESKTOP ? 'Saved on PC' : 'Synced ' + t, detail: `Last synced with your PC at ${t}. ${shifts.filter(s => !s.deleted).length} shifts and ${nPhotos} slip photo${nPhotos === 1 ? '' : 's'} stored on both devices.${sent ? ` Sent ${sent} new photo${sent === 1 ? '' : 's'}.` : ''}` };
    render();
  } catch (e) {
    const last = LS.get('last_sync', 0);
    syncState = { cls: 'warn', text: 'Offline', detail: `Can't reach your PC right now. That's normal away from home; everything is saved on this phone and syncs when you open the app on home Wi-Fi with the PC app running.${last ? ' Last sync: ' + new Date(last).toLocaleString() : ''}` };
    renderSync();
  } finally { clearTimeout(to); }
}

// ------------------------------------------------------------ backup, restore, export
// In phone-only mode there is no PC copy, so the app makes backup files you keep
// in Google Drive, email or Downloads. One file holds shifts, paystubs, settings and photos.
const DAY_MS = 86400000;
const BACKUP_KIND = 'revenue-estimator-backup';

function backupReminder() {
  if (!STANDALONE || !shifts.some(x => !x.deleted)) return '';
  const last = LS.get('last_backup', 0);
  if (last && Date.now() - last < 7 * DAY_MS) return '';
  const when = last ? `Your last backup was ${Math.floor((Date.now() - last) / DAY_MS)} days ago.` : "You haven't backed up yet.";
  return `<div class="flag">${when} Your shifts live only on this phone, so keep a copy in Google Drive or email. <button class="small" data-goto-backup>Back up now</button></div>`;
}

function toBase64(blob) {
  return new Promise((ok, bad) => { const r = new FileReader(); r.onload = () => ok(String(r.result).split(',')[1] || ''); r.onerror = bad; r.readAsDataURL(blob); });
}
function fromBase64(b64, type) {
  const bin = atob(b64), u = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i);
  return new Blob([u], { type });
}

async function buildBackup() {
  const ids = new Map();
  for (const s of shifts) if (!s.deleted) for (const p of s.photos || []) ids.set(p.id, 'image/jpeg');
  for (const ps of paystubs) if (!ps.deleted && ps.file_id) ids.set(ps.file_id, ps.mime || 'application/octet-stream');
  const files = [];
  let missing = 0;
  for (const [id, mime] of ids) {
    const rec = await photoGet(id).catch(() => null);
    if (!rec?.blob) { missing++; continue; }
    files.push({ id, kind: rec.kind || 'photo', mime: rec.blob.type || mime, data: await toBase64(rec.blob) });
  }
  const body = JSON.stringify({ kind: BACKUP_KIND, version: 1, exported_at: new Date().toISOString(),
    settings, settings_updated_at: settingsUpdatedAt, shifts, paystubs, files });
  const name = `earnings-backup-${localISO().slice(0, 10)}`;
  let f = new File([body], name + '.json', { type: 'application/json' });
  // Android's share sheet doesn't take .json files; the same content as .txt shares fine.
  if (navigator.canShare && !navigator.canShare({ files: [f] })) {
    const t = new File([body], name + '.txt', { type: 'text/plain' });
    if (navigator.canShare({ files: [t] })) f.shareAs = t;
  }
  f.missing = missing;
  return f;
}

function download(file) {
  const u = URL.createObjectURL(file), a = document.createElement('a');
  a.href = u; a.download = file.name; document.body.append(a); a.click(); a.remove();
  setTimeout(() => URL.revokeObjectURL(u), 60000);
}

// Share sheet (Drive, Gmail…) when the phone has one, otherwise a download. Resolves true when saved.
async function shareOrDownload(file, preferShare) {
  const share = file.shareAs || file;
  if (preferShare && navigator.canShare?.({ files: [share] })) {
    try { await navigator.share({ files: [share], title: share.name }); return true; }
    catch (e) { if (e.name === 'AbortError') return false; }
  }
  download(file); return true;
}

async function backup(preferShare) {
  const st = $('#backupStatus'); st.textContent = 'Preparing…';
  try {
    const f = await buildBackup();
    if (await shareOrDownload(f, preferShare)) {
      LS.set('last_backup', Date.now());
      const mb = f.size / 1048576;
      st.textContent = `Saved ${f.name} (${mb >= 1 ? mb.toFixed(1) + ' MB' : Math.max(1, Math.round(f.size / 1024)) + ' KB'}).` +
        (f.missing ? ` ${f.missing} photo(s) weren't on this phone and aren't included.` : '');
      sync(); render();
    } else st.textContent = '';
  } catch (e) { console.error(e); st.textContent = 'Backup failed: ' + (e.message || e); }
  renderBackup();
}

async function restore() {
  const inp = $('#restoreInput'); inp.value = '';
  const file = await new Promise(ok => { inp.onchange = () => ok(inp.files[0] || null); inp.click(); });
  if (!file) return;
  const st = $('#backupStatus');
  try {
    const b = JSON.parse(await file.text());
    if (b?.kind !== BACKUP_KIND || !Array.isArray(b.shifts)) throw new Error("That file isn't an Earnings backup.");
    const before = shifts.filter(x => !x.deleted).length;
    if (!confirm(`Restore ${b.shifts.filter(x => !x.deleted).length} shifts and ${(b.paystubs || []).filter(x => !x.deleted).length} paystubs from ${new Date(b.exported_at).toLocaleString()}?\n\nThey're merged with what's on this phone: for anything in both, the most recently edited version is kept. Nothing newer is lost.`)) return;
    shifts = JSON.parse(merge(JSON.stringify(b.shifts), JSON.stringify(shifts)));
    paystubs = JSON.parse(merge_paystubs(JSON.stringify(b.paystubs || []), JSON.stringify(paystubs)));
    if (b.settings && (b.settings_updated_at || 0) > settingsUpdatedAt) {
      settings = b.settings; settingsUpdatedAt = b.settings_updated_at; saveSettings(false); fillSettings();
    }
    let added = 0;
    for (const f of b.files || []) {
      if (await photoGet(f.id).catch(() => null)) continue;
      await photoPut({ id: f.id, blob: fromBase64(f.data, f.mime), uploaded: false, kind: f.kind === 'paystub' ? 'paystub' : undefined }); added++;
    }
    saveShifts(); savePaystubs(); render(); renderStubs(); scheduleSync();
    const now = shifts.filter(x => !x.deleted).length;
    st.textContent = `Restored. ${now - before} new shift(s), ${added} photo/file(s) added. You now have ${now} shifts.`;
  } catch (e) { console.warn(e); st.textContent = 'Restore failed: ' + (e.message || e); }
}

async function exportDays() {
  const csv = days_csv(JSON.stringify(settings), JSON.stringify(shifts), localISO());
  const f = new File([csv], `earnings-all-days-${localISO().slice(0, 10)}.csv`, { type: 'text/csv' });
  await shareOrDownload(f, true);
}

function renderBackup() {
  const last = LS.get('last_backup', 0);
  $('#lastBackup').textContent = last ? `Last backup: ${new Date(last).toLocaleString()}` : 'No backup yet.';
}

// ------------------------------------------------------------ tabs
const TABS = ['today', 'shifts', 'pay', 'settings'];
function currentTab() { return document.querySelector('nav button.active')?.dataset.tab || 'today'; }
function showTab(t) {
  if (!TABS.includes(t)) t = 'today';
  document.querySelectorAll('nav button, .tab').forEach(x => x.classList.remove('active'));
  document.querySelector(`nav button[data-tab="${t}"]`).classList.add('active');
  $('#tab-' + t).classList.add('active'); window.scrollTo(0, 0);
}

// ------------------------------------------------------------ install hint
// Shown when the app is open in a browser tab instead of installed from the Home Screen.
let installEvent = null;
window.addEventListener('beforeinstallprompt', e => { e.preventDefault(); installEvent = e; installHint(); });
window.addEventListener('appinstalled', () => { installEvent = null; $('#installHint').innerHTML = ''; });
function installHint() {
  const ua = navigator.userAgent;
  const ios = /iPhone|iPad|iPod/.test(ua), android = /Android/.test(ua);
  const standalone = navigator.standalone || matchMedia('(display-mode: standalone)').matches;
  if (!(ios || android) || standalone || IS_DESKTOP || LS.get('hide_install_hint', false)) return;
  let how;
  if (installEvent) how = '<button class="small primary" id="doInstall">Install app</button>';
  else if (/SamsungBrowser/.test(ua)) how = 'Tap the install icon in the address bar, or <b>☰</b> › <b>Add page to</b> › <b>Home screen</b>.';
  else if (android) how = 'Tap <b>⋮</b> › <b>Add to home screen</b> › <b>Install</b>.';
  else if (/CriOS/.test(ua)) how = 'In Chrome, tap <b>Share</b> (square with arrow, right side of the address bar) › <b>Add to Home Screen</b>.';
  else how = 'Tap <b>Share</b> (square with arrow) › <b>Add to Home Screen</b>.';
  const why = android ? 'It opens full screen with its own icon, works offline at work, and Android keeps its data safe from browser clean-ups.'
    : 'It opens full screen, works offline at work, and iOS is less likely to clear its saved data.';
  $('#installHint').innerHTML = `<div class="notice">Install this app. ${why} ${installEvent ? '' : how}
    <div class="btnrow">${installEvent ? how : ''}<button class="small" id="hideHint">${installEvent ? 'Not now' : 'Got it'}</button></div></div>`;
  $('#hideHint').onclick = () => { LS.set('hide_install_hint', true); $('#installHint').innerHTML = ''; };
  const b = $('#doInstall');
  if (b) b.onclick = async () => {
    const e = installEvent; installEvent = null; if (!e) return;
    e.prompt(); await e.userChoice.catch(() => null); $('#installHint').innerHTML = ''; installHint();
  };
}

// ------------------------------------------------------------ boot
async function boot() {
  await init();
  settings = LS.get('settings', null) || JSON.parse(default_settings());
  if (!LS.get('settings', null)) saveSettings(false);
  fillSettings();

  // Tabs keep browser history, so Android's back gesture returns to Today instead of closing the app.
  document.querySelectorAll('nav button').forEach(b => b.onclick = () => {
    const t = b.dataset.tab;
    if (t === currentTab()) { window.scrollTo(0, 0); return; }
    if (t === 'today') history.back(); else if (currentTab() === 'today') history.pushState({ tab: t }, '', '?tab=' + t);
    else history.replaceState({ tab: t }, '', '?tab=' + t);
    showTab(t);
  });
  window.addEventListener('popstate', e => showTab(e.state?.tab || 'today'));
  // Launcher shortcuts (long-press the icon on Android) open /?tab=shifts and so on.
  const startTab = new URLSearchParams(location.search).get('tab');
  history.replaceState({ tab: 'today' }, '', location.pathname);
  if (TABS.includes(startTab) && startTab !== 'today') { history.pushState({ tab: startTab }, '', '?tab=' + startTab); showTab(startTab); }
  $('#actions').onclick = e => {
    const a = e.target.closest('button')?.dataset.act;
    const fn = ({ in: clockIn, out: clockOut, brk: startBreak, endbrk: endBreak })[a];
    if (!fn) return;
    // A short buzz confirms the tap on Android (iPhone browsers ignore it)
    try { navigator.vibrate?.(a === 'in' || a === 'out' ? [30, 60, 30] : 25); } catch { /* not supported */ }
    fn();
  };
  $('#shiftList').onclick = e => { const id = e.target.closest('[data-edit]')?.dataset.edit; if (id) editShift(id); };
  $('#addShift').onclick = () => editShift(null);
  $('#slips').onclick = async e => {
    const add = e.target.closest('[data-add]'), view = e.target.closest('[data-photo]');
    if (add) {
      const sh = shifts.find(x => x.id === add.dataset.shift);
      if (sh && await attachPhoto(sh, add.dataset.add)) { touch(sh); changed(); }
    } else if (view) viewPhoto(view.dataset.shift, view.dataset.photo);
  };
  $('#openPhotos').onclick = e => { e.preventDefault(); fetch('/api/open-photos', { method: 'POST' }); };
  $('#settingsForm').onsubmit = readSettings;
  $('#saveCode').onclick = () => { LS.set('code', $('#code').value.trim().toUpperCase()); sync(); };
  $('#syncBtn').onclick = () => {
    if (!STANDALONE) return sync();
    $('nav button[data-tab="settings"]').click(); $('#backupCard').scrollIntoView({ block: 'start' });
  };
  $('#uploadStub').onclick = uploadPaystub;
  $('#uploadStub2').onclick = uploadPaystub;
  $('#cmpList').onclick = e => { const id = e.target.closest('[data-cmp]')?.dataset.cmp; if (id) openCompare(id); };
  $('#stubList').onclick = e => { const id = e.target.closest('[data-stub]')?.dataset.stub; if (id) openStub(id); };
  $('#openStubs').onclick = e => { e.preventDefault(); fetch('/api/open-photos?which=paystubs', { method: 'POST' }); };

  $('#backupShare').onclick = () => backup(true);
  $('#backupSave').onclick = () => backup(false);
  $('#restoreBtn').onclick = restore;
  $('#exportDays').onclick = exportDays;
  $('#notices').addEventListener('click', e => { if (e.target.closest('[data-goto-backup]')) $('#syncBtn').onclick(); });
  renderBackup();
  installHint();
  render();
  sync();
  // live ticker: every second while clocked in, otherwise every 30 s
  let n = 0;
  setInterval(() => { n++; if (openShift() || n % 30 === 0) { recompute(); renderToday(); } }, 1000);
  setInterval(() => { if (document.visibilityState === 'visible') sync(); }, IS_DESKTOP ? 15000 : 60000);
  document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') { render(); sync(); } });

  if ('serviceWorker' in navigator && !IS_DESKTOP) navigator.serviceWorker.register('sw.js').catch(console.warn);
  if (navigator.storage?.persist) navigator.storage.persist().catch(() => {});
}
boot();
