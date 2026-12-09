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
    v.sort_by_key(|x| std::cmp::Reverse(x.stub.pay_date));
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
                p.employee_id = e.split_whitespace().next().unwrap_or("").to_string();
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
    /// Neutral, payroll-facing wording for the exported report (empty = use title/detail).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub payroll_title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub payroll_detail: String,
    /// Estimated amount owed to the employee for this item, when it can be priced.
    /// Amounts are built so they don't overlap: unpaid hours at straight time,
    /// overtime at its 0.5× premium, double time at its 1× premium over straight
    /// time, so for hours they add up to exactly the wage difference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<f64>,
}

impl Check {
    /// Set the wording used in the report for the accounting department.
    fn pay(&mut self, title: impl Into<String>, detail: impl Into<String>) -> &mut Check {
        self.payroll_title = title.into();
        self.payroll_detail = detail.into();
        self
    }
    fn owed(&mut self, amount: f64) -> &mut Check {
        self.amount = Some(round2(amount));
        self
    }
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
pub(crate) fn m(v: f64) -> String {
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
    fn add(&mut self, status: Status, area: &str, title: impl Into<String>, detail: impl Into<String>) -> &mut Check {
        self.0.push(Check {
            status,
            area: area.into(),
            title: title.into(),
            detail: detail.into(),
            payroll_title: String::new(),
            payroll_detail: String::new(),
            amount: None,
        });
        self.0.last_mut().unwrap()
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
    if s.employer.is_empty() {
        missing.push("employer's legal name");
    }
    if !s.employer_address {
        missing.push("employer's address");
    }
    if s.employee.is_empty() {
        missing.push("your name");
    }
    if s.employee_id.is_empty() {
        missing.push("employee ID or last 4 of SSN");
    }
    if s.period_start.is_none() || s.period_end.is_none() {
        missing.push("pay period start and end dates");
    }
    if s.gross.is_none() {
        missing.push("gross wages");
    }
    if s.hours_total.is_none() && s.earnings.iter().all(|e| e.hours.is_none()) {
        missing.push("total hours worked");
    }
    if s.earnings.iter().filter(|e| e.hours.unwrap_or(0.0) > 0.0).any(|e| e.rate.is_none()) {
        missing.push("hourly rate for every line with hours");
    }
    if s.net.is_none() {
        missing.push("net wages");
    }
    if s.sick_available.is_none() {
        missing.push("paid sick leave available");
    }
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
                r.add(
                    Status::Issue,
                    "Math",
                    "Earnings lines don't add up to gross pay",
                    format!("The lines add up to {} but gross shows {}.", m(round2(sum)), m(g)),
                );
            }
        }
        let hours: f64 = s.earnings.iter().filter_map(|e| e.hours).sum();
        if let Some(ht) = s.hours_total {
            if hours > 0.0 && !close(hours, ht, 0.011) {
                r.add(
                    Status::Warn,
                    "Math",
                    "Hours lines don't match total hours",
                    format!("Lines: {:.2} h; total shown: {:.2} h. Lines like unpaid time off can explain this.", hours, ht),
                );
            }
        }
        // net = gross - taxes - deductions - tips already received
        let taxes = s.federal.unwrap_or(0.0)
            + s.social_security.unwrap_or(0.0)
            + s.medicare.unwrap_or(0.0)
            + s.california.unwrap_or(0.0)
            + s.ca_sdi.unwrap_or(0.0)
            + s.other_taxes.iter().map(|x| x.current).sum::<f64>();
        let ded: f64 = s.deductions.iter().map(|x| x.current).sum();
        let tips: f64 = if s.tips_in_out { s.earnings.iter().filter(|e| e.label.to_lowercase().contains("tip")).map(|e| e.current).sum() } else { 0.0 };
        if let Some(n) = s.net {
            let expect = round2(g - taxes - ded - tips);
            if close(expect, n, 0.011) {
                r.add(
                    Status::Ok,
                    "Math",
                    "Net pay = gross − taxes − deductions",
                    format!(
                        "{} − {} taxes{}{} = {}.",
                        m(g),
                        m(round2(taxes)),
                        if ded > 0.0 { format!(" − {} deductions", m(round2(ded))) } else { String::new() },
                        if tips > 0.0 { format!(" − {} cash tips already received", m(round2(tips))) } else { String::new() },
                        m(n)
                    ),
                );
            } else {
                r.add(
                    Status::Issue,
                    "Math",
                    "Net pay doesn't add up",
                    format!(
                        "Expected {} ({} gross − {} taxes − {} deductions{}), stub shows {}. Difference: {}.",
                        m(expect),
                        m(g),
                        m(round2(taxes)),
                        m(round2(ded)),
                        if tips > 0.0 { format!(" − {} tips", m(tips)) } else { String::new() },
                        m(n),
                        m(round2(n - expect))
                    ),
                );
            }
        }

        // ---------- 3. Withholding recomputed
        let ytd_before = s.gross_ytd.map(|y| (y - g).max(0.0)).unwrap_or(0.0);
        let days = match (s.period_start, s.period_end) {
            (Some(a), Some(b)) => (b - a).num_days() + 1,
            _ => settings.period_days,
        };
        let ppy = (365.0_f64 / days.max(1) as f64).floor().max(1.0);
        let w = withhold(
            &t,
            &WithholdingInputs {
                gross: g,
                periods_per_year: ppy,
                ytd_ss_wages: ytd_before,
                ytd_medicare_wages: ytd_before,
                ca_allowances: s.ca_status.split('/').nth(1).and_then(|x| x.trim().parse().ok()).unwrap_or(settings.ca_allowances),
                fed_extra_per_period: settings.fed_extra_per_period,
                ca_extra_per_period: settings.ca_extra_per_period,
            },
        );
        let mut wrong = Vec::new();
        let mut right = Vec::new();
        let mut cmp = |name: &str, got: Option<f64>, exp: f64, rule: &str| {
            if let Some(v) = got {
                if close(v, exp, 0.02) {
                    right.push(name.to_string());
                } else {
                    wrong.push(format!("{name}: stub {}, expected {} ({rule})", m(v), m(exp)));
                }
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
                r.add(
                    Status::Ok,
                    "Withholding",
                    "Taxes withheld match the official tables",
                    format!(
                        "Checked {} against {} {} tables, biweekly. They match to the cent.",
                        right.join(", "),
                        t.year,
                        if t.verified { "official" } else { "provisional" }
                    ),
                );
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
            r.add(
                Status::Info,
                "Withholding",
                format!("Federal filing status on the stub is \"{}\"", s.fed_status),
                "You said you file Single. If that's right, consider giving payroll a new W-4 with Single checked.",
            );
        }
        if !s.ca_status.is_empty() && !s.ca_status.to_uppercase().starts_with('S') {
            r.add(
                Status::Info,
                "Withholding",
                format!("California status on the stub is \"{}\"", s.ca_status),
                "You file Single. A DE 4 with Single would make California withholding match.",
            );
        }
        if let Some(ss_ytd) = s.social_security_ytd {
            if s.gross_ytd.map(|gy| gy > t.ss_wage_base).unwrap_or(false) && ss_ytd > t.ss_wage_base * t.ss_rate + 0.05 {
                r.add(
                    Status::Issue,
                    "Withholding",
                    "Social Security withheld past the yearly cap",
                    format!("Social Security stops at {} of wages ({} max). YTD withheld is {}.", m(t.ss_wage_base), m(t.ss_wage_base * t.ss_rate), m(ss_ytd)),
                );
            }
        }
    }

    // ---------- 4. Rates and overtime
    let regular: Vec<&EarningLine> = s
        .earnings
        .iter()
        .filter(|e| {
            let l = e.label.to_lowercase();
            (l.contains("regular") || l.contains("hourly") || l == "reg") && e.rate.unwrap_or(0.0) > 0.0
        })
        .collect();
    let ot: Vec<&EarningLine> = s
        .earnings
        .iter()
        .filter(|e| {
            let l = e.label.to_lowercase();
            (l.contains("overtime") || l == "ot" || l.starts_with("ot ")) && e.rate.is_some()
        })
        .collect();
    let dt: Vec<&EarningLine> = s
        .earnings
        .iter()
        .filter(|e| {
            let l = e.label.to_lowercase();
            l.contains("double") || l == "dt"
        })
        .collect();
    for e in &regular {
        let rate = e.rate.unwrap_or(0.0);
        if rate < t.ca_min_wage - 0.001 && e.hours.unwrap_or(0.0) > 0.0 {
            r.add(
                Status::Issue,
                "Minimum wage",
                format!("{} rate {} is below California minimum wage", e.label, m(rate)),
                format!("The {} statewide minimum is {}. Huntington Beach has no higher local minimum.", t.year, m(t.ca_min_wage)),
            );
        }
    }
    if !regular.is_empty() {
        let low = regular.iter().filter(|e| e.hours.unwrap_or(0.0) > 0.0).all(|e| e.rate.unwrap_or(0.0) >= t.ca_min_wage - 0.001);
        if low {
            r.add(
                Status::Ok,
                "Minimum wage",
                "Every rate worked is at or above California minimum wage",
                format!("{} minimum: {}. No Huntington Beach or Orange County local minimum applies.", t.year, m(t.ca_min_wage)),
            );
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
                    r.add(
                        Status::Issue,
                        "Overtime",
                        format!("Overtime rate {} is less than 1.5 × {}", m(rate), m(base)),
                        format!(
                            "Should be at least {}. Shortfall on {:.2} h: {}.",
                            m(base * 1.5),
                            e.hours.unwrap_or(0.0),
                            m(round2((base * 1.5 - rate) * e.hours.unwrap_or(0.0)))
                        ),
                    );
                }
            }
        } else if worked.len() > 1 {
            r.add(Status::Warn, "Overtime", "You worked at two regular rates in this period",
                "If both rates were worked in the same week, California requires overtime at 1.5 × the weighted average of the rates for that week, not just the lower rate. Ask payroll how they calculated it.");
        }
        // bonuses / differentials must be included in the regular rate
        if s.earnings.iter().any(|e| {
            let l = e.label.to_lowercase();
            l.contains("bonus") || l.contains("differential") || l.contains("incentive")
        }) {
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
    let meal_prem = s.earnings.iter().any(|e| {
        let l = e.label.to_lowercase();
        l.contains("meal") || l.contains("rest") || l.contains("premium")
    });

    // ---------- 5. Payday timing (Labor Code 204)
    if let (Some(end), Some(pay)) = (s.period_end, s.pay_date) {
        let lag = (pay - end).num_days();
        if (0..=7).contains(&lag) {
            r.add(
                Status::Ok,
                "Payday",
                format!("Paid {lag} days after the period ended"),
                "California requires wages for a pay period to be paid within 7 calendar days after it ends (Labor Code 204(d)).",
            );
        } else if lag > 7 {
            r.add(Status::Issue, "Payday", format!("Paid {lag} days after the period ended"),
                "California generally requires payment within 7 calendar days after the pay period ends (Labor Code 204(d)). Late pay can carry penalties (Labor Code 210).");
        }
    }

    // ---------- 6. Sick leave (Labor Code 246)
    let hours_worked: f64 = s
        .earnings
        .iter()
        .filter(|e| {
            let l = e.label.to_lowercase();
            // paid time off and meal/rest/split premiums are paid hours, not hours worked
            !(l.contains("unpaid")
                || l.contains("sick")
                || l.contains("vacation")
                || l.contains("pto")
                || l.contains("holiday")
                || l.contains("meal")
                || l.contains("rest")
                || l.contains("premium")
                || l.contains("split")
                || l.contains("reporting")
                || l.contains("tip"))
        })
        .filter_map(|e| e.hours)
        .sum();
    if let Some(acc) = s.sick_accrued {
        let exp = hours_worked / 30.0;
        if acc + 0.011 >= (exp * 100.0).floor() / 100.0 {
            r.add(
                Status::Ok,
                "Sick leave",
                format!("Earned {:.2} h of sick leave", acc),
                format!("At least 1 hour per 30 hours worked: {:.2} h ÷ 30 = {:.2} h (Labor Code 246(b)).", hours_worked, exp),
            );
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
        let prev = others
            .iter()
            .filter(|o| !o.deleted)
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
                    r.add(
                        Status::Ok,
                        "Year to date",
                        format!("YTD totals carry forward correctly from the {} stub", pdate.format("%-m/%-d")),
                        "Previous YTD + this period = this YTD for gross, every tax, net and sick leave.",
                    );
                } else {
                    r.add(
                        Status::Warn,
                        "Year to date",
                        format!("Some YTD totals don't follow from the {} stub", pdate.format("%-m/%-d")),
                        format!("{}. Small differences can come from corrections or a paycheck between these two that you haven't uploaded.", bad.join("; ")),
                    );
                }
            }
            if let Some(g) = gap {
                if g > 1 {
                    r.add(
                        Status::Info,
                        "Year to date",
                        "There's a gap between this stub and your previous one",
                        format!("{} days between the previous period's end and this one's start. Upload the missing stub for a complete check.", g - 1),
                    );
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
            r.add(
                Status::Info,
                "Your shifts",
                "No logged shifts in this pay period",
                "Log your shifts in the app and future reviews will compare your hours and pay line by line.",
            );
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
                    mm.regular_hours,
                    mm.overtime_hours,
                    mm.double_time_hours,
                    mm.hours,
                    m(mm.wages),
                    stub_reg,
                    stub_ot,
                    stub_dt,
                    stub_reg + stub_ot + stub_dt
                );
                if diff_h.abs() <= 0.1 && (mm.overtime_hours + mm.double_time_hours - stub_ot - stub_dt).abs() <= 0.1 {
                    r.add(Status::Ok, "Your shifts", "Hours match your logged shifts", detail);
                } else if diff_h < -0.1 {
                    r.add(
                        Status::Warn,
                        "Your shifts",
                        format!("Stub shows {:.2} h fewer than you logged", -diff_h),
                        format!(
                            "{detail} At {} that's about {}. Compare with your clock-out slips and ask payroll if your log is right.",
                            m(settings.base_rate),
                            m(round2(-diff_h * settings.base_rate))
                        ),
                    );
                } else if mm.overtime_hours + mm.double_time_hours > stub_ot + stub_dt + 0.1 {
                    r.add(
                        Status::Warn,
                        "Your shifts",
                        "Your log has more overtime than the stub",
                        format!("{detail} California counts overtime per day (over 8 h, 2× over 12 h) and per week (over 40 h). Check your days over 8 hours."),
                    );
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
    let rank = |s: &Status| match s {
        Status::Issue => 0,
        Status::Warn => 1,
        Status::Ok => 2,
        Status::Info => 3,
    };
    let mut checks = r.0;
    checks.sort_by_key(|c| rank(&c.status));
    Review { checks, ok, warnings, issues, headline }
}

// ------------------------------------------------------------------ estimate vs actual

/// One line of the side-by-side: what your logged days add up to vs the stub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareRow {
    pub segment: String,
    /// "hours" or "money"
    pub unit: String,
    pub estimate: Option<f64>,
    pub actual: Option<f64>,
    /// actual − estimate
    pub diff: Option<f64>,
    /// "match" (green), "minor" (yellow), "major" (red), "info" (no verdict)
    pub status: String,
    pub note: String,
}

/// Whether something you logged also shows up on the stub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Accounted {
    pub item: String,
    pub in_log: String,
    pub on_stub: String,
    /// "ok", "warn", "issue", "info"
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareDay {
    pub date: NaiveDate,
    pub hours: f64,
    pub regular_hours: f64,
    pub overtime_hours: f64,
    pub double_time_hours: f64,
    pub gross: f64,
    pub cash_tips: f64,
    pub card_tips: f64,
    pub net_check: f64,
    pub checkout_slip: bool,
    pub clockout_slip: bool,
    pub flags: Vec<String>,
    /// Punch times, one entry per shift: "10:02 AM–7:30 PM (meal 2:00–2:30 PM)".
    #[serde(default)]
    pub punches: Vec<String>,
    /// Unpaid break minutes that day.
    #[serde(default)]
    pub break_minutes: f64,
}

fn clock(t: NaiveDateTime) -> String {
    t.format("%-I:%M %p").to_string()
}

/// "12:00–12:30 PM" (one AM/PM when both ends share it).
fn span(a: NaiveDateTime, b: Option<NaiveDateTime>) -> String {
    match b {
        Some(b) if a.format("%p").to_string() == b.format("%p").to_string() => format!("{}–{}", a.format("%-I:%M"), clock(b)),
        Some(b) => format!("{}–{}", clock(a), clock(b)),
        None => format!("{}–open", clock(a)),
    }
}

/// "8:30 AM–6:15 PM" plus a second line "break 12:00–12:30 PM" when there were breaks.
fn punch_text(x: &Shift) -> String {
    let mut s = format!("{}–{}", clock(x.clock_in), x.clock_out.map(clock).unwrap_or_else(|| "open".into()));
    let br: Vec<String> = x.breaks.iter().map(|b| span(b.start, b.end)).collect();
    if !br.is_empty() {
        s.push_str(&format!("\nbreak {}", br.join(", ")));
    }
    s
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Comparison {
    pub period_start: Option<NaiveDate>,
    pub period_end: Option<NaiveDate>,
    pub pay_date: Option<NaiveDate>,
    pub logged_days: usize,
    pub estimate_net: f64,
    pub actual_net: Option<f64>,
    pub estimate_gross: f64,
    pub actual_gross: Option<f64>,
    pub headline: String,
    /// "match", "minor" or "major": the overall color
    pub status: String,
    pub rows: Vec<CompareRow>,
    pub accounted: Vec<Accounted>,
    pub flags: Vec<Check>,
    pub net_explained: Vec<String>,
    pub days: Vec<CompareDay>,
    pub red: usize,
    pub yellow: usize,
    /// Sum of the priced red (ACTION) items: the estimated amount owed.
    #[serde(default)]
    pub owed_total: f64,
}

#[derive(Default)]
struct StubBuckets {
    reg_h: f64,
    reg_amt: f64,
    ot_h: f64,
    ot_amt: f64,
    dt_h: f64,
    dt_amt: f64,
    cash_tips: f64,
    card_tips: f64,
    premium_amt: f64,
    premium_h: f64,
    sick_pay_h: f64,
    other: Vec<(String, f64)>,
    rates: Vec<f64>,
    tip_pool: bool,
}

fn bucket(s: &Paystub) -> StubBuckets {
    let mut b = StubBuckets::default();
    for e in &s.earnings {
        let l = e.label.to_lowercase();
        let h = e.hours.unwrap_or(0.0);
        if l.contains("tip") {
            if l.contains("pool") || l.contains("share") {
                b.tip_pool = true;
            }
            if l.contains("charge") || l.contains("credit") || l.contains("card") || l.contains("cc ") || l.starts_with("cc") || l.contains("paid") {
                b.card_tips += e.current;
            } else {
                b.cash_tips += e.current;
            }
        } else if l.contains("double") || l == "dt" {
            b.dt_h += h;
            b.dt_amt += e.current;
        } else if l.contains("overtime") || l == "ot" || l.starts_with("ot ") {
            b.ot_h += h;
            b.ot_amt += e.current;
        } else if l.contains("meal") || l.contains("rest") || l.contains("premium") || l.contains("split") || l.contains("reporting") {
            b.premium_amt += e.current;
            b.premium_h += h;
        } else if l.contains("sick") || l.contains("pto") || l.contains("vacation") || l.contains("holiday") {
            b.sick_pay_h += h;
            b.other.push((e.label.clone(), e.current));
        } else if l.contains("regular") || l.contains("hourly") || l == "reg" {
            b.reg_h += h;
            b.reg_amt += e.current;
            if h > 0.0 {
                if let Some(r) = e.rate {
                    b.rates.push(r);
                }
            }
        } else if l.contains("unpaid") {
            // informational line, no pay
        } else if e.current != 0.0 {
            b.other.push((e.label.clone(), e.current));
        }
    }
    b
}

fn row(segment: &str, unit: &str, est: Option<f64>, act: Option<f64>, note: impl Into<String>) -> CompareRow {
    let diff = match (est, act) {
        (Some(e), Some(a)) => Some(if unit == "hours" { ((a - e) * 100.0).round() / 100.0 } else { round2(a - e) }),
        _ => None,
    };
    let status = match (diff, act) {
        (Some(d), Some(a)) => {
            let ad = d.abs();
            if unit == "hours" {
                if ad <= 0.05 {
                    "match"
                } else if ad <= 0.25 {
                    "minor"
                } else {
                    "major"
                }
            } else if ad <= 0.05 {
                "match"
            } else if ad <= (a.abs() * 0.01).max(2.0) {
                "minor"
            } else {
                "major"
            }
        }
        _ => "info",
    };
    CompareRow { segment: segment.into(), unit: unit.into(), estimate: est, actual: act, diff, status: status.into(), note: note.into() }
}

/// Compare your logged days for the stub's pay period with what the stub paid.
pub fn compare(stub: &Paystub, settings: &Settings, shifts: &[Shift]) -> Comparison {
    let s = stub;
    let mut flags = R(Vec::new());
    let mut accounted = Vec::new();
    let (Some(a), Some(b)) = (s.period_start, s.period_end) else {
        return Comparison {
            period_start: s.period_start,
            period_end: s.period_end,
            pay_date: s.pay_date,
            logged_days: 0,
            estimate_net: 0.0,
            actual_net: s.net,
            estimate_gross: 0.0,
            actual_gross: s.gross,
            headline: "Add the pay period dates to this stub to compare it with your log".into(),
            status: "minor".into(),
            rows: vec![],
            accounted,
            flags: vec![],
            net_explained: vec![],
            days: vec![],
            red: 0,
            yellow: 0,
            owed_total: 0.0,
        };
    };
    let year = chrono::Datelike::year(&s.pay_date.unwrap_or(b));
    let t = tables_for_year(year);

    // ---- your estimate for exactly this period
    let mut st = settings.clone();
    st.period_anchor = a;
    st.period_days = (b - a).num_days() + 1;
    st.baseline = None;
    let now = NaiveDateTime::new(b + Duration::days(1), chrono::NaiveTime::MIN);
    let in_period: Vec<&Shift> = shifts.iter().filter(|x| !x.deleted && x.clock_in.date() >= a && x.clock_in.date() <= b).collect();
    let rep = compute(&st, shifts, now);
    let est = rep.periods.iter().find(|p| p.start == a).map(|p| p.money.clone()).unwrap_or_default();
    let rate = settings.base_rate;

    let days: Vec<CompareDay> = rep
        .days
        .iter()
        .rev()
        .filter(|d| d.date >= a && d.date <= b)
        .map(|d| {
            let sh: Vec<&&Shift> = in_period.iter().filter(|x| x.clock_in.date() == d.date).collect();
            CompareDay {
                date: d.date,
                hours: d.money.hours,
                regular_hours: d.money.regular_hours,
                overtime_hours: d.money.overtime_hours,
                double_time_hours: d.money.double_time_hours,
                gross: d.money.gross,
                cash_tips: d.money.tips,
                card_tips: d.money.card_tips,
                net_check: d.money.net_check,
                checkout_slip: sh.iter().any(|x| x.photos.iter().any(|p| p.kind == "checkout")),
                clockout_slip: sh.iter().any(|x| x.photos.iter().any(|p| p.kind == "clockout")),
                flags: d.flags.clone(),
                punches: {
                    let mut v = sh.clone();
                    v.sort_by_key(|x| x.clock_in);
                    v.iter().map(|x| punch_text(x)).collect()
                },
                break_minutes: sh.iter().flat_map(|x| x.breaks.iter()).filter_map(|b| b.end.map(|e| (e - b.start).num_minutes() as f64)).sum::<f64>() + 0.0,
            }
        })
        .collect();

    let bk = bucket(s);
    let deductions: f64 = s.deductions.iter().map(|x| x.current).sum();
    let other_taxes: f64 = s.other_taxes.iter().map(|x| x.current).sum();
    let other_pay: f64 = bk.other.iter().map(|x| x.1).sum();

    // ---- side-by-side rows
    let mut rows = vec![
        row("Regular hours", "hours", Some(est.regular_hours), Some(bk.reg_h), ""),
        row("Overtime hours (1.5×)", "hours", Some(est.overtime_hours), Some(bk.ot_h), ""),
        row("Double-time hours (2×)", "hours", Some(est.double_time_hours), Some(bk.dt_h), ""),
        row(
            "Total hours worked",
            "hours",
            Some(est.hours),
            Some(bk.reg_h + bk.ot_h + bk.dt_h),
            "The log uses exact punch minutes; stub hours are rounded to 2 decimals.",
        ),
        row("Regular pay", "money", Some(round2(est.regular_hours * rate)), Some(bk.reg_amt), ""),
        row("Overtime pay", "money", Some(round2(est.overtime_hours * rate * 1.5)), Some(bk.ot_amt), ""),
        row("Double-time pay", "money", Some(round2(est.double_time_hours * rate * 2.0)), Some(bk.dt_amt), ""),
        row("Meal/rest premiums", "money", Some(est.premiums), Some(bk.premium_amt), ""),
        row("Declared cash tips", "money", Some(est.tips), Some(bk.cash_tips), "Taxed, then deducted from net pay (already received in cash)."),
        row("Credit-card tips", "money", Some(est.card_tips), Some(bk.card_tips), "Paid through payroll in the check."),
    ];
    if other_pay != 0.0 {
        rows.push(row(
            "Other pay (sick, PTO…)",
            "money",
            Some(0.0),
            Some(round2(other_pay)),
            bk.other.iter().map(|x| x.0.clone()).collect::<Vec<_>>().join(", "),
        ));
    }
    rows.push(row("Gross pay", "money", Some(est.gross), s.gross, ""));
    let w = &est.withholding;
    rows.push(row("Federal withholding", "money", Some(w.federal), s.federal, ""));
    rows.push(row("Social Security", "money", Some(w.social_security), s.social_security, ""));
    rows.push(row("Medicare", "money", Some(w.medicare), s.medicare, ""));
    rows.push(row("California withholding", "money", Some(w.california), s.california, ""));
    rows.push(row("CA SDI", "money", Some(w.ca_sdi), s.ca_sdi, ""));
    if other_taxes != 0.0 {
        rows.push(row(
            "Other taxes",
            "money",
            Some(0.0),
            Some(round2(other_taxes)),
            s.other_taxes.iter().map(|x| x.label.clone()).collect::<Vec<_>>().join(", "),
        ));
    }
    if deductions != 0.0 {
        rows.push(row("Deductions", "money", Some(0.0), Some(round2(deductions)), s.deductions.iter().map(|x| x.label.clone()).collect::<Vec<_>>().join(", ")));
    }
    rows.push(row("Net pay (deposit)", "money", Some(est.net_check), s.net, ""));
    rows.push(row("Sick leave earned", "hours", Some(est.sick_hours_accrued), s.sick_accrued, ""));

    // ---- what explains the net difference
    let mut net_explained = Vec::new();
    if let (Some(an), Some(ag)) = (s.net, s.gross) {
        let dn = round2(an - est.net_check);
        if dn.abs() > 0.05 {
            let dg = round2(ag - est.gross);
            let act_tax = s.federal.unwrap_or(0.0)
                + s.social_security.unwrap_or(0.0)
                + s.medicare.unwrap_or(0.0)
                + s.california.unwrap_or(0.0)
                + s.ca_sdi.unwrap_or(0.0)
                + other_taxes;
            let dt = round2(act_tax - est.taxes);
            let dtip = round2((if s.tips_in_out { bk.cash_tips } else { 0.0 }) - est.tips);
            if dg.abs() > 0.005 {
                net_explained.push(format!("Gross pay {}{}", if dg > 0.0 { "+" } else { "−" }, m(dg.abs())));
            }
            if dt.abs() > 0.005 {
                net_explained.push(format!(
                    "Taxes {}{} (net {}{})",
                    if dt > 0.0 { "+" } else { "−" },
                    m(dt.abs()),
                    if dt > 0.0 { "−" } else { "+" },
                    m(dt.abs())
                ));
            }
            if deductions.abs() > 0.005 {
                net_explained.push(format!("Deductions −{} (net −{})", m(deductions), m(deductions)));
            }
            if dtip.abs() > 0.005 {
                net_explained.push(format!("Cash tips taken back out {}{}", if dtip > 0.0 { "+" } else { "−" }, m(dtip.abs())));
            }
            let left = round2(dn - (dg - dt - deductions - dtip));
            if left.abs() > 0.02 {
                net_explained.push(format!("Unexplained: {}", m(left)));
            }
        }
    }

    // ---- items accounted for
    let ld = days.len();
    let co = days.iter().filter(|d| d.checkout_slip).count();
    let cl = days.iter().filter(|d| d.clockout_slip).count();
    accounted.push(Accounted {
        item: "Days worked".into(),
        in_log: format!("{ld} day{}", if ld == 1 { "" } else { "s" }),
        on_stub: format!("{:.2} h paid", bk.reg_h + bk.ot_h + bk.dt_h),
        status: if ld == 0 { "warn".into() } else { "info".into() },
    });
    accounted.push(Accounted {
        item: "Checkout slips".into(),
        in_log: format!("{co} of {ld} days"),
        on_stub: "—".into(),
        status: if co < ld { "warn".into() } else { "ok".into() },
    });
    accounted.push(Accounted {
        item: "Clock-out slips".into(),
        in_log: format!("{cl} of {ld} days"),
        on_stub: "—".into(),
        status: if cl < ld { "warn".into() } else { "ok".into() },
    });
    let acc = |item: &str, e: f64, a: f64, money: bool| -> Accounted {
        let fmt = |v: f64| if money { m(v) } else { format!("{:.2} h", v) };
        let st = if e.abs() < 0.005 && a.abs() < 0.005 {
            "info"
        } else if (e - a).abs() <= 0.05 {
            "ok"
        } else if e > a {
            "issue"
        } else {
            "warn"
        };
        Accounted { item: item.into(), in_log: fmt(e), on_stub: fmt(a), status: st.into() }
    };
    accounted.push(acc("Overtime hours", est.overtime_hours, bk.ot_h, false));
    accounted.push(acc("Double-time hours", est.double_time_hours, bk.dt_h, false));
    accounted.push(acc("Cash tips declared", est.tips, bk.cash_tips, true));
    accounted.push(acc("Credit-card tips", est.card_tips, bk.card_tips, true));
    let logged_prem_h: f64 = in_period.iter().map(|x| x.premium_hours).sum();
    let flagged_meal_days: Vec<&CompareDay> = days.iter().filter(|d| d.flags.iter().any(|f| f.contains("premium"))).collect();
    accounted.push(Accounted {
        item: "Meal/rest premiums".into(),
        in_log: format!("{} recorded · {} day(s) flagged", logged_prem_h, flagged_meal_days.len()),
        on_stub: if bk.premium_amt > 0.0 { m(bk.premium_amt) } else { "none".into() },
        status: if (logged_prem_h > 0.0 || !flagged_meal_days.is_empty()) && bk.premium_amt <= 0.0 {
            "issue".into()
        } else if bk.premium_amt > 0.0 {
            "ok".into()
        } else {
            "info".into()
        },
    });
    accounted.push(Accounted {
        item: "Sick leave earned".into(),
        in_log: format!("{:.2} h", est.sick_hours_accrued),
        on_stub: s.sick_accrued.map(|v| format!("{v:.2} h")).unwrap_or("not shown".into()),
        status: match s.sick_accrued {
            Some(v) if v + 0.05 < (est.sick_hours_accrued * 100.0).floor() / 100.0 => "warn".into(),
            Some(_) => "ok".into(),
            None => "warn".into(),
        },
    });

    // ---- payroll-expert flags (yellow = warn, red = issue)
    if ld == 0 {
        flags
            .add(
                Status::Warn,
                "Coverage",
                "No shifts logged for this pay period",
                "Log each shift (clock in/out and your checkout) and this section will compare every segment.",
            )
            .pay(
                "No time log for this pay period",
                "The employee has no shifts recorded for this period, so the paystub could not be compared with a time log.",
            );
    } else {
        let paid_h = bk.reg_h + bk.ot_h + bk.dt_h;
        let gap = est.hours - paid_h;
        // Non-overlapping pricing (see Check::amount): straight time here,
        // overtime/double-time premiums in their own flags below.
        let gap_value = round2(gap * rate);
        let d_ot = est.overtime_hours - bk.ot_h;
        let d_dt = est.double_time_hours - bk.dt_h;
        let ot_prem = round2(d_ot * rate * 0.5);
        // if double time was paid as overtime, the OT premium difference is negative: net it here
        let dt_prem = round2(d_dt * rate + if ot_prem < 0.0 { ot_prem } else { 0.0 });
        if gap > 0.25 {
            flags.add(Status::Issue, "Hours", format!("{:.2} h you logged weren't paid", gap),
                format!("Logged {:.2} h, stub paid {:.2} h, worth about {} at straight time (any overtime premium on them is listed separately). Common causes: a missed punch, time edited in the POS, a break auto-deducted that you didn't take, or rounding. Match your clock-out slips against the stub and ask payroll for a correction. California requires paying all hours worked (Labor Code 1194, 1197).", est.hours, paid_h, m(gap_value)))
                .owed(gap_value)
                .pay(format!("Hours worked not paid: {:.2} h", gap),
                    format!("The employee's time log shows {:.2} h worked; the paystub pays {:.2} h. Estimated value: {} at straight time (overtime premiums on these hours are listed separately). Punch times for each day are in the daily time log. Requested: compare with the timekeeping/POS punch records and pay any unpaid time (Lab. Code §§ 1194, 1197).", est.hours, paid_h, m(gap_value)));
        } else if gap > 0.05 {
            flags.add(Status::Warn, "Hours", format!("{:.2} h less paid than logged", gap),
                "A few minutes' difference usually means punch rounding. California allows rounding only if it's neutral over time, and courts have increasingly rejected it when exact punch times are recorded. Keep watching: if it's always in the employer's favor, raise it.")
                .owed(gap_value)
                .pay(format!("Paid hours {:.2} h below logged hours", gap),
                    format!("Logged {:.2} h vs. {:.2} h paid. The difference is consistent with punch rounding. Requested: confirm the rounding policy, and that it is neutral over time or that time is paid to the minute.", est.hours, paid_h));
        } else if gap < -0.25 {
            flags
                .add(
                    Status::Warn,
                    "Hours",
                    format!("Stub paid {:.2} h more than you logged", -gap),
                    "You may have a shift that isn't in your log, or a corrected punch. Add any missing shifts so your estimates stay accurate.",
                )
                .pay(
                    format!("Paystub pays {:.2} h more than the time log", -gap),
                    "The employee will check for a shift missing from their log. No action requested unless the timekeeping record differs.",
                );
        } else {
            flags
                .add(Status::Ok, "Hours", "Paid hours match your log", format!("{:.2} h logged vs {:.2} h paid.", est.hours, paid_h))
                .pay("Paid hours match the time log", format!("{:.2} h logged vs. {:.2} h paid.", est.hours, paid_h));
        }

        let ot_days: Vec<String> = days
            .iter()
            .filter(|d| d.overtime_hours > 0.0 || d.double_time_hours > 0.0)
            .map(|d| format!("{} ({:.2} h)", d.date.format("%a %-m/%-d"), d.hours))
            .collect();
        if est.overtime_hours > bk.ot_h + 0.1 {
            flags.add(Status::Issue, "Overtime", format!("{:.2} h of overtime in your log isn't on the stub", est.overtime_hours - bk.ot_h),
                format!("California pays 1.5× after 8 h in a day as well as after 40 h in a week. Days over 8 h in your log: {}. The missing half-time premium is about {} (the straight-time part is in the hours line).", if ot_days.is_empty() { "none".into() } else { ot_days.join(", ") }, m(ot_prem)))
                .owed(ot_prem)
                .pay(format!("Overtime not paid: {:.2} h", est.overtime_hours - bk.ot_h),
                    format!("Lab. Code § 510 requires 1.5× pay for hours over 8 in a workday and over 40 in a workweek. Time log: {:.2} OT hours; paystub: {:.2}. Days over 8 h: {}. Estimated underpayment of the half-time premium: {} (straight time for any unpaid hours is in the hours item). Requested: recompute overtime by workday.", est.overtime_hours, bk.ot_h, if ot_days.is_empty() { "none".into() } else { ot_days.join(", ") }, m(ot_prem)));
        } else if bk.ot_h > est.overtime_hours + 0.1 {
            flags
                .add(Status::Info, "Overtime", "Stub has more overtime than your log", "Usually means an unlogged shift or a longer day than you recorded.")
                .pay("Paystub has more overtime than the time log", "No action requested.");
        } else if est.overtime_hours > 0.0 {
            flags.add(Status::Ok, "Overtime", "Overtime hours match your log", ot_days.join(", ")).pay("Overtime hours match the time log", ot_days.join(", "));
        }
        if est.double_time_hours > bk.dt_h + 0.05 {
            let dt_days: Vec<String> = days.iter().filter(|d| d.double_time_hours > 0.0).map(|d| d.date.format("%a %-m/%-d").to_string()).collect();
            flags.add(Status::Issue, "Overtime", format!("{:.2} h of double time not paid", est.double_time_hours - bk.dt_h),
                format!("2× applies after 12 h in a day, and after 8 h on the 7th straight day of a workweek. Days: {}. The unpaid double-time premium (above straight time) is about {}.", dt_days.join(", "), m(dt_prem)))
                .owed(dt_prem)
                .pay(format!("Double time not paid: {:.2} h", est.double_time_hours - bk.dt_h),
                    format!("Lab. Code § 510 requires 2× pay for hours over 12 in a workday and over 8 on the 7th consecutive workday. Days: {}. Estimated unpaid double-time premium (above straight time; net of any overtime paid on these hours): {}. Requested: recompute double time for these days.", dt_days.join(", "), m(dt_prem)));
        }
    }

    // pay rate
    let rates: Vec<f64> = bk.rates.clone();
    if let Some(&r0) = rates.iter().max_by(|x, y| x.partial_cmp(y).unwrap()) {
        if (r0 - rate).abs() > 0.004 {
            flags
                .add(
                    if r0 < rate { Status::Issue } else { Status::Warn },
                    "Rate",
                    format!("Stub pays {}/h; your app rate is {}/h", m(r0), m(rate)),
                    if r0 < rate {
                        "If you were promised the higher rate, ask payroll when it takes effect. Otherwise update your rate in Settings.".to_string()
                    } else {
                        "Looks like a raise. Update your base rate in Settings so daily estimates match.".to_string()
                    },
                )
                .pay(
                    format!("Hourly rate on stub ({}) differs from the employee's rate ({})", m(r0), m(rate)),
                    if r0 < rate {
                        "Requested: confirm the employee's current rate of pay and the effective date of any change."
                    } else {
                        "The employee will update their records. No action needed if the stub rate is current."
                    },
                );
        }
    }

    // tips
    if (est.tips - bk.cash_tips).abs() > 1.0 {
        flags.add(Status::Warn, "Tips", format!("Cash tips: you logged {}, payroll recorded {}", m(est.tips), m(bk.cash_tips)),
            "Check your checkout slips. Under-reported tips lower your Social Security and disability credit and can create IRS problems. Over-reported tips mean extra tax. Report tips to your employer by the 10th of the next month if they're $20 or more (IRS Form 4070).")
            .pay(format!("Declared cash tips differ: time log {}, payroll {}", m(est.tips), m(bk.cash_tips)), "Requested: confirm the cash tips entered for this period against the employee's checkout slips and tip reports (IRS Form 4070).");
    }
    if est.card_tips > bk.card_tips + 1.0 {
        flags.add(Status::Issue, "Tips", format!("{} of credit-card tips not on this check", m(round2(est.card_tips - bk.card_tips))),
            "California requires charged tips to be paid to you no later than the next regular payday after the customer paid (Labor Code 351). The employer can't take a fee or cut. If they're on the next check, that's fine.")
            .owed(est.card_tips - bk.card_tips)
            .pay(format!("Credit-card tips not on this check: {}", m(round2(est.card_tips - bk.card_tips))),
                format!("Checkout slips show {} in charged tips; the paystub shows {}. Lab. Code § 351 requires charged tips to be paid no later than the next regular payday after the customer paid, without deducting processing fees. Requested: confirm when these tips will be paid.", m(est.card_tips), m(bk.card_tips)));
    } else if bk.card_tips > est.card_tips + 1.0 {
        flags
            .add(
                Status::Info,
                "Tips",
                "Stub has more card tips than your log",
                "Add the credit-card tips from your checkout slips to your shifts so estimates include them.",
            )
            .pay("Paystub has more card tips than the time log", "No action requested.");
    }
    if bk.tip_pool {
        flags.add(Status::Warn, "Tips", "Tip pool / tip share on the stub",
            "Tip pools are legal in California. An employer's \"agent\" (someone with authority to hire, fire, or supervise and direct other employees) can't share in one (Labor Code 350-351). Shift supervisors who mostly do the same service work have been allowed to participate (Chau v. Starbucks, 2009), and federal rules bar only true managers. Whether you qualify depends on your actual duties.")
            .pay("Tip pool share paid to a shift supervisor", "Lab. Code § 351 bars an employer's agents (those with authority to hire, discharge, or supervise and direct employees) from sharing in a tip pool; shift supervisors who primarily perform service work may participate (Chau v. Starbucks Corp., 2009). Under federal law (29 U.S.C. § 203(m)(2)(B)), managers and supervisors meeting the executive-duties test may not keep employees' tips. Requested: confirm the employee's eligibility given their actual duties.");
    }

    // premiums
    if !flagged_meal_days.is_empty() && bk.premium_amt <= 0.0 {
        let list: Vec<String> = flagged_meal_days.iter().map(|d| d.date.format("%a %-m/%-d").to_string()).collect();
        flags.add(Status::Issue, "Breaks", format!("{} possible meal premium{} not paid", flagged_meal_days.len(), if flagged_meal_days.len() == 1 { "" } else { "s" }),
            format!("Your log shows a missing, late (after the 5th hour) or short meal break on {}. Each of those days is owed 1 hour of pay ({}) unless you validly waived the meal (Labor Code 226.7, 512). Only one meal premium per day.", list.join(", "), m(rate)))
            .pay(format!("Meal period premiums not paid: {} day{}", flagged_meal_days.len(), if flagged_meal_days.len() == 1 { "" } else { "s" }),
                format!("The time log shows a missing, late (after the end of the 5th hour) or short (under 30 min) meal period on {}. One additional hour of pay at the regular rate of compensation is owed for each day unless a valid waiver applies (Lab. Code §§ 226.7, 512). Estimated: {}. Requested: review the punch records and pay the premiums owed.", list.join(", "), m(flagged_meal_days.len() as f64 * rate)))
                .owed(flagged_meal_days.len() as f64 * rate);
    } else if logged_prem_h > 0.0 && bk.premium_amt <= 0.0 {
        flags.add(Status::Issue, "Breaks", format!("{logged_prem_h} premium hour(s) you recorded aren't on the stub"), format!("About {} owed.", m(logged_prem_h * rate)))
            .pay(format!("Recorded premium hours not paid: {logged_prem_h} h"), format!("The employee recorded {logged_prem_h} meal/rest premium hour(s) this period, but none are on the paystub. Estimated: {} (Lab. Code § 226.7). Requested: confirm and pay.", m(logged_prem_h * rate)))
            .owed(logged_prem_h * rate);
    }

    // split shifts / short shifts
    for d in &days {
        let sh: Vec<&&Shift> = in_period.iter().filter(|x| x.clock_in.date() == d.date).collect();
        // unpaid gaps between worked intervals that day (between punches, or a long break within one shift)
        let mut v: Vec<(NaiveDateTime, NaiveDateTime)> = sh.iter().filter(|x| x.clock_out.is_some()).flat_map(|x| crate::work_intervals(x, now)).collect();
        v.sort();
        let gap_h = v.windows(2).map(|w| (w[1].0 - w[0].1).num_minutes() as f64 / 60.0).fold(0.0, f64::max);
        let separate_punches = sh.len() >= 2;
        {
            if gap_h > 1.0 {
                let owed =
                    (t.ca_min_wage * (d.hours + 1.0) - (d.regular_hours * rate + d.overtime_hours * rate * 1.5 + d.double_time_hours * rate * 2.0)).max(0.0);
                if owed > 0.005 && !separate_punches {
                    flags.add(Status::Warn, "Split shift", format!("{:.1} h unpaid break on {}: possible split shift", gap_h, d.date.format("%a %-m/%-d")),
                        format!("An unpaid break longer than an hour that the employer scheduled (not a meal period you chose to extend) makes it a split shift, owed about {} that day (IWC Wage Order 5, §4(C)).", m(round2(owed))))
                        .owed(owed)
                        .pay(format!("Possible split shift on {}: {}", d.date.format("%a %-m/%-d"), m(round2(owed))), format!("The time log shows a {:.1} h unpaid break within the shift. If the break was set by the employer rather than a bona fide meal period, IWC Wage Order 5 § 4(C) requires one hour at minimum wage, less pay above minimum wage for the day. Requested: confirm whether this was a scheduled split.", gap_h));
                } else if owed > 0.005 {
                    flags.add(Status::Issue, "Split shift", format!("Split shift on {} may be owed {}", d.date.format("%a %-m/%-d"), m(round2(owed))), "California's split-shift premium: 1 hour at minimum wage, reduced by what you earned above minimum that day (IWC Wage Order 5, §4(C)).")
                        .owed(owed)
                        .pay(format!("Split-shift premium on {}: {}", d.date.format("%a %-m/%-d"), m(round2(owed))), format!("Two work periods separated by {:.1} h. IWC Wage Order 5 § 4(C) requires one hour at minimum wage, less pay above minimum wage for the day. Requested: pay the premium or explain why it doesn't apply.", gap_h));
                } else {
                    flags
                        .add(
                            Status::Info,
                            "Split shift",
                            format!("Split shift on {} ({:.1} h gap)", d.date.format("%a %-m/%-d"), gap_h),
                            "At your rate, the split-shift premium is already covered by what you earn above minimum wage, so nothing extra is owed.",
                        )
                        .pay(
                            format!("Split shift on {} ({:.1} h gap)", d.date.format("%a %-m/%-d"), gap_h),
                            "Premium covered by pay above minimum wage. No action requested.",
                        );
                }
            }
        }
        if d.hours > 0.0 && d.hours < 2.0 && sh.len() == 1 {
            flags.add(Status::Info, "Reporting time", format!("Short shift on {} ({:.2} h)", d.date.format("%a %-m/%-d"), d.hours),
                "If you were scheduled for longer and sent home early, California reporting-time pay may apply: half the scheduled hours, at least 2 and at most 4 hours (Wage Order 5, §5).")
                .pay(format!("Short shift on {} ({:.2} h)", d.date.format("%a %-m/%-d"), d.hours), "Noted in case the employee was sent home before half the scheduled shift. Reporting-time pay may apply (Wage Order 5 § 5).");
        }
    }

    // deductions a restaurant payroll auditor looks at
    for dd in &s.deductions {
        let l = dd.label.to_lowercase();
        if ["short", "shortage", "walk", "breakage", "broken", "comp", "dine", "till", "drawer"].iter().any(|k| l.contains(k)) {
            flags.add(Status::Issue, "Deductions", format!("{} deduction ({})", dd.label, m(dd.current)),
                "California generally prohibits deducting cash-register shortages, breakage, walkouts or comps from your pay unless caused by dishonesty, willful act or gross negligence (Wage Order 5, §8; Labor Code 221).")
                .owed(dd.current)
                .pay(format!("Deduction for {}: {}", dd.label, m(dd.current)), "Wage Order 5 § 8 and Lab. Code § 221 prohibit deductions for cash shortages, breakage or loss unless caused by a dishonest or willful act or gross negligence. Requested: provide the basis for this deduction or refund it.");
        } else if l.contains("uniform") || l.contains("apron") || l.contains("shoe") {
            flags.add(Status::Issue, "Deductions", format!("{} deduction ({})", dd.label, m(dd.current)),
                "If a uniform is required, the employer must provide and maintain it (Wage Order 5, §9; Labor Code 2802).")
                .owed(dd.current)
                .pay(format!("Deduction for {}: {}", dd.label, m(dd.current)), "When a uniform is required, the employer must provide and maintain it (Wage Order 5 § 9; Lab. Code § 2802). Requested: refund the deduction or explain it.");
        } else if l.contains("meal") || l.contains("food") {
            flags.add(Status::Warn, "Deductions", format!("{} deduction ({})", dd.label, m(dd.current)),
                "Meal deductions require your voluntary written agreement, must be for meals actually eaten, and can't exceed the state's meal credit (Wage Order 5, §10).")
                .pay(format!("Meal deduction: {}", m(dd.current)), "Requested: provide the employee's voluntary written meal agreement, and confirm the deduction is within the Wage Order 5 § 10 meal credit.");
        } else {
            flags
                .add(
                    Status::Info,
                    "Deductions",
                    format!("{} ({})", dd.label, m(dd.current)),
                    "Not in your estimate. Make sure you authorized it in writing (Labor Code 224).",
                )
                .pay(
                    format!("Deduction: {} {}", dd.label, m(dd.current)),
                    "Not in the employee's estimate. Please confirm it is authorized in writing (Lab. Code § 224).",
                );
        }
    }

    // taxes: are differences explained by the gross difference?
    if let Some(g) = s.gross {
        let ytd_before = s.gross_ytd.map(|y| (y - g).max(0.0)).unwrap_or(0.0);
        let on_actual = withhold(
            &t,
            &WithholdingInputs {
                gross: g,
                periods_per_year: (365.0_f64 / st.period_days as f64).floor().max(1.0),
                ytd_ss_wages: ytd_before,
                ytd_medicare_wages: ytd_before,
                ca_allowances: s.ca_status.split('/').nth(1).and_then(|x| x.trim().parse().ok()).unwrap_or(settings.ca_allowances),
                fed_extra_per_period: settings.fed_extra_per_period,
                ca_extra_per_period: settings.ca_extra_per_period,
            },
        );
        let pairs = [
            ("Federal", s.federal, on_actual.federal),
            ("Social Security", s.social_security, on_actual.social_security),
            ("Medicare", s.medicare, on_actual.medicare),
            ("California", s.california, on_actual.california),
            ("CA SDI", s.ca_sdi, on_actual.ca_sdi),
        ];
        let unexplained: Vec<String> =
            pairs.iter().filter_map(|(n, a, e)| a.filter(|a| !close(*a, *e, 0.02)).map(|a| format!("{n} {} vs {}", m(a), m(*e)))).collect();
        if unexplained.is_empty() {
            if (g - est.gross).abs() > 0.05 {
                flags.add(Status::Ok, "Taxes", "Tax differences are fully explained by the gross difference",
                    format!("On the stub's gross of {}, every tax line is exactly what the tables give. The gap comes from pay, not from withholding.", m(g)))
                    .pay("Tax withholding verified", format!("On the paystub gross of {}, every tax line matches the IRS Pub 15-T and EDD DE 44 tables. Net differences come from pay, not withholding.", m(g)));
            } else {
                flags
                    .add(Status::Ok, "Taxes", "Taxes match your estimate", "")
                    .pay("Tax withholding verified", "Every tax line matches the IRS Pub 15-T and EDD DE 44 tables.");
            }
        } else {
            flags
                .add(
                    Status::Warn,
                    "Taxes",
                    "Withholding differs beyond what the gross explains",
                    format!("{}. Check your W-4/DE 4 on file with payroll.", unexplained.join("; ")),
                )
                .pay(
                    "Withholding differs from the published tables",
                    format!(
                        "Paystub vs. table amounts on the paystub gross: {}. Requested: confirm the W-4 and DE 4 elections on file.",
                        unexplained.join("; ")
                    ),
                );
        }
    }

    let mut checks = flags.0;
    let rank = |s: &Status| match s {
        Status::Issue => 0,
        Status::Warn => 1,
        Status::Ok => 2,
        Status::Info => 3,
    };
    checks.sort_by_key(|c| rank(&c.status));
    let red = checks.iter().filter(|c| c.status == Status::Issue).count();
    let yellow = checks.iter().filter(|c| c.status == Status::Warn).count();
    let owed_total = round2(checks.iter().filter(|c| c.status == Status::Issue).filter_map(|c| c.amount).filter(|a| *a > 0.0).sum());
    let dn = s.net.map(|n| round2(n - est.net_check));
    let headline = match dn {
        Some(d) if ld == 0 => format!("Actual net {} (no shifts logged to compare)", m(s.net.unwrap_or(0.0))).replace(&format!(" {}", m(d)), ""),
        Some(d) if d.abs() <= 0.05 => format!("Matches your estimate: {}", m(s.net.unwrap_or(0.0))),
        Some(d) => format!("Paid {} {} than estimated", m(d.abs()), if d > 0.0 { "more" } else { "less" }),
        None => "Add the stub's net pay to compare".into(),
    };
    let status = if red > 0 {
        "major"
    } else if yellow > 0 || dn.map(|d| d.abs() > 2.0).unwrap_or(true) {
        "minor"
    } else {
        "match"
    };
    Comparison {
        period_start: Some(a),
        period_end: Some(b),
        pay_date: s.pay_date,
        logged_days: ld,
        estimate_net: est.net_check,
        actual_net: s.net,
        estimate_gross: est.gross,
        actual_gross: s.gross,
        headline,
        status: status.into(),
        rows,
        accounted,
        flags: checks,
        net_explained,
        days,
        red,
        yellow,
        owed_total,
    }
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

    fn mk(id: &str, a: &str, b: &str, meal: Option<(&str, &str)>) -> crate::Shift {
        let p = |x: &str| NaiveDateTime::parse_from_str(x, "%Y-%m-%d %H:%M").unwrap();
        crate::Shift {
            id: id.into(),
            clock_in: p(a),
            clock_out: Some(p(b)),
            breaks: meal.map(|(x, y)| vec![crate::Break { start: p(x), end: Some(p(y)) }]).unwrap_or_default(),
            tips: 0.0,
            card_tips: 0.0,
            premium_hours: 0.0,
            note: String::new(),
            photos: vec![],
            updated_at: 1,
            deleted: false,
        }
    }

    /// Log that reproduces the 11/10-11/23 stub exactly: 92.55 h, 12.58 OT.
    fn log_for_1127() -> Vec<crate::Shift> {
        // 10 days: 9 days of 9.25 h (8 reg + 1.25 OT) and one 9.30 h day.
        // 9*9.25 + 9.30 = 92.55 h; OT = 9*1.25 + 1.30 = 12.55 + weekly? keep simple and verify by numbers below
        let days = ["10", "11", "12", "13", "14", "17", "18", "19", "20", "21"];
        let mut v = Vec::new();
        for (i, d) in days.iter().enumerate() {
            let end = if i == 9 { "18:18" } else { "18:15" };
            v.push(mk(
                &i.to_string(),
                &format!("2026-11-{d} 08:30"),
                &format!("2026-11-{d} {end}"),
                Some((&format!("2026-11-{d} 12:00"), &format!("2026-11-{d} 12:30"))),
            ));
        }
        v
    }

    #[test]
    fn compare_matching_log() {
        let stub = parse_lines(&lines(STUB_1127));
        let log = log_for_1127();
        let st = Settings { baseline: None, ..Settings::default() };
        let c = compare(&stub, &st, &log);
        for r in &c.rows {
            eprintln!("{:<26} est {:?} act {:?} diff {:?} {}", r.segment, r.estimate, r.actual, r.diff, r.status);
        }
        for f in &c.flags {
            eprintln!("{:?} {}: {}", f.status, f.area, f.title);
        }
        eprintln!("{} | {:?}", c.headline, c.net_explained);
        assert_eq!(c.logged_days, 10);
        let hours = c.rows.iter().find(|r| r.segment == "Total hours worked").unwrap();
        assert!(hours.diff.unwrap().abs() <= 0.05, "{:?}", hours);
        assert_eq!(c.red, 0, "{:?}", c.flags);
    }

    #[test]
    fn compare_catches_missing_hours_ot_tips_and_premiums() {
        let stub = parse_lines(&lines(STUB_1127));
        let mut log = log_for_1127();
        // extra long day with no meal break: 13 h -> OT + DT + meal premium
        log.push(mk("x", "2026-11-22 07:00", "2026-11-22 20:00", None));
        log[0].card_tips = 85.0;
        log[1].tips = 40.0;
        let c = compare(&stub, &Settings::default(), &log);
        let titles: Vec<String> = c.flags.iter().filter(|f| f.status == Status::Issue).map(|f| f.title.clone()).collect();
        eprintln!("{titles:#?}");
        assert!(titles.iter().any(|t| t.contains("weren't paid")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("double time")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("credit-card tips")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("meal premium")), "{titles:?}");
        assert!(c.flags.iter().any(|f| f.status == Status::Warn && f.title.starts_with("Cash tips")));
        assert!(c.red >= 4);
        assert_eq!(c.status, "major");

        // The priced hour items don't overlap: straight time + OT premium + DT premium
        // equals exactly the wage difference (estimate - stub) on reg/OT/DT lines.
        let amt = |area: &str| -> f64 { c.flags.iter().filter(|f| f.area == area && f.status == Status::Issue).filter_map(|f| f.amount).sum() };
        let row = |name: &str| c.rows.iter().find(|r| r.segment == name).unwrap().diff.unwrap();
        let wage_gap = -(row("Regular pay") + row("Overtime pay") + row("Double-time pay"));
        assert!((amt("Hours") + amt("Overtime") - wage_gap).abs() < 0.70, "hours+OT+DT {} vs wage gap {}", amt("Hours") + amt("Overtime"), wage_gap);
        // Owed total = priced red items (hours, OT, DT, card tips, meal premium)
        let card = amt("Tips");
        let meal = amt("Breaks");
        assert_eq!(card, 85.0);
        assert_eq!(meal, 22.0);
        assert!((c.owed_total - (amt("Hours") + amt("Overtime") + card + meal)).abs() < 0.011);
    }

    #[test]
    fn compare_flags_illegal_deductions() {
        let mut stub = parse_lines(&lines(STUB_1127));
        stub.deductions.push(Amount { label: "Cash Shortage".into(), current: 25.0, ytd: None });
        stub.deductions.push(Amount { label: "Uniform".into(), current: 15.0, ytd: None });
        let c = compare(&stub, &Settings::default(), &log_for_1127());
        assert_eq!(c.flags.iter().filter(|f| f.area == "Deductions" && f.status == Status::Issue).count(), 2);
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
            id: "a".into(),
            file_id: None,
            file_name: String::new(),
            mime: String::new(),
            stub: parse_lines(&lines(STUB_1113)),
            added_at: 0,
            updated_at: 0,
            deleted: false,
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
            breaks: vec![],
            tips: 0.0,
            card_tips: 0.0,
            premium_hours: 0.0,
            note: String::new(),
            photos: vec![],
            updated_at: 1,
            deleted: false,
        };
        let rv = review(&p, &Settings::default(), &[sh], &[]);
        assert!(rv.checks.iter().any(|c| c.area == "Your shifts"));
        // 12 h with no meal: flagged meal premium warning
        assert!(rv.checks.iter().any(|c| c.area == "Breaks" && c.status == Status::Warn));
    }
}
