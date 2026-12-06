//! Dates and time spans typed on the command line.

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};

use crate::error::{CliError, Res};

pub const DAY_MS: i64 = 86_400_000;
/// Far more than any exchange has, and small enough that the day arithmetic cannot overflow.
const MAX_YEARS: f64 = 100.0;

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// "2026-01-31" -> midnight UTC in ms.
pub fn parse_date(s: &str) -> Res<i64> {
    let day = NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d")
        .map_err(|_| CliError::new(format!("'{s}' is not a date")).hint("write dates as YYYY-MM-DD, e.g. 2026-01-31"))?;
    Ok(day.and_time(NaiveTime::MIN).and_utc().timestamp_millis())
}

/// ms -> "2026-01-31" (UTC).
pub fn fmt_date(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_else(|| "?".into())
}

/// How far back to look. Either `--years N` (decimals fine) or `--from`, and an optional `--to`.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct SpanArgs {
    /// Years of history ending today (default 1; 0.5 = six months)
    #[arg(long, conflicts_with = "from")]
    pub years: Option<f64>,
    /// First day, YYYY-MM-DD
    #[arg(long)]
    pub from: Option<String>,
    /// End day, YYYY-MM-DD, not included (default: today, so the span is stable all day)
    #[arg(long)]
    pub to: Option<String>,
}

impl SpanArgs {
    /// Like `resolve`, but with `default_years` when neither `--years` nor `--from` was given.
    pub fn resolve_or(&self, now_ms: i64, default_years: f64) -> Res<(i64, i64)> {
        let mut span = self.clone();
        if span.years.is_none() && span.from.is_none() {
            span.years = Some(default_years);
        }
        span.resolve(now_ms)
    }

    /// (from_ms, to_ms), both at midnight UTC, `to` exclusive.
    pub fn resolve(&self, now_ms: i64) -> Res<(i64, i64)> {
        let to = match &self.to {
            Some(s) => parse_date(s)?,
            None => now_ms - now_ms.rem_euclid(DAY_MS),
        };
        let from = match &self.from {
            Some(s) => parse_date(s)?,
            None => {
                let years = self.years.unwrap_or(1.0);
                let days = (years * 365.25).round();
                if !years.is_finite() || days < 1.0 {
                    return Err(CliError::new("--years must be a positive number").hint("for example --years 1 or --years 0.5"));
                }
                if years > MAX_YEARS {
                    return Err(CliError::new(format!("--years can be at most {MAX_YEARS}")).hint("crypto exchanges have no older data anyway"));
                }
                to - days as i64 * DAY_MS
            }
        };
        if from >= to {
            return Err(CliError::new(format!("the span is empty: {} is not before {}", fmt_date(from), fmt_date(to))));
        }
        Ok((from, to))
    }
}

/// The span as flags that reproduce it exactly, e.g. " --from 2025-12-06 --to 2026-12-06".
pub fn span_flags(from_ms: i64, to_ms: i64) -> String {
    format!(" --from {} --to {}", fmt_date(from_ms), fmt_date(to_ms))
}

/// Whole days between two timestamps.
pub fn days_between(first_ms: i64, last_ms: i64) -> usize {
    ((last_ms - first_ms).max(0) / DAY_MS) as usize
}


#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> i64 {
        parse_date(s).unwrap()
    }

    #[test]
    fn dates_round_trip() {
        assert_eq!(d("1970-01-02"), DAY_MS);
        assert_eq!(fmt_date(d("2026-12-06")), "2026-12-06");
        assert_eq!(fmt_date(d("2026-12-06") + 13 * 3_600_000), "2026-12-06");
    }

    #[test]
    fn bad_dates_are_friendly() {
        for bad in ["06/12/2026", "2026-13-01", "yesterday", ""] {
            let e = parse_date(bad).unwrap_err();
            assert!(e.message.contains("not a date"));
            assert!(e.hint.unwrap().contains("YYYY-MM-DD"));
        }
    }

    #[test]
    fn default_span_is_one_year_ending_today() {
        let now = d("2026-12-06") + 13 * 3_600_000;
        let (from, to) = SpanArgs::default().resolve(now).unwrap();
        assert_eq!(fmt_date(to), "2026-12-06");
        assert_eq!(fmt_date(from), "2025-12-06");
    }

    #[test]
    fn years_can_be_fractional() {
        let now = d("2026-12-06");
        let span = SpanArgs { years: Some(0.5), ..Default::default() };
        let (from, to) = span.resolve(now).unwrap();
        assert_eq!((to - from) / DAY_MS, 183);
        let span = SpanArgs { years: Some(3.0), ..Default::default() };
        let (from, to) = span.resolve(now).unwrap();
        assert_eq!((to - from) / DAY_MS, 1096);
    }

    #[test]
    fn default_years_can_be_chosen_by_the_caller() {
        let now = d("2026-12-06");
        let (from, to) = SpanArgs::default().resolve_or(now, 0.25).unwrap();
        assert_eq!((to - from) / DAY_MS, 91);
        let typed = SpanArgs { years: Some(1.0), ..Default::default() };
        assert_eq!((typed.resolve_or(now, 0.25).map(|(f, t)| (t - f) / DAY_MS)).unwrap(), 365);
    }

    #[test]
    fn explicit_dates_win() {
        let span = SpanArgs { from: Some("2025-01-01".into()), to: Some("2026-01-01".into()), ..Default::default() };
        let (from, to) = span.resolve(d("2026-12-06")).unwrap();
        assert_eq!((to - from) / DAY_MS, 365);
        let from_only = SpanArgs { from: Some("2026-12-01".into()), ..Default::default() };
        let (from, to) = from_only.resolve(d("2026-12-06") + 1000).unwrap();
        assert_eq!((fmt_date(from), fmt_date(to)), ("2026-12-01".to_string(), "2026-12-06".to_string()));
    }

    #[test]
    fn nonsense_spans_are_rejected() {
        let now = d("2026-12-06");
        for years in [0.0, -1.0, f64::NAN, 0.001] {
            let span = SpanArgs { years: Some(years), ..Default::default() };
            assert!(span.resolve(now).is_err(), "years {years}");
        }
        // REGRESSION: a huge --years used to overflow and panic.
        let huge = SpanArgs { years: Some(1e9), ..Default::default() };
        assert!(huge.resolve(now).unwrap_err().message.contains("at most"));
        let backwards = SpanArgs { from: Some("2026-02-01".into()), to: Some("2026-01-01".into()), ..Default::default() };
        assert!(backwards.resolve(now).is_err());
    }

    #[test]
    fn flags_reproduce_the_span() {
        assert_eq!(span_flags(d("2025-12-06"), d("2026-12-06")), " --from 2025-12-06 --to 2026-12-06");
        assert_eq!(days_between(0, 3 * DAY_MS + 5), 3);
    }
}
