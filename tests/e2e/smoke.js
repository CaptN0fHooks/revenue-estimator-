// End-to-end smoke test: a simulated iPhone and the desktop view against a running hub.
//
//   1. Start the hub:   REVEST_NO_BROWSER=1 target/release/revenue-estimator
//   2. Run:             node tests/e2e/smoke.js            (needs Playwright + Chromium)
//
// Env: HUB_IP (the PC's LAN address shown by the hub), STORE (path to store.json, to read
// the pairing code). Uses synthetic data only: no real paystubs in the repo.
// Fails (exit 1) on any page error, console error or failed check.

const { chromium, devices } = require('playwright');
const fs = require('fs');
const os = require('os');
const path = require('path');

const HUB_IP = process.env.HUB_IP || '127.0.0.1';
const STORE = process.env.STORE || path.join(process.env.XDG_DATA_HOME || path.join(os.homedir(), '.local/share'), 'RevenueEstimator/store.json');
const CODE = JSON.parse(fs.readFileSync(STORE, 'utf8')).pairing_code;

const failures = [];
const check = (ok, what) => { console.log(`${ok ? 'ok  ' : 'FAIL'} ${what}`); if (!ok) failures.push(what); };

// A two-week log for 11/10–11/23/2026 plus one 13-hour day with no meal break.
function shifts() {
  const days = ['10', '11', '12', '13', '14', '17', '18', '19', '20', '21'];
  const v = days.map((d, i) => ({
    id: 's' + i, clock_in: `2026-11-${d}T08:30:00`, clock_out: `2026-11-${d}T18:15:00`,
    breaks: [{ start: `2026-11-${d}T12:00:00`, end: `2026-11-${d}T12:30:00` }],
    tips: 0, card_tips: i === 4 ? 85 : 0, premium_hours: 0, note: '', photos: [], updated_at: 1, deleted: false,
  }));
  v.push({ id: 'long', clock_in: '2026-11-22T07:00:00', clock_out: '2026-11-22T20:00:00', breaks: [], tips: 0, card_tips: 0, premium_hours: 0, note: '', photos: [], updated_at: 1, deleted: false });
  return v;
}

// Synthetic stub that paid 92.55 h (so the log above shows unpaid hours, OT, DT, card tips, meal premium).
const stub = {
  id: 'stub-e2e', file_id: null, file_name: '', mime: '', added_at: 1, updated_at: 1, deleted: false,
  stub: {
    pay_date: '2026-11-27', period_start: '2026-11-10', period_end: '2026-11-23', employer: 'EXAMPLE RESTAURANT', employer_address: true,
    employee: 'DOE, JANE', employee_id: '0000', tips_in_out: false, hours_total: 92.55,
    earnings: [{ label: 'Regular', rate: 22, hours: 79.97, current: 1759.34, ytd: null }, { label: 'Overtime', rate: 33, hours: 12.58, current: 415.14, ytd: null }],
    gross: 2174.48, federal: 177.09, social_security: 134.82, medicare: 31.53, california: 67.05, ca_sdi: 28.27, net: 1735.72,
    other_taxes: [], deductions: [], fed_status: 'S', ca_status: 'S/0', source: 'manual',
  },
};

(async () => {
  const browser = await chromium.launch({ args: ['--ignore-certificate-errors'] });
  const errors = [];
  const watch = p => {
    p.on('pageerror', e => errors.push(`${p.url()}: ${e.message}`));
    p.on('console', m => m.type() === 'error' && errors.push(`${p.url()}: ${m.text()}`));
  };

  // ---- phone
  const phone = await browser.newContext({ ...devices['iPhone 14'], acceptDownloads: true });
  const p = await phone.newPage(); watch(p);
  p.on('dialog', d => d.accept());
  await p.goto(`https://${HUB_IP}:8443/`);
  await p.waitForSelector('[data-act="in"]');
  await p.evaluate(([code, sh, st]) => {
    localStorage.setItem('re.code', JSON.stringify(code));
    localStorage.setItem('re.hide_install_hint', 'true');
    localStorage.setItem('re.shifts', JSON.stringify(sh));
    localStorage.setItem('re.paystubs', JSON.stringify([st]));
  }, [CODE, shifts(), stub]);
  await p.reload(); await p.waitForSelector('[data-act="in"]');
  await p.waitForFunction(() => /Synced/.test(document.body.innerText), null, { timeout: 15000 }).then(() => check(true, 'phone syncs with the PC'), () => check(false, 'phone syncs with the PC'));

  await p.click('nav button[data-tab="pay"]');
  await p.click('[data-cmp="stub-e2e"]');
  await p.waitForSelector('#cmpDlg[open]');
  const headline = await p.textContent('#cmpDlg .badge.big');
  check(/less than estimated/.test(headline), `comparison headline: ${headline.trim()}`);
  const owed = await p.textContent('#cmpDlg .owed').catch(() => '');
  // Worked by hand: unpaid 12.95 h x $22 = 284.90; OT premium (24.50 - 12.58) x $11 = 131.12;
  // DT premium 1 h x $22 = 22.00; card tips 85.00; meal premium 22.00 -> 545.02
  check(/\$545\.02/.test(owed), `amount owed shown: ${owed.replace(/\s+/g, ' ').trim()}`);

  await p.click('#cmpExport');
  await p.waitForSelector('#exportDlg[open]');
  for (const kind of ['pdf', 'csv']) {
    await p.click(`#exportDlg [data-export="${kind}"]`);
    await p.waitForFunction(k => document.querySelector('#exportName')?.textContent.endsWith(k), kind);
    const [dl] = await Promise.all([p.waitForEvent('download'), p.click('#exportDownload')]);
    const file = path.join(os.tmpdir(), dl.suggestedFilename());
    await dl.saveAs(file);
    const head = fs.readFileSync(file).subarray(0, 24).toString('utf8');
    check(kind === 'pdf' ? head.startsWith('%PDF-1.4') : head.includes('Paycheck'), `${kind} export (${fs.statSync(file).size} bytes)`);
  }
  await p.click('#exportDlg [data-close]');
  check(!(await p.$('#exportDlg[open]')), 'dialog close button works');

  // ---- desktop view (this PC)
  const desk = await browser.newContext({ viewport: { width: 1280, height: 860 } });
  const d = await desk.newPage(); watch(d);
  await d.goto('http://localhost:8080/');
  await d.waitForFunction(() => /Saved on PC/.test(document.body.innerText), null, { timeout: 15000 }).then(() => check(true, 'desktop view loads and saves'), () => check(false, 'desktop view loads and saves'));
  await d.goto('http://localhost:8080/setup');
  check(/([0-9A-F]{2} ){31}[0-9A-F]{2}/.test(await d.textContent('body')), 'setup page shows the certificate fingerprint');

  // ---- security: a cross-site page can't change the pairing code
  const evil = await desk.newPage();
  await evil.goto('about:blank');
  const status = await evil.evaluate(() => fetch('http://localhost:8080/setup/new-code', { method: 'POST', mode: 'no-cors' }).then(() => 'sent', () => 'blocked'));
  const after = JSON.parse(fs.readFileSync(STORE, 'utf8')).pairing_code;
  check(after === CODE, `cross-site request didn't change the pairing code (${status})`);

  check(errors.length === 0, `no page or console errors${errors.length ? ':\n  ' + errors.join('\n  ') : ''}`);
  await browser.close();
  if (failures.length) { console.error(`\n${failures.length} check(s) failed`); process.exit(1); }
  console.log('\nall checks passed');
})().catch(e => { console.error(e); process.exit(1); });
