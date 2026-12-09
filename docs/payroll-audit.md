# Payroll engine audit

Review of every calculation in the app against California and federal payroll rules, for an
hourly, non-exempt restaurant shift supervisor in Huntington Beach (Orange County), paid
biweekly, filing Single (federal) and S/0 (California). Date of review: December 9, 2026.

Method: every rule was read in the code (`core/src/lib.rs`, `tax.rs`, `paystub.rs`, `report.rs`),
recomputed by hand, and pinned with tests. The tests use expected values worked out on paper, not
values the engine produced. Withholding is also checked against three real paystubs (10/30,
11/13 and 11/27/2026), and it matches to the cent.

## Verified correct

| Area | Rule | How it was checked |
|---|---|---|
| Daily overtime | 1.5× over 8 h in a workday; 2× over 12 h (Lab. Code § 510) | test `daily_overtime_and_double_time` |
| Weekly overtime | 1.5× for straight-time hours over 40; daily-OT hours aren't counted twice | `weekly_overtime_no_pyramiding`, `audit_full_workweek_...` |
| 7th consecutive day | First 8 h at 1.5×, over 8 at 2×, only when all 7 days of the workweek are worked | `seventh_consecutive_day`, `audit_full_workweek_...` (63 h: 40 reg / 22 OT / 1 DT = $1,650.00) |
| Workweek | Fixed 7-day week starting on the pay period's weekday (Tuesday) | calendar matches the stubs' Tue–Mon periods |
| Meal periods | 1st meal by the end of the 5th hour (waivable ≤ 6 h); 2nd by the end of the 10th (waivable ≤ 12 h if the 1st was taken); ≥ 30 min (§ 512) | `meal_flags` |
| Meal premium | 1 h at the regular rate of compensation, at most one per day (§ 226.7; *Ferra*, 2021). With no bonuses or differentials, that's the base rate | code review |
| Rest breaks | 10 min per 4 h or major fraction; none under 3.5 h | `audit_rest_break_counts` (3.5 / 6 / 6.1 / 10 / 10.1 / 14 / 14.1 h) |
| Sick leave | 1 h per 30 h worked (§ 246(b)), overtime hours included | stub: 92.55 h → 3.08 h; `audit_take_home_identity_...` |
| Tips | Cash tips declared: taxed (FIT, FICA, CA PIT, SDI), then deducted from net ("In/Out"). Card tips: taxed and paid in the check. Tips never count toward the wage (§ 351) | stub net reconciles; `tips_taxed_but_not_in_check`, `card_tips_...` |
| Net pay | check = gross − taxes − cash tips; take-home = check + cash tips | `audit_take_home_identity_...` |
| Federal withholding 2026 | Pub 15-T annual percentage method, Single, standard: Step 1(g) $8,600; table rebuilt from the 2026 brackets and $16,100 standard deduction | `fed_2026_table_rebuilds_from_brackets`, 3 real stubs |
| California withholding 2026 | DE 44 Method B: low-income exemption, standard deduction $5,706, rates ×1.1 | 3 real stubs |
| FICA | SS 6.2% to the wage base, stopping exactly at the cap; Medicare 1.45% + 0.9% on wages over $200k YTD | `ss_cap_and_additional_medicare` |
| CA SDI | 1.3% (2026), 1.4% (2027), no wage cap since 2024 | stubs; `tables_2027_official_parts` |
| Daily attribution | Each day's taxes = increase in the paycheck's withholding, so the days add up exactly to the check | `day_taxes_sum_to_period_withholding` |
| Payday | Within 7 days after the period ends (§ 204(d)); the stubs show 4 days | review check |
| Minimum wage | $16.90 (2026), $17.40 (2027, certified by Dept. of Finance on 7/31/2026). Huntington Beach and Orange County have no local minimum | tables |
| Split shift | 1 h at minimum wage, offset by pay above minimum that day (Wage Order 5 § 4(C)) | formula review |
| Federal qualified OT (2025–2028) | Deduction counts only the FLSA half-time premium on hours over 40/week. California daily OT doesn't qualify, and California taxes it in full | `audit_full_workweek_...` ($253.00 on 23 FLSA OT hours) |

## Found and fixed in this review

1. **2027 tax tables.** The 1/8/2027 paycheck (period 12/22–1/4) would have used 2026 federal
   brackets and the 2026 Social Security cap. Now it uses the official 2027 federal figures (Rev. Proc. 2026-35:
   standard deduction $16,600; brackets 12,800 / 52,025 / 109,125 / 208,325 / 264,550 / 661,375),
   SS wage base $192,300, SDI 1.4% and minimum wage $17.40. California PIT 2027 is still an
   estimate (see below).
2. **Year to date by pay date.** YTD was grouped by the date worked. Payroll and the W-2 count wages
   when they're paid, so late-December shifts paid in January belong to the next year. YTD now
   follows the paycheck date, and the baseline is keyed to the baseline stub's pay year.
   Test: `audit_year_to_date_follows_pay_date`.
3. **Dollar amounts on flags double-counted.** Unpaid hours were priced at 1.5×, and the
   missing-OT flag counted the same hours' premium again. In the test case the items summed to $678.67
   against a real shortfall of $546.67. Pricing now splits it without overlap:
   - unpaid hours at straight time
   - OT at its 0.5× premium
   - DT at its 1× premium over straight time, net of any OT already paid on those hours

   These three add up to exactly the wage difference, and the report shows the total.
   Test: `compare_catches_missing_hours_ot_tips_and_premiums` ($286.00 + $131.67 + $22.00 =
   $439.67 = wage gap).
4. **Tip-pool flag overstated the law.** Under § 351, an employer's *agent* can't share in a tip
   pool, but shift supervisors who mainly do service work may (*Chau v. Starbucks*, 2009). The
   federal bar (29 U.S.C. § 203(m)(2)(B)) applies to managers who meet the executive-duties test.
   The flag is now "verify eligibility".
5. **Split shifts missed within one shift.** Only gaps between separate punches were checked. An
   unpaid break over 1 h inside a single shift is now flagged for verification as a possible split
   shift.
6. **Sick-leave check counted premium "hours" as hours worked.** Meal/rest/split premium lines
   are paid hours, not hours worked. They're now excluded from the accrual check.

## Assumptions and limits (not errors)

- **California 2027 income-tax withholding is estimated.** EDD's 2027 DE 44 couldn't be reached
  from the build environment. The reported 2027 standard deduction ($5,900) implies 3.4% indexing,
  which is applied to the 2026 thresholds. The app shows a notice. Your first 2027 stub's review
  recomputes California withholding and shows any difference. Expect a few dollars at most.
- **The workday is the clock-in date.** A shift that crosses midnight counts entirely on the day you
  clocked in. California lets the employer fix any 24-hour workday (§ 500(a)). If your employer
  uses midnight-to-midnight and a shift runs past midnight, daily OT could differ slightly. This
  doesn't affect shifts that end before midnight.
- **No pre-tax deductions are modeled.** The stubs have none. If you enroll in a 401(k) or Section
  125 health plan, those reduce taxable wages, and income-tax estimates will run high until a
  setting is added.
- **Sick-leave balance isn't capped.** Employers may cap accrual at 80 h / 10 days (§ 246(b)(4)).
  Your balance (48.65 h) is under that cap.
- **Fast-food minimum wage ($20, AB 1228) doesn't apply.** It covers limited-service chains with
  60+ locations nationwide. A full-service restaurant isn't covered.
- **Rest-break premiums can't be detected.** Paid rest breaks don't appear in punches. Add any premium you were paid as premium hours on the shift.
- **Regular rate.** OT is figured on the base rate. If you ever receive a non-discretionary bonus
  or shift differential, it must be built into the regular rate for OT and premiums. The paystub
  review flags this when it sees one.
- **Federal "no tax on tips / overtime" (2025–2028)** is a deduction claimed when you file. It
  doesn't change withholding or California tax.

## Re-checking each year

The tests named above encode the rules. When new tables are entered in `tax.rs`, `cargo test`
must stay green, and the first stub of the year should review as "Taxes withheld match the
official tables."
