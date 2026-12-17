# Revenue Estimator

A personal pay tracker for an hourly, non-exempt restaurant job in Huntington Beach, California.
Clock in and out on your phone (Android, such as a Galaxy S26+, or iPhone) and see a live estimate of what you've earned today, this week,
this pay period, this month and this year, before and after taxes. When you get home, it syncs
to your Windows PC.

Everything stays on your own devices. There is no cloud and no account.

```
 Phone (installed web app)                Windows 11 PC
 ┌──────────────────────┐   home Wi-Fi    ┌──────────────────────────────┐
 │ Clock in / out       │ ── HTTPS ────▶  │ revenue-estimator.exe        │
 │ Live earnings        │ ◀─ sync ─────── │  • master copy (store.json)  │
 │ Works offline        │  pairing code   │  • desktop view (localhost)  │
 │ Rust engine (WASM)   │                 │  • CSV export for Excel      │
 └──────────────────────┘                 └──────────────────────────────┘
          both run the same Rust pay/tax engine: core/
```

## Two ways to run it

* **Phone only (no PC):** the app is published at **https://captn0fhooks.github.io/earnings/**
  (repository `CaptN0fHooks/earnings`). Open it in Chrome on the phone and tap **Install app**.
  Everything stays on the phone; back up from Settings › *Back up to Drive or email*. To publish
  a new version: `./build.sh pages /path/to/earnings/site`, then commit and push that repository.
* **Phone + Windows PC:** the PC app below adds sync over home Wi-Fi, a PC copy of every slip
  photo and paystub, and daily backups. Setup is further down.

The phone-only build is the same app with `<meta name="revest-mode" content="standalone">`. The
pay engine has no personal figures built in: year-to-date numbers come from your latest paystub
(Paychecks › *Use for year-to-date*).

## Why it's built this way

The PC app serves the phone app over your home Wi-Fi as an installable web app (PWA). That needs no
app store, no developer account and no Mac, and the same app runs on Android and iPhone. You install
it once, and from then on it opens like a normal app, works
offline at work, and syncs when you're home. All the pay and tax math is Rust. The phone runs it
as WebAssembly and the PC runs it natively, so both always give the same numbers.

## Accuracy

The withholding engine was checked against three real paystubs (pay dates 10/30, 11/13 and
11/27/2026). Every line matched to the cent: Federal W/H (S), Social Security, Medicare,
California W/H (S/0) and CA SDI. See `cargo test -p wage_core` (`paystub_*` tests).

## What it calculates

| Area | Rule |
|---|---|
| Daily overtime | 1.5× over 8 h in a workday, 2× over 12 h (Labor Code §510) |
| Weekly overtime | 1.5× for straight-time hours over 40 per workweek, never counting an hour twice |
| 7th consecutive day | 1.5× for the first 8 h, 2× after that |
| Meal breaks | Flags a missing or late first meal (must start by the end of hour 5), a missing second meal (by the end of hour 10), and breaks under 30 min. Gives a live warning before the hour-5 deadline. |
| Rest breaks | Shows how many paid 10-min breaks you were due |
| Premium pay | You can add the meal/rest premium hours you were paid (1 h of pay each) |
| Paid sick leave | 1 h per 30 h worked, added to the balance from your last stub |
| Tips | Declared cash tips are taxed through payroll and subtracted from the check, as on your stub. Card tips (entered at clock-out) are taxed and paid in the check. |
| Withholding | Federal Pub 15-T (Single), CA DE 44 Method B (S/0), SS 6.2% (wage base $184,500 in 2026, $192,300 in 2027), Medicare 1.45% (+0.9% over $200k), CA SDI 1.3% in 2026 / 1.4% in 2027 (no cap). Tables are picked by **pay date**, like payroll does. |
| Year to date | Counted by pay date, as on your stub and W-2: shifts worked in late December but paid in January count toward the next year. |
| Local | Huntington Beach and Orange County have no local income tax and no local minimum wage. The state minimum ($16.90 in 2026, $17.40 in 2027) is checked. |
| Federal 2025–2028 deductions | Shows the "qualified overtime" amount (half-time premium on hours over 40/week; California daily OT doesn't count). It's a filing-time deduction and doesn't change withholding. |

**Slip photos:** attach a photo of your checkout slip and clock-out slip to each shift, from the
Today screen after you clock out, or from any shift in the Shifts tab. Use the camera or your photo
library. Photos are shrunk to about 300 KB, kept on the phone so they work offline, and copied to
the PC on sync as `%APPDATA%\RevenueEstimator\photos\<date>_<checkout|clockout>_<id>.jpg`.
Removing a photo in the app leaves the PC's copy alone.

**Paystub review:** Paychecks tab › *Upload paystub*. PDFs from payroll are read automatically,
using pdf.js, which runs on the device. For a photo or any other file, you type in the values. The
Rust engine (`core/src/paystub.rs`) then checks:

* **Math:** each line = rate × hours, the lines add up to gross, and net = gross − taxes −
  deductions − cash tips already received
* **Withholding:** federal, California, Social Security, Medicare and SDI recomputed from the
  official tables, plus the Social Security yearly cap
* **California law:** every wage-statement item (Labor Code 226(a), 246(i)), payday within 7 days
  of period end (204), minimum wage, OT at 1.5× and DT at 2× (or a weighted-average rate when two
  rates were worked), sick leave accrual of 1 h per 30 h (246)
* **Year to date:** previous stub's YTD + this period = this YTD for every line
* **Your log:** hours compared with your logged shifts, and days with possible missed meal breaks
  but no premium on the stub

*Use for year-to-date* updates the app's YTD and sick-leave baseline from your latest stub.
Uploaded files are copied to the PC under `%APPDATA%\RevenueEstimator\paystubs\`. The review is
an automated checklist, not a lawyer or CPA.

**Estimate vs. actual:** at the top of the Paychecks tab. Each day you log clock in/out, tips and
your slips. On payday you upload the stub (*Upload payday stub*). The app adds up every logged day
in that pay period (Tue–Mon, paid the Friday after) and lines it up with the stub:

* **Totals:** your estimated take-home vs. the actual check, with what makes up the difference
  (gross, taxes, cash tips taken back out)
* **Segment by segment:** regular, OT and DT hours and pay, total hours, meal/rest premiums,
  cash and card tips, sick hours, each tax and net. Green is a match, yellow is small
  (rounding, under $2 or 1%), red is worth asking about.
* **Items accounted for:** each item in your log and whether it shows up on the stub
* **Auditor flags:** red and yellow flags a restaurant payroll auditor would raise. These cover
  unpaid hours or rounding (LC 1194/1197), missing daily OT/DT (510), the wrong OT rate, card tips
  not paid (351), a tip pool that includes a supervisor (351), missed meal premiums (226.7),
  split-shift and reporting-time pay (Wage Order 5), and deductions for shortages, walkouts,
  breakage, uniforms or meals (Wage Order 5 §§8–10, LC 221/224/2802). Tax differences that are
  explained by a gross difference are noted, not flagged.
* **Daily estimates:** every day that went into the estimate, with 🧾/⏱ marking the days you
  attached a checkout or clock-out slip

The current period's card shows the running estimate until you upload that period's stub.

**Export report:** in any comparison, tap *Export report*:

* **PDF report** is a printable summary for payroll or accounting, written in neutral language:
  * Header: employee, employer, pay period, pay date, base rate, tax status
  * Summary: estimated vs. paystub net pay, the difference, and how many items need review
  * **Items for payroll to review:** each one marked ACTION (likely underpayment) or VERIFY
    (please confirm), with the amount, the law cited and what's being asked
  * Line-by-line comparison and reconciliation of the net difference
  * Items accounted for
  * The daily time log: punch times, breaks, hours, regular/OT/DT, tips and which slips you kept
  * A sign-off box for the reviewer (reviewed by, date, resolution, adjustment amount)
  * How the estimate was calculated, plus your slip photos as an appendix (optional)
* **CSV** has the same numbers for Excel or Google Sheets.

On the phone, *Share or save…* opens the share sheet (Gmail, Messages, Drive, Save to Files, Print).
On the PC, *Download* saves to your Downloads folder. The PDF is generated on the device by the
Rust engine (`core/src/report.rs`, `core/src/pdf.rs`), so it works offline.

Not added to the estimate automatically: reporting-time pay, split-shift premium and missed rest breaks. The comparison flags likely cases. Add any of these
as premium hours on the shift.

Daily take-home is attributed marginally. Each day's taxes are how much that day added to the
current paycheck's withholding, so the daily numbers add up exactly to the paycheck estimate.

### Updating each January

Tax tables live in `core/src/tax.rs`. For 2027, the federal brackets (Rev. Proc. 2026-35), the
Social Security wage base ($192,300), SDI (1.4%) and minimum wage ($17.40) are the official
figures. California income-tax withholding for 2027 is an estimate: the 2026 DE 44 tables indexed
3.4%. The app shows a notice until it's confirmed. When your first 2027 paystub arrives, upload it:
the review recomputes California withholding, and any difference shows up there. Then enter
EDD's 2027 DE 44 Method B values in `tables_2027()` and rebuild. See `docs/payroll-audit.md`.

## Setup (once)

1. **On the PC:** run `revenue-estimator.exe`. The exe isn't code-signed, so SmartScreen may say
   "Windows protected your PC": click **More info › Run anyway** (only for the copy you built or
   downloaded from this repo's Actions/Releases). When Windows Firewall asks, allow it on
   **Private networks** only. It opens the desktop view in your browser.
   *Optional:* to start it with Windows, press Win+R, type `shell:startup`, and put a shortcut to
   the exe in that folder.
2. Open **http://localhost:8080/setup** and follow the three steps:
   1. Scan QR 1 with the phone's camera. It opens a short setup page with the steps for your
      phone and browser. Tap **Download the certificate**, then install it:
      * **Android (Galaxy):** *Settings › Security and privacy › More security settings › Install
        from device storage › CA certificate › Install anyway*, then pick
        `RevenueEstimatorHome.crt` from Downloads. (Or search Settings for *CA certificate*.)
        Android needs a screen lock for this, and may then show "Network may be monitored": that
        only means a certificate you added is installed.
      * **iPhone:** *Settings › Profile Downloaded › Install*, then turn it on under *Settings ›
        General › About › Certificate Trust Settings*. In Chrome, save the file to Files first.

      Check that the certificate's SHA-256 fingerprint matches the one on the PC's setup page
      (Android: *View security certificates › User*; iPhone: *More Details*).
   2. Back on the phone's setup page, tap **Check the connection**. A green tick means the phone
      trusts the PC. Then tap **Open the app** and install it:
      * **Android, Chrome:** tap **Install app** on the Today screen (or *⋮ › Add to home screen ›
        Install*). **Samsung Internet:** the install icon in the address bar, or *☰ › Add page to
        › Home screen*.
      * **iPhone:** *Share › Add to Home Screen*.
   3. Open the **Earnings** icon, go to Settings, and enter the pairing code.

   **Android and `.local` names:** many Android phones can't look up `revenue-estimator.local`.
   The setup page tries it, and if it fails it uses the PC's IP address instead. The app's data
   is tied to the address it was installed from, so give the PC a fixed address: in your Wi-Fi
   router's settings, add a *DHCP reservation* for the PC. (If the address ever changes, install
   the app again from the new address and sync: the PC has the full copy.)
3. Add the shifts you've worked since your last paystub (Shifts tab), so the current pay period
   is complete.

Day to day: open the app, tap **Clock in** (on Android, the phone buzzes to confirm).
On Android, long-press the app icon for shortcuts to Today, Shifts and Paychecks, and the back
gesture returns to Today before it closes the app. Tap **Start meal break** / **End meal break**. Tap
**Clock out** and enter any cash tips. When you're home with the PC app running, opening the app
syncs it.

After each new paystub, update the year-to-date numbers in Settings so year totals and the
Social Security cap stay right.

## Data and privacy

* PC: `%APPDATA%\RevenueEstimator\store.json` (shifts and settings), plus a certificate authority
  key that exists only on your PC.
* Phone: the app's local storage (the installed app asks the browser to keep it permanently).
* The phone can only sync with the pairing code. On the PC's plain-HTTP port, other devices can
  only reach the setup page and the certificate.
* Backups: once a day, a dated copy of the store goes to `%APPDATA%\RevenueEstimator\backups\` (the
  last 30 days are kept). To restore, close the app and copy a backup over `store.json`.

## Security model

* **Local certificate authority, limited by name constraints.** The CA the phone trusts can only
  vouch for `localhost`, `*.local` and private-network addresses (10/8, 172.16/12, 192.168/16,
  127/8, 100.64/10, 169.254/16). Even if its key leaked, it couldn't impersonate a real website.
  Its key never leaves the PC. The setup pages show its SHA-256 fingerprint so you can check it.
* **Pairing code.** Sync needs the code, compared in constant time. After 10 wrong tries from one
  address, that address is locked out for 10 minutes.
* **Browser protections.** Requests that change data must come from the app's own origin (blocks
  cross-site request forgery), the Host header must be the PC's own name or address (blocks DNS
  rebinding), and a strict Content-Security-Policy, `nosniff`, `frame-ancestors 'none'` and
  no-referrer headers are sent on every response. The PDF viewer runs with script evaluation off.
* **Data integrity.** Saves are atomic (write to a temp file, flush to disk, then rename), so a
  crash or power loss can't leave a half-written store. Upload and sync sizes are capped.
* **No cloud.** Nothing is sent anywhere except between your phone and your PC on your own
  network. There are no accounts, analytics or third-party requests.

Known limits: the exe isn't code-signed; sync is last-write-wins by timestamp, so keep the phone's
and PC's clocks on automatic time; the 2027 California withholding schedule is an estimate until
EDD publishes it (the app says so on screen).

## Build

```powershell
# Windows 11, with Rust from https://rustup.rs
./build.ps1        # → dist\revenue-estimator.exe
```
```bash
./build.sh windows # cross-compile from Linux (needs mingw-w64)
```
GitHub Actions runs on every push: format and lint checks (`cargo fmt`, `clippy -D warnings`),
all unit tests, a dependency vulnerability scan (`cargo audit`), an end-to-end browser test
(`tests/e2e/smoke.js` for iPhone and the PC, `tests/e2e/android.js` for a Galaxy-sized
Android screen in Chrome and Samsung Internet, `tests/e2e/standalone.js` for the phone-only
build with backup and restore; Playwright, synthetic data only), and the Windows build (Actions tab ›
artifacts). Pushing a tag like `v1.0.0` publishes a Release with the zip.

```bash
cargo test --workspace                              # unit tests (pay rules, tax, report, hub security)
HUB_IP=<lan ip> node tests/e2e/smoke.js             # with the hub running
HUB_IP=<lan ip> node tests/e2e/android.js
```

Third-party: pdf.js 3.11 (Apache-2.0, `web/vendor/pdfjs/LICENSE`).

Layout: `core/` pay and tax engine and tests · `wasm/` WebAssembly bridge · `desktop/` PC
hub (axum + rustls) · `web/` the app UI.

*This is an estimator, not legal or tax advice. Your paystub is the official record.*
