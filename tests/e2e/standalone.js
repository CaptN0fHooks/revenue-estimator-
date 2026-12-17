// End-to-end checks for the phone-only build (GitHub Pages): no PC, data on the phone,
// backups as files. Serves the site from a sub-folder like Pages does.
//
//   ./build.sh pages /tmp/site/earnings
//   (cd /tmp/site && python3 -m http.server 8099) &
//   SITE=http://localhost:8099/earnings/ node tests/e2e/standalone.js
//
// Env: SITE (the app's address), PHOTO (optional path to a small JPEG).
// Fails (exit 1) on any page error, console error or failed check.

const { chromium } = require('playwright');
const fs = require('fs');
const os = require('os');
const path = require('path');

const SITE = process.env.SITE || 'http://localhost:8099/earnings/';
const failures = [];
const check = (ok, what) => { console.log(`${ok ? 'ok  ' : 'FAIL'} ${what}`); if (!ok) failures.push(what); };

const GALAXY = { viewport: { width: 384, height: 832 }, deviceScaleFactor: 2.8125, isMobile: true, hasTouch: true,
  userAgent: 'Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Mobile Safari/537.36' };

// Smallest valid JPEG (1x1 grey), used as a slip photo when PHOTO isn't given.
const TINY_JPEG = Buffer.from('/9j/4AAQSkZJRgABAQEASABIAAD/2wBDAP//////////////////////////////////////////////////////////////////////////////////////wgALCAABAAEBAREA/8QAFBABAAAAAAAAAAAAAAAAAAAAAP/aAAgBAQABPxA=', 'base64');

(async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'earnings-e2e-'));
  const photo = process.env.PHOTO || path.join(tmp, 'slip.jpg');
  if (!process.env.PHOTO) fs.writeFileSync(photo, TINY_JPEG);

  const browser = await chromium.launch();
  const errors = [];
  const watch = p => {
    p.on('pageerror', e => errors.push(`${p.url()}: ${e.message}`));
    p.on('console', m => m.type() === 'error' && !/Failed to load resource.*ERR_INTERNET_DISCONNECTED/.test(m.text()) && errors.push(`${p.url()}: ${m.text()}`));
  };

  // ---- first phone
  const ctx = await browser.newContext({ ...GALAXY, acceptDownloads: true });
  const p = await ctx.newPage(); watch(p);
  p.on('dialog', d => d.accept());
  await p.goto(SITE);
  await p.waitForSelector('[data-act="in"]');
  check((await p.textContent('#syncText')).includes('On this phone'), 'phone-only mode: status says "On this phone"');
  check(!(await p.evaluate(() => document.body.innerText.includes('Not paired'))), 'no pairing prompts');
  await p.evaluate(() => localStorage.setItem('re.hide_install_hint', 'true'));

  // installable from a sub-folder
  const man = await p.evaluate(async () => {
    const href = document.querySelector('link[rel=manifest]').href;
    const m = await (await fetch(href)).json();
    const abs = u => new URL(u, href).href;
    const icons = [...m.icons.map(i => i.src), ...m.shortcuts.flatMap(s => s.icons.map(i => i.src))].map(abs);
    return { start: abs(m.start_url), scope: abs(m.scope), shortcut: abs(m.shortcuts[1].url), codes: await Promise.all(icons.map(u => fetch(u).then(r => r.status))) };
  });
  check(man.start === SITE && man.scope === SITE, `manifest start and scope are the site folder (${man.start})`);
  check(man.codes.every(c => c === 200), `all ${man.codes.length} icons load from the sub-folder`);

  // offline: the service worker serves the app with no connection
  await p.waitForFunction(() => navigator.serviceWorker?.controller, null, { timeout: 15000 }).catch(() => p.reload());
  await p.waitForFunction(() => navigator.serviceWorker?.controller, null, { timeout: 15000 }).then(() => check(true, 'service worker installed'), () => check(false, 'service worker installed'));
  await ctx.setOffline(true);
  await p.reload(); await p.waitForSelector('[data-act="in"]', { timeout: 10000 }).then(() => check(true, 'opens with no connection'), () => check(false, 'opens with no connection'));
  await ctx.setOffline(false);

  // a shift with tips and a slip photo
  await p.tap('[data-act="in"]');
  await p.waitForSelector('[data-act="out"]');
  await p.tap('[data-act="out"]');
  await p.waitForSelector('#tipsDlg[open]');
  await p.fill('#tipsIn', '23.75');
  await p.click('#tipsDlg button[value="ok"]');
  const [chooser] = await Promise.all([p.waitForEvent('filechooser'), p.click('#slips [data-add]')]);
  await chooser.setFiles(photo);
  await p.waitForSelector('#slips img[src^="blob:"]', { timeout: 10000 }).then(() => check(true, 'slip photo attached'), () => check(false, 'slip photo attached'));
  check((await p.textContent('#notices')).includes("haven't backed up"), 'Today reminds to back up');

  // backup file
  await p.tap('nav button[data-tab="settings"]');
  check(await p.isVisible('#backupCard') && !(await p.isVisible('#code')), 'Settings shows backup, hides PC pairing');
  const [dl] = await Promise.all([p.waitForEvent('download'), p.click('#backupSave')]);
  const backupPath = path.join(tmp, dl.suggestedFilename());
  await dl.saveAs(backupPath);
  const b = JSON.parse(fs.readFileSync(backupPath, 'utf8'));
  check(b.kind === 'revenue-estimator-backup' && b.shifts.filter(s => !s.deleted).length === 1 && b.files.length === 1 && b.shifts[0].tips === 23.75,
    `backup has the shift, tips and photo (${dl.suggestedFilename()}, ${fs.statSync(backupPath).size} bytes)`);
  check((await p.textContent('#lastBackup')).startsWith('Last backup'), 'last backup time shown');
  await p.tap('nav button[data-tab="today"]');
  check(!(await p.textContent('#notices')).includes('backed up'), 'reminder clears after a backup');

  // all days to Excel
  await p.tap('nav button[data-tab="settings"]');
  const [csvDl] = await Promise.all([p.waitForEvent('download'), p.click('#exportDays')]);
  const csv = fs.readFileSync(await csvDl.path(), 'utf8');
  check(csv.startsWith('\ufeffDate,Hours') && csv.trim().split('\n').length === 2, `all-days CSV (${csvDl.suggestedFilename()})`);

  // shortcut into a tab works inside the folder
  await p.goto(SITE + '?tab=pay');
  check(await p.isVisible('#tab-pay'), 'shortcut ?tab=pay opens Paychecks');

  // ---- a new phone: restore the backup
  const ctx2 = await browser.newContext({ ...GALAXY });
  const q = await ctx2.newPage(); watch(q);
  q.on('dialog', d => d.accept());
  await q.goto(SITE);
  await q.waitForSelector('[data-act="in"]');
  await q.tap('nav button[data-tab="settings"]');
  const [ch2] = await Promise.all([q.waitForEvent('filechooser'), q.click('#restoreBtn')]);
  await ch2.setFiles(backupPath);
  await q.waitForFunction(() => /Restored/.test(document.querySelector('#backupStatus').textContent), null, { timeout: 10000 });
  check((await q.textContent('#backupStatus')).includes('1 new shift(s), 1 photo'), `restore: ${await q.textContent('#backupStatus')}`);
  await q.tap('nav button[data-tab="today"]');
  await q.waitForSelector('#slips img[src^="blob:"]', { timeout: 10000 }).then(() => check(true, 'restored photo shows'), () => check(false, 'restored photo shows'));
  // restoring the same file again adds nothing
  await q.tap('nav button[data-tab="settings"]');
  const [ch3] = await Promise.all([q.waitForEvent('filechooser'), q.click('#restoreBtn')]);
  await ch3.setFiles(backupPath);
  await q.waitForFunction(() => /Restored/.test(document.querySelector('#backupStatus').textContent));
  check((await q.textContent('#backupStatus')).includes('0 new shift(s), 0 photo'), 'restoring twice adds nothing');

  // a file that isn't a backup is refused
  const bad = path.join(tmp, 'notes.json'); fs.writeFileSync(bad, '{"hello":1}');
  const [ch4] = await Promise.all([q.waitForEvent('filechooser'), q.click('#restoreBtn')]);
  await ch4.setFiles(bad);
  await q.waitForFunction(() => /failed/.test(document.querySelector('#backupStatus').textContent));
  check(true, 'a non-backup file is refused');

  check(errors.length === 0, 'no page or console errors' + (errors.length ? ':\n  ' + errors.join('\n  ') : ''));
  await browser.close();
  console.log(failures.length ? `\n${failures.length} check(s) failed` : '\nall checks passed');
  process.exit(failures.length ? 1 : 0);
})().catch(e => { console.error(e); process.exit(1); });
