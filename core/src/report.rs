//! Exportable "estimate vs. paystub" report for a payroll or accounting
//! department: a printable PDF and a CSV of the same data.
//!
//! The wording is neutral and payroll-facing (each flag's `payroll_title` /
//! `payroll_detail`), and every number comes from `paystub::compare`, so the
//! report always agrees with what the app shows.

use crate::paystub::{compare, m, Check, Comparison, Paystub, Status};
use crate::pdf::{self, Pdf, Rgb};
use crate::{Settings, Shift};
use chrono::{NaiveDate, NaiveDateTime};
use serde::Deserialize;

/// A slip photo to append to the report.
#[derive(Debug, Clone, Deserialize)]
pub struct PhotoIn {
    pub date: NaiveDate,
    /// "checkout" or "clockout"
    pub kind: String,
    #[serde(skip)]
    pub data: Vec<u8>,
}

// ---------------------------------------------------------------- layout constants

const ML: f32 = 50.0;
const MR: f32 = 562.0;
const CW: f32 = MR - ML;
const TOP: f32 = 742.0;
const BOTTOM: f32 = 64.0;

const INK: Rgb = Rgb::hex(0x1b1f1d);
const MUTED: Rgb = Rgb::hex(0x5f6763);
const RULE: Rgb = Rgb::hex(0xd5dad7);
const HEAD_BG: Rgb = Rgb::hex(0xeef1ef);
const BRAND: Rgb = Rgb::hex(0x0e6e4f);
const RED: Rgb = Rgb::hex(0xb42318);
const RED_BG: Rgb = Rgb::hex(0xfdecea);
const AMBER: Rgb = Rgb::hex(0x8a5a00);
const AMBER_BG: Rgb = Rgb::hex(0xfff3d6);
const GREEN: Rgb = Rgb::hex(0x1a7f37);
const GREEN_BG: Rgb = Rgb::hex(0xe7f4ec);
const GRAY_BG: Rgb = Rgb::hex(0xf3f4f4);

fn fmt_date(d: Option<NaiveDate>) -> String {
    d.map(|d| d.format("%-m/%-d/%Y").to_string()).unwrap_or_else(|| "—".into())
}

fn long_date(d: NaiveDate) -> String {
    d.format("%b %-d, %Y").to_string()
}

/// Money for tables: "-$1.23" with a real minus.
fn money(v: f64) -> String {
    m(v)
}

fn signed(v: f64, hours: bool) -> String {
    let sign = if v > 0.0 {
        "+"
    } else if v < 0.0 {
        "-"
    } else {
        ""
    };
    if hours {
        format!("{sign}{:.2} h", v.abs())
    } else {
        format!("{sign}{}", m(v.abs()))
    }
}

fn val(v: Option<f64>, hours: bool) -> String {
    match v {
        None => "—".into(),
        Some(x) if hours => format!("{x:.2} h"),
        Some(x) => money(x),
    }
}

fn result_label(status: &str) -> (&'static str, Rgb) {
    match status {
        "match" => ("Match", GREEN),
        "minor" => ("Minor", AMBER),
        "major" => ("Review", RED),
        _ => ("—", MUTED),
    }
}

fn accounted_label(status: &str) -> (&'static str, Rgb) {
    match status {
        "ok" => ("OK", GREEN),
        "warn" => ("Verify", AMBER),
        "issue" => ("Missing", RED),
        _ => ("", MUTED),
    }
}

fn period_text(c: &Comparison) -> String {
    format!("{} – {}", fmt_date(c.period_start), fmt_date(c.period_end))
}

/// The one-line, neutral summary used at the top of the report.
fn summary_line(c: &Comparison) -> String {
    match c.actual_net {
        _ if c.logged_days == 0 => "No time log for this pay period".into(),
        None => "Paystub net pay not entered".into(),
        Some(a) => {
            let d = a - c.estimate_net;
            if d.abs() <= 0.05 {
                "Net pay matches the time-log estimate".into()
            } else {
                format!("Net pay is {} {} than the time-log estimate", m(d.abs()), if d < 0.0 { "lower" } else { "higher" })
            }
        }
    }
}

pub fn file_name(stub: &Paystub, ext: &str) -> String {
    match (stub.period_start, stub.period_end) {
        (Some(a), Some(b)) => format!("Paycheck-review_{}_to_{}.{ext}", a.format("%Y-%m-%d"), b.format("%Y-%m-%d")),
        _ => format!("Paycheck-review.{ext}"),
    }
}

fn title_of(f: &Check) -> &str {
    if f.payroll_title.is_empty() {
        &f.title
    } else {
        &f.payroll_title
    }
}

fn detail_of(f: &Check) -> &str {
    if f.payroll_title.is_empty() {
        &f.detail
    } else {
        &f.payroll_detail
    }
}

// ---------------------------------------------------------------- page flow

struct Cell {
    text: String,
    color: Rgb,
    bold: bool,
    sub: Option<(String, Rgb)>,
}

fn cell(t: impl Into<String>) -> Cell {
    Cell { text: t.into(), color: INK, bold: false, sub: None }
}

impl Cell {
    fn color(mut self, c: Rgb) -> Self {
        self.color = c;
        self
    }
    fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
    fn sub(mut self, s: impl Into<String>, c: Rgb) -> Self {
        let s = s.into();
        if !s.is_empty() {
            self.sub = Some((s, c));
        }
        self
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    L,
    R,
}

struct Col {
    head: &'static str,
    w: f32,
    align: Align,
}

const fn col(head: &'static str, w: f32, align: Align) -> Col {
    Col { head, w, align }
}

struct Flow {
    pdf: Pdf,
    y: f32,
    running: String,
}

impl Flow {
    fn new_page(&mut self) {
        let first = self.pdf.page_count() == 0;
        self.pdf.add_page();
        if first {
            self.y = TOP;
        } else {
            self.pdf.text(ML, 760.0, 8.0, false, MUTED, &self.running);
            self.pdf.line(ML, 754.0, MR, 754.0, RULE, 0.5);
            self.y = 738.0;
        }
    }

    fn need(&mut self, h: f32) -> bool {
        if self.y - h < BOTTOM {
            self.new_page();
            return true;
        }
        false
    }

    fn gap(&mut self, h: f32) {
        self.y -= h;
    }

    fn para(&mut self, s: &str, size: f32, bold: bool, c: Rgb) {
        self.para_at(ML, CW, s, size, bold, c);
    }

    fn para_at(&mut self, x: f32, w: f32, s: &str, size: f32, bold: bool, c: Rgb) {
        let lead = size * 1.35;
        for line in pdf::wrap(s, w, size, bold) {
            self.need(lead);
            self.y -= lead;
            self.pdf.text(x, self.y + size * 0.3, size, bold, c, &line);
        }
    }

    fn h2(&mut self, s: &str) {
        self.need(100.0);
        self.y -= 20.0;
        self.pdf.text(ML, self.y, 12.5, true, BRAND, s);
        self.y -= 6.0;
        self.pdf.line(ML, self.y, MR, self.y, BRAND, 0.8);
        self.y -= 8.0;
    }

    fn table(&mut self, cols: &[Col], rows: Vec<(Vec<Cell>, Option<Rgb>)>) {
        let size = 8.6;
        let lead = size * 1.3;
        let pad = 4.0;
        let draw_head = |f: &mut Flow| {
            let h = 16.0;
            f.pdf.fill_rect(ML, f.y - h, CW, h, HEAD_BG);
            let mut x = ML;
            for c in cols {
                let ty = f.y - 11.0;
                match c.align {
                    Align::L => f.pdf.text(x + pad, ty, 7.6, true, MUTED, c.head),
                    Align::R => f.pdf.text_right(x + c.w - pad, ty, 7.6, true, MUTED, c.head),
                }
                x += c.w;
            }
            f.y -= h;
        };
        self.need(16.0 + 22.0);
        draw_head(self);
        for (cells, fill) in rows {
            let wrapped: Vec<(Vec<String>, Vec<String>)> = cells
                .iter()
                .zip(cols)
                .map(|(c, col)| {
                    let main = pdf::wrap(&c.text, col.w - pad * 2.0, size, c.bold);
                    let sub = c.sub.as_ref().map(|(s, _)| pdf::wrap(s, col.w - pad * 2.0, size - 1.2, false)).unwrap_or_default();
                    (main, sub)
                })
                .collect();
            let lines = wrapped.iter().map(|(a, b)| a.len() as f32 * lead + b.len() as f32 * (lead - 1.4)).fold(0.0, f32::max);
            let h = lines + 7.0;
            if self.need(h) {
                draw_head(self);
            }
            if let Some(bg) = fill {
                self.pdf.fill_rect(ML, self.y - h, CW, h, bg);
            }
            let mut x = ML;
            for ((c, col), (main, sub)) in cells.iter().zip(cols).zip(&wrapped) {
                let mut ty = self.y - 4.0 - size;
                for l in main {
                    match col.align {
                        Align::L => self.pdf.text(x + pad, ty, size, c.bold, c.color, l),
                        Align::R => self.pdf.text_right(x + col.w - pad, ty, size, c.bold, c.color, l),
                    }
                    ty -= lead;
                }
                if let Some((_, sc)) = &c.sub {
                    for l in sub {
                        match col.align {
                            Align::L => self.pdf.text(x + pad, ty + 1.0, size - 1.2, false, *sc, l),
                            Align::R => self.pdf.text_right(x + col.w - pad, ty + 1.0, size - 1.2, false, *sc, l),
                        }
                        ty -= lead - 1.4;
                    }
                }
                x += col.w;
            }
            self.y -= h;
            self.pdf.line(ML, self.y, MR, self.y, RULE, 0.4);
        }
    }

    /// A labelled tag such as "ACTION" drawn at (x, baseline y); returns its width.
    fn tag(&mut self, x: f32, y: f32, label: &str, fg: Rgb, bg: Rgb) -> f32 {
        let w = pdf::width(label, 7.0, true) + 8.0;
        self.pdf.fill_rect(x, y - 2.5, w, 10.5, bg);
        self.pdf.text(x + 4.0, y, 7.0, true, fg, label);
        w
    }
}

// ---------------------------------------------------------------- PDF

/// Build the PDF report. `prepared` is the date shown as the preparation date;
/// `created` is the PDF timestamp (YYYYMMDDHHMMSS).
pub fn report_pdf(stub: &Paystub, settings: &Settings, shifts: &[Shift], prepared: NaiveDateTime, photos: &[PhotoIn]) -> Vec<u8> {
    let c = compare(stub, settings, shifts);
    let employee = if stub.employee.trim().is_empty() { "—".to_string() } else { stub.employee.trim().to_string() };
    let title = format!("Paycheck review {} – {}", employee, period_text(&c));
    let mut f = Flow {
        pdf: Pdf::new(&title),
        y: TOP,
        running: format!("Paycheck review · {} · Pay period {} · Pay date {}", employee, period_text(&c), fmt_date(c.pay_date)),
    };
    f.new_page();

    // ---- title block
    f.pdf.text(ML, f.y - 18.0, 20.0, true, INK, "Paycheck Review");
    f.pdf.text_right(MR, f.y - 9.0, 8.5, true, BRAND, "ESTIMATE VS. PAYSTUB");
    f.pdf.text_right(MR, f.y - 20.0, 8.0, false, MUTED, &format!("Prepared {}", long_date(prepared.date())));
    f.y -= 34.0;
    f.para("Hours, tips and pay from the employee's daily time log, compared line by line with the paystub issued for the same pay period.", 9.5, false, MUTED);
    f.gap(10.0);

    // info grid: 4 columns × 2 rows
    let rate = format!("{}/h", m(settings.base_rate));
    let days = format!("{} day{}", c.logged_days, if c.logged_days == 1 { "" } else { "s" });
    let info = [
        ("EMPLOYEE", employee.clone()),
        ("EMPLOYEE ID", if stub.employee_id.is_empty() { "—".into() } else { stub.employee_id.clone() }),
        ("EMPLOYER", if stub.employer.is_empty() { "—".into() } else { stub.employer.clone() }),
        ("BASE RATE (TIME LOG)", rate),
        ("PAY PERIOD", period_text(&c)),
        ("PAY DATE", fmt_date(c.pay_date)),
        ("DAYS IN TIME LOG", days),
        (
            "TAX STATUS ON STUB",
            format!(
                "Fed {} · CA {}",
                if stub.fed_status.is_empty() { "—" } else { &stub.fed_status },
                if stub.ca_status.is_empty() { "—" } else { &stub.ca_status }
            ),
        ),
    ];
    let cw4 = CW / 4.0;
    for rowi in 0..2 {
        let mut maxl = 1;
        let wrapped: Vec<Vec<String>> = (0..4).map(|ci| pdf::wrap(&info[rowi * 4 + ci].1, cw4 - 10.0, 9.5, true)).collect();
        for w in &wrapped {
            maxl = maxl.max(w.len().min(2));
        }
        for ci in 0..4 {
            let x = ML + ci as f32 * cw4;
            f.pdf.text(x, f.y - 8.0, 6.8, true, MUTED, info[rowi * 4 + ci].0);
            for (li, l) in wrapped[ci].iter().take(2).enumerate() {
                f.pdf.text(x, f.y - 20.0 - li as f32 * 11.5, 9.5, true, INK, l);
            }
        }
        f.y -= 26.0 + (maxl as f32 - 1.0) * 11.5 + 6.0;
    }
    f.gap(4.0);

    // ---- summary boxes
    let d = c.actual_net.map(|a| a - c.estimate_net);
    let dcol = match c.status.as_str() {
        "match" => GREEN,
        "minor" => AMBER,
        _ => RED,
    };
    let actions = c.flags.iter().filter(|x| x.status == Status::Issue).count();
    let verifies = c.flags.iter().filter(|x| x.status == Status::Warn).count();
    let boxes = [
        ("NET PAY, TIME-LOG ESTIMATE", money(c.estimate_net), format!("Gross {}", money(c.estimate_gross)), INK),
        ("NET PAY, PAYSTUB", val(c.actual_net, false), format!("Gross {}", val(c.actual_gross, false)), INK),
        (
            "DIFFERENCE (PAYSTUB − ESTIMATE)",
            d.map(|d| signed((d * 100.0).round() / 100.0, false)).unwrap_or("—".into()),
            match (c.actual_gross, d) {
                (Some(g), Some(_)) => format!("Gross {}", signed(((g - c.estimate_gross) * 100.0).round() / 100.0, false)),
                _ => String::new(),
            },
            dcol,
        ),
        (
            "ITEMS FOR PAYROLL",
            format!("{}", actions + verifies),
            format!("{actions} action · {verifies} verify"),
            if actions > 0 {
                RED
            } else if verifies > 0 {
                AMBER
            } else {
                GREEN
            },
        ),
    ];
    let bw = (CW - 3.0 * 8.0) / 4.0;
    let bh = 56.0;
    for (i, (label, value, sub, vc)) in boxes.iter().enumerate() {
        let x = ML + i as f32 * (bw + 8.0);
        f.pdf.stroke_rect(x, f.y - bh, bw, bh, RULE, 0.8);
        for (li, l) in pdf::wrap(label, bw - 12.0, 6.6, true).iter().take(2).enumerate() {
            f.pdf.text(x + 7.0, f.y - 12.0 - li as f32 * 8.0, 6.6, true, MUTED, l);
        }
        f.pdf.text(x + 7.0, f.y - 38.0, 15.0, true, *vc, value);
        f.pdf.text(x + 7.0, f.y - 50.0, 7.8, false, MUTED, sub);
    }
    f.y -= bh + 10.0;

    // result banner
    let (bfg, bbg) = match c.status.as_str() {
        "match" => (GREEN, GREEN_BG),
        "minor" => (AMBER, AMBER_BG),
        _ => (RED, RED_BG),
    };
    f.pdf.fill_rect(ML, f.y - 24.0, CW, 24.0, bbg);
    f.pdf.fill_rect(ML, f.y - 24.0, 3.0, 24.0, bfg);
    f.pdf.text(ML + 12.0, f.y - 15.5, 11.0, true, bfg, &summary_line(&c));
    f.y -= 24.0;

    // ---- items for review
    f.h2("Items for payroll to review");
    let review: Vec<&Check> = c.flags.iter().filter(|x| x.status == Status::Issue || x.status == Status::Warn).collect();
    if review.is_empty() {
        f.para("No discrepancies found. Hours, rates, tips and withholding on the paystub agree with the time log.", 9.5, false, INK);
    } else {
        f.para("ACTION = likely underpayment or a pay practice to correct.   VERIFY = please confirm; it may be correct.", 8.0, false, MUTED);
        if c.owed_total > 0.0 {
            f.need(20.0);
            f.y -= 15.0;
            f.pdf.text(ML, f.y, 10.5, true, RED, &format!("Estimated amount owed (ACTION items): {}", m(c.owed_total)));
            f.para("Priced without overlap: unpaid hours at straight time, overtime at its 0.5× premium, double time at its premium over straight time, plus tips, premiums and deductions. Items without an amount are not included.", 7.8, false, MUTED);
        }
        f.gap(4.0);
        for (i, x) in review.iter().enumerate() {
            let (label, fg, bg) = if x.status == Status::Issue { ("ACTION", RED, RED_BG) } else { ("VERIFY", AMBER, AMBER_BG) };
            let tx = ML + 74.0;
            let amt = x.amount.filter(|a| a.abs() >= 0.005).map(|a| format!("Est. {}", m(a)));
            let aw = amt.as_ref().map(|a| pdf::width(a, 10.0, true) + 12.0).unwrap_or(0.0);
            let tw = MR - tx - aw;
            let tl = pdf::wrap(title_of(x), tw, 10.0, true);
            let dl = pdf::wrap(detail_of(x), tw, 8.8, false);
            let h = tl.len() as f32 * 13.0 + dl.len() as f32 * 11.6 + 12.0;
            f.need(h.min(300.0));
            let top = f.y;
            let page = f.pdf.page_count();
            f.pdf.text(ML + 9.0, top - 13.0, 9.0, true, MUTED, &format!("{}.", i + 1));
            f.tag(ML + 25.0, top - 12.5, label, fg, bg);
            if let Some(a) = &amt {
                f.pdf.text_right(MR, top - 13.0, 10.0, true, fg, a);
            }
            let mut ty = top - 13.0;
            for l in &tl {
                f.pdf.text(tx, ty, 10.0, true, INK, l);
                ty -= 13.0;
            }
            for l in &dl {
                if ty < BOTTOM {
                    f.new_page();
                    ty = f.y - 10.0;
                }
                f.pdf.text(tx, ty + 1.0, 8.8, false, INK, l);
                ty -= 11.6;
            }
            f.y = ty - 4.0;
            let bar_top = if f.pdf.page_count() == page { top - 3.0 } else { 738.0 };
            f.pdf.fill_rect(ML, f.y + 5.0, 2.5, bar_top - f.y - 5.0, fg);
            f.pdf.line(ML + 9.0, f.y + 2.0, MR, f.y + 2.0, RULE, 0.4);
        }
    }

    let notes: Vec<&Check> = c.flags.iter().filter(|x| x.status == Status::Ok || x.status == Status::Info).collect();
    if !notes.is_empty() {
        f.gap(8.0);
        f.need(20.0);
        f.y -= 12.0;
        f.pdf.text(ML, f.y, 9.5, true, INK, "Verified and informational");
        f.gap(2.0);
        for x in notes {
            let (label, fg, bg) = if x.status == Status::Ok { ("OK", GREEN, GREEN_BG) } else { ("NOTE", MUTED, GRAY_BG) };
            let text = if detail_of(x).is_empty() { title_of(x).to_string() } else { format!("{} — {}", title_of(x), detail_of(x)) };
            let lines = pdf::wrap(&text, CW - 46.0, 8.6, false);
            f.need(lines.len() as f32 * 11.2 + 6.0);
            f.y -= 13.0;
            f.tag(ML, f.y, label, fg, bg);
            for (li, l) in lines.iter().enumerate() {
                f.pdf.text(ML + 40.0, f.y - li as f32 * 11.2, 8.6, false, INK, l);
            }
            f.y -= (lines.len() as f32 - 1.0) * 11.2;
        }
    }

    // ---- line by line
    f.h2("Line-by-line comparison");
    let cols = [
        col("ITEM", 196.0, Align::L),
        col("TIME-LOG ESTIMATE", 88.0, Align::R),
        col("PAYSTUB", 82.0, Align::R),
        col("DIFFERENCE", 82.0, Align::R),
        col("RESULT", 64.0, Align::R),
    ];
    let rows = c
        .rows
        .iter()
        .map(|r| {
            let hours = r.unit == "hours";
            let (lab, lc) = result_label(&r.status);
            let total = r.segment == "Gross pay" || r.segment.starts_with("Net pay");
            let mut first = cell(r.segment.clone()).sub(r.note.clone(), MUTED);
            let mut e = cell(val(r.estimate, hours));
            let mut a = cell(val(r.actual, hours));
            if total {
                first = first.bold();
                e = e.bold();
                a = a.bold();
            }
            let diff = match r.diff {
                Some(d) if d.abs() > 0.004 => signed(d, hours),
                Some(_) => "0.00".into(),
                None => "—".into(),
            };
            (
                vec![first, e, a, cell(diff).color(if r.status == "match" { INK } else { lc }), cell(lab).color(lc).bold()],
                if total { Some(GRAY_BG) } else { None },
            )
        })
        .collect();
    f.table(&cols, rows);
    f.gap(4.0);
    f.para("Match: within $0.05 or 0.05 h.  Minor: rounding-size (up to $2 or 1%, or 0.25 h).  Review: larger difference.", 7.8, false, MUTED);

    if !c.net_explained.is_empty() {
        f.gap(6.0);
        f.need(30.0);
        f.y -= 12.0;
        f.pdf.text(ML, f.y, 9.5, true, INK, "Reconciliation of the net difference");
        f.gap(2.0);
        for x in &c.net_explained {
            f.para_at(ML + 10.0, CW - 10.0, &format!("•  {}", x.replace('−', "-")), 8.8, false, INK);
        }
    }

    // ---- accounted for
    f.h2("Items accounted for");
    let cols = [col("ITEM", 170.0, Align::L), col("TIME LOG", 150.0, Align::L), col("PAYSTUB", 128.0, Align::L), col("RESULT", 64.0, Align::R)];
    let rows = c
        .accounted
        .iter()
        .map(|a| {
            let (lab, lc) = accounted_label(&a.status);
            (vec![cell(a.item.clone()), cell(a.in_log.clone()), cell(a.on_stub.clone()), cell(lab).color(lc).bold()], None)
        })
        .collect();
    f.table(&cols, rows);

    // ---- daily log
    f.h2("Daily time log (employee's record)");
    if c.days.is_empty() {
        f.para("No shifts were logged in this pay period.", 9.0, false, INK);
    } else {
        let cols = [
            col("DATE", 58.0, Align::L),
            col("PUNCHES", 158.0, Align::L),
            col("HOURS", 40.0, Align::R),
            col("REG", 36.0, Align::R),
            col("OT", 34.0, Align::R),
            col("DT", 32.0, Align::R),
            col("CASH TIPS", 50.0, Align::R),
            col("CARD TIPS", 50.0, Align::R),
            col("SLIPS", 54.0, Align::R),
        ];
        let hrs = |v: f64| if v.abs() < 0.005 { "—".to_string() } else { format!("{v:.2}") };
        let tip = |v: f64| if v.abs() < 0.005 { "—".to_string() } else { money(v) };
        let mut rows: Vec<(Vec<Cell>, Option<Rgb>)> = c
            .days
            .iter()
            .map(|x| {
                let slips = match (x.checkout_slip, x.clockout_slip) {
                    (true, true) => "Both",
                    (true, false) => "Checkout",
                    (false, true) => "Clock-out",
                    _ => "None",
                };
                let punches = if x.punches.is_empty() { "—".to_string() } else { x.punches.join("\n") };
                (
                    vec![
                        cell(x.date.format("%a %-m/%-d").to_string()),
                        cell(punches).sub(x.flags.join(" "), AMBER),
                        cell(format!("{:.2}", x.hours)),
                        cell(hrs(x.regular_hours)),
                        cell(hrs(x.overtime_hours)),
                        cell(hrs(x.double_time_hours)),
                        cell(tip(x.cash_tips)),
                        cell(tip(x.card_tips)),
                        cell(slips).color(if slips == "None" { AMBER } else { INK }),
                    ],
                    None,
                )
            })
            .collect();
        let sum = |g: fn(&crate::paystub::CompareDay) -> f64| c.days.iter().map(g).sum::<f64>();
        rows.push((
            vec![
                cell("Total").bold(),
                cell(format!("{} day{}", c.days.len(), if c.days.len() == 1 { "" } else { "s" })).bold(),
                cell(format!("{:.2}", sum(|x| x.hours))).bold(),
                cell(format!("{:.2}", sum(|x| x.regular_hours))).bold(),
                cell(format!("{:.2}", sum(|x| x.overtime_hours))).bold(),
                cell(format!("{:.2}", sum(|x| x.double_time_hours))).bold(),
                cell(money(sum(|x| x.cash_tips))).bold(),
                cell(money(sum(|x| x.card_tips))).bold(),
                cell(format!("{}/{}", c.days.iter().filter(|x| x.checkout_slip && x.clockout_slip).count(), c.days.len())).bold(),
            ],
            Some(GRAY_BG),
        ));
        f.table(&cols, rows);
        f.gap(4.0);
        f.para("Times are as recorded by the employee at clock-in and clock-out. Hours exclude unpaid breaks. Slips: photos of the checkout slip and clock-out slip kept for that day.", 7.8, false, MUTED);
    }

    // ---- reviewer block
    f.need(170.0);
    f.h2("For payroll / accounting use");
    let top = f.y;
    let line_at = |f: &mut Flow, x: f32, y: f32, label: &str, w: f32| {
        f.pdf.text(x, y, 9.0, false, INK, label);
        let lx = x + pdf::width(label, 9.0, false) + 4.0;
        f.pdf.line(lx, y - 2.0, lx + w, y - 2.0, MUTED, 0.6);
    };
    line_at(&mut f, ML, top - 16.0, "Reviewed by:", 190.0);
    line_at(&mut f, ML + 300.0, top - 16.0, "Date:", 120.0);
    f.pdf.text(ML, top - 40.0, 9.0, false, INK, "Resolution:");
    let boxes = ["No change needed", "Adjustment on next paycheck  $", "Off-cycle check  $"];
    let mut bx = ML + 58.0;
    for (i, b) in boxes.iter().enumerate() {
        f.pdf.stroke_rect(bx, top - 42.0, 8.0, 8.0, INK, 0.6);
        f.pdf.text(bx + 12.0, top - 40.0, 9.0, false, INK, b);
        bx += 12.0 + pdf::width(b, 9.0, false) + 4.0;
        if i > 0 {
            f.pdf.line(bx, top - 42.0, bx + 50.0, top - 42.0, MUTED, 0.6);
            bx += 50.0;
        }
        bx += 14.0;
    }
    f.pdf.text(ML, top - 64.0, 9.0, false, INK, "Notes:");
    for k in 0..3 {
        let y = top - 66.0 - k as f32 * 20.0;
        f.pdf.line(ML + 34.0, y, MR, y, MUTED, 0.6);
    }
    f.y = top - 122.0;

    // ---- method
    f.h2("How the estimate was calculated");
    let method = format!(
        "The estimate applies California wage law to each logged shift: daily overtime at 1.5× over 8 h and double time at 2× over 12 h (Lab. Code § 510), weekly overtime over 40 h without counting an hour twice, the 7th-consecutive-day rule, meal-period checks (§§ 512, 226.7), and paid sick leave accrual of 1 h per 30 h (§ 246). \
Withholding uses IRS Publication 15-T (percentage method) and EDD DE 44 (Method B) for the filing status on the paystub, Social Security 6.2%, Medicare 1.45% and CA SDI. \
Declared cash tips are taxed and then deducted from net pay; credit-card tips are taxed and paid in the check. Base rate {}/h. \
This report was prepared by the employee from their own time records using an automated estimator. Differences are listed for payroll to review; they are not a legal or tax determination.",
        m(settings.base_rate)
    );
    f.para(&method, 8.2, false, MUTED);

    // ---- appendix: slip photos, two per page side by side
    let mut imgs: Vec<(String, usize, u32, u32)> = Vec::new();
    let mut ph: Vec<&PhotoIn> = photos.iter().collect();
    ph.sort_by_key(|p| (p.date, p.kind != "checkout"));
    for p in ph {
        if let Some((idx, w, h)) = f.pdf.add_jpeg(&p.data) {
            let kind = if p.kind == "checkout" { "Checkout slip" } else { "Clock-out slip" };
            imgs.push((format!("{} · {}", p.date.format("%a %-m/%-d/%Y"), kind), idx, w, h));
        }
    }
    for (pi, chunk) in imgs.chunks(2).enumerate() {
        f.new_page();
        if pi == 0 {
            f.pdf.text(ML, f.y - 10.0, 12.5, true, BRAND, "Appendix: slip photos");
        }
        let cap_y = f.y - 32.0;
        let slot_w = (CW - 16.0) / 2.0;
        let slot_h = cap_y - 10.0 - BOTTOM;
        for (k, (cap, idx, w, h)) in chunk.iter().enumerate() {
            let x = ML + k as f32 * (slot_w + 16.0);
            f.pdf.text(x, cap_y, 9.0, true, INK, cap);
            let scale = (slot_w / *w as f32).min(slot_h / *h as f32);
            let (dw, dh) = (*w as f32 * scale, *h as f32 * scale);
            let top = cap_y - 8.0;
            f.pdf.image(*idx, x, top - dh, dw, dh);
            f.pdf.stroke_rect(x, top - dh, dw, dh, RULE, 0.5);
        }
    }

    // ---- footers
    let total = f.pdf.page_count();
    let foot = format!("Prepared {} by the employee from their own time records with Revenue Estimator.", long_date(prepared.date()));
    for i in 0..total {
        f.pdf.set_page(i);
        f.pdf.line(ML, 46.0, MR, 46.0, RULE, 0.5);
        f.pdf.text(ML, 34.0, 7.5, false, MUTED, &foot);
        f.pdf.text_right(MR, 34.0, 7.5, false, MUTED, &format!("Page {} of {}", i + 1, total));
    }
    f.pdf.finish(&prepared.format("%Y%m%d%H%M%S").to_string())
}

// ---------------------------------------------------------------- CSV

fn csv_field(s: &str) -> String {
    // Neutralize spreadsheet formulas, then quote.
    let s = if s.starts_with(['=', '+', '@']) || (s.starts_with('-') && s.parse::<f64>().is_err()) { format!("'{s}") } else { s.to_string() };
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

fn csv_row(out: &mut String, cells: &[String]) {
    out.push_str(&cells.iter().map(|c| csv_field(c)).collect::<Vec<_>>().join(","));
    out.push_str("\r\n");
}

fn num(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.2}")).unwrap_or_default()
}

/// Every logged day, oldest first, for a spreadsheet (UTF-8 with BOM for Excel).
/// Used by the phone's "Export all days" and the PC's /export.csv.
pub fn days_csv(r: &crate::Report) -> String {
    let mut o = String::from("\u{feff}");
    let head = [
        "Date",
        "Hours",
        "Regular h",
        "Overtime h",
        "Double time h",
        "Wages",
        "Premiums",
        "Tips",
        "Gross",
        "Federal",
        "Social Security",
        "Medicare",
        "California",
        "CA SDI",
        "Total taxes",
        "Net check",
        "Take-home",
        "Sick h accrued",
        "Flags",
    ];
    csv_row(&mut o, &head.map(String::from));
    let h = |x: f64| format!("{x:.2}");
    for d in r.days.iter().rev() {
        let (m, w) = (&d.money, &d.money.withholding);
        csv_row(
            &mut o,
            &[
                d.date.to_string(),
                h(m.hours),
                h(m.regular_hours),
                h(m.overtime_hours),
                h(m.double_time_hours),
                h(m.wages),
                h(m.premiums),
                h(m.tips),
                h(m.gross),
                h(w.federal),
                h(w.social_security),
                h(w.medicare),
                h(w.california),
                h(w.ca_sdi),
                h(m.taxes),
                h(m.net_check),
                h(m.take_home),
                format!("{:.3}", m.sick_hours_accrued),
                d.flags.join(" | "),
            ],
        );
    }
    o
}

/// The same report as CSV for a spreadsheet (UTF-8 with BOM for Excel).
pub fn report_csv(stub: &Paystub, settings: &Settings, shifts: &[Shift], prepared: NaiveDateTime) -> String {
    let c = compare(stub, settings, shifts);
    let mut o = String::from("\u{feff}");
    let s = |x: &str| x.to_string();
    csv_row(&mut o, &[s("Paycheck review: time-log estimate vs. paystub")]);
    csv_row(&mut o, &[s("Employee"), stub.employee.clone()]);
    csv_row(&mut o, &[s("Employee ID"), stub.employee_id.clone()]);
    csv_row(&mut o, &[s("Employer"), stub.employer.clone()]);
    csv_row(&mut o, &[s("Pay period"), period_text(&c)]);
    csv_row(&mut o, &[s("Pay date"), fmt_date(c.pay_date)]);
    csv_row(&mut o, &[s("Base rate"), format!("{:.2}", settings.base_rate)]);
    csv_row(&mut o, &[s("Prepared"), prepared.format("%Y-%m-%d %H:%M").to_string()]);
    csv_row(&mut o, &[s("Summary"), summary_line(&c)]);
    csv_row(&mut o, &[s("Net pay, time-log estimate"), format!("{:.2}", c.estimate_net)]);
    csv_row(&mut o, &[s("Net pay, paystub"), num(c.actual_net)]);
    csv_row(&mut o, &[s("Difference (paystub - estimate)"), num(c.actual_net.map(|a| a - c.estimate_net))]);
    csv_row(&mut o, &[s("Estimated amount owed (ACTION items)"), format!("{:.2}", c.owed_total)]);
    o.push_str("\r\n");

    csv_row(&mut o, &["Line".into(), "Unit".into(), "Time-log estimate".into(), "Paystub".into(), "Difference".into(), "Result".into(), "Note".into()]);
    for r in &c.rows {
        csv_row(
            &mut o,
            &[r.segment.clone(), r.unit.clone(), num(r.estimate), num(r.actual), num(r.diff), result_label(&r.status).0.replace('—', ""), r.note.clone()],
        );
    }
    o.push_str("\r\n");

    csv_row(&mut o, &["Severity".into(), "Area".into(), "Item".into(), "Estimated amount".into(), "Detail".into()]);
    for x in &c.flags {
        let sev = match x.status {
            Status::Issue => "ACTION",
            Status::Warn => "VERIFY",
            Status::Ok => "OK",
            Status::Info => "NOTE",
        };
        csv_row(&mut o, &[sev.into(), x.area.clone(), title_of(x).into(), num(x.amount), detail_of(x).into()]);
    }
    o.push_str("\r\n");

    csv_row(&mut o, &["Item accounted for".into(), "Time log".into(), "Paystub".into(), "Result".into()]);
    for a in &c.accounted {
        csv_row(&mut o, &[a.item.clone(), a.in_log.clone(), a.on_stub.clone(), accounted_label(&a.status).0.into()]);
    }
    o.push_str("\r\n");

    csv_row(
        &mut o,
        &[
            "Date".into(),
            "Punches".into(),
            "Break minutes".into(),
            "Hours".into(),
            "Regular".into(),
            "OT".into(),
            "DT".into(),
            "Gross".into(),
            "Cash tips".into(),
            "Card tips".into(),
            "Checkout slip".into(),
            "Clock-out slip".into(),
            "Flags".into(),
        ],
    );
    for d in &c.days {
        csv_row(
            &mut o,
            &[
                d.date.format("%Y-%m-%d").to_string(),
                d.punches.iter().map(|p| p.replace('\n', ", ")).collect::<Vec<_>>().join("; "),
                format!("{:.0}", d.break_minutes),
                format!("{:.2}", d.hours),
                format!("{:.2}", d.regular_hours),
                format!("{:.2}", d.overtime_hours),
                format!("{:.2}", d.double_time_hours),
                format!("{:.2}", d.gross),
                format!("{:.2}", d.cash_tips),
                format!("{:.2}", d.card_tips),
                (if d.checkout_slip { "yes" } else { "no" }).into(),
                (if d.clockout_slip { "yes" } else { "no" }).into(),
                d.flags.join(" "),
            ],
        );
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paystub::parse_lines;
    use crate::Settings;

    fn shift(day: u32, from: (u32, u32), to: (u32, u32)) -> Shift {
        let d = NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
        serde_json::from_value(serde_json::json!({
            "id": format!("s{day}"),
            "clock_in": d.and_hms_opt(from.0, from.1, 0).unwrap(),
            "clock_out": d.and_hms_opt(to.0, to.1, 0).unwrap(),
            "card_tips": 20.0,
            "photos": [{"id": format!("p{day}"), "kind": "checkout"}],
        }))
        .unwrap()
    }

    fn stub() -> Paystub {
        let text = "Pay Date: 11/27/2026\nPeriod Beginning: 11/10/2026\nPeriod Ending: 11/23/2026\nEmployee: DOE, JANE\nRegular 22.00 16.00 352.00 352.00\nGross Pay 352.00 352.00\nNet Pay 300.00 300.00";
        let lines: Vec<String> = text.lines().map(String::from).collect();
        let mut s = parse_lines(&lines);
        s.period_start = NaiveDate::from_ymd_opt(2026, 11, 10);
        s.period_end = NaiveDate::from_ymd_opt(2026, 11, 23);
        s.pay_date = NaiveDate::from_ymd_opt(2026, 11, 27);
        s.employee = "DOE, JANE".into();
        s
    }

    #[test]
    fn pdf_and_csv_report() {
        let shifts = vec![shift(10, (10, 0), (18, 0)), shift(11, (10, 0), (20, 30))];
        let at = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap().and_hms_opt(12, 0, 0).unwrap();
        let jpeg = [0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x40, 0x00, 0x20, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xD9];
        let photos = vec![PhotoIn { date: NaiveDate::from_ymd_opt(2026, 11, 10).unwrap(), kind: "checkout".into(), data: jpeg.to_vec() }];
        let pdf = report_pdf(&stub(), &Settings::default(), &shifts, at, &photos);
        let s = String::from_utf8_lossy(&pdf);
        assert!(s.starts_with("%PDF-1.4") && s.trim_end().ends_with("%%EOF"));
        assert!(s.contains("(Paycheck Review) Tj"));
        assert!(s.contains("(Items for payroll to review) Tj"));
        assert!(s.contains("/Subtype /Image /Width 32 /Height 64"));
        assert!(s.contains("ACTION"), "missing hours and card tips should be flagged");
        assert!(s.contains(r"(10:00 AM\2266:00 PM) Tj"), "punch times with an en dash");

        let csv = report_csv(&stub(), &Settings::default(), &shifts, at);
        assert!(csv.starts_with('\u{feff}'));
        assert!(csv.contains("Employee,\"DOE, JANE\""));
        assert!(csv.contains("2026-11-11,10:00 AM–8:30 PM"));
        assert!(csv.contains("ACTION,Tips,Credit-card tips not on this check: $40.00,40.00,"), "{csv}");
        assert_eq!(file_name(&stub(), "pdf"), "Paycheck-review_2026-11-10_to_2026-11-23.pdf");
    }

    #[test]
    fn days_csv_lists_every_day() {
        let s = crate::Settings::default();
        let sh: Vec<crate::Shift> = serde_json::from_str(
            r#"[{"id":"a","clock_in":"2026-12-01T09:00:00","clock_out":"2026-12-01T17:30:00","breaks":[{"start":"2026-12-01T13:00:00","end":"2026-12-01T13:30:00"}]},
                {"id":"b","clock_in":"2026-12-02T08:00:00","clock_out":"2026-12-02T19:00:00","breaks":[]}]"#,
        )
        .unwrap();
        let r = crate::compute(&s, &sh, chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap().and_hms_opt(12, 0, 0).unwrap());
        let csv = days_csv(&r);
        let lines: Vec<&str> = csv.trim_start_matches('\u{feff}').lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("Date,Hours"));
        // oldest first; 11 h with no meal break: 8 regular + 3 overtime, and a flag
        assert!(lines[1].starts_with("2026-12-01,8.00,8.00,0.00,0.00,"), "{}", lines[1]);
        assert!(lines[2].starts_with("2026-12-02,11.00,8.00,3.00,0.00,"), "{}", lines[2]);
        assert!(lines[2].len() > lines[1].len(), "the long day carries a meal-break flag");
    }

    #[test]
    fn csv_neutralizes_formulas() {
        assert_eq!(csv_field("=HYPERLINK(1)"), "'=HYPERLINK(1)");
        assert_eq!(csv_field("-12.50"), "-12.50");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
    }
}
