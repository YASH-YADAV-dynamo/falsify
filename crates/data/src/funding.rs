//! Perpetual funding-rate history from Bybit, cached so it is never pulled twice.

use std::str::FromStr;

use falsify_core::{Decimal, Error, FundingPoint, Result};
use rusqlite::params;
use serde::Deserialize;

use crate::bybit::{get_with_retries, parse_decimal, parse_envelope, validate_symbol};
use crate::ensure::missing_ranges;
use crate::store::{conversion_error, db_err, merge_ranges};
use crate::Store;

const FUNDING_URL: &str = "https://api.bybit.com/v5/market/funding/history";
const FUNDING_PAGE_LIMIT: usize = 200;
/// A settlement published a moment ago may not be in the API yet, so coverage stops short of "now".
const PUBLISH_DELAY_MS: i64 = 60_000;

/// Downloads missing funding settlements in [from_ms, to_ms) from Bybit; returns how many were new.
pub fn ensure_funding(store: &mut Store, symbol: &str, from_ms: i64, to_ms: i64) -> Result<usize> {
    validate_symbol(symbol)?;
    let now_ms = chrono::Utc::now().timestamp_millis();
    ensure_funding_with(store, &fetch_from_bybit, symbol, from_ms, to_ms, now_ms)
}

/// Returns the newest `FUNDING_PAGE_LIMIT` settlements with time in [start_ms, end_ms] (both inclusive), ascending.
type FundingFetcher<'a> = &'a dyn Fn(&str, i64, i64) -> Result<Vec<FundingPoint>>;

pub(crate) fn ensure_funding_with(
    store: &mut Store,
    fetch: FundingFetcher,
    symbol: &str,
    from_ms: i64,
    to_ms: i64,
    now_ms: i64,
) -> Result<usize> {
    let to = to_ms.min(now_ms - PUBLISH_DELAY_MS);
    if from_ms >= to {
        return Ok(0);
    }
    let covered = store.funding_coverage(symbol)?;
    let mut new_points = 0;
    for (gap_start, gap_end) in missing_ranges((from_ms, to), &covered) {
        new_points += fill_gap(store, fetch, symbol, gap_start, gap_end)?;
    }
    Ok(new_points)
}

/// Bybit answers newest first and caps a page, so walk backwards from the end of the gap.
/// A full page proves everything from its oldest point up to the page's end was received; a short
/// page proves the whole remainder was. Each page is saved atomically with its coverage.
fn fill_gap(store: &mut Store, fetch: FundingFetcher, symbol: &str, gap_start: i64, gap_end: i64) -> Result<usize> {
    let mut upper = gap_end;
    let mut new_points = 0;
    while upper > gap_start {
        let page: Vec<FundingPoint> =
            fetch(symbol, gap_start, upper - 1)?.into_iter().filter(|p| p.ts_ms >= gap_start && p.ts_ms < upper).collect();
        let page_is_full = page.len() >= FUNDING_PAGE_LIMIT;
        let covered_from = match page.first() {
            Some(oldest) if page_is_full => oldest.ts_ms.max(gap_start),
            _ => gap_start,
        };
        new_points += store.save_funding_page(symbol, &page, (covered_from, upper))?;
        upper = covered_from;
    }
    Ok(new_points)
}

fn fetch_from_bybit(symbol: &str, start_ms: i64, end_ms: i64) -> Result<Vec<FundingPoint>> {
    let url = format!(
        "{FUNDING_URL}?category=linear&symbol={symbol}&startTime={start_ms}&endTime={end_ms}&limit={FUNDING_PAGE_LIMIT}"
    );
    parse_funding_response(&get_with_retries(&url)?)
}

#[derive(Deserialize, Default)]
struct FundingResult {
    #[serde(default)]
    list: Vec<FundingRow>,
}

#[derive(Deserialize)]
struct FundingRow {
    #[serde(rename = "fundingRate")]
    funding_rate: String,
    #[serde(rename = "fundingRateTimestamp")]
    funding_rate_timestamp: String,
}

/// Turns a Bybit funding-history body into ascending points (Bybit sends newest first).
pub(crate) fn parse_funding_response(body: &str) -> Result<Vec<FundingPoint>> {
    let result: FundingResult = parse_envelope(body)?;
    let mut points = result.list.iter().map(parse_row).collect::<Result<Vec<_>>>()?;
    points.sort_by_key(|p| p.ts_ms);
    points.dedup_by_key(|p| p.ts_ms);
    Ok(points)
}

fn parse_row(row: &FundingRow) -> Result<FundingPoint> {
    let text = &row.funding_rate_timestamp;
    let ts_ms = text.parse::<i64>().map_err(|e| Error::Parse(format!("bad funding time '{text}': {e}")))?;
    Ok(FundingPoint { ts_ms, rate: parse_decimal(&row.funding_rate)? })
}

impl Store {
    /// Cached funding settlements with time in [from_ms, to_ms), ascending.
    pub fn funding(&self, symbol: &str, from_ms: i64, to_ms: i64) -> Result<Vec<FundingPoint>> {
        let mut query = self
            .conn
            .prepare_cached(
                "SELECT ts_ms, rate FROM funding WHERE symbol = ?1 AND ts_ms >= ?2 AND ts_ms < ?3 ORDER BY ts_ms",
            )
            .map_err(db_err)?;
        let rows = query
            .query_map(params![symbol, from_ms, to_ms], |row| {
                let text: String = row.get(1)?;
                let rate = Decimal::from_str(&text).map_err(|e| conversion_error(1, rusqlite::types::Type::Text, e))?;
                Ok(FundingPoint { ts_ms: row.get(0)?, rate })
            })
            .map_err(db_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
    }

    /// Time ranges [start_ms, end_ms) of funding history already downloaded, merged and sorted.
    pub fn funding_coverage(&self, symbol: &str) -> Result<Vec<(i64, i64)>> {
        read_funding_coverage(&self.conn, symbol)
    }

    /// Stores one page of settlements and marks its window covered, atomically. Returns how many were new.
    pub(crate) fn save_funding_page(&mut self, symbol: &str, points: &[FundingPoint], window: (i64, i64)) -> Result<usize> {
        let tx = self.conn.transaction().map_err(db_err)?;
        let mut inserted = 0;
        for point in points {
            inserted += tx
                .execute(
                    "INSERT OR IGNORE INTO funding (symbol, ts_ms, rate) VALUES (?1, ?2, ?3)",
                    params![symbol, point.ts_ms, point.rate.to_string()],
                )
                .map_err(db_err)?;
        }
        let mut ranges = read_funding_coverage(&tx, symbol)?;
        ranges.push(window);
        tx.execute("DELETE FROM funding_coverage WHERE symbol = ?1", params![symbol]).map_err(db_err)?;
        for (start, end) in merge_ranges(ranges) {
            tx.execute(
                "INSERT INTO funding_coverage (symbol, start_ms, end_ms) VALUES (?1, ?2, ?3)",
                params![symbol, start, end],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(inserted)
    }
}

fn read_funding_coverage(conn: &rusqlite::Connection, symbol: &str) -> Result<Vec<(i64, i64)>> {
    let mut query = conn
        .prepare_cached("SELECT start_ms, end_ms FROM funding_coverage WHERE symbol = ?1 ORDER BY start_ms")
        .map_err(db_err)?;
    let rows = query.query_map(params![symbol], |row| Ok((row.get(0)?, row.get(1)?))).map_err(db_err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const EIGHT_HOURS: i64 = 8 * 3_600_000;

    const SAMPLE: &str = r#"{"retCode":0,"retMsg":"OK","result":{"category":"linear","list":[
        {"symbol":"BTCUSDT","fundingRate":"0.0001","fundingRateTimestamp":"1700092800000"},
        {"symbol":"BTCUSDT","fundingRate":"-0.00012345","fundingRateTimestamp":"1700064000000"},
        {"symbol":"BTCUSDT","fundingRate":"1E-4","fundingRateTimestamp":"1700035200000"}]},
        "retExtInfo":{},"time":1796556231934}"#;

    #[test]
    fn parses_newest_first_rows_into_ascending_decimals() {
        let points = parse_funding_response(SAMPLE).unwrap();
        let times: Vec<i64> = points.iter().map(|p| p.ts_ms).collect();
        assert_eq!(times, vec![1_700_035_200_000, 1_700_064_000_000, 1_700_092_800_000]);
        assert_eq!(points[1].rate.to_string(), "-0.00012345");
        assert_eq!(points[0].rate, Decimal::from_str("0.0001").unwrap());
    }

    #[test]
    fn api_errors_and_garbage_are_reported() {
        let rejected = parse_funding_response(r#"{"retCode":10001,"retMsg":"Time Is Invalid","result":{}}"#);
        assert!(matches!(rejected, Err(Error::Invalid(_))));
        assert!(matches!(parse_funding_response("nope"), Err(Error::Parse(_))));
        let bad_time = r#"{"retCode":0,"result":{"list":[{"fundingRate":"0.1","fundingRateTimestamp":"soon"}]}}"#;
        assert!(parse_funding_response(bad_time).is_err());
        assert!(parse_funding_response(r#"{"retCode":0,"result":{"list":[]}}"#).unwrap().is_empty());
    }

    /// Behaves like Bybit: settlements every 8h from `listed_from`, newest 200 of the asked range.
    struct FakeFunding {
        listed_from: i64,
        listed_to: i64,
        calls: RefCell<Vec<(i64, i64)>>,
    }

    impl FakeFunding {
        fn new(listed_from: i64, listed_to: i64) -> Self {
            FakeFunding { listed_from, listed_to, calls: RefCell::new(Vec::new()) }
        }

        fn fetch(&self, _symbol: &str, start_ms: i64, end_ms: i64) -> Result<Vec<FundingPoint>> {
            self.calls.borrow_mut().push((start_ms, end_ms));
            let mut points: Vec<FundingPoint> = (self.listed_from..self.listed_to)
                .step_by(EIGHT_HOURS as usize)
                .filter(|ts| *ts >= start_ms && *ts <= end_ms)
                .map(|ts| FundingPoint { ts_ms: ts, rate: Decimal::new(ts / EIGHT_HOURS, 6) })
                .collect();
            let excess = points.len().saturating_sub(FUNDING_PAGE_LIMIT);
            points.drain(..excess);
            Ok(points)
        }
    }

    fn run(store: &mut Store, fake: &FakeFunding, from: i64, to: i64) -> usize {
        ensure_funding_with(store, &|s, a, b| fake.fetch(s, a, b), "BTCUSDT", from, to, i64::MAX / 2).unwrap()
    }

    #[test]
    fn pages_back_from_the_end_with_no_gap_or_duplicate() {
        let mut store = Store::open_in_memory().unwrap();
        let fake = FakeFunding::new(0, 1000 * EIGHT_HOURS);
        let new = run(&mut store, &fake, 0, 1000 * EIGHT_HOURS);

        assert_eq!(new, 1000);
        assert_eq!(fake.calls.borrow().len(), 5);
        let stored = store.funding("BTCUSDT", 0, i64::MAX).unwrap();
        assert_eq!(stored.len(), 1000);
        assert!(stored.windows(2).all(|w| w[1].ts_ms - w[0].ts_ms == EIGHT_HOURS));
        assert_eq!(store.funding_coverage("BTCUSDT").unwrap(), vec![(0, 1000 * EIGHT_HOURS)]);
    }

    #[test]
    fn a_range_that_is_an_exact_multiple_of_the_page_size_still_terminates_correctly() {
        let mut store = Store::open_in_memory().unwrap();
        let fake = FakeFunding::new(0, 400 * EIGHT_HOURS);
        assert_eq!(run(&mut store, &fake, 0, 400 * EIGHT_HOURS), 400);
        assert_eq!(store.funding_coverage("BTCUSDT").unwrap(), vec![(0, 400 * EIGHT_HOURS)]);
    }

    #[test]
    fn re_ensuring_makes_no_calls_and_extending_fetches_only_the_gap() {
        let mut store = Store::open_in_memory().unwrap();
        let fake = FakeFunding::new(0, 1000 * EIGHT_HOURS);
        run(&mut store, &fake, 100 * EIGHT_HOURS, 300 * EIGHT_HOURS);
        fake.calls.borrow_mut().clear();

        assert_eq!(run(&mut store, &fake, 100 * EIGHT_HOURS, 300 * EIGHT_HOURS), 0);
        assert!(fake.calls.borrow().is_empty());

        assert_eq!(run(&mut store, &fake, 50 * EIGHT_HOURS, 350 * EIGHT_HOURS), 100);
        assert_eq!(
            *fake.calls.borrow(),
            vec![(50 * EIGHT_HOURS, 100 * EIGHT_HOURS - 1), (300 * EIGHT_HOURS, 350 * EIGHT_HOURS - 1)]
        );
    }

    #[test]
    fn history_before_listing_counts_as_covered() {
        let mut store = Store::open_in_memory().unwrap();
        let fake = FakeFunding::new(500 * EIGHT_HOURS, 600 * EIGHT_HOURS);
        assert_eq!(run(&mut store, &fake, 0, 600 * EIGHT_HOURS), 100);
        fake.calls.borrow_mut().clear();
        assert_eq!(run(&mut store, &fake, 0, 600 * EIGHT_HOURS), 0);
        assert!(fake.calls.borrow().is_empty());
    }

    #[test]
    fn a_failure_midway_keeps_earlier_pages_and_the_retry_resumes() {
        let mut store = Store::open_in_memory().unwrap();
        let fake = FakeFunding::new(0, 1000 * EIGHT_HOURS);
        let calls = RefCell::new(0);
        let flaky = |s: &str, a: i64, b: i64| {
            *calls.borrow_mut() += 1;
            if *calls.borrow() == 3 { Err(Error::Http("outage".into())) } else { fake.fetch(s, a, b) }
        };
        assert!(ensure_funding_with(&mut store, &flaky, "BTCUSDT", 0, 1000 * EIGHT_HOURS, i64::MAX / 2).is_err());
        assert_eq!(store.funding("BTCUSDT", 0, i64::MAX).unwrap().len(), 400);
        assert_eq!(store.funding_coverage("BTCUSDT").unwrap(), vec![(600 * EIGHT_HOURS, 1000 * EIGHT_HOURS)]);

        assert_eq!(run(&mut store, &fake, 0, 1000 * EIGHT_HOURS), 600);
        assert_eq!(store.funding("BTCUSDT", 0, i64::MAX).unwrap().len(), 1000);
    }

    #[test]
    fn the_future_is_never_marked_covered() {
        let mut store = Store::open_in_memory().unwrap();
        let fake = FakeFunding::new(0, 1000 * EIGHT_HOURS);
        let now = 10 * EIGHT_HOURS + 5_000;
        ensure_funding_with(&mut store, &|s, a, b| fake.fetch(s, a, b), "BTCUSDT", 0, 50 * EIGHT_HOURS, now).unwrap();
        assert_eq!(store.funding_coverage("BTCUSDT").unwrap(), vec![(0, now - PUBLISH_DELAY_MS)]);
    }

    #[test]
    fn rates_round_trip_exactly_and_symbols_are_separate() {
        let mut store = Store::open_in_memory().unwrap();
        let point = FundingPoint { ts_ms: 8 * 3_600_000, rate: Decimal::from_str("-0.000123456789012345").unwrap() };
        store.save_funding_page("BTCUSDT", std::slice::from_ref(&point), (0, 9 * 3_600_000)).unwrap();
        assert_eq!(store.funding("BTCUSDT", 0, 10 * 3_600_000).unwrap(), vec![point]);
        assert!(store.funding("ETHUSDT", 0, 10 * 3_600_000).unwrap().is_empty());
        assert!(store.funding_coverage("ETHUSDT").unwrap().is_empty());
    }

    #[test]
    fn symbols_are_validated_before_any_request() {
        let mut store = Store::open_in_memory().unwrap();
        assert!(matches!(ensure_funding(&mut store, "BTC&x=1", 0, 1), Err(Error::Invalid(_))));
    }

    #[test]
    #[ignore = "hits the live Bybit API"]
    fn live_funding_history_pages_join() {
        let mut store = Store::open_in_memory().unwrap();
        let from = 1_700_000_000_000;
        let to = from + 120 * 24 * 3_600_000; // 120 days of 8h settlements = 360 points, two pages
        let new = ensure_funding(&mut store, "BTCUSDT", from, to).unwrap();
        let stored = store.funding("BTCUSDT", from, to).unwrap();
        println!("{new} new points, first {:?}, last {:?}", stored.first(), stored.last());
        assert_eq!(new, stored.len());
        assert!(stored.len() >= 359, "{}", stored.len());
        assert!(stored.windows(2).all(|w| w[1].ts_ms - w[0].ts_ms == EIGHT_HOURS), "gap or duplicate");
        assert_eq!(ensure_funding(&mut store, "BTCUSDT", from, to).unwrap(), 0);
    }
}
