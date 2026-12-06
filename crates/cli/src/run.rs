//! One backtest, start to finish: data, split, run, statistics, journal. No printing here.

use falsify_backtest as backtest;
use falsify_core::{BacktestConfig, BacktestResult, Interval, Metrics, Note, Params, StrategyInfo};
use falsify_data::{RunRecord, Store};
use falsify_stats::{LessonContext, StatsContext, compute, lessons};
use rust_decimal::prelude::ToPrimitive;

use crate::error::{CliError, Res};
use crate::range::{days_between, fmt_date, now_ms};
use crate::{fetch, ui};

pub const DEFAULT_HOLDOUT_PCT: f64 = 20.0;

/// Everything that defines one run.
pub struct Setup {
    pub info: StrategyInfo,
    /// Defaults overlaid with what the user typed.
    pub params: Params,
    /// Only what the user typed (for reproducing the run in a hint).
    pub explicit: Params,
    pub symbol: String,
    pub interval: Interval,
    pub from_ms: i64,
    pub to_ms: i64,
    pub cfg: BacktestConfig,
    pub holdout_pct: f64,
    pub final_look: bool,
    pub half_life_days: Option<f64>,
}

impl Setup {
    pub fn new(info: StrategyInfo, symbol: &str, interval: Interval, from_ms: i64, to_ms: i64) -> Self {
        Self {
            info,
            params: info.resolve(&Params::new()),
            explicit: Params::new(),
            symbol: symbol.to_string(),
            interval,
            from_ms,
            to_ms,
            cfg: BacktestConfig::new(symbol, interval),
            holdout_pct: DEFAULT_HOLDOUT_PCT,
            final_look: false,
            half_life_days: None,
        }
    }
}

pub struct Outcome {
    pub result: BacktestResult,
    pub metrics: Metrics,
    pub bench_return: f64,
    pub notes: Vec<Note>,
    pub trials: u32,
    pub first_ms: i64,
    pub last_ms: i64,
    pub tested_len: usize,
    pub holdout_len: usize,
    /// Open time of the first sealed candle, pinned on the first run of this
    /// strategy, symbol and interval. None when no holdout was ever requested.
    pub holdout_start_ms: Option<i64>,
    /// Runs that looked at the holdout before this one (strategy and symbol).
    pub previous_looks: u32,
}

pub fn find_strategy(name: &str) -> Res<StrategyInfo> {
    falsify_strategies::find(name).ok_or_else(|| {
        let names: Vec<&str> = falsify_strategies::all().iter().map(|s| s.name).collect();
        CliError::new(format!("unknown strategy '{name}'")).hint(format!("available: {}  (see: falsify strategies)", names.join(", ")))
    })
}

pub fn execute(store: &mut Store, s: &Setup) -> Res<Outcome> {
    fetch::ensure_range(store, &s.symbol, s.interval, s.from_ms, s.to_ms)?;
    let candles = store.candles(&s.symbol, s.interval, s.from_ms, s.to_ms)?;
    let (Some(first), Some(last)) = (candles.first(), candles.last()) else {
        return Err(CliError::new(format!("no candles found for {} {}", s.symbol, s.interval))
            .hint("check the symbol (e.g. BTCUSDT) and that the dates are not in the future"));
    };
    let (first_ms, last_ms) = (first.ts_ms, last.ts_ms);

    // The holdout boundary is pinned on the first run and reused forever after, so a later or
    // longer span can never turn sealed candles into in-sample ones. --holdout only matters
    // for that first run.
    let pinned = store.holdout_start(s.info.name, &s.symbol, s.interval)?;
    let boundary = pinned.or_else(|| {
        let (_, fresh) = backtest::split_holdout(&candles, s.holdout_pct / 100.0);
        fresh.first().map(|c| c.ts_ms)
    });
    let cut = boundary.map_or(candles.len(), |b| candles.partition_point(|c| c.ts_ms < b));
    let (in_sample, holdout) = candles.split_at(cut);
    let tested = if s.final_look { holdout } else { in_sample };
    let (Some(t_first), Some(t_last)) = (tested.first(), tested.last()) else {
        let sealed_from = boundary.map(fmt_date).unwrap_or_default();
        return Err(match (s.final_look, pinned) {
            (true, None) => CliError::new("there is no holdout to look at").hint("--final needs data held back: do not pass --holdout 0"),
            (true, Some(_)) => CliError::new(format!("this span has no candles in the holdout, which is sealed from {sealed_from}"))
                .hint("extend --to past that date"),
            (false, Some(_)) => CliError::new(format!("no in-sample candles: everything from {sealed_from} on is the sealed holdout"))
                .hint("start --from earlier than that date"),
            (false, None) => CliError::new("not enough candles to test").hint("try a longer span, e.g. --years 2"),
        });
    };
    let (t_from, t_to) = (t_first.ts_ms, t_last.ts_ms + s.interval.millis());
    let data_days = days_between(t_first.ts_ms, t_last.ts_ms);

    let mut strategy = (s.info.build)(&s.params);
    let warmup = strategy.warmup();
    if tested.len() <= warmup {
        return Err(CliError::new(format!(
            "{} needs {warmup} candles before its first trade, but only {} are available",
            s.info.name,
            ui::count(tested.len())
        ))
        .hint("try a longer span, e.g. --years 2, or smaller parameters"));
    }
    let result = backtest::run(strategy.as_mut(), tested, &s.cfg)?;
    let bench = backtest::buy_and_hold(tested, &s.cfg)?;

    // Trials = distinct parameter sets run in-sample. A repeat of an already-tried set (for
    // example the quick run `review` journals) is not a new trial; a holdout look is not a trial.
    let before = store.trial_count(s.info.name, &s.symbol)?;
    let params_json = s.params.to_json();
    let is_new_trial = !s.final_look && !store.has_params(s.info.name, &s.symbol, &params_json)?;
    let trials = (before + u32::from(is_new_trial)).max(1);
    let previous_looks = store.holdout_looks(s.info.name, &s.symbol)?;
    let metrics = compute(&result, s.cfg.initial_equity, &StatsContext { trials, half_life_days: s.half_life_days });

    let holdout_start_ms = match boundary {
        Some(b) if pinned.is_none() && !holdout.is_empty() => Some(store.pin_holdout_start(s.info.name, &s.symbol, s.interval, b)?),
        _ => pinned,
    };
    store.record_run(&RunRecord {
        ts_ms: now_ms(),
        strategy: s.info.name.to_string(),
        params_json,
        symbol: s.symbol.clone(),
        interval: s.interval,
        from_ms: t_from,
        to_ms: t_to,
        sharpe: metrics.sharpe,
        used_holdout: s.final_look,
    })?;
    let mut notes = lessons(
        &result,
        &metrics,
        &LessonContext {
            cfg: &s.cfg,
            params_count: s.params.len(),
            holdout_used: s.final_look,
            previous_holdout_looks: previous_looks,
            data_days,
        },
    );
    notes.truncate(5);

    Ok(Outcome {
        bench_return: bench.total_return(s.cfg.initial_equity),
        result,
        metrics,
        notes,
        trials,
        first_ms,
        last_ms,
        tested_len: tested.len(),
        holdout_len: holdout.len(),
        holdout_start_ms,
        previous_looks,
    })
}

/// Equity curve as plain numbers, for the sparkline.
pub fn equity_values(result: &BacktestResult) -> Vec<f64> {
    result.equity.iter().filter_map(|p| p.equity.to_f64()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::range::{DAY_MS, parse_date};
    use falsify_core::{Candle, Decimal};

    const H: i64 = 3_600_000;

    /// A store that already holds `days` of wavy 1h candles from 2024-01-01, so `execute`
    /// never needs the network.
    fn seeded_store(days: i64) -> (Store, i64) {
        let start = parse_date("2024-01-01").unwrap();
        let candles: Vec<Candle> = (0..days * 24)
            .map(|i| {
                let p = Decimal::from(1000 + ((i as f64 / 7.0).sin() * 50.0) as i64 + (i % 5));
                Candle { ts_ms: start + i * H, open: p, high: p + Decimal::ONE, low: p - Decimal::ONE, close: p, volume: Decimal::ONE, turnover: Decimal::ONE }
            })
            .collect();
        let mut store = Store::open_in_memory().unwrap();
        store.save_page("BTCUSDT", Interval::H1, &candles, (start, start + days * DAY_MS)).unwrap();
        (store, start)
    }

    fn setup(start: i64, days: i64, fast: f64, final_look: bool) -> Setup {
        let info = falsify_strategies::find("sma_cross").unwrap();
        let mut s = Setup::new(info, "BTCUSDT", Interval::H1, start, start + days * DAY_MS);
        s.explicit = Params::new().with("fast", fast).with("slow", 6.0);
        s.params = info.resolve(&s.explicit);
        s.final_look = final_look;
        s
    }

    #[test]
    fn holdout_boundary_is_pinned_and_a_longer_span_cannot_leak_it_into_in_sample() {
        let (mut store, start) = seeded_store(20);
        let first = execute(&mut store, &setup(start, 10, 2.0, false)).unwrap();
        // 240 candles, 20% sealed: the holdout starts at candle 192.
        assert_eq!((first.tested_len, first.holdout_len), (192, 48));
        let boundary = start + 192 * H;
        assert_eq!(first.holdout_start_ms, Some(boundary));

        // REGRESSION: a later --to used to re-split 80/20, putting candles 192..384 in-sample.
        let later = execute(&mut store, &setup(start, 20, 2.0, false)).unwrap();
        assert_eq!(later.tested_len, 192, "in-sample must stop at the pinned boundary");
        assert_eq!(later.holdout_start_ms, Some(boundary));

        // --holdout 0 cannot unseal it either.
        let mut no_holdout = setup(start, 20, 2.0, false);
        no_holdout.holdout_pct = 0.0;
        assert_eq!(execute(&mut store, &no_holdout).unwrap().tested_len, 192);

        // --final tests exactly from the pinned boundary, and the second look is counted.
        let final1 = execute(&mut store, &setup(start, 20, 2.0, true)).unwrap();
        assert_eq!((final1.tested_len, final1.first_ms), (480 - 192, start));
        assert_eq!(final1.result.equity.first().map(|p| p.ts_ms >= boundary), Some(true));
        assert_eq!(final1.previous_looks, 0);
        let final2 = execute(&mut store, &setup(start, 20, 2.0, true)).unwrap();
        assert_eq!(final2.previous_looks, 1);
        assert!(final2.notes.iter().any(|n| n.title.contains("holdout was already used")));

        // A span that starts inside the holdout has no in-sample data: friendly error.
        let inside = setup(start + 9 * DAY_MS, 5, 2.0, false);
        let err = execute(&mut store, &inside).err().expect("should refuse");
        assert!(err.message.contains("sealed holdout"), "{}", err.message);
    }

    #[test]
    fn trials_count_new_parameter_sets_only() {
        let (mut store, start) = seeded_store(10);
        let trials = |store: &mut Store, fast: f64, final_look: bool| execute(store, &setup(start, 10, fast, final_look)).unwrap().trials;
        assert_eq!(trials(&mut store, 2.0, false), 1);
        assert_eq!(trials(&mut store, 2.0, false), 1, "a repeat (e.g. review's quick run) is not a new trial");
        assert_eq!(trials(&mut store, 3.0, false), 2);
        assert_eq!(trials(&mut store, 4.0, true), 2, "a holdout look is not a trial");
        assert_eq!(trials(&mut store, 2.0, false), 2);
        assert_eq!(store.trial_count("sma_cross", "BTCUSDT").unwrap(), 2);
    }
}
