use falsify_core::{Candle, CandleKind, Interval, Result};

use crate::{CandleSource, EnsureReport, Progress, Store};

/// Makes sure [from_ms, to_ms) is in the cache, downloading only the gaps.
/// The still-forming candle is never stored: `to_ms` is clamped to the last closed candle.
pub fn ensure(
    store: &mut Store,
    source: &dyn CandleSource,
    symbol: &str,
    interval: Interval,
    from_ms: i64,
    to_ms: i64,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<EnsureReport> {
    ensure_kind(store, source, CandleKind::Last, symbol, interval, from_ms, to_ms, on_progress)
}

/// Same as `ensure`, for another candle kind. Coverage is tracked per kind.
#[allow(clippy::too_many_arguments)]
pub fn ensure_kind(
    store: &mut Store,
    source: &dyn CandleSource,
    kind: CandleKind,
    symbol: &str,
    interval: Interval,
    from_ms: i64,
    to_ms: i64,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<EnsureReport> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    ensure_kind_at(store, source, kind, symbol, interval, from_ms, to_ms, now_ms, on_progress)
}

/// Same as `ensure`, with the clock passed in so tests are deterministic.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn ensure_at(
    store: &mut Store,
    source: &dyn CandleSource,
    symbol: &str,
    interval: Interval,
    from_ms: i64,
    to_ms: i64,
    now_ms: i64,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<EnsureReport> {
    ensure_kind_at(store, source, CandleKind::Last, symbol, interval, from_ms, to_ms, now_ms, on_progress)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ensure_kind_at(
    store: &mut Store,
    source: &dyn CandleSource,
    kind: CandleKind,
    symbol: &str,
    interval: Interval,
    from_ms: i64,
    to_ms: i64,
    now_ms: i64,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<EnsureReport> {
    let (from, to) = closed_candle_range(interval, from_ms, to_ms, now_ms);
    if from >= to {
        return Ok(EnsureReport::default());
    }

    let covered = store.coverage_kind(symbol, kind, interval)?;
    let gaps = missing_ranges((from, to), &covered);
    let total = slots(interval, from, to);
    let mut done = total - gaps.iter().map(|&(s, e)| slots(interval, s, e)).sum::<usize>();
    let mut report = EnsureReport { fetched: 0, cached: store.count_candles_kind(symbol, kind, interval, from, to)? };

    for (gap_start, gap_end) in gaps {
        let page_span = source.page_limit().max(1) as i64 * interval.millis();
        let mut cursor = gap_start;
        while cursor < gap_end {
            let window_end = gap_end.min(cursor + page_span);
            let page = fetch_window(source, kind, symbol, interval, cursor, window_end)?;
            store.save_page_kind(symbol, kind, interval, &page, (cursor, window_end))?;

            report.fetched += page.len();
            done += slots(interval, cursor, window_end);
            on_progress(Progress { done, total });
            cursor = window_end;
        }
    }
    Ok(report)
}

fn fetch_window(
    source: &dyn CandleSource,
    kind: CandleKind,
    symbol: &str,
    interval: Interval,
    start_ms: i64,
    end_ms: i64,
) -> Result<Vec<Candle>> {
    let page = source.fetch_kind_page(kind, symbol, interval, start_ms, end_ms)?;
    Ok(page.into_iter().filter(|c| c.ts_ms >= start_ms && c.ts_ms < end_ms).collect())
}

/// The candle-aligned range [from, to) of closed candles inside the request.
fn closed_candle_range(interval: Interval, from_ms: i64, to_ms: i64, now_ms: i64) -> (i64, i64) {
    let from = ceil_to_candle(interval, from_ms);
    let to = ceil_to_candle(interval, to_ms).min(interval.floor(now_ms));
    (from, to)
}

fn ceil_to_candle(interval: Interval, ts_ms: i64) -> i64 {
    let floored = interval.floor(ts_ms);
    if floored == ts_ms { ts_ms } else { floored + interval.millis() }
}

fn slots(interval: Interval, from: i64, to: i64) -> usize {
    ((to - from) / interval.millis()).max(0) as usize
}

/// Parts of `wanted` not inside any of the sorted, merged `covered` ranges.
pub(crate) fn missing_ranges(wanted: (i64, i64), covered: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let (wanted_start, wanted_end) = wanted;
    let mut gaps = Vec::new();
    let mut cursor = wanted_start;
    for &(start, end) in covered {
        if end <= cursor {
            continue;
        }
        if start >= wanted_end {
            break;
        }
        if start > cursor {
            gaps.push((cursor, start));
        }
        cursor = cursor.max(end);
    }
    if cursor < wanted_end {
        gaps.push((cursor, wanted_end));
    }
    gaps
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::str::FromStr;

    use falsify_core::Error;
    use rust_decimal::Decimal;

    use super::*;

    const H: i64 = 3_600_000;

    /// Serves one candle per hour slot at or after `listed_from`, and remembers every call.
    struct FakeSource {
        page_limit: usize,
        listed_from: i64,
        fail_on_call: Option<usize>,
        calls: RefCell<Vec<(i64, i64)>>,
    }

    impl FakeSource {
        fn new(page_limit: usize) -> Self {
            FakeSource { page_limit, listed_from: 0, fail_on_call: None, calls: RefCell::new(Vec::new()) }
        }

        fn call_count(&self) -> usize {
            self.calls.borrow().len()
        }
    }

    impl CandleSource for FakeSource {
        fn name(&self) -> &str {
            "fake"
        }

        fn page_limit(&self) -> usize {
            self.page_limit
        }

        fn fetch_page(&self, _symbol: &str, interval: Interval, start_ms: i64, end_ms: i64) -> Result<Vec<Candle>> {
            self.calls.borrow_mut().push((start_ms, end_ms));
            if self.fail_on_call == Some(self.call_count()) {
                return Err(Error::Http("simulated outage".into()));
            }
            let first = start_ms.max(self.listed_from);
            let candles = (first..end_ms)
                .step_by(interval.millis() as usize)
                .filter(|ts| ts % interval.millis() == 0)
                .map(|ts| {
                    let price = Decimal::from_str(&format!("{}.123456789012345678", ts / H)).unwrap();
                    Candle { ts_ms: ts, open: price, high: price, low: price, close: price, volume: price, turnover: price }
                })
                .collect();
            Ok(candles)
        }
    }

    fn run(store: &mut Store, source: &FakeSource, from_h: i64, to_h: i64, now_ms: i64) -> Result<EnsureReport> {
        ensure_at(store, source, "BTCUSDT", Interval::H1, from_h * H, to_h * H, now_ms, &mut |_| {})
    }

    #[test]
    fn first_call_fetches_everything_and_reports_progress() {
        let mut store = Store::open_in_memory().unwrap();
        let source = FakeSource::new(30);
        let mut progress = Vec::new();
        let report = ensure_at(
            &mut store, &source, "BTCUSDT", Interval::H1, 0, 100 * H, 1000 * H, &mut |p| progress.push((p.done, p.total)),
        )
        .unwrap();

        assert_eq!((report.fetched, report.cached), (100, 0));
        assert_eq!(source.call_count(), 4);
        assert_eq!(progress, vec![(30, 100), (60, 100), (90, 100), (100, 100)]);
        assert_eq!(store.candles("BTCUSDT", Interval::H1, 0, 100 * H).unwrap().len(), 100);
        assert_eq!(store.coverage("BTCUSDT", Interval::H1).unwrap(), vec![(0, 100 * H)]);
    }

    #[test]
    fn second_identical_call_makes_no_network_calls() {
        let mut store = Store::open_in_memory().unwrap();
        let source = FakeSource::new(30);
        run(&mut store, &source, 0, 100, 1000 * H).unwrap();
        let calls_before = source.call_count();

        let report = run(&mut store, &source, 0, 100, 1000 * H).unwrap();
        assert_eq!((report.fetched, report.cached), (0, 100));
        assert_eq!(source.call_count(), calls_before);
    }

    #[test]
    fn extending_the_range_fetches_only_the_new_gap() {
        let mut store = Store::open_in_memory().unwrap();
        let source = FakeSource::new(30);
        run(&mut store, &source, 0, 100, 1000 * H).unwrap();
        source.calls.borrow_mut().clear();

        let report = run(&mut store, &source, 0, 150, 1000 * H).unwrap();
        assert_eq!((report.fetched, report.cached), (50, 100));
        assert_eq!(*source.calls.borrow(), vec![(100 * H, 130 * H), (130 * H, 150 * H)]);
        assert_eq!(store.coverage("BTCUSDT", Interval::H1).unwrap(), vec![(0, 150 * H)]);
    }

    #[test]
    fn extending_backwards_fetches_only_the_earlier_gap() {
        let mut store = Store::open_in_memory().unwrap();
        let source = FakeSource::new(1000);
        run(&mut store, &source, 50, 100, 1000 * H).unwrap();
        source.calls.borrow_mut().clear();

        run(&mut store, &source, 0, 100, 1000 * H).unwrap();
        assert_eq!(*source.calls.borrow(), vec![(0, 50 * H)]);
    }

    #[test]
    fn still_forming_candle_is_never_stored() {
        let mut store = Store::open_in_memory().unwrap();
        let source = FakeSource::new(1000);
        let now = 100 * H + H / 2;

        let report = run(&mut store, &source, 0, 200, now).unwrap();
        assert_eq!(report.fetched, 100);
        assert_eq!(store.coverage("BTCUSDT", Interval::H1).unwrap(), vec![(0, 100 * H)]);
        let last = store.candles("BTCUSDT", Interval::H1, 0, 500 * H).unwrap().pop().unwrap();
        assert_eq!(last.ts_ms, 99 * H);
    }

    #[test]
    fn range_entirely_in_the_future_does_nothing() {
        let mut store = Store::open_in_memory().unwrap();
        let source = FakeSource::new(1000);
        let report = run(&mut store, &source, 150, 200, 100 * H).unwrap();
        assert_eq!((report.fetched, report.cached, source.call_count()), (0, 0, 0));
    }

    #[test]
    fn failure_midway_keeps_earlier_pages_and_retry_resumes() {
        let mut store = Store::open_in_memory().unwrap();
        let mut source = FakeSource::new(30);
        source.fail_on_call = Some(3);
        assert!(run(&mut store, &source, 0, 100, 1000 * H).is_err());
        assert_eq!(store.coverage("BTCUSDT", Interval::H1).unwrap(), vec![(0, 60 * H)]);

        source.fail_on_call = None;
        source.calls.borrow_mut().clear();
        let report = run(&mut store, &source, 0, 100, 1000 * H).unwrap();
        assert_eq!((report.fetched, report.cached), (40, 60));
        assert_eq!(source.calls.borrow()[0].0, 60 * H);
    }

    #[test]
    fn history_before_listing_is_covered_even_though_empty() {
        let mut store = Store::open_in_memory().unwrap();
        let mut source = FakeSource::new(1000);
        source.listed_from = 40 * H;

        let report = run(&mut store, &source, 0, 100, 1000 * H).unwrap();
        assert_eq!(report.fetched, 60);
        let calls_before = source.call_count();
        run(&mut store, &source, 0, 100, 1000 * H).unwrap();
        assert_eq!(source.call_count(), calls_before);
    }

    #[test]
    fn unaligned_bounds_are_rounded_to_candle_boundaries() {
        let mut store = Store::open_in_memory().unwrap();
        let source = FakeSource::new(1000);
        let report =
            ensure_at(&mut store, &source, "X", Interval::H1, H / 2, 10 * H - H / 2, 1000 * H, &mut |_| {}).unwrap();
        assert_eq!(report.fetched, 9);
        assert_eq!(store.coverage("X", Interval::H1).unwrap(), vec![(H, 10 * H)]);
    }

    #[test]
    #[ignore = "hits the live Bybit API"]
    fn live_three_pages_join_without_gaps_or_duplicates() {
        let bybit = crate::Bybit::new();
        let start = 1_704_067_200_000; // 2024-01-01 00:00 UTC
        let end = start + 3000 * H;
        let mut store = Store::open_in_memory().unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let report = ensure_at(&mut store, &bybit, "BTCUSDT", Interval::H1, start, end, now, &mut |_| {}).unwrap();
        assert_eq!(report.fetched, 3000);
        let stored = store.candles("BTCUSDT", Interval::H1, start, end).unwrap();
        assert_eq!(stored.len(), 3000);
        assert_eq!(stored[0].ts_ms, start);
        assert!(stored.windows(2).all(|w| w[1].ts_ms - w[0].ts_ms == H), "gap or duplicate at a page join");
        // One fresh request straddling each page join must match what the three pages stored.
        for join in [start + 1000 * H, start + 2000 * H] {
            let fresh = bybit.fetch_page("BTCUSDT", Interval::H1, join - 500 * H, join + 500 * H).unwrap();
            let cached = store.candles("BTCUSDT", Interval::H1, join - 500 * H, join + 500 * H).unwrap();
            assert_eq!(fresh.len(), 1000);
            assert_eq!(fresh, cached);
        }
    }

    /// Serves every candle kind except `unsupported`, and remembers every call.
    struct KindFake {
        calls: RefCell<Vec<(CandleKind, i64, i64)>>,
    }

    impl CandleSource for KindFake {
        fn name(&self) -> &str {
            "kind-fake"
        }

        fn page_limit(&self) -> usize {
            30
        }

        fn fetch_page(&self, symbol: &str, interval: Interval, start_ms: i64, end_ms: i64) -> Result<Vec<Candle>> {
            self.fetch_kind_page(CandleKind::Last, symbol, interval, start_ms, end_ms)
        }

        fn fetch_kind_page(&self, kind: CandleKind, _symbol: &str, interval: Interval, start_ms: i64, end_ms: i64) -> Result<Vec<Candle>> {
            self.calls.borrow_mut().push((kind, start_ms, end_ms));
            let volume = if kind == CandleKind::Last { Decimal::ONE } else { Decimal::ZERO };
            let candles = (start_ms..end_ms)
                .step_by(interval.millis() as usize)
                .map(|ts| {
                    let price = Decimal::from(ts / H);
                    Candle { ts_ms: ts, open: price, high: price, low: price, close: price, volume, turnover: volume }
                })
                .collect();
            Ok(candles)
        }
    }

    fn run_kind(store: &mut Store, source: &KindFake, kind: CandleKind, from_h: i64, to_h: i64) -> EnsureReport {
        ensure_kind_at(store, source, kind, "BTCUSDT", Interval::H1, from_h * H, to_h * H, 1000 * H, &mut |_| {}).unwrap()
    }

    #[test]
    fn each_kind_pages_joins_and_stores_without_gaps_or_duplicates() {
        for kind in [CandleKind::Mark, CandleKind::Index, CandleKind::PremiumIndex] {
            let mut store = Store::open_in_memory().unwrap();
            let source = KindFake { calls: RefCell::new(Vec::new()) };
            let report = run_kind(&mut store, &source, kind, 0, 100);

            assert_eq!(report.fetched, 100);
            assert_eq!(source.calls.borrow().len(), 4);
            assert!(source.calls.borrow().iter().all(|c| c.0 == kind));
            let stored = store.candles_kind("BTCUSDT", kind, Interval::H1, 0, 100 * H).unwrap();
            assert_eq!(stored.len(), 100);
            assert!(stored.windows(2).all(|w| w[1].ts_ms - w[0].ts_ms == H));
            assert_eq!(store.coverage_kind("BTCUSDT", kind, Interval::H1).unwrap(), vec![(0, 100 * H)]);
        }
    }

    #[test]
    fn coverage_is_independent_per_kind() {
        let mut store = Store::open_in_memory().unwrap();
        let source = KindFake { calls: RefCell::new(Vec::new()) };
        run_kind(&mut store, &source, CandleKind::Mark, 0, 100);

        assert!(store.coverage("BTCUSDT", Interval::H1).unwrap().is_empty());
        assert!(store.candles("BTCUSDT", Interval::H1, 0, 100 * H).unwrap().is_empty());
        assert!(store.coverage_kind("BTCUSDT", CandleKind::Index, Interval::H1).unwrap().is_empty());

        source.calls.borrow_mut().clear();
        let report = run_kind(&mut store, &source, CandleKind::Last, 0, 100);
        assert_eq!((report.fetched, report.cached), (100, 0));
        assert_eq!(source.calls.borrow().len(), 4);
        assert_eq!(store.candles_kind("BTCUSDT", CandleKind::Mark, Interval::H1, 0, 100 * H).unwrap().len(), 100);
    }

    #[test]
    fn re_ensuring_a_kind_makes_no_calls_and_extending_fetches_only_the_gap() {
        let mut store = Store::open_in_memory().unwrap();
        let source = KindFake { calls: RefCell::new(Vec::new()) };
        run_kind(&mut store, &source, CandleKind::Mark, 0, 100);
        source.calls.borrow_mut().clear();

        let again = run_kind(&mut store, &source, CandleKind::Mark, 0, 100);
        assert_eq!((again.fetched, again.cached), (0, 100));
        assert!(source.calls.borrow().is_empty());

        run_kind(&mut store, &source, CandleKind::Mark, 0, 120);
        assert_eq!(*source.calls.borrow(), vec![(CandleKind::Mark, 100 * H, 120 * H)]);
    }

    #[test]
    fn forming_candle_is_not_stored_for_other_kinds_either() {
        let mut store = Store::open_in_memory().unwrap();
        let source = KindFake { calls: RefCell::new(Vec::new()) };
        let now = 50 * H + H / 2;
        ensure_kind_at(&mut store, &source, CandleKind::Index, "BTCUSDT", Interval::H1, 0, 200 * H, now, &mut |_| {}).unwrap();
        assert_eq!(store.coverage_kind("BTCUSDT", CandleKind::Index, Interval::H1).unwrap(), vec![(0, 50 * H)]);
    }

    #[test]
    fn a_source_without_kind_support_says_so_but_still_serves_last() {
        let mut store = Store::open_in_memory().unwrap();
        let source = FakeSource::new(1000);
        let err = ensure_kind_at(&mut store, &source, CandleKind::Mark, "X", Interval::H1, 0, 10 * H, 1000 * H, &mut |_| {})
            .unwrap_err();
        assert!(err.to_string().contains("unsupported by this source"), "{err}");
        assert!(store.coverage_kind("X", CandleKind::Mark, Interval::H1).unwrap().is_empty());
        assert_eq!(run(&mut store, &source, 0, 10, 1000 * H).unwrap().fetched, 10);
    }

    #[test]
    fn missing_ranges_subtracts_coverage() {
        assert_eq!(missing_ranges((0, 100), &[]), vec![(0, 100)]);
        assert_eq!(missing_ranges((0, 100), &[(0, 100)]), vec![]);
        assert_eq!(missing_ranges((0, 100), &[(10, 20), (50, 60)]), vec![(0, 10), (20, 50), (60, 100)]);
        assert_eq!(missing_ranges((10, 100), &[(0, 30), (200, 300)]), vec![(30, 100)]);
    }
}
