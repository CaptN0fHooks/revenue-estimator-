//! Paystub reading and review.
//!
//! `parse_lines` turns the text rows of an earnings statement (extracted from a
//! PDF on the phone or PC) into a `Paystub`. Values can also be typed in by hand
//! for photos or other files. `review` then checks the stub the way a payroll
//! auditor would: math, withholding, California wage-statement and payday
//! rules, overtime rate, sick leave, YTD carry-forward and your logged hours.
//!
//! This is a checklist, not legal advice. Possible problems are worded as
//! things to ask payroll about.

use crate::tax::{round2, tables_for_year, withhold, WithholdingInputs};
use crate::{compute, Settings, Shift};
use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EarningLine {
    pub label: String,
    #[serde(default)]
    pub rate: Option<f64>,
    #[serde(default)]
    pub hours: Option<f64>,
    #[serde(default)]
    pub current: f64,
    #[serde(default)]
    pub ytd: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Amount {
    pub label: String,
    #[serde(default)]
    pub current: f64,
    #[serde(default)]
    pub ytd: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Paystub {
    pub pay_date: Option<NaiveDate>,
    pub period_start: Option<NaiveDate>,
    pub period_end: Option<NaiveDate>,
    pub employer: String,
    pub employer_address: bool,
    pub employee: String,
    pub employee_id: String,
    pub earnings: Vec<EarningLine>,
    /// Declared tips marked "In/Out" (already received in cash, so taken back out of net).
    pub tips_in_out: bool,
    pub hours_total: Option<f64>,
    pub gross: Option<f64>,
    pub gross_ytd: Option<f64>,
    pub federal: Option<f64>,
    pub federal_ytd: Option<f64>,
    pub social_security: Option<f64>,
    pub social_security_ytd: Option<f64>,
    pub medicare: Option<f64>,
    pub medicare_ytd: Option<f64>,
    pub california: Option<f64>,
    pub california_ytd: Option<f64>,
    pub ca_sdi: Option<f64>,
    pub ca_sdi_ytd: Option<f64>,
    pub other_taxes: Vec<Amount>,
    pub deductions: Vec<Amount>,
    pub net: Option<f64>,
    pub net_ytd: Option<f64>,
    pub sick_accrued: Option<f64>,
    pub sick_ytd: Option<f64>,
    pub sick_taken: Option<f64>,
    pub sick_available: Option<f64>,
    /// e.g. "S" from "Federal W/H(S)"
    pub fed_status: String,
    /// e.g. "S/0" from "California State W/H(S/0)"
    pub ca_status: String,
    /// How the values got here: "pdf" or "manual"
    pub source: String,
}

/// A paystub you uploaded, synced between phone and PC like a shift.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaystubRecord {
    pub id: String,
    /// Id of the uploaded file (PDF/photo) on the PC, if any.
    #[serde(default)]
    pub file_id: Option<String>,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub mime: String,
    pub stub: Paystub,
    #[serde(default)]
    pub added_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub deleted: bool,
}

pub fn merge_records(a: &[PaystubRecord], b: &[PaystubRecord]) -> Vec<PaystubRecord> {
    let mut m: BTreeMap<String, PaystubRecord> = BTreeMap::new();
    for r in a.iter().chain(b.iter()) {
        match m.get(&r.id) {
            Some(cur) if cur.updated_at >= r.updated_at => {}
            _ => {
                m.insert(r.id.clone(), r.clone());
            }
        }
    }
    let mut v: Vec<PaystubRecord> = m.into_values().collect();
    v.sort_by(|x, y| y.stub.pay_date.cmp(&x.stub.pay_date));
    v
}

// ------------------------------------------------------------------ parsing

fn num(tok: &str) -> Option<f64> {
    let t = tok.trim().trim_start_matches('$').replace(',', "");
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r.to_string()),
        None => match t.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
            Some(r) => (true, r.to_string()),
            None => (false, t),
        },
    };
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_digit() || c == '.') || t.matches('.').count() > 1 {
        return None;
    }
    t.parse::<f64>().ok().map(|v| if neg { -v } else { v })
}

/// Split a row into (label, numbers): label = leading non-numeric words,
/// numbers = the run of numeric tokens right after it.
fn label_numbers(line: &str) -> (String, Vec<f64>, String) {
    let toks: Vec<&str> = line.split_whitespace().collect();
    let mut i = 0;
    while i < toks.len() && num(toks[i]).is_none() {
        i += 1;
    }
    let label = toks[..i].join(" ");
    let mut nums = Vec::new();
    while i < toks.len() {
        match num(toks[i]) {
            Some(v) => nums.push(v),
            None => break,
        }
        i += 1;
    }
    let rest = toks[i..].join(" ");
    (label, nums, rest)
}

fn date_after(line: &str, key: &str) -> Option<NaiveDate> {
    let i = line.find(key)? + key.len();
    let tok = line[i..].split_whitespace().next()?;
    NaiveDate::parse_from_str(tok, "%m/%d/%Y")
        .or_else(|_| NaiveDate::parse_from_str(tok, "%m/%d/%y"))
        .or_else(|_| NaiveDate::parse_from_str(tok, "%Y-%m-%d"))
        .ok()
}

fn between<'a>(line: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let i = line.find(start)? + start.len();
    let rest = &line[i..];
    let j = rest.find(end).unwrap_or(rest.len());
    Some(rest[..j].trim())
}

fn paren(label: &str) -> String {
    match (label.rfind('('), label.rfind(')')) {
        (Some(a), Some(b)) if b > a => label[a + 1..b].trim().to_string(),
        _ => String::new(),
    }
}

fn cur_ytd(nums: &[f64]) -> (Option<f64>, Option<f64>) {
    (nums.first().copied(), nums.get(1).copied())
}

#[derive(PartialEq, Clone, Copy)]
enum Sec {
    Head,
    Earnings,
    Taxes,
    Deductions,
    After,
}

/// Read an earnings statement from its text rows (one string per printed line).
pub fn parse_lines(lines: &[String]) -> Paystub {
    let mut p = Paystub { source: "pdf".into(), ..Default::default() };
    let mut sec = Sec::Head;
    let mut net_seen = false;
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_lowercase();

        // ----- header fields (can appear on the same row as other things)
        if p.pay_date.is_none() {
            p.pay_date = date_after(line, "Pay Date:").or_else(|| date_after(line, "Check Date:"));
        }
        if p.period_start.is_none() {
            p.period_start = date_after(line, "Period Start:").or_else(|| date_after(line, "Period Beginning:"));
        }
        if p.period_end.is_none() {
            p.period_end = date_after(line, "Period End:").or_else(|| date_after(line, "Period Ending:"));
        }
        if p.employer.is_empty() {
            if let Some(c) = between(line, "Company:", "Emp #") {
                // "12899 - POLLY'S INC" -> "POLLY'S INC"
                p.employer = c.split_once(" - ").map(|(_, n)| n).unwrap_or(c).trim().to_string();
            }
        }
        if p.employee_id.is_empty() {
            if let Some(e) = line.split("Emp #:").nth(1) {
                p.employee_id = e.trim().split_whitespace().next().unwrap_or("").to_string();
            }
        }
        if p.employee.is_empty() {
            if let Some(n) = line.strip_prefix("Earnings Statement") {
                p.employee = n.trim().to_string();
            }
        }
        if sec == Sec::Head && !p.employer_address {
            // employer address line in the header, e.g. "PLACENTIA CA 92870"
            let toks: Vec<&str> = line.split_whitespace().collect();
            if toks.windows(2).any(|w| w[0].trim_end_matches(',') == "CA" && w[1].len() >= 5 && w[1][..5].chars().all(|c| c.is_ascii_digit())) {
                p.employer_address = true;
            }
        }

        // ----- section headings
        match lower.as_str() {
            "earnings" => {
                sec = Sec::Earnings;
                continue;
            }
            "w/h taxes" | "taxes" | "withholdings" | "tax withholdings" => {
                sec = Sec::Taxes;
                continue;
            }
            "deductions" | "pre-tax deductions" | "post-tax deductions" => {
                sec = Sec::Deductions;
                continue;
            }
            _ => {}
        }

        let (label, nums, rest) = label_numbers(line);
        let l = label.to_lowercase();

        if l.starts_with("gross pay") || l == "gross" || l.starts_with("total gross") {
            match nums.len() {
                0 => {}
                1 => p.gross = Some(nums[0]),
                2 => {
                    p.gross = Some(nums[0]);
                    p.gross_ytd = Some(nums[1]);
                }
                _ => {
                    p.hours_total = Some(nums[0]);
                    p.gross = Some(nums[1]);
                    p.gross_ytd = Some(nums[2]);
                }
            }
            sec = Sec::Taxes; // taxes follow gross on most stubs
            continue;
        }
        if !net_seen && (l == "net pay" || l == "net pay:" || l == "net check") && !nums.is_empty() {
            let (c, y) = cur_ytd(&nums);
            p.net = c;
            p.net_ytd = y;
            net_seen = true;
            sec = Sec::After;
            continue;
        }
        if l.contains("sick") && nums.len() >= 2 {
            p.sick_accrued = nums.first().copied();
            p.sick_ytd = nums.get(1).copied();
            p.sick_taken = nums.get(2).copied();
            p.sick_available = nums.get(3).copied().or(p.sick_ytd);
            continue;
        }

        match sec {
            Sec::Earnings if !label.is_empty() && !nums.is_empty() => {
                let e = match nums.len() {
                    1 => EarningLine { label: label.clone(), current: nums[0], ..Default::default() },
                    2 => EarningLine { label: label.clone(), current: nums[0], ytd: Some(nums[1]), ..Default::default() },
                    3 => EarningLine { label: label.clone(), hours: Some(nums[0]), current: nums[1], ytd: Some(nums[2]), ..Default::default() },
                    _ => EarningLine { label: label.clone(), rate: Some(nums[0]), hours: Some(nums[1]), current: nums[2], ytd: Some(nums[3]) },
                };
                if l.contains("tip") && rest.to_lowercase().contains("in/out") {
                    p.tips_in_out = true;
                }
                p.earnings.push(e);
            }
            Sec::Taxes if !label.is_empty() && !nums.is_empty() => {
                let (c, y) = cur_ytd(&nums);
                if l.contains("sdi") || l.contains("disability") {
                    p.ca_sdi = c;
                    p.ca_sdi_ytd = y;
                } else if l.contains("federal") || l.starts_with("fed") || l.contains("fit") && l.len() <= 6 {
                    p.federal = c;
                    p.federal_ytd = y;
                    p.fed_status = paren(&label);
                } else if l.contains("medicare") {
                    p.medicare = c;
                    p.medicare_ytd = y;
                } else if l.contains("social security") || l.contains("oasdi") || l == "fica" {
                    p.social_security = c;
                    p.social_security_ytd = y;
                } else if l.contains("california") || l.starts_with("ca ") || l.contains("state") {
                    p.california = c;
                    p.california_ytd = y;
                    p.ca_status = paren(&label);
                } else {
                    p.other_taxes.push(Amount { label: label.clone(), current: c.unwrap_or(0.0), ytd: y });
                }
            }
            Sec::Deductions if !label.is_empty() && !nums.is_empty() => {
                let (c, y) = cur_ytd(&nums);
                p.deductions.push(Amount { label: label.clone(), current: c.unwrap_or(0.0), ytd: y });
            }
            _ => {}
        }
    }
    p
}

// ------------------------------------------------------------------ review

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Info,
    Warn,
    Issue,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Check {
    pub status: Status,
    pub area: String,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Review {
    pub checks: Vec<Check>,
    pub ok: usize,
    pub warnings: usize,
    pub issues: usize,
    pub headline: String,
}

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol + 1e-9
}

/// $1,234.56
fn m(v: f64) -> String {
    let s = format!("{:.2}", v.abs());
    let (int, dec) = s.split_once('.').unwrap_or((&s, "00"));
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}${}.{}", if v < 0.0 { "-" } else { "" }, out, dec)
}

struct R(Vec<Check>);
impl R {
    fn add(&mut self, status: Status, area: &str, title: impl Into<String>, detail: impl Into<String>) {
        self.0.push(Check { status, area: area.into(), title: title.into(), detail: detail.into() });
    }
}

/// Review one stub. `others` are your other uploaded stubs (used for YTD carry-forward).
pub fn review(stub: &Paystub, settings: &Settings, shifts: &[Shift], others: &[PaystubRecord]) -> Review {
    let mut r = R(Vec::new());
    let s = stub;
    let year = s.pay_date.map(|d| chrono::Datelike::year(&d)).unwrap_or(2026);
    let t = tables_for_year(year);

    // ---------- 1. Is everything there? (Labor Code 226(a))
    let mut missing = Vec::new();
    if s.employer.is_empty() { missing.push("employer's legal name"); }
    if !s.employer_address { missing.push("employer's address"); }
    if s.employee.is_empty() { missing.push("your name"); }
    if s.employee_id.is_empty() { missing.push("employee ID or last 4 of SSN"); }
    if s.period_start.is_none() || s.period_end.is_none() { missing.push("pay period start and end dates"); }
    if s.gross.is_none() { missing.push("gross wages"); }
    if s.hours_total.is_none() && s.earnings.iter().all(|e| e.hours.is_none()) { missing.push("total hours worked"); }
    if s.earnings.iter().filter(|e| e.hours.unwrap_or(0.0) > 0.0).any(|e| e.rate.is_none()) { missing.push("hourly rate for every line with hours"); }
    if s.net.is_none() { missing.push("net wages"); }
    if s.sick_available.is_none() { missing.push("paid sick leave available"); }
    if s.source == "pdf" {
        if missing.is_empty() {
            r.add(Status::Ok, "Wage statement", "All required items are on the stub",
                "California Labor Code 226(a) items found: employer name and address, your name and employee ID, pay period, total hours, every rate with its hours, gross, deductions, net, and sick leave available (Labor Code 246(i)).");
        } else {
            r.add(Status::Warn, "Wage statement", "Some required items weren't found",
                format!("Couldn't find: {}. California requires these on every wage statement (Labor Code 226(a), 246(i)). This may just mean the PDF's layout wasn't read correctly. Check the stub itself.", missing.join(", ")));
        }
    }

    // ---------- 2. Earnings math
    let mut line_problems = Vec::new();
    for e in &s.earnings {
        if let (Some(rate), Some(h)) = (e.rate, e.hours) {
            if rate > 0.0 && !close(rate * h, e.current, 0.011) {
                line_problems.push(format!("{} {:.2} h × {} = {}, but the stub shows {}", e.label, h, m(rate), m(round2(rate * h)), m(e.current)));
            }
        }
    }
    if s.earnings.iter().any(|e| e.rate.is_some()) {
        if line_problems.is_empty() {
            r.add(Status::Ok, "Math", "Each earnings line = rate × hours", "");
        } else {
            r.add(Status::Issue, "Math", "An earnings line doesn't add up", line_problems.join("; "));
        }
    }
    if let Some(g) = s.gross {
        let sum: f64 = s.earnings.iter().map(|e| e.current).sum();
        if !s.earnings.is_empty() {
            if close(sum, g, 0.011) {
                r.add(Status::Ok, "Math", "Earnings lines add up to gross pay", format!("{} gross.", m(g)));
            } else {
                r.add(Status::Issue, "Math", "Earnings lines don't add up to gross pay",
                    format!("The lines add up to {} but gross shows {}.", m(round2(sum)), m(g)));
            }
        }
        let hours: f64 = s.earnings.iter().filter_map(|e| e.hours).sum();
        if let Some(ht) = s.hours_total {
            if hours > 0.0 && !close(hours, ht, 0.011) {
                r.add(Status::Warn, "Math", "Hours lines don't match total hours",
                    format!("Lines: {:.2} h; total shown: {:.2} h. Lines like unpaid time off can explain this.", hours, ht));
            }
        }
        // net = gross - taxes - deductions - tips already received
        let taxes = s.federal.unwrap_or(0.0) + s.social_security.unwrap_or(0.0) + s.medicare.unwrap_or(0.0)
            + s.california.unwrap_or(0.0) + s.ca_sdi.unwrap_or(0.0)
            + s.other_taxes.iter().map(|x| x.current).sum::<f64>();
        let ded: f64 = s.deductions.iter().map(|x| x.current).sum();
        let tips: f64 = if s.tips_in_out { s.earnings.iter().filter(|e| e.label.to_lowercase().contains("tip")).map(|e| e.current).sum() } else { 0.0 };
        if let Some(n) = s.net {
            let expect = round2(g - taxes - ded - tips);
            if close(expect, n, 0.011) {
                r.add(Status::Ok, "Math", "Net pay = gross − taxes − deductions",
                    format!("{} − {} taxes{}{} = {}.", m(g), m(round2(taxes)),
                        if ded > 0.0 { format!(" − {} deductions", m(round2(ded))) } else { String::new() },
                        if tips > 0.0 { format!(" − {} cash tips already received", m(round2(tips))) } else { String::new() }, m(n)));
            } else {
                r.add(Status::Issue, "Math", "Net pay doesn't add up",
                    format!("Expected {} ({} gross − {} taxes − {} deductions{}), stub shows {}. Difference: {}.",
                        m(expect), m(g), m(round2(taxes)), m(round2(ded)),
                        if tips > 0.0 { format!(" − {} tips", m(tips)) } else { String::new() }, m(n), m(round2(n - expect))));
            }
        }

        // ---------- 3. Withholding recomputed
        let ytd_before = s.gross_ytd.map(|y| (y - g).max(0.0)).unwrap_or(0.0);
        let days = match (s.period_start, s.period_end) {
            (Some(a), Some(b)) => (b - a).num_days() + 1,
            _ => settings.period_days,
        };
        let ppy = (365.0_f64 / days.max(1) as f64).floor().max(1.0);
        let w = withhold(&t, &WithholdingInputs {
            gross: g,
            periods_per_year: ppy,
            ytd_ss_wages: ytd_before,
            ytd_medicare_wages: ytd_before,
            ca_allowances: s.ca_status.split('/').nth(1).and_then(|x| x.trim().parse().ok()).unwrap_or(settings.ca_allowances),
            fed_extra_per_period: settings.fed_extra_per_period,
            ca_extra_per_period: settings.ca_extra_per_period,
        });
        let mut wrong = Vec::new();
        let mut right = Vec::new();
        let mut cmp = |name: &str, got: Option<f64>, exp: f64, rule: &str| {
            if let Some(v) = got {
                if close(v, exp, 0.02) { right.push(name.to_string()); } else { wrong.push(format!("{name}: stub {}, expected {} ({rule})", m(v), m(exp))); }
            }
        };
        cmp("Social Security", s.social_security, w.social_security, "6.2%");
        cmp("Medicare", s.medicare, w.medicare, "1.45%");
        cmp("CA SDI", s.ca_sdi, w.ca_sdi, &format!("{:.1}%", t.ca_sdi_rate * 100.0));
        let fed_single = s.fed_status.is_empty() || s.fed_status.eq_ignore_ascii_case("S");
        if fed_single {
            cmp("Federal", s.federal, w.federal, "IRS Pub 15-T, Single");
        }
        cmp("California", s.california, w.california, &format!("EDD DE 44, {}", if s.ca_status.is_empty() { "S/0".into() } else { s.ca_status.clone() }));
        if !right.is_empty() || !wrong.is_empty() {
            if wrong.is_empty() {
                r.add(Status::Ok, "Withholding", "Taxes withheld match the official tables",
                    format!("Checked {} against {} {} tables, biweekly. They match to the cent.", right.join(", "), t.year, if t.verified { "official" } else { "provisional" }));
            } else {
                // FICA/SDI are flat rates: a mismatch there is a real problem. Income tax can differ
                // if your W-4/DE 4 has extra withholding or other adjustments.
                let flat = wrong.iter().any(|x| x.starts_with("Social") || x.starts_with("Medicare") || x.starts_with("CA SDI"));
                r.add(if flat { Status::Issue } else { Status::Warn }, "Withholding", "Some withholding doesn't match the tables",
                    format!("{}. {}", wrong.join("; "),
                        if flat { "Social Security, Medicare and SDI are flat percentages of gross, so a difference there is worth asking payroll about." }
                        else { "Income tax withholding also depends on your W-4/DE 4 (extra withholding, dependents, other income). If you filed anything other than Single with no adjustments, this can be expected." }));
            }
        }
        if !fed_single {
            r.add(Status::Info, "Withholding", format!("Federal filing status on the stub is \"{}\"", s.fed_status),
                "You said you file Single. If that's right, consider giving payroll a new W-4 with Single checked.");
        }
        if !s.ca_status.is_empty() && !s.ca_status.to_uppercase().starts_with('S') {
            r.add(Status::Info, "Withholding", format!("California status on the stub is \"{}\"", s.ca_status),
                "You file Single. A DE 4 with Single would make California withholding match.");
        }
        if let Some(ss_ytd) = s.social_security_ytd {
            if s.gross_ytd.map(|gy| gy > t.ss_wage_base).unwrap_or(false) && ss_ytd > t.ss_wage_base * t.ss_rate + 0.05 {
                r.add(Status::Issue, "Withholding", "Social Security withheld past the yearly cap",
                    format!("Social Security stops at {} of wages ({} max). YTD withheld is {}.", m(t.ss_wage_base), m(t.ss_wage_base * t.ss_rate), m(ss_ytd)));
            }
        }
    }

    // ---------- 4. Rates and overtime
    let regular: Vec<&EarningLine> = s.earnings.iter().filter(|e| {
        let l = e.label.to_lowercase();
        (l.contains("regular") || l.contains("hourly") || l == "reg") && e.rate.unwrap_or(0.0) > 0.0
    }).collect();
    let ot: Vec<&EarningLine> = s.earnings.iter().filter(|e| {
        let l = e.label.to_lowercase();
        (l.contains("overtime") || l == "ot" || l.starts_with("ot ")) && e.rate.is_some()
    }).collect();
    let dt: Vec<&EarningLine> = s.earnings.iter().filter(|e| {
        let l = e.label.to_lowercase();
        l.contains("double") || l == "dt"
    }).collect();
    for e in &regular {
        let rate = e.rate.unwrap_or(0.0);
        if rate < t.ca_min_wage - 0.001 && e.hours.unwrap_or(0.0) > 0.0 {
            r.add(Status::Issue, "Minimum wage", format!("{} rate {} is below California minimum wage", e.label, m(rate)),
                format!("The {} statewide minimum is {}. Huntington Beach has no higher local minimum.", t.year, m(t.ca_min_wage)));
        }
    }
    if !regular.is_empty() {
        let low = regular.iter().filter(|e| e.hours.unwrap_or(0.0) > 0.0).all(|e| e.rate.unwrap_or(0.0) >= t.ca_min_wage - 0.001);
        if low {
            r.add(Status::Ok, "Minimum wage", "Every rate worked is at or above California minimum wage",
                format!("{} minimum: {}. No Huntington Beach or Orange County local minimum applies.", t.year, m(t.ca_min_wage)));
        }
    }
    let worked: Vec<&&EarningLine> = regular.iter().filter(|e| e.hours.unwrap_or(0.0) > 0.0).collect();
    let ot_hours: f64 = ot.iter().filter_map(|e| e.hours).sum();
    if ot_hours > 0.0 {
        if worked.len() == 1 {
            let base = worked[0].rate.unwrap_or(0.0);
            for e in &ot {
                let rate = e.rate.unwrap_or(0.0);
                if close(rate, base * 1.5, 0.005) {
                    r.add(Status::Ok, "Overtime", format!("Overtime rate {} = 1.5 × {}", m(rate), m(base)), "");
                } else if rate < base * 1.5 {
                    r.add(Status::Issue, "Overtime", format!("Overtime rate {} is less than 1.5 × {}", m(rate), m(base)),
                        format!("Should be at least {}. Shortfall on {:.2} h: {}.", m(base * 1.5), e.hours.unwrap_or(0.0), m(round2((base * 1.5 - rate) * e.hours.unwrap_or(0.0)))));
                }
            }
        } else if worked.len() > 1 {
            r.add(Status::Warn, "Overtime", "You worked at two regular rates in this period",
                "If both rates were worked in the same week, California requires overtime at 1.5 × the weighted average of the rates for that week, not just the lower rate. Ask payroll how they calculated it.");
        }
        // bonuses / differentials must be included in the regular rate
        if s.earnings.iter().any(|e| { let l = e.label.to_lowercase(); l.contains("bonus") || l.contains("differential") || l.contains("incentive") }) {
            r.add(Status::Info, "Overtime", "Bonus or differential pay found",
                "Non-discretionary bonuses and shift differentials must be included in the 'regular rate' used for overtime (Labor Code 510, DLSE manual 49). Check that an overtime adjustment appears.");
        }
    }
    for e in &dt {
        if let (Some(rate), Some(base)) = (e.rate, worked.first().and_then(|w| w.rate)) {
            if rate < base * 2.0 - 0.005 {
                r.add(Status::Issue, "Overtime", format!("Double-time rate {} is less than 2 × {}", m(rate), m(base)), "");
            }
        }
    }
    let meal_prem = s.earnings.iter().any(|e| { let l = e.label.to_lowercase(); l.contains("meal") || l.contains("rest") || l.contains("premium") });

    // ---------- 5. Payday timing (Labor Code 204)
    if let (Some(end), Some(pay)) = (s.period_end, s.pay_date) {
        let lag = (pay - end).num_days();
        if (0..=7).contains(&lag) {
            r.add(Status::Ok, "Payday", format!("Paid {lag} days after the period ended"),
                "California requires wages for a pay period to be paid within 7 calendar days after it ends (Labor Code 204(d)).");
        } else if lag > 7 {
            r.add(Status::Issue, "Payday", format!("Paid {lag} days after the period ended"),
                "California generally requires payment within 7 calendar days after the pay period ends (Labor Code 204(d)). Late pay can carry penalties (Labor Code 210).");
        }
    }

    // ---------- 6. Sick leave (Labor Code 246)
    let hours_worked: f64 = s.earnings.iter().filter(|e| {
        let l = e.label.to_lowercase();
        !(l.contains("unpaid") || l.contains("sick") || l.contains("vacation") || l.contains("pto") || l.contains("holiday"))
    }).filter_map(|e| e.hours).sum();
    if let Some(acc) = s.sick_accrued {
        let exp = hours_worked / 30.0;
        if acc + 0.011 >= (exp * 100.0).floor() / 100.0 {
            r.add(Status::Ok, "Sick leave", format!("Earned {:.2} h of sick leave", acc),
                format!("At least 1 hour per 30 hours worked: {:.2} h ÷ 30 = {:.2} h (Labor Code 246(b)).", hours_worked, exp));
        } else {
            r.add(Status::Warn, "Sick leave", format!("Sick leave earned ({:.2} h) looks low", acc),
                format!("{:.2} h worked ÷ 30 = {:.2} h. Employers may cap accrual once you have 80 h / 10 days, or use another method that gives at least 40 h / 5 days per year.", hours_worked, exp));
        }
    }
    if let Some(av) = s.sick_available {
        r.add(Status::Info, "Sick leave", format!("{:.2} h of paid sick leave available", av),
            "You can use at least 40 hours / 5 days per year. Unused sick leave carries over (it can be capped at 80 h / 10 days) but isn't paid out when you leave.");
    }

    // ---------- 7. Tips
    let tips_ytd: f64 = s.earnings.iter().filter(|e| e.label.to_lowercase().contains("tip")).filter_map(|e| e.ytd).sum();
    if tips_ytd > 0.0 || s.earnings.iter().any(|e| e.label.to_lowercase().contains("tip") && e.current > 0.0) {
        r.add(Status::Info, "Tips", format!("{} of declared tips this year", m(tips_ytd)),
            format!("Tips are yours by law (Labor Code 351) and can't count toward your wage. Declared tips are taxed through payroll{}. For 2025-2028, qualified tips may be deductible on your federal return (up to $25,000). That lowers federal income tax only, not Social Security, Medicare or California tax.",
                if s.tips_in_out { " and taken back out of the check because you already got them in cash (\"In/Out\")" } else { "" }));
    }

    // ---------- 8. YTD carry-forward from your previous stub
    if let Some(pd) = s.pay_date {
        let prev = others.iter().filter(|o| !o.deleted)
            .filter_map(|o| o.stub.pay_date.filter(|d| *d < pd && chrono::Datelike::year(d) == chrono::Datelike::year(&pd)).map(|d| (d, &o.stub)))
            .max_by_key(|(d, _)| *d);
        if let Some((pdate, p)) = prev {
            let mut bad = Vec::new();
            let mut n = 0;
            let mut chk = |name: &str, py: Option<f64>, cur: Option<f64>, y: Option<f64>, tol: f64| {
                if let (Some(py), Some(cur), Some(y)) = (py, cur, y) {
                    n += 1;
                    if !close(py + cur, y, tol) {
                        bad.push(format!("{name}: {} + {} ≠ {} (off by {})", m(py), m(cur), m(y), m(round2(y - py - cur))));
                    }
                }
            };
            chk("Gross", p.gross_ytd, s.gross, s.gross_ytd, 0.011);
            chk("Federal", p.federal_ytd, s.federal, s.federal_ytd, 0.011);
            chk("Social Security", p.social_security_ytd, s.social_security, s.social_security_ytd, 0.011);
            chk("Medicare", p.medicare_ytd, s.medicare, s.medicare_ytd, 0.011);
            chk("California", p.california_ytd, s.california, s.california_ytd, 0.011);
            chk("CA SDI", p.ca_sdi_ytd, s.ca_sdi, s.ca_sdi_ytd, 0.011);
            chk("Net", p.net_ytd, s.net, s.net_ytd, 0.011);
            chk("Sick leave", p.sick_ytd, s.sick_accrued, s.sick_ytd, 0.021);
            let gap = s.period_start.zip(p.period_end).map(|(a, b)| (a - b).num_days());
            if n > 0 {
                if bad.is_empty() {
                    r.add(Status::Ok, "Year to date", format!("YTD totals carry forward correctly from the {} stub", pdate.format("%-m/%-d")),
                        "Previous YTD + this period = this YTD for gross, every tax, net and sick leave.");
                } else {
                    r.add(Status::Warn, "Year to date", format!("Some YTD totals don't follow from the {} stub", pdate.format("%-m/%-d")),
                        format!("{}. Small differences can come from corrections or a paycheck between these two that you haven't uploaded.", bad.join("; ")));
                }
            }
            if let Some(g) = gap {
                if g > 1 {
                    r.add(Status::Info, "Year to date", "There's a gap between this stub and your previous one",
                        format!("{} days between the previous period's end and this one's start. Upload the missing stub for a complete check.", g - 1));
                }
            }
        } else {
            r.add(Status::Info, "Year to date", "Upload your previous paystub to check YTD carry-forward", "");
        }
    }

    // ---------- 9. Against your logged shifts
    if let (Some(a), Some(b)) = (s.period_start, s.period_end) {
        let in_period: Vec<Shift> = shifts.iter().filter(|x| !x.deleted && x.clock_in.date() >= a && x.clock_in.date() <= b).cloned().collect();
        if in_period.is_empty() {
            r.add(Status::Info, "Your shifts", "No logged shifts in this pay period",
                "Log your shifts in the app and future reviews will compare your hours and pay line by line.");
        } else {
            let mut st = settings.clone();
            st.period_anchor = a;
            st.period_days = (b - a).num_days() + 1;
            let now = NaiveDateTime::new(b + Duration::days(1), chrono::NaiveTime::MIN);
            let rep = compute(&st, shifts, now);
            if let Some(pr) = rep.periods.iter().find(|p| p.start == a) {
                let mm = &pr.money;
                let stub_reg: f64 = regular.iter().filter_map(|e| e.hours).sum();
                let stub_ot = ot_hours;
                let stub_dt: f64 = dt.iter().filter_map(|e| e.hours).sum();
                let diff_h = (stub_reg + stub_ot + stub_dt) - mm.hours;
                let detail = format!(
                    "Your log: {:.2} reg + {:.2} OT + {:.2} DT = {:.2} h, {} wages. Stub: {:.2} reg + {:.2} OT + {:.2} DT = {:.2} h.",
                    mm.regular_hours, mm.overtime_hours, mm.double_time_hours, mm.hours, m(mm.wages),
                    stub_reg, stub_ot, stub_dt, stub_reg + stub_ot + stub_dt);
                if diff_h.abs() <= 0.1 && (mm.overtime_hours + mm.double_time_hours - stub_ot - stub_dt).abs() <= 0.1 {
                    r.add(Status::Ok, "Your shifts", "Hours match your logged shifts", detail);
                } else if diff_h < -0.1 {
                    r.add(Status::Warn, "Your shifts", format!("Stub shows {:.2} h fewer than you logged", -diff_h),
                        format!("{detail} At {} that's about {}. Compare with your clock-out slips and ask payroll if your log is right.", m(settings.base_rate), m(round2(-diff_h * settings.base_rate))));
                } else if mm.overtime_hours + mm.double_time_hours > stub_ot + stub_dt + 0.1 {
                    r.add(Status::Warn, "Your shifts", "Your log has more overtime than the stub",
                        format!("{detail} California counts overtime per day (over 8 h, 2× over 12 h) and per week (over 40 h). Check your days over 8 hours."));
                } else {
                    r.add(Status::Info, "Your shifts", "Hours differ from your log", format!("{detail} You may have shifts that aren't logged."));
                }
                let flagged: usize = rep.days.iter().filter(|d| d.date >= a && d.date <= b && d.flags.iter().any(|f| f.contains("premium"))).count();
                if flagged > 0 && !meal_prem {
                    r.add(Status::Warn, "Breaks", format!("{flagged} day(s) with a possible missed or late meal break, no premium on the stub"),
                        "Each workday with a missed, late or short meal period is owed 1 extra hour of pay (Labor Code 226.7). Only if your log is accurate and you didn't waive it.");
                }
            }
        }
    }

    let ok = r.0.iter().filter(|c| c.status == Status::Ok).count();
    let warnings = r.0.iter().filter(|c| c.status == Status::Warn).count();
    let issues = r.0.iter().filter(|c| c.status == Status::Issue).count();
    let headline = if issues > 0 {
        format!("{issues} possible problem{} to ask payroll about", if issues == 1 { "" } else { "s" })
    } else if warnings > 0 {
        format!("Looks mostly right. {warnings} thing{} to double-check", if warnings == 1 { "" } else { "s" })
    } else {
        "Everything checks out".to_string()
    };
    // order: issues, warnings, ok, info
    let rank = |s: &Status| match s { Status::Issue => 0, Status::Warn => 1, Status::Ok => 2, Status::Info => 3 };
    let mut checks = r.0;
    checks.sort_by_key(|c| rank(&c.status));
    Review { checks, ok, warnings, issues, headline }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Text rows as extracted from the 11/27/2026 Polly's Inc earnings statement
    // (name and home address replaced).
    const STUB_1127: &str = "Earnings Statement DOE, JANE
Pay Date: 11/27/2026 Company: 12899 - POLLY'S INC Emp #: 4215
Period Start: 11/10/2026 1150 E ORANGETHORPE AVE STE 101 Dept: 208 - HUNTINGTON BEACH
Period End: 11/23/2026 PLACENTIA CA 92870 (714) 459-0041
Pay Basis: Hourly
Rate Hours/Units Current Period Year To Date
Earnings
Regular 16.90 0.00 0.00 3294.87
Overtime 33.00 12.58 415.14 471.57
Regular 22.00 79.97 1759.34 4723.62
Declared Tips 0.00 2384.58 *In/Out
Gross Pay 92.55 2174.48 10874.64
W/H Taxes
Federal W/H(S) 177.09 231.14
Medicare 31.53 157.69
Social Security 134.82 674.23
California State W/H(S/0) 67.05 85.44
CaliforniaSDI Tax 28.27 141.37
Deductions
Net Pay 1735.72 7200.19 Voucher No. 42052DD
Net Pay Distribution
Direct Deposit Net Check 1735.72 7200.19 A/C:0000
Employee Benefits, Allowances, and Other Current Period Year To Date YTD Taken Available
Paid Sick Leave (Hours) 3.08 48.65 0.00 48.65
Voucher No. 42052DD
POLLY'S INC
Net Pay: 1735.72";

    const STUB_1113: &str = "Earnings Statement DOE, JANE
Pay Date: 11/13/2026 Company: 12899 - POLLY'S INC Emp #: 4215
Period Start: 10/27/2026 1150 E ORANGETHORPE AVE STE 101 Dept: 208 - HUNTINGTON BEACH
Period End: 11/09/2026 PLACENTIA CA 92870 (714) 459-0041
Earnings
Regular 16.90 0.00 0.00 3294.87
Overtime 33.00 1.71 56.43 56.43
Regular 22.00 39.90 877.80 2964.28
Declared Tips 0.00 2384.58 *In/Out
Gross Pay 41.61 934.23 8700.16
W/H Taxes
Federal W/H(S) 31.50 54.05
Medicare 13.55 126.16
Social Security 57.92 539.41
California State W/H(S/0) 11.04 18.39
CaliforniaSDI Tax 12.14 113.10
Deductions
Net Pay 808.08 5464.47 Voucher No. 41512DD
Paid Sick Leave (Hours) 1.39 45.56 0.00 45.56";

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(String::from).collect()
    }
    fn d(y: i32, mo: u32, da: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, mo, da).unwrap()
    }

    #[test]
    fn parses_real_stub() {
        let p = parse_lines(&lines(STUB_1127));
        assert_eq!(p.pay_date, Some(d(2026, 11, 27)));
        assert_eq!(p.period_start, Some(d(2026, 11, 10)));
        assert_eq!(p.period_end, Some(d(2026, 11, 23)));
        assert_eq!(p.employer, "POLLY'S INC");
        assert_eq!(p.employee, "DOE, JANE");
        assert_eq!(p.employee_id, "4215");
        assert!(p.employer_address);
        assert_eq!(p.earnings.len(), 4);
        assert_eq!(p.earnings[1], EarningLine { label: "Overtime".into(), rate: Some(33.0), hours: Some(12.58), current: 415.14, ytd: Some(471.57) });
        assert_eq!(p.earnings[3].label, "Declared Tips");
        assert_eq!(p.earnings[3].current, 0.0);
        assert!(p.tips_in_out);
        assert_eq!((p.hours_total, p.gross, p.gross_ytd), (Some(92.55), Some(2174.48), Some(10874.64)));
        assert_eq!((p.federal, p.federal_ytd), (Some(177.09), Some(231.14)));
        assert_eq!((p.medicare, p.social_security), (Some(31.53), Some(134.82)));
        assert_eq!((p.california, p.ca_sdi), (Some(67.05), Some(28.27)));
        assert_eq!((p.fed_status.as_str(), p.ca_status.as_str()), ("S", "S/0"));
        assert_eq!((p.net, p.net_ytd), (Some(1735.72), Some(7200.19)));
        assert_eq!((p.sick_accrued, p.sick_available), (Some(3.08), Some(48.65)));
        assert!(p.deductions.is_empty());
    }

    #[test]
    fn real_stub_review_is_clean() {
        let p = parse_lines(&lines(STUB_1127));
        let prev = PaystubRecord {
            id: "a".into(), file_id: None, file_name: String::new(), mime: String::new(),
            stub: parse_lines(&lines(STUB_1113)), added_at: 0, updated_at: 0, deleted: false,
        };
        let rv = review(&p, &Settings::default(), &[], &[prev]);
        for c in &rv.checks {
            eprintln!("{:?} [{}] {}: {}", c.status, c.area, c.title, c.detail);
        }
        assert_eq!(rv.issues, 0, "{:?}", rv.checks);
        assert_eq!(rv.warnings, 0, "{:?}", rv.checks);
        let titles: Vec<&str> = rv.checks.iter().map(|c| c.title.as_str()).collect();
        assert!(titles.iter().any(|t| t.contains("match the official tables")));
        assert!(titles.iter().any(|t| t.contains("carry forward correctly")));
        assert!(titles.iter().any(|t| t.contains("Overtime rate $33.00 = 1.5 × $22.00")));
        assert!(titles.iter().any(|t| t.contains("Paid 4 days")));
        assert_eq!(m(10874.64), "$10,874.64");
        assert_eq!(m(-5.0), "-$5.00");
        assert!(titles.iter().any(|t| t.contains("All required items")));
    }

    #[test]
    fn catches_problems() {
        let mut p = parse_lines(&lines(STUB_1127));
        p.earnings[1].rate = Some(30.0); // short OT rate
        p.earnings[1].current = round2(30.0 * 12.58);
        p.social_security = Some(140.00); // wrong flat tax
        p.pay_date = Some(d(2026, 12, 4)); // 11 days late
        let rv = review(&p, &Settings::default(), &[], &[]);
        let t: Vec<String> = rv.checks.iter().filter(|c| c.status == Status::Issue).map(|c| c.title.clone()).collect();
        assert!(t.iter().any(|x| x.contains("less than 1.5")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("doesn't match the tables")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("Paid 11 days")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("doesn't add up") || x.contains("don't add up")), "{t:?}");
    }

    #[test]
    fn compares_against_logged_shifts() {
        let p = parse_lines(&lines(STUB_1127));
        // log only one 8-h day in the period: stub shows many more hours, which is "Info"
        let sh = crate::Shift {
            id: "s".into(),
            clock_in: NaiveDateTime::parse_from_str("2026-11-10 08:00", "%Y-%m-%d %H:%M").unwrap(),
            clock_out: Some(NaiveDateTime::parse_from_str("2026-11-10 20:00", "%Y-%m-%d %H:%M").unwrap()),
            breaks: vec![], tips: 0.0, premium_hours: 0.0, note: String::new(), photos: vec![], updated_at: 1, deleted: false,
        };
        let rv = review(&p, &Settings::default(), &[sh], &[]);
        assert!(rv.checks.iter().any(|c| c.area == "Your shifts"));
        // 12 h with no meal: flagged meal premium warning
        assert!(rv.checks.iter().any(|c| c.area == "Breaks" && c.status == Status::Warn));
    }
}
