use std::path::Path;
use std::str::FromStr;

use falsify_core::{Candle, CandleKind, Error, Interval, Result, home_dir};
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, params};
use rust_decimal::Decimal;

use crate::RunRecord;

const SCHEMA_VERSION: i64 = 3;

const SCHEMA_V1: &str = "
CREATE TABLE candles (
    symbol   TEXT NOT NULL,
    interval TEXT NOT NULL,
    ts_ms    INTEGER NOT NULL,
    open TEXT NOT NULL, high TEXT NOT NULL, low TEXT NOT NULL,
    close TEXT NOT NULL, volume TEXT NOT NULL, turnover TEXT NOT NULL,
    PRIMARY KEY (symbol, interval, ts_ms)
) WITHOUT ROWID;

CREATE TABLE coverage (
    symbol   TEXT NOT NULL,
    interval TEXT NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms   INTEGER NOT NULL,
    PRIMARY KEY (symbol, interval, start_ms)
) WITHOUT ROWID;

CREATE TABLE runs (
    id          INTEGER PRIMARY KEY,
    ts_ms       INTEGER NOT NULL,
    strategy    TEXT NOT NULL,
    params_json TEXT NOT NULL,
    symbol      TEXT NOT NULL,
    interval    TEXT NOT NULL,
    from_ms     INTEGER NOT NULL,
    to_ms       INTEGER NOT NULL,
    sharpe      REAL,
    used_holdout INTEGER NOT NULL
);
CREATE INDEX runs_by_strategy ON runs (strategy, symbol);
";

/// v2: the sealed-holdout boundary, pinned on the first run so it cannot drift later.
const SCHEMA_V2: &str = "
CREATE TABLE holdouts (
    strategy   TEXT NOT NULL,
    symbol     TEXT NOT NULL,
    interval   TEXT NOT NULL,
    start_ms   INTEGER NOT NULL,
    PRIMARY KEY (strategy, symbol, interval)
) WITHOUT ROWID;
";

/// v3: candles and coverage gain a `kind` (last, mark, index, premium) in their primary key, so the
/// tables are rebuilt and every existing row becomes 'last'. Also funding and gas history.
const SCHEMA_V3: &str = "
CREATE TABLE candles_v3 (
    symbol   TEXT NOT NULL,
    kind     TEXT NOT NULL CHECK (kind IN ('last', 'mark', 'index', 'premium')),
    interval TEXT NOT NULL,
    ts_ms    INTEGER NOT NULL,
    open TEXT NOT NULL, high TEXT NOT NULL, low TEXT NOT NULL,
    close TEXT NOT NULL, volume TEXT NOT NULL, turnover TEXT NOT NULL,
    PRIMARY KEY (symbol, kind, interval, ts_ms)
) WITHOUT ROWID;
INSERT INTO candles_v3 (symbol, kind, interval, ts_ms, open, high, low, close, volume, turnover)
    SELECT symbol, 'last', interval, ts_ms, open, high, low, close, volume, turnover FROM candles;
DROP TABLE candles;
ALTER TABLE candles_v3 RENAME TO candles;

CREATE TABLE coverage_v3 (
    symbol   TEXT NOT NULL,
    kind     TEXT NOT NULL CHECK (kind IN ('last', 'mark', 'index', 'premium')),
    interval TEXT NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms   INTEGER NOT NULL,
    PRIMARY KEY (symbol, kind, interval, start_ms)
) WITHOUT ROWID;
INSERT INTO coverage_v3 (symbol, kind, interval, start_ms, end_ms)
    SELECT symbol, 'last', interval, start_ms, end_ms FROM coverage;
DROP TABLE coverage;
ALTER TABLE coverage_v3 RENAME TO coverage;

CREATE TABLE funding (
    symbol TEXT NOT NULL,
    ts_ms  INTEGER NOT NULL,
    rate   TEXT NOT NULL,
    PRIMARY KEY (symbol, ts_ms)
) WITHOUT ROWID;

CREATE TABLE funding_coverage (
    symbol   TEXT NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms   INTEGER NOT NULL,
    PRIMARY KEY (symbol, start_ms)
) WITHOUT ROWID;

CREATE TABLE gas_blocks (
    chain          TEXT NOT NULL,
    number         INTEGER NOT NULL,
    base_fee_wei   TEXT NOT NULL,
    gas_used_ratio REAL NOT NULL,
    tip_p50_wei    TEXT NOT NULL,
    PRIMARY KEY (chain, number)
) WITHOUT ROWID;
";

pub(crate) fn db_err(e: rusqlite::Error) -> Error {
    Error::Db(e.to_string())
}

/// The local database: `~/.falsify/falsify.db`.
pub struct Store {
    pub(crate) conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).map_err(db_err)?;
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(db_err)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        Self::from_connection(conn)
    }

    /// Opens (creating if needed) the default database under `falsify_core::home_dir()`.
    pub fn open_default() -> Result<Self> {
        let dir = home_dir();
        std::fs::create_dir_all(&dir)?;
        Self::open(&dir.join("falsify.db"))
    }

    /// A throwaway database that lives only in memory (for tests and dry runs).
    pub fn open_in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory().map_err(db_err)?)
    }

    fn from_connection(mut conn: Connection) -> Result<Self> {
        migrate(&mut conn)?;
        Ok(Store { conn })
    }

    /// Time ranges [start_ms, end_ms) of last-price candles already downloaded, merged and sorted.
    pub fn coverage(&self, symbol: &str, interval: Interval) -> Result<Vec<(i64, i64)>> {
        self.coverage_kind(symbol, CandleKind::Last, interval)
    }

    /// Same as `coverage`, for one candle kind.
    pub fn coverage_kind(&self, symbol: &str, kind: CandleKind, interval: Interval) -> Result<Vec<(i64, i64)>> {
        read_coverage(&self.conn, symbol, kind, interval)
    }

    /// Records [start_ms, end_ms) as downloaded, merging it with touching or overlapping ranges.
    pub fn add_coverage(&mut self, symbol: &str, interval: Interval, start_ms: i64, end_ms: i64) -> Result<()> {
        let tx = self.conn.transaction().map_err(db_err)?;
        write_coverage(&tx, symbol, CandleKind::Last, interval, start_ms, end_ms)?;
        tx.commit().map_err(db_err)
    }

    /// Stores one downloaded page and marks its window as covered, atomically.
    /// The window counts as covered even if it holds fewer candles than it could (or none).
    pub fn save_page(
        &mut self,
        symbol: &str,
        interval: Interval,
        candles: &[Candle],
        window: (i64, i64),
    ) -> Result<()> {
        self.save_page_kind(symbol, CandleKind::Last, interval, candles, window)
    }

    /// Same as `save_page`, for one candle kind.
    pub fn save_page_kind(
        &mut self,
        symbol: &str,
        kind: CandleKind,
        interval: Interval,
        candles: &[Candle],
        window: (i64, i64),
    ) -> Result<()> {
        let tx = self.conn.transaction().map_err(db_err)?;
        {
            let mut insert = tx
                .prepare_cached(
                    "INSERT OR REPLACE INTO candles
                     (symbol, kind, interval, ts_ms, open, high, low, close, volume, turnover)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                )
                .map_err(db_err)?;
            for c in candles {
                insert
                    .execute(params![
                        symbol,
                        kind.label(),
                        interval.label(),
                        c.ts_ms,
                        c.open.to_string(),
                        c.high.to_string(),
                        c.low.to_string(),
                        c.close.to_string(),
                        c.volume.to_string(),
                        c.turnover.to_string(),
                    ])
                    .map_err(db_err)?;
            }
        }
        write_coverage(&tx, symbol, kind, interval, window.0, window.1)?;
        tx.commit().map_err(db_err)
    }

    /// Cached last-price candles with open time in [from_ms, to_ms), ascending.
    pub fn candles(&self, symbol: &str, interval: Interval, from_ms: i64, to_ms: i64) -> Result<Vec<Candle>> {
        self.candles_kind(symbol, CandleKind::Last, interval, from_ms, to_ms)
    }

    /// Cached candles of one kind in [from_ms, to_ms), ascending.
    pub fn candles_kind(
        &self,
        symbol: &str,
        kind: CandleKind,
        interval: Interval,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<Vec<Candle>> {
        let mut query = self
            .conn
            .prepare_cached(
                "SELECT ts_ms, open, high, low, close, volume, turnover FROM candles
                 WHERE symbol = ?1 AND kind = ?2 AND interval = ?3 AND ts_ms >= ?4 AND ts_ms < ?5
                 ORDER BY ts_ms",
            )
            .map_err(db_err)?;
        let rows = query
            .query_map(params![symbol, kind.label(), interval.label(), from_ms, to_ms], candle_from_row)
            .map_err(db_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
    }

    /// How many last-price candles are cached with open time in [from_ms, to_ms).
    pub fn count_candles(&self, symbol: &str, interval: Interval, from_ms: i64, to_ms: i64) -> Result<usize> {
        self.count_candles_kind(symbol, CandleKind::Last, interval, from_ms, to_ms)
    }

    /// Same as `count_candles`, for one candle kind.
    pub fn count_candles_kind(
        &self,
        symbol: &str,
        kind: CandleKind,
        interval: Interval,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<usize> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM candles
                 WHERE symbol = ?1 AND kind = ?2 AND interval = ?3 AND ts_ms >= ?4 AND ts_ms < ?5",
                params![symbol, kind.label(), interval.label(), from_ms, to_ms],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        Ok(count as usize)
    }

    pub fn record_run(&mut self, run: &RunRecord) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO runs
                 (ts_ms, strategy, params_json, symbol, interval, from_ms, to_ms, sharpe, used_holdout)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    run.ts_ms,
                    run.strategy,
                    run.params_json,
                    run.symbol,
                    run.interval.label(),
                    run.from_ms,
                    run.to_ms,
                    run.sharpe,
                    run.used_holdout,
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Distinct parameter sets tried for this strategy on this symbol (the "number of trials").
    /// Runs that peeked at the holdout are counted by `holdout_looks` instead.
    pub fn trial_count(&self, strategy: &str, symbol: &str) -> Result<u32> {
        self.count_runs(
            "SELECT COUNT(DISTINCT params_json) FROM runs WHERE strategy = ?1 AND symbol = ?2 AND used_holdout = 0",
            strategy,
            symbol,
        )
    }

    /// True if this exact parameter set was already counted by `trial_count`
    /// (an in-sample run of this strategy on this symbol). Lets a caller know the trial count
    /// a new run will produce before recording it.
    pub fn has_params(&self, strategy: &str, symbol: &str, params_json: &str) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM runs
                 WHERE strategy = ?1 AND symbol = ?2 AND params_json = ?3 AND used_holdout = 0)",
                params![strategy, symbol, params_json],
                |row| row.get(0),
            )
            .map_err(db_err)
    }

    /// Open time of the first sealed-holdout candle, if one was pinned for this
    /// strategy, symbol and interval.
    pub fn holdout_start(&self, strategy: &str, symbol: &str, interval: Interval) -> Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT start_ms FROM holdouts WHERE strategy = ?1 AND symbol = ?2 AND interval = ?3",
                params![strategy, symbol, interval.label()],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)
    }

    /// Pins the holdout boundary unless one is already pinned. Returns the boundary in force,
    /// which is the EARLIER pin if there was one: a pin never moves.
    pub fn pin_holdout_start(&mut self, strategy: &str, symbol: &str, interval: Interval, start_ms: i64) -> Result<i64> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO holdouts (strategy, symbol, interval, start_ms) VALUES (?1, ?2, ?3, ?4)",
                params![strategy, symbol, interval.label(), start_ms],
            )
            .map_err(db_err)?;
        Ok(self.holdout_start(strategy, symbol, interval)?.unwrap_or(start_ms))
    }

    /// How many runs have looked at the sealed holdout for this strategy on this symbol.
    pub fn holdout_looks(&self, strategy: &str, symbol: &str) -> Result<u32> {
        self.count_runs(
            "SELECT COUNT(*) FROM runs WHERE strategy = ?1 AND symbol = ?2 AND used_holdout = 1",
            strategy,
            symbol,
        )
    }

    fn count_runs(&self, sql: &str, strategy: &str, symbol: &str) -> Result<u32> {
        let count: i64 = self.conn.query_row(sql, params![strategy, symbol], |row| row.get(0)).map_err(db_err)?;
        Ok(count as u32)
    }

    /// Last-price candles cached: (symbol, interval, first_ms, last_ms, candle_count).
    pub fn summary(&self) -> Result<Vec<(String, Interval, i64, i64, u64)>> {
        let mut query = self
            .conn
            .prepare(
                "SELECT symbol, interval, MIN(ts_ms), MAX(ts_ms), COUNT(*) FROM candles
                 WHERE kind = 'last' GROUP BY symbol, interval ORDER BY symbol, interval",
            )
            .map_err(db_err)?;
        let rows = query
            .query_map([], |row| {
                let interval_label: String = row.get(1)?;
                let interval = Interval::from_str(&interval_label).map_err(|e| conversion_error(1, Type::Text, e))?;
                Ok((row.get(0)?, interval, row.get(2)?, row.get(3)?, row.get::<_, i64>(4)? as u64))
            })
            .map_err(db_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
    }
}

/// Each step runs in one transaction together with its version bump, so a crash
/// mid-migration leaves the database at the previous version, never half-built.
fn migrate(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0)).map_err(db_err)?;
    if version > SCHEMA_VERSION {
        return Err(Error::Db(format!(
            "database schema v{version} is newer than this falsify (v{SCHEMA_VERSION}); please upgrade"
        )));
    }
    for (target, sql) in [(1, SCHEMA_V1), (2, SCHEMA_V2), (3, SCHEMA_V3)] {
        if version < target {
            let tx = conn.transaction().map_err(db_err)?;
            tx.execute_batch(sql).map_err(db_err)?;
            tx.pragma_update(None, "user_version", target).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
        }
    }
    Ok(())
}

fn read_coverage(conn: &Connection, symbol: &str, kind: CandleKind, interval: Interval) -> Result<Vec<(i64, i64)>> {
    let mut query = conn
        .prepare_cached(
            "SELECT start_ms, end_ms FROM coverage
             WHERE symbol = ?1 AND kind = ?2 AND interval = ?3 ORDER BY start_ms",
        )
        .map_err(db_err)?;
    let rows = query
        .query_map(params![symbol, kind.label(), interval.label()], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(db_err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
}

fn write_coverage(
    conn: &Connection,
    symbol: &str,
    kind: CandleKind,
    interval: Interval,
    start_ms: i64,
    end_ms: i64,
) -> Result<()> {
    let mut ranges = read_coverage(conn, symbol, kind, interval)?;
    ranges.push((start_ms, end_ms));
    let merged = merge_ranges(ranges);

    conn.execute(
        "DELETE FROM coverage WHERE symbol = ?1 AND kind = ?2 AND interval = ?3",
        params![symbol, kind.label(), interval.label()],
    )
    .map_err(db_err)?;
    for (start, end) in merged {
        conn.execute(
            "INSERT INTO coverage (symbol, kind, interval, start_ms, end_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![symbol, kind.label(), interval.label(), start, end],
        )
        .map_err(db_err)?;
    }
    Ok(())
}

/// Sorts ranges and joins any that overlap or touch.
pub(crate) fn merge_ranges(mut ranges: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    ranges.retain(|(start, end)| start < end);
    ranges.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

fn candle_from_row(row: &Row) -> rusqlite::Result<Candle> {
    Ok(Candle {
        ts_ms: row.get(0)?,
        open: decimal_column(row, 1)?,
        high: decimal_column(row, 2)?,
        low: decimal_column(row, 3)?,
        close: decimal_column(row, 4)?,
        volume: decimal_column(row, 5)?,
        turnover: decimal_column(row, 6)?,
    })
}

pub(crate) fn decimal_column(row: &Row, index: usize) -> rusqlite::Result<Decimal> {
    let text: String = row.get(index)?;
    Decimal::from_str(&text).map_err(|e| conversion_error(index, Type::Text, e))
}

pub(crate) fn conversion_error(index: usize, kind: Type, e: impl std::error::Error + Send + Sync + 'static) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(index, kind, Box::new(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candle(ts_ms: i64, close: &str) -> Candle {
        let price = Decimal::from_str(close).unwrap();
        Candle { ts_ms, open: price, high: price, low: price, close: price, volume: price, turnover: price }
    }

    fn run(strategy: &str, params: &str, used_holdout: bool) -> RunRecord {
        RunRecord {
            ts_ms: 1,
            strategy: strategy.into(),
            params_json: params.into(),
            symbol: "BTCUSDT".into(),
            interval: Interval::H1,
            from_ms: 0,
            to_ms: 10,
            sharpe: 1.5,
            used_holdout,
        }
    }

    #[test]
    fn decimals_with_18_places_round_trip_exactly() {
        let mut store = Store::open_in_memory().unwrap();
        let precise = candle(3_600_000, "0.123456789012345678");
        store.save_page("PEPEUSDT", Interval::H1, std::slice::from_ref(&precise), (3_600_000, 7_200_000)).unwrap();

        let back = store.candles("PEPEUSDT", Interval::H1, 0, 10_000_000).unwrap();
        assert_eq!(back, vec![precise]);
        assert_eq!(back[0].close.to_string(), "0.123456789012345678");
    }

    #[test]
    fn candles_are_filtered_by_range_and_returned_ascending() {
        let mut store = Store::open_in_memory().unwrap();
        let page = [candle(3000, "3"), candle(1000, "1"), candle(2000, "2")];
        store.save_page("X", Interval::M1, &page, (1000, 4000)).unwrap();
        let got: Vec<i64> = store.candles("X", Interval::M1, 1000, 3000).unwrap().iter().map(|c| c.ts_ms).collect();
        assert_eq!(got, vec![1000, 2000]);
        assert_eq!(store.count_candles("X", Interval::M1, 0, 10_000).unwrap(), 3);
    }

    #[test]
    fn coverage_merges_touching_and_overlapping_ranges() {
        let mut store = Store::open_in_memory().unwrap();
        store.add_coverage("X", Interval::H1, 0, 10).unwrap();
        store.add_coverage("X", Interval::H1, 20, 30).unwrap();
        assert_eq!(store.coverage("X", Interval::H1).unwrap(), vec![(0, 10), (20, 30)]);

        store.add_coverage("X", Interval::H1, 10, 20).unwrap();
        assert_eq!(store.coverage("X", Interval::H1).unwrap(), vec![(0, 30)]);

        store.add_coverage("X", Interval::H1, 5, 50).unwrap();
        assert_eq!(store.coverage("X", Interval::H1).unwrap(), vec![(0, 50)]);
        assert!(store.coverage("X", Interval::M1).unwrap().is_empty());
    }

    #[test]
    fn merge_ranges_ignores_empty_ranges() {
        assert_eq!(merge_ranges(vec![(5, 5), (0, 3), (3, 4)]), vec![(0, 4)]);
    }

    #[test]
    fn trial_count_counts_distinct_params_without_holdout_runs() {
        let mut store = Store::open_in_memory().unwrap();
        store.record_run(&run("sma", r#"{"n":10}"#, false)).unwrap();
        store.record_run(&run("sma", r#"{"n":10}"#, false)).unwrap();
        store.record_run(&run("sma", r#"{"n":20}"#, false)).unwrap();
        store.record_run(&run("sma", r#"{"n":30}"#, true)).unwrap();
        store.record_run(&run("rsi", r#"{"n":14}"#, false)).unwrap();

        assert_eq!(store.trial_count("sma", "BTCUSDT").unwrap(), 2);
        assert_eq!(store.trial_count("rsi", "BTCUSDT").unwrap(), 1);
        assert_eq!(store.trial_count("sma", "ETHUSDT").unwrap(), 0);
    }

    #[test]
    fn holdout_looks_counts_every_holdout_run() {
        let mut store = Store::open_in_memory().unwrap();
        store.record_run(&run("sma", r#"{"n":10}"#, true)).unwrap();
        store.record_run(&run("sma", r#"{"n":10}"#, true)).unwrap();
        store.record_run(&run("sma", r#"{"n":10}"#, false)).unwrap();
        assert_eq!(store.holdout_looks("sma", "BTCUSDT").unwrap(), 2);
        assert_eq!(store.holdout_looks("rsi", "BTCUSDT").unwrap(), 0);
    }

    #[test]
    fn has_params_matches_what_trial_count_counts() {
        let mut store = Store::open_in_memory().unwrap();
        assert!(!store.has_params("sma", "BTCUSDT", r#"{"n":10}"#).unwrap());
        store.record_run(&run("sma", r#"{"n":10}"#, false)).unwrap();
        store.record_run(&run("sma", r#"{"n":30}"#, true)).unwrap();
        assert!(store.has_params("sma", "BTCUSDT", r#"{"n":10}"#).unwrap());
        // holdout runs are not trials, so their params do not count as tried
        assert!(!store.has_params("sma", "BTCUSDT", r#"{"n":30}"#).unwrap());
        assert!(!store.has_params("sma", "ETHUSDT", r#"{"n":10}"#).unwrap());
        assert!(!store.has_params("rsi", "BTCUSDT", r#"{"n":10}"#).unwrap());
    }

    #[test]
    fn holdout_pin_is_set_once_and_never_moves() {
        let mut store = Store::open_in_memory().unwrap();
        assert_eq!(store.holdout_start("sma", "BTCUSDT", Interval::H1).unwrap(), None);
        assert_eq!(store.pin_holdout_start("sma", "BTCUSDT", Interval::H1, 5000).unwrap(), 5000);
        // a later run with a longer span would compute a later boundary: the first pin wins
        assert_eq!(store.pin_holdout_start("sma", "BTCUSDT", Interval::H1, 9000).unwrap(), 5000);
        assert_eq!(store.holdout_start("sma", "BTCUSDT", Interval::H1).unwrap(), Some(5000));
        assert_eq!(store.holdout_start("sma", "BTCUSDT", Interval::H4).unwrap(), None);
        assert_eq!(store.holdout_start("sma", "ETHUSDT", Interval::H1).unwrap(), None);
    }

    #[test]
    fn a_v1_database_is_migrated_and_keeps_its_data() {
        let path = std::env::temp_dir().join(format!("falsify-migrate-test-{}.db", std::process::id()));
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            conn.execute(
                "INSERT INTO runs (ts_ms, strategy, params_json, symbol, interval, from_ms, to_ms, sharpe, used_holdout)
                 VALUES (1, 'sma', '{}', 'BTCUSDT', '1h', 0, 1, 0.5, 0)",
                [],
            )
            .unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.trial_count("sma", "BTCUSDT").unwrap(), 1);
        assert_eq!(store.pin_holdout_start("sma", "BTCUSDT", Interval::H1, 7).unwrap(), 7);
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.holdout_start("sma", "BTCUSDT", Interval::H1).unwrap(), Some(7));
        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn a_v2_database_is_migrated_to_v3_keeping_candles_and_coverage_as_last() {
        let path = std::env::temp_dir().join(format!("falsify-migrate-v2-test-{}.db", std::process::id()));
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.execute_batch(SCHEMA_V2).unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
            conn.execute(
                "INSERT INTO candles VALUES ('BTCUSDT', '1h', 3600000, '1.5', '2', '1', '1.75', '10', '17.5')",
                [],
            )
            .unwrap();
            conn.execute("INSERT INTO coverage VALUES ('BTCUSDT', '1h', 3600000, 7200000)", []).unwrap();
            conn.execute("INSERT INTO holdouts VALUES ('sma', 'BTCUSDT', '1h', 5000)", []).unwrap();
        }
        let store = Store::open(&path).unwrap();
        let version: i64 = store.conn.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap();
        assert_eq!(version, 3);

        let old = store.candles("BTCUSDT", Interval::H1, 0, 10_000_000).unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].close.to_string(), "1.75");
        assert_eq!(old[0].turnover.to_string(), "17.5");
        assert_eq!(store.coverage("BTCUSDT", Interval::H1).unwrap(), vec![(3_600_000, 7_200_000)]);
        assert!(store.coverage_kind("BTCUSDT", CandleKind::Mark, Interval::H1).unwrap().is_empty());
        assert_eq!(store.holdout_start("sma", "BTCUSDT", Interval::H1).unwrap(), Some(5000));
        assert!(store.funding("BTCUSDT", 0, i64::MAX).unwrap().is_empty());
        assert!(store.gas_blocks("ethereum", 10).unwrap().is_empty());
        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn the_same_candle_time_can_exist_once_per_kind() {
        let mut store = Store::open_in_memory().unwrap();
        store.save_page("X", Interval::H1, &[candle(0, "1")], (0, 3_600_000)).unwrap();
        store.save_page_kind("X", CandleKind::Mark, Interval::H1, &[candle(0, "2")], (0, 3_600_000)).unwrap();
        assert_eq!(store.candles("X", Interval::H1, 0, 1).unwrap()[0].close.to_string(), "1");
        let mark = store.candles_kind("X", CandleKind::Mark, Interval::H1, 0, 1).unwrap();
        assert_eq!(mark[0].close.to_string(), "2");
        assert_eq!(store.summary().unwrap().len(), 1);
    }

    #[test]
    fn summary_lists_each_symbol_and_interval() {
        let mut store = Store::open_in_memory().unwrap();
        let page = [candle(1000, "1"), candle(2000, "2")];
        store.save_page("BTCUSDT", Interval::M1, &page, (1000, 3000)).unwrap();
        store.save_page("ETHUSDT", Interval::H1, &page[..1], (1000, 2000)).unwrap();
        assert_eq!(
            store.summary().unwrap(),
            vec![
                ("BTCUSDT".to_string(), Interval::M1, 1000, 2000, 2),
                ("ETHUSDT".to_string(), Interval::H1, 1000, 1000, 1),
            ]
        );
    }

    #[test]
    fn data_survives_reopening_a_file_database() {
        let path = std::env::temp_dir().join(format!("falsify-store-test-{}.db", std::process::id()));
        {
            let mut store = Store::open(&path).unwrap();
            store.save_page("X", Interval::M1, &[candle(0, "1")], (0, 60_000)).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.coverage("X", Interval::M1).unwrap(), vec![(0, 60_000)]);
        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
}
