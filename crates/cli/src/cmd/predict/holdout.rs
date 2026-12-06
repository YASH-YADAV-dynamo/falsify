//! The sealed holdout for predictors. Same pinned boundary and repeat-look warning as
//! `backtest`, but looks are recorded without any parameters, so they never count as trials.

use falsify_backtest::split_holdout;
use falsify_core::{Candle, Interval};
use falsify_data::{RunRecord, Store};

use crate::error::{CliError, Res};
use crate::range::{fmt_date, now_ms};

pub const DEFAULT_PCT: f64 = 20.0;

pub struct Seal {
    pub start_ms: Option<i64>,
    pub pinned: bool,
}

/// The pinned boundary if there is one, else where `pct` percent of the newest candles begin.
pub fn seal(store: &Store, name: &str, symbol: &str, interval: Interval, candles: &[Candle], pct: f64) -> Res<Seal> {
    let pinned = store.holdout_start(name, symbol, interval)?;
    Ok(Seal { start_ms: pinned.or_else(|| fresh_start(candles, pct)), pinned: pinned.is_some() })
}

pub fn fresh_start(candles: &[Candle], pct: f64) -> Option<i64> {
    split_holdout(candles, pct / 100.0).1.first().map(|c| c.ts_ms)
}

/// Makes a new boundary permanent. Call once the run has worked.
pub fn pin(store: &mut Store, name: &str, symbol: &str, interval: Interval, seal: &Seal) -> Res<()> {
    if let (false, Some(start)) = (seal.pinned, seal.start_ms) {
        store.pin_holdout_start(name, symbol, interval, start)?;
    }
    Ok(())
}

/// Refuses spans where there is nothing to test, with a hint on how to fix it.
pub fn check(seal: &Seal, candles: &[Candle], final_look: bool) -> Res<()> {
    let sealed_from = seal.start_ms.map(fmt_date).unwrap_or_default();
    let in_sample = seal.start_ms.map_or(candles.len(), |b| candles.partition_point(|c| c.ts_ms < b));
    match (final_look, seal.start_ms) {
        (true, None) => Err(CliError::new("there is no holdout to look at").hint("--final needs data held back: do not pass --holdout 0")),
        (true, Some(_)) if in_sample == candles.len() => Err(CliError::new(format!(
            "this span has no candles in the holdout, which is sealed from {sealed_from}"
        ))
        .hint("extend --to past that date")),
        (false, Some(_)) if in_sample == 0 => Err(CliError::new(format!(
            "no in-sample candles: everything from {sealed_from} on is the sealed holdout"
        ))
        .hint("start --from earlier than that date")),
        (false, None) if candles.is_empty() => Err(CliError::new("not enough candles to test").hint("try a longer span, e.g. --years 1")),
        _ => Ok(()),
    }
}

pub fn previous_looks(store: &Store, name: &str, symbol: &str) -> Res<u32> {
    Ok(store.holdout_looks(name, symbol)?)
}

pub fn record_look(store: &mut Store, name: &str, symbol: &str, interval: Interval, span: (i64, i64)) -> Res<()> {
    store.record_run(&RunRecord {
        ts_ms: now_ms(),
        strategy: name.to_string(),
        params_json: "{}".to_string(),
        symbol: symbol.to_string(),
        interval,
        from_ms: span.0,
        to_ms: span.1,
        sharpe: 0.0,
        used_holdout: true,
    })?;
    Ok(())
}

pub fn repeat_warning(name: &str, symbol: &str, looks: u32) -> Option<String> {
    (looks > 0).then(|| {
        format!(
            "WARNING: the holdout of {name} on {symbol} was already looked at {looks} time(s). It is no longer a clean test: treat this result as in-sample."
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use falsify_core::Decimal;

    fn candles(n: i64) -> Vec<Candle> {
        (0..n)
            .map(|i| Candle {
                ts_ms: i * 60_000,
                open: Decimal::ONE,
                high: Decimal::ONE,
                low: Decimal::ONE,
                close: Decimal::ONE,
                volume: Decimal::ONE,
                turnover: Decimal::ONE,
            })
            .collect()
    }

    #[test]
    fn fresh_boundary_seals_the_newest_share() {
        let c = candles(100);
        assert_eq!(fresh_start(&c, 20.0), Some(80 * 60_000));
        assert_eq!(fresh_start(&c, 0.0), None);
    }

    #[test]
    fn pinned_boundary_wins_over_a_new_split() {
        let mut store = Store::open_in_memory().unwrap();
        let c = candles(100);
        let first = seal(&store, "predict-mark", "BTCUSDT", Interval::M1, &c, 20.0).unwrap();
        assert!(!first.pinned);
        pin(&mut store, "predict-mark", "BTCUSDT", Interval::M1, &first).unwrap();
        let longer = candles(200);
        let again = seal(&store, "predict-mark", "BTCUSDT", Interval::M1, &longer, 20.0).unwrap();
        assert_eq!((again.pinned, again.start_ms), (true, Some(80 * 60_000)));
        let none = seal(&store, "predict-mark", "ETHUSDT", Interval::M1, &longer, 0.0).unwrap();
        assert_eq!(none.start_ms, None);
    }

    #[test]
    fn looks_are_counted_without_becoming_trials() {
        let mut store = Store::open_in_memory().unwrap();
        assert_eq!(previous_looks(&store, "predict-mark", "BTCUSDT").unwrap(), 0);
        record_look(&mut store, "predict-mark", "BTCUSDT", Interval::M1, (0, 1)).unwrap();
        assert_eq!(previous_looks(&store, "predict-mark", "BTCUSDT").unwrap(), 1);
        assert_eq!(store.trial_count("predict-mark", "BTCUSDT").unwrap(), 0);
        assert!(repeat_warning("predict-mark", "BTCUSDT", 0).is_none());
        assert!(repeat_warning("predict-mark", "BTCUSDT", 1).unwrap().contains("already looked at 1 time"));
    }

    #[test]
    fn empty_sides_are_refused_with_a_hint() {
        let c = candles(100);
        let sealed = Seal { start_ms: Some(80 * 60_000), pinned: true };
        assert!(check(&sealed, &c, false).is_ok());
        assert!(check(&sealed, &c, true).is_ok());
        assert!(check(&sealed, &c[..50], true).unwrap_err().message.contains("no candles in the holdout"));
        assert!(check(&sealed, &c[80..], false).unwrap_err().message.contains("no in-sample"));
        let open = Seal { start_ms: None, pinned: false };
        assert!(check(&open, &c, true).unwrap_err().message.contains("no holdout"));
        assert!(check(&open, &c, false).is_ok());
    }
}
