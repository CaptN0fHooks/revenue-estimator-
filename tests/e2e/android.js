// End-to-end checks for Android phones (Galaxy S-class screen, Chrome and Samsung Internet).
//
//   1. Start the hub:   REVEST_NO_BROWSER=1 target/release/revenue-estimator
//   2. Run:             HUB_IP=<lan ip> node tests/e2e/android.js
//
// Env: HUB_IP, STORE (as in smoke.js), SHOTS (optional folder for screenshots).
// Uses synthetic data only. Fails (exit 1) on any page error, console error or failed check.

const { chromium } = require('playwright');
const fs = require('fs');
const os = require('os');
const path = require('path');

const HUB_IP = process.env.HUB_IP || '127.0.0.1';
const STORE = process.env.STORE || path.join(process.env.XDG_DATA_HOME || path.join(os.homedir(), '.local/share'), 'RevenueEstimator/store.json');
const CODE = JSON.parse(fs.readFileSync(STORE, 'utf8')).pairing_code;
const SHOTS = process.env.SHOTS;

const failures = [];
const check = (ok, what) => { console.log(`${ok ? 'ok  ' : 'FAIL'} ${what}`); if (!ok) failures.push(what); };

// Galaxy S26+-class screen: 1440x3120 shown at the default FHD+ scale, 384x832 CSS pixels.
const GALAXY = { viewport: { width: 384, height: 832 }, deviceScaleFactor: 2.8125, isMobile: true, hasTouch: true };
// Chrome on Android sends a reduced user agent ("Android 10; K"); Samsung Internet adds its own token.
const CHROME_UA = 'Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Mobile Safari/537.36';
const SAMSUNG_UA = 'Mozilla/5.0 (Linux; Android 16; SAMSUNG SM-S947U) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/29.0 Chrome/136.0.0.0 Mobile Safari/537.36';

function shifts() {
  const days = ['01', '02', '03', '04', '07', '08'];
  return days.map((d, i) => ({
    id: 'a' + i, clock_in: `2026-12-${d}T09:00:00`, clock_out: `2026-12-${d}T17:30:00`,
    breaks: [{ start: `2026-12-${d}T13:00:00`, end: `2026-12-${d}T13:30:00` }],
    tips: i === 2 ? 40 : 0, card_tips: 0, premium_hours: 0, note: '', photos: [], updated_at: 1, deleted: false,
  }));
}

async function noSideScroll(p) {
  return p.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth + 1);
}

(async () => {
  const browser = await chromium.launch({ args: ['--ignore-certificate-errors'] });
  const errors = [];
  const watch = p => {
    p.on('pageerror', e => errors.push(`${p.url()}: ${e.message}`));
    p.on('console', m => m.type() === 'error' && errors.push(`${p.url()}: ${m.text()}`));
  };
  const shot = async (p, name) => { if (SHOTS) await p.screenshot({ path: path.join(SHOTS, name + '.png') }); };

  // ---- phone setup page (plain HTTP, before the certificate is trusted)
  for (const [ua, label] of [[CHROME_UA, 'Chrome'], [SAMSUNG_UA, 'Samsung Internet']]) {
    const ctx = await browser.newContext({ ...GALAXY, userAgent: ua, acceptDownloads: true });
    const p = await ctx.newPage(); watch(p);
    await p.goto(`http://${HUB_IP}:8080/phone-setup`);
    check(await p.isVisible('#android') && !(await p.isVisible('#safari')), `${label}: setup page shows the Android steps`);
    check((await p.textContent('#browser')).includes(label), `${label}: browser detected (${await p.textContent('#browser')})`);
    check(await p.getAttribute('#certLink', 'href') === '/ca-android.crt', `${label}: certificate link is the Android download`);
    await p.waitForSelector('#result.ok, #result.bad', { timeout: 15000 });
    const ok = await p.isVisible('#result.ok');
    const href = await p.getAttribute('#open', 'href');
    check(ok && /^https:\/\/.+:8443\/$/.test(href), `${label}: connection check finds the app at ${href}`);
    check(await noSideScroll(p), `${label}: setup page fits the screen`);
    if (label === 'Chrome') {
      const [dl] = await Promise.all([p.waitForEvent('download'), p.click('#certLink')]);
      const file = await dl.path();
      const der = fs.readFileSync(file);
      check(dl.suggestedFilename() === 'RevenueEstimatorHome.crt' && der[0] === 0x30, `certificate downloads as a DER file (${der.length} bytes)`);
      await shot(p, 'android-setup');
    }
    await ctx.close();
  }

  // ---- the app, Chrome on Android
  const ctx = await browser.newContext({ ...GALAXY, userAgent: CHROME_UA });
  await ctx.addInitScript(() => { window.__buzz = []; navigator.vibrate = v => { window.__buzz.push(v); return true; }; });
  const p = await ctx.newPage(); watch(p);
  p.on('dialog', d => d.accept());
  await p.goto(`https://${HUB_IP}:8443/`);
  await p.waitForSelector('[data-act="in"]');
  check((await p.textContent('#installHint')).includes('Add to home screen'), 'install hint gives the Android steps');
  await p.evaluate(([code, sh]) => {
    localStorage.setItem('re.code', JSON.stringify(code));
    localStorage.setItem('re.hide_install_hint', 'true');
    localStorage.setItem('re.shifts', JSON.stringify(sh));
  }, [CODE, shifts()]);
  await p.reload(); await p.waitForSelector('[data-act="in"]');
  await p.waitForFunction(() => /Synced/.test(document.body.innerText), null, { timeout: 15000 }).then(() => check(true, 'phone syncs with the PC'), () => check(false, 'phone syncs with the PC'));

  // manifest: maskable icons and launcher shortcuts, every icon reachable
  const man = await p.evaluate(() => fetch('/manifest.webmanifest').then(r => r.json()));
  check(man.icons.some(i => i.purpose === 'maskable') && man.shortcuts?.length === 3 && new URL(man.id, `https://${HUB_IP}:8443/manifest.webmanifest`).pathname === '/', 'manifest has maskable icons, an id and 3 shortcuts');
  const icons = [...man.icons.map(i => i.src), ...man.shortcuts.flatMap(s => s.icons.map(i => i.src))];
  const codes = await p.evaluate(list => Promise.all(list.map(u => fetch(u).then(r => r.status))), icons);
  check(codes.every(c => c === 200), `all ${icons.length} icons load`);

  // clock in and out with haptic feedback
  await p.tap('[data-act="in"]');
  await p.waitForSelector('[data-act="out"]');
  await shot(p, 'android-today');
  await p.tap('[data-act="out"]');
  await p.waitForSelector('#tipsDlg[open]');
  check(await p.evaluate(() => getComputedStyle(document.body).overflow === 'hidden'), 'page behind a dialog does not scroll');
  await p.fill('#tipsIn', '12.50');
  await p.click('#tipsDlg button[value="ok"], #tipsDlg button.primary');
  check((await p.evaluate(() => window.__buzz.length)) === 2, 'clock in and clock out buzz');

  // tabs and the back gesture
  for (const t of ['shifts', 'pay', 'settings']) {
    await p.tap(`nav button[data-tab="${t}"]`);
    check(await p.isVisible(`#tab-${t}`) && await noSideScroll(p), `${t} tab fits the screen`);
    if (t === 'shifts') await shot(p, 'android-shifts');
  }
  await p.goBack();
  check(await p.isVisible('#tab-today') && p.url().startsWith(`https://${HUB_IP}:8443/`), 'back gesture from a tab returns to Today, inside the app');
  await p.tap('nav button[data-tab="shifts"]');
  await p.tap('nav button[data-tab="today"]');
  check(await p.isVisible('#tab-today'), 'tapping Today goes back to Today');

  // launcher shortcut
  await p.goto(`https://${HUB_IP}:8443/?tab=pay`);
  await p.waitForSelector('#tab-pay.active');
  check(true, 'shortcut /?tab=pay opens Paychecks');
  await p.goBack();
  check(await p.isVisible('#tab-today'), 'back from a shortcut tab lands on Today');

  // narrower Android screens (Galaxy A, older phones) still fit
  for (const w of [360, 412]) {
    await p.setViewportSize({ width: w, height: 800 });
    let fits = true;
    for (const t of ['today', 'shifts', 'pay', 'settings']) { await p.tap(`nav button[data-tab="${t}"]`); fits = fits && await noSideScroll(p); }
    check(fits, `every tab fits at ${w}px wide`);
  }

  check(errors.length === 0, 'no page or console errors' + (errors.length ? ':\n  ' + errors.join('\n  ') : ''));
  await browser.close();
  console.log(failures.length ? `\n${failures.length} check(s) failed` : '\nall checks passed');
  process.exit(failures.length ? 1 : 0);
})().catch(e => { console.error(e); process.exit(1); });
