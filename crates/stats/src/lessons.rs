//! Plain-English lessons. Each detector looks for one classic mistake and returns at most one note.

use std::cmp::Reverse;

use falsify_core::{Metrics, Note, Severity};

use crate::LessonContext;

const MAX_LESSONS: usize = 5;
const MANY_TRADES: usize = 30;

type Detector = fn(&Metrics, &LessonContext) -> Option<Note>;

/// Listed in the order they win ties: equally severe lessons keep this order.
const DETECTORS: [Detector; 11] = [
    zero_costs,
    holdout_peeked,
    too_few_trades,
    too_little_history,
    many_trials_low_deflated_sharpe,
    holdout_unused,
    profits_concentrated,
    suspiciously_good,
    too_many_parameters,
    big_drawdown,
    edge_faded,
];

pub(crate) fn collect(metrics: &Metrics, ctx: &LessonContext) -> Vec<Note> {
    let mut notes: Vec<Note> = DETECTORS.iter().filter_map(|detect| detect(metrics, ctx)).collect();
    notes.sort_by_key(|n| Reverse(rank(n.severity)));
    notes.truncate(MAX_LESSONS);
    notes
}

fn rank(severity: Severity) -> u8 {
    match severity {
        Severity::Info => 0,
        Severity::Warn => 1,
        Severity::Stop => 2,
    }
}

fn note(severity: Severity, title: &str, why: String, fix: &str) -> Option<Note> {
    Some(Note { severity, title: title.to_string(), why, fix: fix.to_string() })
}

fn too_few_trades(m: &Metrics, _ctx: &LessonContext) -> Option<Note> {
    let severity = match m.n_trades {
        n if n < 10 => Severity::Stop,
        n if n < MANY_TRADES => Severity::Warn,
        _ => return None,
    };
    note(
        severity,
        "Too few trades to trust",
        format!(
            "Only {} trades. With so few, one lucky or unlucky trade can swing the whole result, so most of what you see is noise.",
            m.n_trades
        ),
        "Aim for at least 30 trades (100 is better): test a longer period, a faster timeframe, or more symbols.",
    )
}

fn zero_costs(_m: &Metrics, ctx: &LessonContext) -> Option<Note> {
    if !(ctx.cfg.fee_bps.is_zero() && ctx.cfg.slippage_bps.is_zero()) {
        return None;
    }
    note(
        Severity::Stop,
        "Free trading does not exist",
        "This run charges no fees and no slippage (the small price move against you each time you trade). Real exchanges charge both, and frequent strategies can be wiped out by them.".to_string(),
        "Re-run with the default costs (fee 5.5 bps, slippage 2 bps) or your exchange's real numbers.",
    )
}

fn too_little_history(_m: &Metrics, ctx: &LessonContext) -> Option<Note> {
    let severity = match ctx.data_days {
        d if d < 90 => Severity::Stop,
        d if d < 365 => Severity::Warn,
        _ => return None,
    };
    note(
        severity,
        "Not enough history",
        format!(
            "Only {} days of data. Markets switch between regimes (bull, bear, sideways), and a short window may show just one of them.",
            ctx.data_days
        ),
        "Use at least a year of data, ideally several, so the strategy meets more than one kind of market.",
    )
}

fn many_trials_low_deflated_sharpe(m: &Metrics, _ctx: &LessonContext) -> Option<Note> {
    if m.trials < 5 || m.deflated_sharpe >= 0.95 {
        return None;
    }
    note(
        Severity::Warn,
        "The best of many tries is partly luck",
        format!(
            "You have tried {} parameter sets. Pick the best of many and some of its edge is just luck. After deflating for that, the chance the edge is real is {:.0}%.",
            m.trials,
            m.deflated_sharpe * 100.0
        ),
        "Try fewer variants, decide the idea before you tune it, and confirm the winner once on data it never saw.",
    )
}

fn holdout_peeked(_m: &Metrics, ctx: &LessonContext) -> Option<Note> {
    if !(ctx.holdout_used && ctx.previous_holdout_looks >= 1) {
        return None;
    }
    note(
        Severity::Stop,
        "The holdout was already used",
        format!(
            "This holdout (data kept sealed for one final test) has been looked at {} time(s) before. A holdout you look at twice is no longer a holdout: each peek lets you tune toward it.",
            ctx.previous_holdout_looks
        ),
        "Treat this number as just another in-sample result. For a clean test, gather new data that no run has seen.",
    )
}

fn holdout_unused(m: &Metrics, ctx: &LessonContext) -> Option<Note> {
    if ctx.holdout_used || m.trials < 3 {
        return None;
    }
    note(
        Severity::Info,
        "You have not used your holdout yet",
        format!(
            "After {} tries you have a favourite, but it has never faced data it could not influence.",
            m.trials
        ),
        "When you are done tuning, run once with `--final` to test on the sealed holdout, and accept whatever it says.",
    )
}

fn profits_concentrated(m: &Metrics, _ctx: &LessonContext) -> Option<Note> {
    if m.top5_days_share <= 0.5 {
        return None;
    }
    note(
        Severity::Warn,
        "A few lucky days drive the result",
        if m.top5_days_share > 1.0 {
            "Your 5 best days made more than all of the profit: without them the strategy loses money.".to_string()
        } else {
            format!(
                "Your 5 best days made {:.0}% of all profit. Remove them and the strategy may look very different.",
                m.top5_days_share * 100.0
            )
        },
        "Check the return without the best 5 days, and look for what those days have in common (news, a squeeze).",
    )
}

fn suspiciously_good(m: &Metrics, _ctx: &LessonContext) -> Option<Note> {
    let sharpe_too_high = m.sharpe > 3.0;
    let win_rate_too_high = m.win_rate > 0.8 && m.n_trades >= MANY_TRADES;
    if !(sharpe_too_high || win_rate_too_high) {
        return None;
    }
    note(
        Severity::Warn,
        "Too good to be true",
        format!(
            "A Sharpe of {:.1} (return per unit of risk) or a win rate of {:.0}% is rare in real trading. Far more often it means a bug or look-ahead (using information from the future).",
            m.sharpe,
            m.win_rate * 100.0
        ),
        "Re-check that signals only use closed candles, that costs are on, and that no future data leaks in.",
    )
}

fn too_many_parameters(m: &Metrics, ctx: &LessonContext) -> Option<Note> {
    if m.n_trades >= 10 * ctx.params_count {
        return None;
    }
    note(
        Severity::Warn,
        "Too many knobs for so few trades",
        format!(
            "{} parameters but only {} trades. With that many knobs you can fit the past almost perfectly (overfitting) without learning anything that repeats.",
            ctx.params_count, m.n_trades
        ),
        "Aim for at least 10 trades per parameter: drop parameters you cannot justify, or get more data.",
    )
}

fn big_drawdown(m: &Metrics, _ctx: &LessonContext) -> Option<Note> {
    if m.max_drawdown >= -0.4 {
        return None;
    }
    note(
        Severity::Warn,
        "Could you sit through that drawdown?",
        format!(
            "At its worst the account fell {:.0}% from a peak. Most people abandon a strategy long before that, which turns paper losses into real ones.",
            m.max_drawdown.abs() * 100.0
        ),
        "Cut position size or add a stop-loss until the worst fall is one you would really tolerate.",
    )
}

fn edge_faded(m: &Metrics, _ctx: &LessonContext) -> Option<Note> {
    let recent = m.recent_weighted_sharpe?;
    if m.sharpe <= 0.0 || recent >= 0.5 * m.sharpe {
        return None;
    }
    note(
        Severity::Warn,
        "The edge may have faded",
        format!(
            "Weighting recent days more gives a Sharpe of {:.1}, well below the full-period {:.1}. The strategy may have worked mostly in the past.",
            recent, m.sharpe
        ),
        "Look at the equity curve over the last months. If it is flat or falling, do not assume the old edge still exists.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use falsify_core::{BacktestConfig, Interval};

    fn cfg() -> BacktestConfig {
        BacktestConfig::new("BTCUSDT", Interval::D1)
    }

    fn ctx(cfg: &BacktestConfig) -> LessonContext<'_> {
        LessonContext { cfg, params_count: 2, holdout_used: false, previous_holdout_looks: 0, data_days: 800 }
    }

    /// Nothing in here should trigger a lesson.
    fn healthy() -> Metrics {
        Metrics {
            n_trades: 120,
            sharpe: 1.2,
            win_rate: 0.5,
            max_drawdown: -0.15,
            top5_days_share: 0.2,
            deflated_sharpe: 0.97,
            trials: 1,
            recent_weighted_sharpe: Some(1.0),
            ..Metrics::default()
        }
    }

    fn titles(metrics: &Metrics, ctx: &LessonContext) -> Vec<String> {
        collect(metrics, ctx).into_iter().map(|n| n.title).collect()
    }

    #[test]
    fn healthy_run_triggers_nothing() {
        let cfg = cfg();
        assert!(collect(&healthy(), &ctx(&cfg)).is_empty());
    }

    #[test]
    fn too_few_trades_scales_with_count() {
        let cfg = cfg();
        let few = |n| Metrics { n_trades: n, ..healthy() };
        assert_eq!(too_few_trades(&few(5), &ctx(&cfg)).map(|n| n.severity), Some(Severity::Stop));
        assert_eq!(too_few_trades(&few(29), &ctx(&cfg)).map(|n| n.severity), Some(Severity::Warn));
        assert!(too_few_trades(&few(30), &ctx(&cfg)).is_none());
    }

    #[test]
    fn zero_costs_stop_only_when_both_are_zero() {
        let mut free = cfg();
        free.fee_bps = falsify_core::Decimal::ZERO;
        free.slippage_bps = falsify_core::Decimal::ZERO;
        let note = zero_costs(&healthy(), &ctx(&free));
        assert_eq!(note.map(|n| n.severity), Some(Severity::Stop));

        free.slippage_bps = falsify_core::Decimal::ONE;
        assert!(zero_costs(&healthy(), &ctx(&free)).is_none());
    }

    #[test]
    fn short_history_warns_then_stops() {
        let cfg = cfg();
        let days = |d| LessonContext { data_days: d, ..ctx(&cfg) };
        assert_eq!(too_little_history(&healthy(), &days(200)).map(|n| n.severity), Some(Severity::Warn));
        assert_eq!(too_little_history(&healthy(), &days(89)).map(|n| n.severity), Some(Severity::Stop));
        assert!(too_little_history(&healthy(), &days(365)).is_none());
    }

    #[test]
    fn many_trials_with_low_deflated_sharpe_warns() {
        let cfg = cfg();
        let tried = |trials, dsr| Metrics { trials, deflated_sharpe: dsr, ..healthy() };
        assert!(many_trials_low_deflated_sharpe(&tried(10, 0.6), &ctx(&cfg)).is_some());
        assert!(many_trials_low_deflated_sharpe(&tried(10, 0.96), &ctx(&cfg)).is_none());
        assert!(many_trials_low_deflated_sharpe(&tried(4, 0.6), &ctx(&cfg)).is_none());
    }

    #[test]
    fn repeated_holdout_look_stops() {
        let cfg = cfg();
        let looked = LessonContext { holdout_used: true, previous_holdout_looks: 1, ..ctx(&cfg) };
        assert_eq!(holdout_peeked(&healthy(), &looked).map(|n| n.severity), Some(Severity::Stop));
        let first_time = LessonContext { holdout_used: true, previous_holdout_looks: 0, ..ctx(&cfg) };
        assert!(holdout_peeked(&healthy(), &first_time).is_none());
    }

    #[test]
    fn unused_holdout_after_several_trials_is_an_info() {
        let cfg = cfg();
        let tuned = Metrics { trials: 3, ..healthy() };
        assert_eq!(holdout_unused(&tuned, &ctx(&cfg)).map(|n| n.severity), Some(Severity::Info));
        assert!(holdout_unused(&Metrics { trials: 2, ..healthy() }, &ctx(&cfg)).is_none());
        let used = LessonContext { holdout_used: true, ..ctx(&cfg) };
        assert!(holdout_unused(&tuned, &used).is_none());
    }

    #[test]
    fn concentrated_profits_warn() {
        let cfg = cfg();
        let m = Metrics { top5_days_share: 0.7, ..healthy() };
        assert_eq!(profits_concentrated(&m, &ctx(&cfg)).map(|n| n.severity), Some(Severity::Warn));
        assert!(profits_concentrated(&Metrics { top5_days_share: 0.5, ..healthy() }, &ctx(&cfg)).is_none());
        // Above 100% must not print a nonsense percentage of "all profit".
        let all = profits_concentrated(&Metrics { top5_days_share: 1.8, ..healthy() }, &ctx(&cfg)).unwrap();
        assert!(all.why.contains("loses money") && !all.why.contains("180%"), "{}", all.why);
    }

    #[test]
    fn suspiciously_good_results_warn() {
        let cfg = cfg();
        let high_sharpe = Metrics { sharpe: 3.5, ..healthy() };
        let high_win_rate = Metrics { win_rate: 0.9, ..healthy() };
        let few_wins = Metrics { win_rate: 0.9, n_trades: 8, ..healthy() };
        assert!(suspiciously_good(&high_sharpe, &ctx(&cfg)).is_some());
        assert!(suspiciously_good(&high_win_rate, &ctx(&cfg)).is_some());
        assert!(suspiciously_good(&few_wins, &ctx(&cfg)).is_none());
    }

    #[test]
    fn too_many_parameters_for_the_trade_count_warns() {
        let cfg = cfg();
        let many = LessonContext { params_count: 13, ..ctx(&cfg) };
        assert!(too_many_parameters(&healthy(), &many).is_some());
        let enough = LessonContext { params_count: 12, ..ctx(&cfg) };
        assert!(too_many_parameters(&healthy(), &enough).is_none());
        let none = LessonContext { params_count: 0, ..ctx(&cfg) };
        assert!(too_many_parameters(&Metrics { n_trades: 0, ..healthy() }, &none).is_none());
    }

    #[test]
    fn deep_drawdown_warns() {
        let cfg = cfg();
        let deep = Metrics { max_drawdown: -0.45, ..healthy() };
        assert!(big_drawdown(&deep, &ctx(&cfg)).is_some());
        assert!(big_drawdown(&Metrics { max_drawdown: -0.4, ..healthy() }, &ctx(&cfg)).is_none());
    }

    #[test]
    fn faded_edge_warns_only_for_a_positive_sharpe() {
        let cfg = cfg();
        let faded = Metrics { sharpe: 2.0, recent_weighted_sharpe: Some(0.9), ..healthy() };
        assert!(edge_faded(&faded, &ctx(&cfg)).is_some());
        let fine = Metrics { sharpe: 2.0, recent_weighted_sharpe: Some(1.0), ..healthy() };
        assert!(edge_faded(&fine, &ctx(&cfg)).is_none());
        let negative = Metrics { sharpe: -1.0, recent_weighted_sharpe: Some(-3.0), ..healthy() };
        assert!(edge_faded(&negative, &ctx(&cfg)).is_none());
        let not_requested = Metrics { sharpe: 2.0, recent_weighted_sharpe: None, ..healthy() };
        assert!(edge_faded(&not_requested, &ctx(&cfg)).is_none());
    }

    #[test]
    fn most_serious_first_and_at_most_five() {
        let mut free = cfg();
        free.fee_bps = falsify_core::Decimal::ZERO;
        free.slippage_bps = falsify_core::Decimal::ZERO;
        let context = LessonContext { params_count: 50, holdout_used: true, previous_holdout_looks: 2, data_days: 50, ..ctx(&free) };
        let awful = Metrics {
            n_trades: 4,
            sharpe: 4.0,
            max_drawdown: -0.6,
            top5_days_share: 0.9,
            trials: 20,
            deflated_sharpe: 0.3,
            ..healthy()
        };
        let notes = collect(&awful, &context);
        assert_eq!(notes.len(), MAX_LESSONS);
        assert!(notes.windows(2).all(|w| rank(w[0].severity) >= rank(w[1].severity)));
        assert_eq!(notes[0].title, "Free trading does not exist");
        assert!(notes.iter().take(4).all(|n| n.severity == Severity::Stop));
    }

    #[test]
    fn info_comes_after_warnings() {
        let cfg = cfg();
        let m = Metrics { trials: 3, top5_days_share: 0.8, ..healthy() };
        let t = titles(&m, &ctx(&cfg));
        assert_eq!(t, vec!["A few lucky days drive the result", "You have not used your holdout yet"]);
    }

    #[test]
    fn every_note_is_filled_in() {
        let mut free = cfg();
        free.fee_bps = falsify_core::Decimal::ZERO;
        free.slippage_bps = falsify_core::Decimal::ZERO;
        let context = LessonContext { params_count: 50, holdout_used: true, previous_holdout_looks: 2, data_days: 50, ..ctx(&free) };
        let awful = Metrics { n_trades: 4, sharpe: 4.0, ..healthy() };
        for n in collect(&awful, &context) {
            assert!(!n.title.is_empty() && !n.why.is_empty() && !n.fix.is_empty());
        }
    }
}
