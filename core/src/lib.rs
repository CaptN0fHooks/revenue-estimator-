//! wage_core: the shared pay-estimation engine.
//!
//! The same code is compiled to WebAssembly for the iPhone app and natively
//! for the Windows desktop app, so both always produce the same numbers.
//!
//! What it models (California non-exempt hourly employee):
//! * Daily overtime: 1.5x over 8 h/day, 2x over 12 h/day (Labor Code 510)
//! * Weekly overtime: 1.5x over 40 straight-time hours/workweek, no pyramiding
//! * 7th consecutive workday in a workweek: 1.5x first 8 h, 2x beyond 8
//! * Meal period checks (Labor Code 512) and rest-break entitlement.
//!   Missed or late breaks are flagged; you can record premium hours that were paid.
//! * Paid sick leave accrual: 1 h per 30 h worked (Labor Code 246)
//! * Declared cash tips: taxed through payroll and subtracted from the check
//! * Per-paycheck withholding: federal, CA PIT, SS, Medicare, CA SDI (see `tax`)
//! * Informational: federal 2025-2028 "no tax on tips / overtime" deduction amounts

pub mod paystub;
pub mod pdf;
mod pdf_widths;
pub mod report;
pub mod tax;

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tax::{round2, tables_for_year, withhold, Withholding, WithholdingInputs};

// ---------------------------------------------------------------- inputs

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Break {
    pub start: NaiveDateTime,
    #[serde(default)]
    pub end: Option<NaiveDateTime>,
}

/// A photo attached to a shift (e.g. the checkout slip or clock-out slip).
/// Only this record is synced with the shift; the image itself is stored on
/// the phone and uploaded to the PC separately.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Photo {
    pub id: String,
    /// "checkout" (checkout slip) or "clockout" (clock-out slip)
    pub kind: String,
    #[serde(default)]
    pub added_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Shift {
    pub id: String,
    pub clock_in: NaiveDateTime,
    #[serde(default)]
    pub clock_out: Option<NaiveDateTime>,
    /// Unpaid meal breaks (clocked out).
    #[serde(default)]
    pub breaks: Vec<Break>,
    /// Cash tips you declare to payroll for this shift.
    #[serde(default)]
    pub tips: f64,
    /// Credit-card (charged) tips paid to you through payroll for this shift.
    /// Taxed like wages and, unlike cash tips, included in the check.
    #[serde(default)]
    pub card_tips: f64,
    /// Meal/rest premium hours paid for this shift (1 h of pay each).
    #[serde(default)]
    pub premium_hours: f64,
    #[serde(default)]
    pub note: String,
    /// Photos of the day's slips.
    #[serde(default)]
    pub photos: Vec<Photo>,
    /// Milliseconds since epoch, used by sync (last write wins).
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub deleted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Baseline {
    /// Last day covered by the paystub these numbers come from.
    /// Shifts on or before this date are not added on top of it.
    pub as_of: NaiveDate,
    pub ytd_gross: f64,
    pub ytd_federal: f64,
    pub ytd_social_security: f64,
    pub ytd_medicare: f64,
    pub ytd_california: f64,
    pub ytd_ca_sdi: f64,
    pub ytd_tips: f64,
    pub ytd_net: f64,
    pub sick_hours_available: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub base_rate: f64,
    /// Any first day of a pay period. Workweeks start on the same weekday.
    pub period_anchor: NaiveDate,
    pub period_days: i64,
    /// Payday = period end + this many days.
    pub pay_date_offset_days: i64,
    pub ca_allowances: u32,
    pub fed_extra_per_period: f64,
    pub ca_extra_per_period: f64,
    pub baseline: Option<Baseline>,
}

impl Default for Settings {
    /// Rate and pay schedule from your paystubs. Year-to-date figures are not built in (the
    /// app is published as a public web page): they come from your latest paystub
    /// (Paychecks › Use for year-to-date) or Settings.
    fn default() -> Self {
        Settings {
            base_rate: 22.0,
            period_anchor: NaiveDate::from_ymd_opt(2026, 11, 10).unwrap(),
            period_days: 14,
            pay_date_offset_days: 4,
            ca_allowances: 0,
            fed_extra_per_period: 0.0,
            ca_extra_per_period: 0.0,
            baseline: None,
        }
    }
}

// ---------------------------------------------------------------- outputs

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Money {
    pub hours: f64,
    pub regular_hours: f64,
    pub overtime_hours: f64,
    pub double_time_hours: f64,
    pub wages: f64,
    pub premiums: f64,
    pub tips: f64,
    /// Credit-card tips paid through payroll.
    pub card_tips: f64,
    /// Taxable gross (wages, premiums and tips), as on the paystub.
    pub gross: f64,
    pub withholding: Withholding,
    pub taxes: f64,
    /// The direct deposit amount: gross minus taxes minus tips you already took home.
    pub net_check: f64,
    /// net_check + cash tips, i.e. everything you actually keep.
    pub take_home: f64,
    pub sick_hours_accrued: f64,
    /// Federal 2025-2028 deduction amounts, applied when you file, not to withholding.
    pub fed_qualified_ot_premium: f64,
}

impl Money {
    fn add(&mut self, o: &Money) {
        self.hours += o.hours;
        self.regular_hours += o.regular_hours;
        self.overtime_hours += o.overtime_hours;
        self.double_time_hours += o.double_time_hours;
        self.wages += o.wages;
        self.premiums += o.premiums;
        self.tips += o.tips;
        self.card_tips += o.card_tips;
        self.gross += o.gross;
        self.withholding = self.withholding.add(&o.withholding);
        self.taxes += o.taxes;
        self.net_check += o.net_check;
        self.take_home += o.take_home;
        self.sick_hours_accrued += o.sick_hours_accrued;
        self.fed_qualified_ot_premium += o.fed_qualified_ot_premium;
    }
    fn tidy(mut self) -> Self {
        for v in [&mut self.hours, &mut self.regular_hours, &mut self.overtime_hours, &mut self.double_time_hours, &mut self.sick_hours_accrued] {
            *v = (*v * 100.0).round() / 100.0;
        }
        for v in [
            &mut self.wages,
            &mut self.premiums,
            &mut self.tips,
            &mut self.card_tips,
            &mut self.gross,
            &mut self.taxes,
            &mut self.net_check,
            &mut self.take_home,
            &mut self.fed_qualified_ot_premium,
        ] {
            *v = round2(*v);
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DayResult {
    pub date: NaiveDate,
    pub in_progress: bool,
    pub seventh_day: bool,
    pub money: Money,
    pub rest_breaks_owed: u32,
    pub flags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeriodResult {
    pub start: NaiveDate,
    pub end: NaiveDate,
    pub pay_date: NaiveDate,
    pub money: Money,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Summary {
    pub label: String,
    pub start: NaiveDate,
    pub end: NaiveDate,
    pub money: Money,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub now: NaiveDateTime,
    pub clocked_in: bool,
    pub on_break: bool,
    pub today: Summary,
    pub week: Summary,
    pub period: Summary,
    pub period_pay_date: NaiveDate,
    pub month: Summary,
    pub year: Summary,
    /// Year to date: paystub baseline plus logged shifts after it.
    pub ytd_gross: f64,
    pub ytd_net_check: f64,
    pub ytd_tips: f64,
    pub ytd_withholding: Withholding,
    pub sick_hours_available: f64,
    pub days: Vec<DayResult>,
    pub periods: Vec<PeriodResult>,
    pub notices: Vec<String>,
}

// ---------------------------------------------------------------- engine

fn hours_between(a: NaiveDateTime, b: NaiveDateTime) -> f64 {
    ((b - a).num_seconds().max(0)) as f64 / 3600.0
}

/// Worked intervals of one shift (clock-in to clock-out minus meal breaks).
pub(crate) fn work_intervals(s: &Shift, now: NaiveDateTime) -> Vec<(NaiveDateTime, NaiveDateTime)> {
    let end = s.clock_out.unwrap_or(now).max(s.clock_in);
    let mut breaks: Vec<(NaiveDateTime, NaiveDateTime)> =
        s.breaks.iter().map(|b| (b.start.max(s.clock_in), b.end.unwrap_or(now).min(end))).filter(|(a, b)| b > a).collect();
    breaks.sort();
    let mut out = Vec::new();
    let mut cur = s.clock_in;
    for (bs, be) in breaks {
        if bs > cur {
            out.push((cur, bs));
        }
        cur = cur.max(be);
    }
    if end > cur {
        out.push((cur, end));
    }
    out
}

struct Calendar {
    anchor: NaiveDate,
    period_days: i64,
}

impl Calendar {
    fn period_start(&self, d: NaiveDate) -> NaiveDate {
        let off = (d - self.anchor).num_days().rem_euclid(self.period_days);
        d - Duration::days(off)
    }
    fn week_start(&self, d: NaiveDate) -> NaiveDate {
        let off = (d - self.anchor).num_days().rem_euclid(7);
        d - Duration::days(off)
    }
}

/// Meal-period and rest-break checks for one workday.
fn break_flags(intervals: &[(NaiveDateTime, NaiveDateTime)], total: f64) -> (u32, Vec<String>) {
    let mut flags = Vec::new();
    let rest = if total < 3.5 { 0 } else { ((total - 2.0) / 4.0).ceil() as u32 };

    // Meals = gaps between worked intervals. For each gap: worked hours before it, and its length.
    let mut meals: Vec<(f64, f64)> = Vec::new();
    let mut worked = 0.0;
    for w in intervals.windows(2) {
        worked += hours_between(w[0].0, w[0].1);
        meals.push((worked, hours_between(w[0].1, w[1].0)));
    }
    let real_meals: Vec<(f64, f64)> = meals.iter().copied().filter(|m| m.1 >= 0.5 - 1e-9).collect();
    let short = meals.iter().filter(|m| m.1 < 0.5 - 1e-9).count();

    if total > 5.0 {
        match real_meals.first() {
            None if total <= 6.0 => flags.push("No 30-min meal break. Allowed only if you and your employer agreed to waive it (shift of 6 h or less).".into()),
            None => flags.push("No 30-min meal break on a shift over 6 h. A missed meal is owed 1 hour of premium pay.".into()),
            Some((before, _)) if *before > 5.0 + 1e-9 => flags
                .push(format!("First meal break started after {:.2} h of work (must start by the end of the 5th hour). Possible 1-hour meal premium.", before)),
            _ => {}
        }
    }
    if total > 10.0 {
        let second_ok = real_meals.get(1).map(|m| m.0 <= 10.0 + 1e-9).unwrap_or(false);
        if !second_ok {
            if total <= 12.0 && !real_meals.is_empty() {
                flags.push("No second meal break before hour 10. Allowed only if waived (shift of 12 h or less, first meal taken).".into());
            } else {
                flags.push("Missing second 30-min meal break (required before the end of the 10th hour). Possible 1-hour meal premium.".into());
            }
        }
    }
    if short > 0 {
        flags.push(format!("{short} break(s) under 30 minutes. A meal period must be at least 30 uninterrupted minutes."));
    }
    (rest, flags)
}

/// Run the whole estimate. `shifts` may include deleted tombstones (ignored).
pub fn compute(settings: &Settings, shifts: &[Shift], now: NaiveDateTime) -> Report {
    let cal = Calendar { anchor: settings.period_anchor, period_days: settings.period_days };
    let rate = settings.base_rate;
    let mut notices = Vec::new();

    // ---- group work intervals by workday (the date you clocked in)
    // per workday: (worked intervals, cash tips, premium hours, still clocked in)
    type DayAcc = (Vec<(NaiveDateTime, NaiveDateTime)>, f64, f64, bool);
    let mut by_day: BTreeMap<NaiveDate, DayAcc> = BTreeMap::new();
    let mut card_by_day: BTreeMap<NaiveDate, f64> = BTreeMap::new();
    let mut clocked_in = false;
    let mut on_break = false;
    for s in shifts.iter().filter(|s| !s.deleted) {
        let e = by_day.entry(s.clock_in.date()).or_default();
        e.0.extend(work_intervals(s, now));
        e.1 += s.tips;
        *card_by_day.entry(s.clock_in.date()).or_default() += s.card_tips;
        e.2 += s.premium_hours;
        if s.clock_out.is_none() {
            e.3 = true;
            clocked_in = true;
            if s.breaks.iter().any(|b| b.end.is_none()) {
                on_break = true;
            }
        }
    }

    // ---- per-workweek overtime classification
    struct DayWork {
        hours: f64,
        reg: f64,
        ot: f64,
        dt: f64,
        tips: f64,
        card: f64,
        prem_h: f64,
        in_progress: bool,
        seventh: bool,
        rest: u32,
        flags: Vec<String>,
        flsa_ot_premium: f64,
    }
    let mut days: BTreeMap<NaiveDate, DayWork> = BTreeMap::new();
    let mut weeks: BTreeMap<NaiveDate, Vec<NaiveDate>> = BTreeMap::new();
    for (d, (iv, _, _, _)) in by_day.iter_mut() {
        iv.sort();
        weeks.entry(cal.week_start(*d)).or_default().push(*d);
    }
    for (wk, dates) in &weeks {
        let worked_all_7 =
            (0..7).all(|i| by_day.get(&(*wk + Duration::days(i))).map(|x| x.0.iter().map(|(a, b)| hours_between(*a, *b)).sum::<f64>() > 0.0).unwrap_or(false));
        let mut week_regular: f64 = 0.0;
        let mut week_total: f64 = 0.0;
        for d in dates {
            let (iv, tips, prem, inprog) = &by_day[d];
            let h: f64 = iv.iter().map(|(a, b)| hours_between(*a, *b)).sum();
            let seventh = worked_all_7 && (*d - *wk).num_days() == 6;
            let (mut reg, mut ot, dt) =
                if seventh { (0.0, h.min(8.0), (h - 8.0).max(0.0)) } else { (h.min(8.0), (h - 8.0).clamp(0.0, 4.0), (h - 12.0).max(0.0)) };
            // weekly: straight-time hours past 40 become overtime
            let room = (40.0 - week_regular).max(0.0);
            if reg > room {
                ot += reg - room;
                reg = room;
            }
            week_regular += reg;
            // FLSA (federal) OT = hours over 40 in the workweek, the only kind the
            // federal "no tax on overtime" deduction counts. Premium = 0.5x rate.
            let flsa_before = (week_total - 40.0_f64).max(0.0);
            week_total += h;
            let flsa_after = (week_total - 40.0_f64).max(0.0);
            let (rest, flags) = break_flags(iv, h);
            days.insert(
                *d,
                DayWork {
                    hours: h,
                    reg,
                    ot,
                    dt,
                    tips: *tips,
                    card: card_by_day.get(d).copied().unwrap_or(0.0),
                    prem_h: *prem,
                    in_progress: *inprog,
                    seventh,
                    rest,
                    flags,
                    flsa_ot_premium: (flsa_after - flsa_before) * 0.5 * rate,
                },
            );
        }
    }

    // ---- per-paycheck withholding, attributed to days marginally
    let mut periods: BTreeMap<NaiveDate, Vec<NaiveDate>> = BTreeMap::new();
    for d in days.keys() {
        periods.entry(cal.period_start(*d)).or_default().push(*d);
    }
    let baseline = settings.baseline.clone();
    let after_baseline = |d: NaiveDate| baseline.as_ref().map(|b| d > b.as_of).unwrap_or(true);

    let mut day_results: BTreeMap<NaiveDate, DayResult> = BTreeMap::new();
    let mut period_results = Vec::new();
    // YTD SS/Medicare wages by pay-date year, seeded from the paystub baseline
    // The baseline comes from a paystub whose period ended on `as_of`; its YTD
    // belongs to that stub's pay-date year (W-2 wages are counted when paid).
    let baseline_pay_year = baseline.as_ref().map(|b| (b.as_of + Duration::days(settings.pay_date_offset_days)).year());
    let mut ytd_wages: BTreeMap<i32, f64> = BTreeMap::new();
    if let (Some(b), Some(y)) = (&baseline, baseline_pay_year) {
        ytd_wages.insert(y, b.ytd_gross);
    }
    // pay date of each day's paycheck, for year-to-date by pay date
    let mut paid_on: BTreeMap<NaiveDate, NaiveDate> = BTreeMap::new();
    let mut warned_years = std::collections::BTreeSet::new();

    for (pstart, dates) in &periods {
        let pend = *pstart + Duration::days(settings.period_days - 1);
        let pay_date = pend + Duration::days(settings.pay_date_offset_days);
        let tables = tables_for_year(pay_date.year());
        if !tables.verified && warned_years.insert(pay_date.year()) {
            notices.push(format!("Paychecks dated {}. {}", pay_date.year(), tables.provisional_note));
        }
        if rate < tables.ca_min_wage {
            notices.push(format!("Base rate ${rate:.2} is below the California minimum wage (${:.2}) for {}.", tables.ca_min_wage, tables.year));
        }
        let counts = dates.iter().all(|d| after_baseline(*d));
        let ytd_before = if counts { *ytd_wages.get(&pay_date.year()).unwrap_or(&0.0) } else { 0.0 };
        let mut cum_gross = 0.0;
        let mut cum_wh = Withholding::default();
        let mut pm = Money::default();
        for d in dates {
            let w = &days[d];
            let wages = w.reg * rate + w.ot * rate * 1.5 + w.dt * rate * 2.0;
            let premiums = w.prem_h * rate;
            let gross = wages + premiums + w.tips + w.card;
            cum_gross += gross;
            let wh = withhold(
                &tables,
                &WithholdingInputs {
                    gross: round2(cum_gross),
                    periods_per_year: 365.0_f64.div_euclid(settings.period_days as f64).max(1.0),
                    ytd_ss_wages: ytd_before,
                    ytd_medicare_wages: ytd_before,
                    ca_allowances: settings.ca_allowances,
                    fed_extra_per_period: settings.fed_extra_per_period,
                    ca_extra_per_period: settings.ca_extra_per_period,
                },
            );
            let day_wh = wh.sub(&cum_wh);
            cum_wh = wh;
            let taxes = day_wh.total();
            let m = Money {
                hours: w.hours,
                regular_hours: w.reg,
                overtime_hours: w.ot,
                double_time_hours: w.dt,
                wages,
                premiums,
                tips: w.tips,
                card_tips: w.card,
                gross,
                withholding: day_wh,
                taxes,
                net_check: gross - taxes - w.tips,
                take_home: gross - taxes,
                sick_hours_accrued: w.hours / 30.0,
                fed_qualified_ot_premium: w.flsa_ot_premium,
            }
            .tidy();
            pm.add(&m);
            paid_on.insert(*d, pay_date);
            day_results.insert(
                *d,
                DayResult { date: *d, in_progress: w.in_progress, seventh_day: w.seventh, money: m, rest_breaks_owed: w.rest, flags: w.flags.clone() },
            );
        }
        if counts {
            *ytd_wages.entry(pay_date.year()).or_insert(0.0) += cum_gross;
        }
        period_results.push(PeriodResult { start: *pstart, end: pend, pay_date, money: pm.tidy() });
    }

    // ---- summaries
    let today = now.date();
    let sum = |label: &str, a: NaiveDate, b: NaiveDate| {
        let mut m = Money::default();
        for (_, r) in day_results.range(a..=b) {
            m.add(&r.money);
        }
        Summary { label: label.into(), start: a, end: b, money: m.tidy() }
    };
    let wk = cal.week_start(today);
    let ps = cal.period_start(today);
    let pe = ps + Duration::days(settings.period_days - 1);
    let ms = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap();
    let me = if today.month() == 12 {
        NaiveDate::from_ymd_opt(today.year() + 1, 1, 1).unwrap()
    } else {
        NaiveDate::from_ymd_opt(today.year(), today.month() + 1, 1).unwrap()
    } - Duration::days(1);
    let ys = NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap();
    let ye = NaiveDate::from_ymd_opt(today.year(), 12, 31).unwrap();

    // YTD, the way the paystub and W-2 count it: by PAY date. Paystub baseline
    // (if its paycheck is dated this year) + logged days whose paycheck is dated
    // this year and that aren't already in the baseline. Days worked in late
    // December but paid in January belong to next year.
    let (mut ytd_gross, mut ytd_net, mut ytd_tips, mut ytd_wh, mut sick) = (0.0, 0.0, 0.0, Withholding::default(), 0.0);
    if let Some(b) = &baseline {
        if baseline_pay_year == Some(today.year()) {
            ytd_gross = b.ytd_gross;
            ytd_net = b.ytd_net;
            ytd_tips = b.ytd_tips;
            ytd_wh = Withholding {
                federal: b.ytd_federal,
                social_security: b.ytd_social_security,
                medicare: b.ytd_medicare,
                california: b.ytd_california,
                ca_sdi: b.ytd_ca_sdi,
            };
        }
        sick = b.sick_hours_available;
    }
    for (d, r) in &day_results {
        let paid_this_year = paid_on.get(d).map(|p| p.year() == today.year()).unwrap_or(false);
        if paid_this_year && after_baseline(*d) {
            ytd_gross += r.money.gross;
            ytd_net += r.money.net_check;
            ytd_tips += r.money.tips;
            ytd_wh = ytd_wh.add(&r.money.withholding);
        }
    }
    for (d, r) in &day_results {
        if after_baseline(*d) {
            sick += r.money.sick_hours_accrued;
        }
    }

    Report {
        now,
        clocked_in,
        on_break,
        today: sum("Today", today, today),
        week: sum("This workweek", wk, wk + Duration::days(6)),
        period: sum("This pay period", ps, pe),
        period_pay_date: pe + Duration::days(settings.pay_date_offset_days),
        month: sum("This month", ms, me),
        year: sum("This year (logged shifts)", ys, ye),
        ytd_gross: round2(ytd_gross),
        ytd_net_check: round2(ytd_net),
        ytd_tips: round2(ytd_tips),
        ytd_withholding: ytd_wh,
        sick_hours_available: (sick * 100.0).round() / 100.0,
        days: day_results.into_values().rev().collect(),
        periods: period_results.into_iter().rev().collect(),
        notices,
    }
}

/// Merge two shift lists for sync: union by id, newest `updated_at` wins.
pub fn merge(a: &[Shift], b: &[Shift]) -> Vec<Shift> {
    let mut m: BTreeMap<String, Shift> = BTreeMap::new();
    for s in a.iter().chain(b.iter()) {
        match m.get(&s.id) {
            Some(cur) if cur.updated_at >= s.updated_at => {}
            _ => {
                m.insert(s.id.clone(), s.clone());
            }
        }
    }
    let mut v: Vec<Shift> = m.into_values().collect();
    v.sort_by_key(|s| s.clock_in);
    v
}

/// Read a paystub from its text rows (JSON array of strings).
pub fn parse_paystub_json(lines: &str) -> Result<String, String> {
    let l: Vec<String> = serde_json::from_str(lines).map_err(|e| format!("lines: {e}"))?;
    serde_json::to_string(&paystub::parse_lines(&l)).map_err(|e| e.to_string())
}

/// Review a paystub against the law, the tax tables, your other stubs and your shifts.
pub fn review_paystub_json(stub: &str, settings: &str, shifts: &str, records: &str) -> Result<String, String> {
    let p: paystub::Paystub = serde_json::from_str(stub).map_err(|e| format!("stub: {e}"))?;
    let s: Settings = serde_json::from_str(settings).map_err(|e| format!("settings: {e}"))?;
    let sh: Vec<Shift> = serde_json::from_str(shifts).map_err(|e| format!("shifts: {e}"))?;
    let r: Vec<paystub::PaystubRecord> = serde_json::from_str(records).map_err(|e| format!("records: {e}"))?;
    serde_json::to_string(&paystub::review(&p, &s, &sh, &r)).map_err(|e| e.to_string())
}

/// Estimate (your logged days) vs actual (the stub), segment by segment.
pub fn compare_paystub_json(stub: &str, settings: &str, shifts: &str) -> Result<String, String> {
    let p: paystub::Paystub = serde_json::from_str(stub).map_err(|e| format!("stub: {e}"))?;
    let s: Settings = serde_json::from_str(settings).map_err(|e| format!("settings: {e}"))?;
    let sh: Vec<Shift> = serde_json::from_str(shifts).map_err(|e| format!("shifts: {e}"))?;
    serde_json::to_string(&paystub::compare(&p, &s, &sh)).map_err(|e| e.to_string())
}

/// Photo list for the report: one entry per image, in the order their bytes
/// are concatenated in `blob`.
#[derive(Deserialize)]
struct PhotoMeta {
    date: NaiveDate,
    kind: String,
    len: usize,
}

fn report_inputs(stub: &str, settings: &str, shifts: &str, prepared: &str) -> Result<(paystub::Paystub, Settings, Vec<Shift>, NaiveDateTime), String> {
    let p: paystub::Paystub = serde_json::from_str(stub).map_err(|e| format!("stub: {e}"))?;
    let s: Settings = serde_json::from_str(settings).map_err(|e| format!("settings: {e}"))?;
    let sh: Vec<Shift> = serde_json::from_str(shifts).map_err(|e| format!("shifts: {e}"))?;
    let at: NaiveDateTime = prepared.parse().map_err(|e| format!("prepared: {e}"))?;
    Ok((p, s, sh, at))
}

/// The estimate-vs-paystub report as a PDF, with optional slip photos appended.
pub fn report_pdf_json(stub: &str, settings: &str, shifts: &str, prepared: &str, photos: &str, blob: &[u8]) -> Result<Vec<u8>, String> {
    let (p, s, sh, at) = report_inputs(stub, settings, shifts, prepared)?;
    let meta: Vec<PhotoMeta> = if photos.trim().is_empty() { vec![] } else { serde_json::from_str(photos).map_err(|e| format!("photos: {e}"))? };
    let mut off = 0usize;
    let mut list = Vec::new();
    for m in meta {
        let end = off.checked_add(m.len).filter(|&e| e <= blob.len()).ok_or("photos: lengths don't match the data")?;
        list.push(report::PhotoIn { date: m.date, kind: m.kind, data: blob[off..end].to_vec() });
        off = end;
    }
    Ok(report::report_pdf(&p, &s, &sh, at, &list))
}

/// The same report as CSV.
pub fn report_csv_json(stub: &str, settings: &str, shifts: &str, prepared: &str) -> Result<String, String> {
    let (p, s, sh, at) = report_inputs(stub, settings, shifts, prepared)?;
    Ok(report::report_csv(&p, &s, &sh, at))
}

/// Suggested file name, e.g. "Paycheck-review_2026-11-10_to_2026-11-23.pdf".
pub fn report_file_name_json(stub: &str, ext: &str) -> Result<String, String> {
    let p: paystub::Paystub = serde_json::from_str(stub).map_err(|e| format!("stub: {e}"))?;
    Ok(report::file_name(&p, ext))
}

/// Every logged day as CSV (the phone's "Export all days").
pub fn days_csv_json(settings: &str, shifts: &str, now: &str) -> Result<String, String> {
    let s: Settings = serde_json::from_str(settings).map_err(|e| format!("settings: {e}"))?;
    let sh: Vec<Shift> = serde_json::from_str(shifts).map_err(|e| format!("shifts: {e}"))?;
    let n: NaiveDateTime = now.parse().map_err(|e| format!("now: {e}"))?;
    Ok(report::days_csv(&compute(&s, &sh, n)))
}

/// JSON entry point used by the WebAssembly build.
pub fn compute_json(settings: &str, shifts: &str, now: &str) -> Result<String, String> {
    let s: Settings = serde_json::from_str(settings).map_err(|e| format!("settings: {e}"))?;
    let sh: Vec<Shift> = serde_json::from_str(shifts).map_err(|e| format!("shifts: {e}"))?;
    let n: NaiveDateTime = now.parse().map_err(|e| format!("now: {e}"))?;
    serde_json::to_string(&compute(&s, &sh, n)).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use tax::tables_2026;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }
    fn shift(id: &str, a: &str, b: &str, meal: Option<(&str, &str)>) -> Shift {
        Shift {
            id: id.into(),
            clock_in: dt(a),
            clock_out: Some(dt(b)),
            breaks: meal.map(|(x, y)| vec![Break { start: dt(x), end: Some(dt(y)) }]).unwrap_or_default(),
            tips: 0.0,
            card_tips: 0.0,
            premium_hours: 0.0,
            note: String::new(),
            photos: vec![],
            updated_at: 1,
            deleted: false,
        }
    }
    fn wh(gross: f64, ytd: f64) -> Withholding {
        withhold(
            &tables_2026(),
            &WithholdingInputs {
                gross,
                periods_per_year: 26.0,
                ytd_ss_wages: ytd,
                ytd_medicare_wages: ytd,
                ca_allowances: 0,
                fed_extra_per_period: 0.0,
                ca_extra_per_period: 0.0,
            },
        )
    }

    // Real paystubs: Polly's Inc, Huntington Beach, Single / CA S-0, biweekly.
    #[test]
    fn paystub_2026_11_27() {
        let w = wh(2174.48, 8700.16);
        assert_eq!(w, Withholding { federal: 177.09, social_security: 134.82, medicare: 31.53, california: 67.05, ca_sdi: 28.27 });
        assert_eq!(round2(2174.48 - w.total()), 1735.72); // net pay on stub
    }
    #[test]
    fn paystub_2026_11_13() {
        let w = wh(934.23, 7765.93);
        assert_eq!(w, Withholding { federal: 31.50, social_security: 57.92, medicare: 13.55, california: 11.04, ca_sdi: 12.14 });
        assert_eq!(round2(934.23 - w.total()), 808.08);
    }
    #[test]
    fn paystub_2026_10_30() {
        let w = wh(386.10, 7379.83);
        assert_eq!(w, Withholding { federal: 0.0, social_security: 23.94, medicare: 5.60, california: 0.0, ca_sdi: 5.02 });
        assert_eq!(round2(386.10 - w.total()), 351.54);
    }

    #[test]
    fn ss_wage_base_cap() {
        let w = wh(2000.0, 184_000.0);
        assert_eq!(w.social_security, round2(500.0 * 0.062));
    }

    #[test]
    fn daily_overtime_and_double_time() {
        // 13.5 h on the clock with a 30-min meal = 13 h worked: 8 reg, 4 OT, 1 DT
        let s = vec![shift("a", "2026-12-01 08:00", "2026-12-01 21:30", Some(("2026-12-01 12:00", "2026-12-01 12:30")))];
        let r = compute(&Settings::default(), &s, dt("2026-12-02 00:00"));
        let d = &r.days[0].money;
        assert_eq!((d.regular_hours, d.overtime_hours, d.double_time_hours), (8.0, 4.0, 1.0));
        assert_eq!(d.wages, 8.0 * 22.0 + 4.0 * 33.0 + 44.0);
    }

    #[test]
    fn weekly_overtime_no_pyramiding() {
        // Workweek starts Tuesday (anchor 2026-11-10). Five 9-h days (Tue-Sat) then 6 h on Sunday.
        // Daily: 5x(8 reg + 1 OT). Weekly: regular 40 reached after 5 days, so Sunday's 6 h is all OT.
        let mut s = Vec::new();
        for (i, d) in ["01", "02", "03", "04", "05"].iter().enumerate() {
            s.push(shift(
                &i.to_string(),
                &format!("2026-12-{d} 08:00"),
                &format!("2026-12-{d} 17:30"),
                Some((&format!("2026-12-{d} 12:00"), &format!("2026-12-{d} 12:30"))),
            ));
        }
        s.push(shift("6", "2026-12-06 08:00", "2026-12-06 14:00", None));
        let r = compute(&Settings::default(), &s, dt("2026-12-07 23:00"));
        assert_eq!(r.week.money.regular_hours, 40.0);
        assert_eq!(r.week.money.overtime_hours, 11.0);
        // FLSA (weekly) OT = 51 - 40 = 11 h; premium half-time = 11 * 11
        assert_eq!(r.week.money.fed_qualified_ot_premium, 121.0);
    }

    #[test]
    fn seventh_consecutive_day() {
        let days = ["01", "02", "03", "04", "05", "06", "07"]; // Tue..Mon
        let s: Vec<Shift> =
            days.iter().enumerate().map(|(i, d)| shift(&i.to_string(), &format!("2026-12-{d} 09:00"), &format!("2026-12-{d} 15:00"), None)).collect();
        let r = compute(&Settings::default(), &s, dt("2026-12-08 00:00"));
        let mon = r.days.iter().find(|d| d.date == NaiveDate::from_ymd_opt(2026, 12, 7).unwrap()).unwrap();
        assert!(mon.seventh_day);
        assert_eq!(mon.money.overtime_hours, 6.0);
        assert_eq!(mon.money.regular_hours, 0.0);
    }

    #[test]
    fn meal_flags() {
        // 7 h straight, no meal
        let s = vec![shift("a", "2026-12-01 09:00", "2026-12-01 16:00", None)];
        let r = compute(&Settings::default(), &s, dt("2026-12-02 00:00"));
        assert!(r.days[0].flags.iter().any(|f| f.contains("No 30-min meal")));
        assert_eq!(r.days[0].rest_breaks_owed, 2);
        // late meal: starts after 5.5 h of work
        let s = vec![shift("a", "2026-12-01 09:00", "2026-12-01 17:30", Some(("2026-12-01 14:30", "2026-12-01 15:00")))];
        let r = compute(&Settings::default(), &s, dt("2026-12-02 00:00"));
        assert!(r.days[0].flags.iter().any(|f| f.contains("after 5.50 h")));
        // compliant
        let s = vec![shift("a", "2026-12-01 09:00", "2026-12-01 17:30", Some(("2026-12-01 13:00", "2026-12-01 13:30")))];
        let r = compute(&Settings::default(), &s, dt("2026-12-02 00:00"));
        assert!(r.days[0].flags.is_empty());
    }

    #[test]
    fn live_shift_uses_now() {
        let mut s = shift("a", "2026-12-07 09:00", "2026-12-07 09:00", None);
        s.clock_out = None;
        let r = compute(&Settings::default(), &[s], dt("2026-12-07 13:00"));
        assert!(r.clocked_in);
        assert_eq!(r.today.money.hours, 4.0);
        assert_eq!(r.today.money.wages, 88.0);
    }

    #[test]
    fn tips_taxed_but_not_in_check() {
        let mut s = shift("a", "2026-12-01 09:00", "2026-12-01 13:00", None);
        s.tips = 50.0;
        let r = compute(&Settings::default(), &[s], dt("2026-12-02 00:00"));
        let m = &r.days[0].money;
        assert_eq!(m.gross, 138.0);
        assert_eq!(m.net_check, round2(138.0 - m.taxes - 50.0));
        assert_eq!(m.take_home, round2(138.0 - m.taxes));
    }

    #[test]
    fn card_tips_taxed_and_paid_in_check() {
        let mut s = shift("a", "2026-12-01 09:00", "2026-12-01 13:00", None);
        s.tips = 20.0;
        s.card_tips = 60.0;
        let r = compute(&Settings::default(), &[s], dt("2026-12-02 00:00"));
        let m = &r.days[0].money;
        assert_eq!(m.gross, 88.0 + 20.0 + 60.0);
        assert_eq!(m.net_check, round2(168.0 - m.taxes - 20.0)); // card tips stay in the check
    }

    #[test]
    fn day_taxes_sum_to_period_withholding() {
        // Reproduce the 11/10-11/23 period: ~92.55 h, 12.58 OT
        let mut s = Vec::new();
        let dates = ["10", "11", "12", "13", "14", "17", "18", "19", "20", "21"];
        for (i, d) in dates.iter().enumerate() {
            s.push(shift(
                &i.to_string(),
                &format!("2026-11-{d} 08:00"),
                &format!("2026-11-{d} 18:00"),
                Some((&format!("2026-11-{d} 12:00"), &format!("2026-11-{d} 12:45"))),
            ));
        }
        let st = Settings { baseline: None, ..Settings::default() };
        let r = compute(&st, &s, dt("2026-11-24 00:00"));
        let p = r.periods.iter().find(|p| p.start == NaiveDate::from_ymd_opt(2026, 11, 10).unwrap()).unwrap();
        let direct = wh(p.money.gross, 0.0);
        assert!((p.money.taxes - direct.total()).abs() < 0.02, "{} vs {}", p.money.taxes, direct.total());
        assert_eq!(p.pay_date, NaiveDate::from_ymd_opt(2026, 11, 27).unwrap());
    }

    #[test]
    fn merge_last_write_wins() {
        let mut a = shift("x", "2026-12-01 09:00", "2026-12-01 10:00", None);
        let mut b = a.clone();
        b.updated_at = 5;
        b.tips = 9.0;
        a.updated_at = 3;
        let m = merge(&[a], &[b]);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].tips, 9.0);
    }

    #[test]
    fn photos_survive_sync_and_json() {
        let mut a = shift("x", "2026-12-01 09:00", "2026-12-01 10:00", None);
        a.photos.push(Photo { id: "p1".into(), kind: "checkout".into(), added_at: 2 });
        a.updated_at = 9;
        let old = shift("x", "2026-12-01 09:00", "2026-12-01 10:00", None);
        let m = merge(&[old], &[a.clone()]);
        assert_eq!(m[0].photos, a.photos);
        // Shifts saved before photos existed still load
        let legacy = r#"[{"id":"y","clock_in":"2026-12-01T09:00:00","clock_out":null}]"#;
        let v: Vec<Shift> = serde_json::from_str(legacy).unwrap();
        assert!(v[0].photos.is_empty());
    }

    // ---- audit scenarios: expected values worked by hand, not by the engine
    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn audit_full_workweek_daily_weekly_and_seventh_day() {
        // Workweek Tue 11/24 - Mon 11/30/2026 (same weekday as the period anchor).
        // Tue-Fri 10 h, Sat 6 h, Sun 8 h, Mon 9 h (7th consecutive day). No meals needed to test hours.
        //   Tue-Fri: 8 reg + 2 OT each   -> reg 32, OT 8
        //   Sat 6:   6 reg               -> reg 38
        //   Sun 8:   only 2 reg left to 40 -> reg 40, the other 6 h weekly OT -> OT 14
        //   Mon 7th day 9 h: first 8 at 1.5x, last 1 at 2x -> OT 22, DT 1
        // Wages: 40 x 22 + 22 x 33 + 1 x 44 = 880 + 726 + 44 = 1,650.00
        // FLSA OT = 63 - 40 = 23 h -> federal qualified-OT premium 23 x 11 = 253.00
        let mut v = Vec::new();
        for (i, (day, h)) in [(24, 10), (25, 10), (26, 10), (27, 10), (28, 6), (29, 8), (30, 9)].iter().enumerate() {
            let a = format!("2026-11-{day} 06:00");
            let b = format!("2026-11-{day} {:02}:00", 6 + h);
            v.push(shift(&format!("w{i}"), &a, &b, None));
        }
        let r = compute(&Settings::default(), &v, dt("2026-12-01 00:00"));
        let m = &r.periods.iter().find(|p| p.start == d(2026, 11, 24)).unwrap().money;
        assert_eq!((m.hours, m.regular_hours, m.overtime_hours, m.double_time_hours), (63.0, 40.0, 22.0, 1.0));
        assert_eq!(m.wages, 1_650.0);
        assert_eq!(m.fed_qualified_ot_premium, 253.0);
        assert!(r.days.iter().find(|x| x.date == d(2026, 11, 30)).unwrap().seventh_day);
    }

    #[test]
    fn audit_take_home_identity_and_sick_accrual() {
        // gross = wages + premiums + cash tips + card tips; check = gross - taxes - cash tips
        let mut s = shift("a", "2026-12-01 09:00", "2026-12-01 17:30", Some(("2026-12-01 13:00", "2026-12-01 13:30")));
        s.tips = 30.0;
        s.card_tips = 50.0;
        s.premium_hours = 1.0;
        let r = compute(&Settings::default(), &[s], dt("2026-12-02 00:00"));
        let m = &r.days[0].money;
        assert_eq!(m.hours, 8.0);
        assert_eq!(m.wages, 176.0);
        assert_eq!(m.premiums, 22.0);
        assert_eq!(m.gross, 176.0 + 22.0 + 30.0 + 50.0);
        assert_eq!(m.net_check, round2(m.gross - m.taxes - 30.0));
        assert_eq!(m.take_home, round2(m.gross - m.taxes));
        assert_eq!(m.sick_hours_accrued, round2(8.0 / 30.0));
    }

    #[test]
    fn audit_year_to_date_follows_pay_date() {
        // Period 12/22/2026 - 1/4/2027 is paid 1/8/2027: it's 2027 W-2 wages.
        let s = vec![shift("dec", "2026-12-28 09:00", "2026-12-28 13:00", None)];
        // A synthetic year-to-date baseline as of the last 2026 period end
        let base = Baseline {
            as_of: NaiveDate::from_ymd_opt(2026, 12, 21).unwrap(),
            ytd_gross: 40_000.0,
            ytd_federal: 2_000.0,
            ytd_social_security: 2_480.0,
            ytd_medicare: 580.0,
            ytd_california: 600.0,
            ytd_ca_sdi: 520.0,
            ytd_tips: 5_000.0,
            ytd_net: 33_820.0,
            sick_hours_available: 40.0,
        };
        let set = Settings { baseline: Some(base.clone()), ..Settings::default() };
        let in_2026 = compute(&set, &s, dt("2026-12-31 18:00"));
        assert_eq!(in_2026.ytd_gross, base.ytd_gross, "Dec 28 work isn't in 2026 YTD");
        let in_2027 = compute(&set, &s, dt("2027-01-10 12:00"));
        assert_eq!(in_2027.ytd_gross, 88.0, "2027 YTD starts fresh and includes the Jan 8 check");
        // 2027 tables: SDI 1.4% on the Jan 8 check
        assert_eq!(in_2027.ytd_withholding.ca_sdi, round2(88.0 * 0.014));
        assert!(in_2027.notices.iter().any(|n| n.contains("2027")));
    }

    #[test]
    fn audit_rest_break_counts() {
        // 10 min per 4 h or major fraction; none under 3.5 h
        for (h, want) in [(3.4, 0), (3.5, 1), (6.0, 1), (6.1, 2), (10.0, 2), (10.1, 3), (14.0, 3), (14.1, 4)] {
            assert_eq!(break_flags(&[], h).0, want, "{h} h");
        }
    }
}
