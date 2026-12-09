//! Payroll withholding tables.
//!
//! These reproduce how a payroll system withholds from ONE paycheck. They are
//! not your final income tax (that is settled when you file your return).
//!
//! 2026 values were checked against three real Polly's Inc biweekly paystubs
//! (10/30, 11/13 and 11/27/2026). See the `paystub_*` tests in `lib.rs`.
//! Every federal, California, Social Security, Medicare and SDI line matched
//! to the cent.
//!
//! Every January: add the new year's table below and point `tables_for_year`
//! at it. Sources: IRS Pub 15-T (Worksheet 1A, annual, Single/MFS, Standard)
//! and EDD DE 44 "Method B - Exact Calculation" (single, annual).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bracket {
    /// Annual wage at which this bracket starts.
    pub over: f64,
    /// Tax owed on everything below `over`.
    pub base: f64,
    pub rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaxTables {
    pub year: i32,
    /// True when these are the real published tables for `year`.
    /// False means some figures are estimates: the UI shows `provisional_note`.
    pub verified: bool,
    /// What isn't official yet (shown as a notice when `verified` is false).
    pub provisional_note: String,
    // Federal (Pub 15-T, Worksheet 1A, W-4 2020+, Single, Step 2 unchecked)
    pub fed_single_step1g: f64,
    pub fed_single_brackets: Vec<Bracket>,
    // FICA
    pub ss_rate: f64,
    pub ss_wage_base: f64,
    pub medicare_rate: f64,
    pub addl_medicare_rate: f64,
    pub addl_medicare_threshold: f64,
    // California (DE 44 Method B, single)
    pub ca_low_income_exemption_single: f64,
    pub ca_standard_deduction_single: f64,
    pub ca_allowance_credit: f64,
    pub ca_single_brackets: Vec<Bracket>,
    pub ca_sdi_rate: f64,
    // Labor law
    pub ca_min_wage: f64,
}

fn b(over: f64, base: f64, rate: f64) -> Bracket {
    Bracket { over, base, rate }
}

pub fn tables_2026() -> TaxTables {
    TaxTables {
        year: 2026,
        verified: true,
        provisional_note: String::new(),
        fed_single_step1g: 8_600.0,
        fed_single_brackets: vec![
            b(0.0, 0.0, 0.0),
            b(7_500.0, 0.0, 0.10),
            b(19_900.0, 1_240.0, 0.12),
            b(57_900.0, 5_800.0, 0.22),
            b(113_200.0, 17_966.0, 0.24),
            b(209_275.0, 41_024.0, 0.32),
            b(263_725.0, 58_448.0, 0.35),
            b(648_100.0, 192_979.25, 0.37),
        ],
        ss_rate: 0.062,
        ss_wage_base: 184_500.0,
        medicare_rate: 0.0145,
        addl_medicare_rate: 0.009,
        addl_medicare_threshold: 200_000.0,
        ca_low_income_exemption_single: 18_896.0,
        ca_standard_deduction_single: 5_706.0,
        ca_allowance_credit: 168.30,
        // Bases are cumulative tax at each threshold.
        // The 1.1%-6.6% rows were confirmed against the paystubs.
        // The higher rows are indexed from 2025 and only matter above
        // about $63k/yr of wages. Re-check them against DE 44 if you get there.
        ca_single_brackets: ca_brackets(&[
            (0.0, 0.011),
            (11_079.0, 0.022),
            (26_264.0, 0.044),
            (41_452.0, 0.066),
            (57_542.0, 0.088),
            (72_724.0, 0.1023),
            (371_479.0, 0.1133),
            (445_771.0, 0.1243),
            (742_953.0, 0.1353),
            (1_000_000.0, 0.1463),
        ]),
        ca_sdi_rate: 0.013,
        ca_min_wage: 16.90,
    }
}

/// 2027 tables.
///
/// Official: federal brackets and standard deduction (Rev. Proc. 2026-35:
/// single $16,600; 10% to $12,800, 12% to $52,025, 22% to $109,125, 24% to
/// $208,325, 32% to $264,550, 35% to $661,375), Social Security wage base
/// $192,300 (SSA, Oct 14 2026), CA SDI 1.4% (EDD) and CA minimum wage $17.40
/// (Dept. of Finance, Jul 31 2026). Pub 15-T's Step 1(g) for Single stays
/// $8,600, so the annual table starts at $16,600 - $8,600 = $8,000.
///
/// Estimated: California PIT (DE 44 Method B). The EDD tables weren't
/// reachable when this was written; reported 2027 standard deduction is
/// $5,900 (2026: $5,706, i.e. +3.4%), so the 2026 thresholds are indexed by
/// the same factor. Check against your first 2027 paystub: the paystub
/// review recomputes California withholding and will show any difference.
pub fn tables_2027() -> TaxTables {
    let mut t = tables_2026();
    t.year = 2027;
    t.verified = false;
    t.provisional_note = "2027: federal, Social Security, Medicare, SDI (1.4%) and minimum wage ($17.40) use the official figures. California income-tax withholding is estimated (2026 tables indexed 3.4%) until checked against EDD's 2027 DE 44; it may be off by a few dollars per check.".into();
    t.fed_single_brackets =
        fed_brackets(8_000.0, &[(12_800.0, 0.10), (52_025.0, 0.12), (109_125.0, 0.22), (208_325.0, 0.24), (264_550.0, 0.32), (661_375.0, 0.35)], 0.37);
    t.ss_wage_base = 192_300.0;
    t.ca_sdi_rate = 0.014;
    t.ca_min_wage = 17.40;
    let k = 5_900.0 / 5_706.0;
    let idx = |v: f64| (v * k).round();
    t.ca_standard_deduction_single = 5_900.0;
    t.ca_low_income_exemption_single = idx(18_896.0);
    t.ca_allowance_credit = (168.30 * k * 10.0).round() / 10.0;
    let rows: Vec<(f64, f64)> = [
        (0.0, 0.011),
        (11_079.0, 0.022),
        (26_264.0, 0.044),
        (41_452.0, 0.066),
        (57_542.0, 0.088),
        (72_724.0, 0.1023),
        (371_479.0, 0.1133),
        (445_771.0, 0.1243),
        (742_953.0, 0.1353),
    ]
    .iter()
    .map(|&(o, r)| (idx(o), r))
    .chain(std::iter::once((1_000_000.0, 0.1463)))
    .collect();
    t.ca_single_brackets = ca_brackets(&rows);
    t
}

/// Pub 15-T annual table from the tax brackets: thresholds are shifted by
/// (standard deduction - Step 1(g)); `tops` are (bracket top of taxable income, rate).
fn fed_brackets(shift: f64, tops: &[(f64, f64)], top_rate: f64) -> Vec<Bracket> {
    let mut out = vec![b(0.0, 0.0, 0.0)];
    let mut lower = 0.0;
    let mut base = 0.0;
    for &(top, rate) in tops {
        out.push(b(shift + lower, round2(base), rate));
        base += (top - lower) * rate;
        lower = top;
    }
    out.push(b(shift + lower, round2(base), top_rate));
    out
}

pub fn tables_for_year(year: i32) -> TaxTables {
    match year {
        ..=2026 => {
            let mut t = tables_2026();
            if year < 2026 {
                t.verified = false;
                t.year = year;
                t.provisional_note = format!("{year}: using 2026 tables. Figures for {year} may differ.");
            }
            t
        }
        2027 => tables_2027(),
        _ => {
            let mut t = tables_2027();
            t.year = year;
            t.provisional_note = format!("{year}: official withholding tables aren't loaded yet; using 2027 figures. Estimates may be off by a few dollars.");
            t
        }
    }
}

fn ca_brackets(rows: &[(f64, f64)]) -> Vec<Bracket> {
    let mut out = Vec::new();
    let mut base = 0.0;
    for (i, &(over, rate)) in rows.iter().enumerate() {
        if i > 0 {
            let (prev_over, prev_rate) = rows[i - 1];
            base += (over - prev_over) * prev_rate;
        }
        out.push(Bracket { over, base: round2(base), rate });
    }
    out
}

fn bracket_tax(brackets: &[Bracket], amount: f64) -> f64 {
    if amount <= 0.0 {
        return 0.0;
    }
    let row = brackets.iter().rev().find(|r| amount > r.over).unwrap_or(&brackets[0]);
    row.base + (amount - row.over) * row.rate
}

pub fn round2(x: f64) -> f64 {
    (x * 100.0 + if x >= 0.0 { 0.5 } else { -0.5 }).trunc() / 100.0
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct Withholding {
    pub federal: f64,
    pub social_security: f64,
    pub medicare: f64,
    pub california: f64,
    pub ca_sdi: f64,
}

impl Withholding {
    pub fn total(&self) -> f64 {
        round2(self.federal + self.social_security + self.medicare + self.california + self.ca_sdi)
    }
    pub fn sub(&self, o: &Withholding) -> Withholding {
        Withholding {
            federal: round2(self.federal - o.federal),
            social_security: round2(self.social_security - o.social_security),
            medicare: round2(self.medicare - o.medicare),
            california: round2(self.california - o.california),
            ca_sdi: round2(self.ca_sdi - o.ca_sdi),
        }
    }
    pub fn add(&self, o: &Withholding) -> Withholding {
        Withholding {
            federal: round2(self.federal + o.federal),
            social_security: round2(self.social_security + o.social_security),
            medicare: round2(self.medicare + o.medicare),
            california: round2(self.california + o.california),
            ca_sdi: round2(self.ca_sdi + o.ca_sdi),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WithholdingInputs {
    /// Taxable gross for this paycheck: wages, premiums and declared tips.
    pub gross: f64,
    pub periods_per_year: f64,
    /// Social Security wages already paid this calendar year (for the wage-base cap).
    pub ytd_ss_wages: f64,
    /// Medicare wages already paid this calendar year (for the 0.9% additional tax).
    pub ytd_medicare_wages: f64,
    pub ca_allowances: u32,
    pub fed_extra_per_period: f64,
    pub ca_extra_per_period: f64,
}

/// Withholding for one paycheck, the way the payroll system computes it.
pub fn withhold(t: &TaxTables, i: &WithholdingInputs) -> Withholding {
    let g = i.gross.max(0.0);
    let annual = g * i.periods_per_year;

    // Federal: Pub 15-T Worksheet 1A, Single, standard
    let adj = annual - t.fed_single_step1g;
    let fed_annual = bracket_tax(&t.fed_single_brackets, adj);
    let federal = round2((fed_annual / i.periods_per_year).max(0.0) + i.fed_extra_per_period);

    // Social Security, capped at the wage base
    let ss_room = (t.ss_wage_base - i.ytd_ss_wages).max(0.0);
    let social_security = round2(g.min(ss_room) * t.ss_rate);

    // Medicare + 0.9% additional over $200k YTD (employer withholds at $200k regardless of status)
    let over = (i.ytd_medicare_wages + g - t.addl_medicare_threshold).max(0.0).min(g);
    let medicare = round2(g * t.medicare_rate + over * t.addl_medicare_rate);

    // California: DE 44 Method B
    let california = if annual < t.ca_low_income_exemption_single {
        0.0
    } else {
        let taxable = annual - t.ca_standard_deduction_single;
        let tax = bracket_tax(&t.ca_single_brackets, taxable) - t.ca_allowance_credit * i.ca_allowances as f64;
        round2((tax / i.periods_per_year).max(0.0) + i.ca_extra_per_period)
    };

    // CA SDI (State Disability Insurance + Paid Family Leave), no wage cap since 2024
    let ca_sdi = round2(g * t.ca_sdi_rate);

    Withholding { federal, social_security, medicare, california, ca_sdi }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fed_2026_table_rebuilds_from_brackets() {
        // the hand-entered 2026 Pub 15-T table equals the one derived from the tax brackets
        let derived =
            fed_brackets(7_500.0, &[(12_400.0, 0.10), (50_400.0, 0.12), (105_700.0, 0.22), (201_775.0, 0.24), (256_225.0, 0.32), (640_600.0, 0.35)], 0.37);
        let t = tables_2026();
        assert_eq!(derived.len(), t.fed_single_brackets.len());
        for (a, b) in derived.iter().zip(&t.fed_single_brackets) {
            assert!((a.over - b.over).abs() < 0.005 && (a.base - b.base).abs() < 0.005 && a.rate == b.rate, "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn tables_2027_official_parts() {
        let t = tables_for_year(2027);
        assert_eq!(t.ss_wage_base, 192_300.0);
        assert_eq!(t.ca_sdi_rate, 0.014);
        assert_eq!(t.ca_min_wage, 17.40);
        assert!(!t.verified && !t.provisional_note.is_empty());
        let f = &t.fed_single_brackets;
        assert_eq!((f[1].over, f[1].base, f[1].rate), (8_000.0, 0.0, 0.10));
        assert_eq!((f[2].over, f[2].base), (20_800.0, 1_280.0));
        assert_eq!((f[3].over, f[3].base), (60_025.0, 5_987.0));
        assert_eq!((f[4].over, f[4].base), (117_125.0, 18_549.0));
        // $2,000 biweekly, Single: annual 52,000 - 8,600 = 43,400 -> 1,280 + 12% x 22,600 = 3,992 -> 153.54
        let w = withhold(
            &t,
            &WithholdingInputs {
                gross: 2_000.0,
                periods_per_year: 26.0,
                ytd_ss_wages: 0.0,
                ytd_medicare_wages: 0.0,
                ca_allowances: 0,
                fed_extra_per_period: 0.0,
                ca_extra_per_period: 0.0,
            },
        );
        assert_eq!(w.federal, 153.54);
        assert_eq!(w.ca_sdi, 28.0);
        assert_eq!(w.social_security, 124.0);
        assert_eq!(w.medicare, 29.0);
    }

    #[test]
    fn ss_cap_and_additional_medicare() {
        let t = tables_2026();
        let w = withhold(
            &t,
            &WithholdingInputs {
                gross: 3_000.0,
                periods_per_year: 26.0,
                ytd_ss_wages: 183_500.0,
                ytd_medicare_wages: 199_000.0,
                ca_allowances: 0,
                fed_extra_per_period: 0.0,
                ca_extra_per_period: 0.0,
            },
        );
        assert_eq!(w.social_security, 62.0); // only $1,000 left under the cap
        assert_eq!(w.medicare, round2(3_000.0 * 0.0145 + 2_000.0 * 0.009));
    }
}
