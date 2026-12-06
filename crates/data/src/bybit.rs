use std::str::FromStr;
use std::thread::sleep;
use std::time::Duration;

use falsify_core::{Candle, CandleKind, Error, Interval, Result};
use reqwest::StatusCode;
use reqwest::blocking::Client;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::CandleSource;

const BYBIT_MARKET_URL: &str = "https://api.bybit.com/v5/market";
const MAX_TRIES: u32 = 5;
const FIRST_BACKOFF: Duration = Duration::from_millis(500);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Bybit v5 public kline endpoint (linear USDT perpetuals by default). No API key needed.
pub struct Bybit;

impl Bybit {
    pub fn new() -> Self {
        Bybit
    }
}

impl Default for Bybit {
    fn default() -> Self {
        Bybit::new()
    }
}

impl Bybit {
    /// One bounded window of one candle kind. Bybit treats `end` as inclusive, our windows are half-open.
    fn fetch_window(&self, kind: CandleKind, symbol: &str, interval: Interval, start_ms: i64, end_ms: i64) -> Result<Vec<Candle>> {
        validate_symbol(symbol)?;
        let window_end = end_ms.min(start_ms + self.page_limit() as i64 * interval.millis());
        if window_end <= start_ms {
            return Ok(Vec::new());
        }
        let url = format!(
            "{BYBIT_MARKET_URL}/{}?category=linear&symbol={symbol}&interval={}&start={start_ms}&end={}&limit={}",
            kline_endpoint(kind),
            interval.bybit_code(),
            window_end - 1,
            self.page_limit()
        );
        let body = get_with_retries(&url)?;
        let candles = parse_candle_response(kind, &body)?;
        Ok(candles.into_iter().filter(|c| c.ts_ms >= start_ms && c.ts_ms < window_end).collect())
    }
}

impl CandleSource for Bybit {
    fn name(&self) -> &str {
        "bybit"
    }

    fn page_limit(&self) -> usize {
        1000
    }

    fn fetch_page(&self, symbol: &str, interval: Interval, start_ms: i64, end_ms: i64) -> Result<Vec<Candle>> {
        self.fetch_window(CandleKind::Last, symbol, interval, start_ms, end_ms)
    }

    fn fetch_kind_page(
        &self,
        kind: CandleKind,
        symbol: &str,
        interval: Interval,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<Candle>> {
        self.fetch_window(kind, symbol, interval, start_ms, end_ms)
    }
}

fn kline_endpoint(kind: CandleKind) -> &'static str {
    match kind {
        CandleKind::Last => "kline",
        CandleKind::Mark => "mark-price-kline",
        CandleKind::Index => "index-price-kline",
        CandleKind::PremiumIndex => "premium-index-price-kline",
    }
}

/// The symbol goes straight into a URL, so only plain exchange tickers are allowed.
pub(crate) fn validate_symbol(symbol: &str) -> Result<()> {
    let plain = !symbol.is_empty() && symbol.len() <= 32 && symbol.chars().all(|c| c.is_ascii_alphanumeric());
    if plain { Ok(()) } else { Err(Error::Invalid(format!("'{symbol}' is not a valid symbol (expected e.g. BTCUSDT)"))) }
}

pub(crate) fn get_with_retries(url: &str) -> Result<String> {
    let client = Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent("falsify")
        .build()
        .map_err(|e| Error::Http(format!("could not build HTTP client: {e}")))?;

    let mut backoff = FIRST_BACKOFF;
    let mut last_problem = String::new();
    for attempt in 1..=MAX_TRIES {
        match client.get(url).send() {
            Ok(response) if response.status().is_success() => {
                return response.text().map_err(|e| Error::Http(format!("could not read Bybit response: {e}")));
            }
            Ok(response) if is_retryable(response.status()) => {
                last_problem = format!("HTTP {}", response.status());
            }
            Ok(response) => {
                return Err(Error::Http(format!("Bybit answered HTTP {} for {url}", response.status())));
            }
            Err(e) => last_problem = e.to_string(),
        }
        if attempt < MAX_TRIES {
            sleep(backoff);
            backoff *= 2;
        }
    }
    Err(Error::Http(format!("Bybit request failed after {MAX_TRIES} tries ({last_problem})")))
}

fn is_retryable(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

/// Bybit wraps every answer as {retCode, retMsg, result}.
#[derive(Deserialize)]
struct Envelope<T> {
    #[serde(rename = "retCode")]
    ret_code: i64,
    #[serde(rename = "retMsg", default)]
    ret_msg: String,
    #[serde(default)]
    result: T,
}

#[derive(Deserialize, Default)]
struct KlineResult {
    #[serde(default)]
    list: Vec<Vec<String>>,
}

/// Decodes a Bybit answer; a non-zero retCode becomes `Error::Invalid` with the exchange's message.
pub(crate) fn parse_envelope<T: DeserializeOwned + Default>(body: &str) -> Result<T> {
    let envelope: Envelope<T> =
        serde_json::from_str(body).map_err(|e| Error::Parse(format!("unexpected Bybit response: {e}")))?;
    if envelope.ret_code != 0 {
        // The exchange answered, so this is not a connection problem (e.g. 10001 = unknown symbol).
        return Err(Error::Invalid(format!(
            "Bybit rejected the request (error {}: {})",
            envelope.ret_code, envelope.ret_msg
        )));
    }
    Ok(envelope.result)
}

/// Turns a Bybit kline response body into ascending candles (Bybit sends newest first).
#[cfg(test)]
pub(crate) fn parse_kline_response(body: &str) -> Result<Vec<Candle>> {
    parse_candle_response(CandleKind::Last, body)
}

/// Same for any kind. Mark, index and premium rows have no volume or turnover; they are stored as zero.
pub(crate) fn parse_candle_response(kind: CandleKind, body: &str) -> Result<Vec<Candle>> {
    let result: KlineResult = parse_envelope(body)?;
    let mut candles = result.list.iter().map(|row| parse_row(kind, row)).collect::<Result<Vec<_>>>()?;
    candles.sort_by_key(|c| c.ts_ms);
    Ok(candles)
}

fn parse_row(kind: CandleKind, row: &[String]) -> Result<Candle> {
    let expected = if kind == CandleKind::Last { 7 } else { 5 };
    if row.len() < expected {
        return Err(Error::Parse(format!("Bybit {} kline row has {} fields, expected {expected}", kind.label(), row.len())));
    }
    let ts_ms = row[0].parse::<i64>().map_err(|e| Error::Parse(format!("bad candle time '{}': {e}", row[0])))?;
    let (volume, turnover) = if kind == CandleKind::Last {
        (parse_decimal(&row[5])?, parse_decimal(&row[6])?)
    } else {
        (Decimal::ZERO, Decimal::ZERO)
    };
    Ok(Candle {
        ts_ms,
        open: parse_decimal(&row[1])?,
        high: parse_decimal(&row[2])?,
        low: parse_decimal(&row[3])?,
        close: parse_decimal(&row[4])?,
        volume,
        turnover,
    })
}

pub(crate) fn parse_decimal(text: &str) -> Result<Decimal> {
    Decimal::from_str(text)
        .or_else(|_| Decimal::from_scientific(text))
        .map_err(|e| Error::Parse(format!("bad number '{text}': {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "retCode": 0, "retMsg": "OK",
        "result": {"symbol": "BTCUSDT", "category": "linear", "list": [
            ["1700003600000", "35010.5", "35100", "34990", "35050.25", "12.345", "432000.1234"],
            ["1700000000000", "35000", "35020.5", "34950", "35010.5", "10.5", "367000.5"]
        ]},
        "retExtInfo": {}, "time": 1700007200000
    }"#;

    #[test]
    fn parses_rows_into_ascending_candles() {
        let candles = parse_kline_response(SAMPLE).unwrap();
        assert_eq!(candles.len(), 2);
        assert_eq!(candles[0].ts_ms, 1_700_000_000_000);
        assert_eq!(candles[1].ts_ms, 1_700_003_600_000);
        assert_eq!(candles[1].close.to_string(), "35050.25");
        assert_eq!(candles[1].turnover.to_string(), "432000.1234");
    }

    #[test]
    fn empty_list_is_ok() {
        let body = r#"{"retCode":0,"retMsg":"OK","result":{"list":[]}}"#;
        assert!(parse_kline_response(body).unwrap().is_empty());
    }

    #[test]
    fn api_error_keeps_the_message_and_is_not_a_network_error() {
        let body = r#"{"retCode":10001,"retMsg":"Invalid symbol","result":{}}"#;
        let err = parse_kline_response(body).unwrap_err();
        // REGRESSION: this used to be Error::Http, so the CLI told users with a typo in the
        // symbol to "check your internet connection".
        assert!(!matches!(err, Error::Http(_)));
        let message = err.to_string();
        assert!(message.contains("10001") && message.contains("Invalid symbol"), "{message}");
    }

    #[test]
    fn short_row_is_rejected() {
        let body = r#"{"retCode":0,"result":{"list":[["1700000000000","1","2"]]}}"#;
        assert!(parse_kline_response(body).is_err());
    }

    #[test]
    fn garbage_is_a_parse_error() {
        assert!(matches!(parse_kline_response("<html>"), Err(Error::Parse(_))));
    }

    const MARK_SAMPLE: &str = r#"{"retCode":0,"retMsg":"OK","result":{"symbol":"BTCUSDT","category":"linear","list":[
        ["1700010000000","35513","35678.8","35427.9","35442.68"],
        ["1700006400000","35564","35640.52","35500.9","35513"]]},"retExtInfo":{},"time":1796556228390}"#;

    const PREMIUM_SAMPLE: &str = r#"{"retCode":0,"retMsg":"OK","result":{"symbol":"BTCUSDT","category":"linear","list":[
        ["1700006400000","0.0004278","0.0005954","0.00042141","0.00042141"]]},"retExtInfo":{},"time":1796556229353}"#;

    #[test]
    fn mark_rows_have_five_fields_and_zero_volume() {
        let candles = parse_candle_response(CandleKind::Mark, MARK_SAMPLE).unwrap();
        assert_eq!(candles.iter().map(|c| c.ts_ms).collect::<Vec<_>>(), vec![1_700_006_400_000, 1_700_010_000_000]);
        assert_eq!(candles[1].high.to_string(), "35678.8");
        assert_eq!(candles[1].close.to_string(), "35442.68");
        assert!(candles.iter().all(|c| c.volume.is_zero() && c.turnover.is_zero()));
    }

    #[test]
    fn index_and_premium_use_the_same_five_field_shape() {
        for kind in [CandleKind::Index, CandleKind::PremiumIndex] {
            let candles = parse_candle_response(kind, PREMIUM_SAMPLE).unwrap();
            assert_eq!(candles.len(), 1);
            assert_eq!(candles[0].open.to_string(), "0.0004278");
        }
    }

    #[test]
    fn last_kind_still_demands_seven_fields() {
        assert!(parse_candle_response(CandleKind::Last, MARK_SAMPLE).is_err());
        assert!(parse_candle_response(CandleKind::Mark, r#"{"retCode":0,"result":{"list":[["1","2","3"]]}}"#).is_err());
    }

    #[test]
    fn each_kind_has_its_own_endpoint() {
        let urls: std::collections::HashSet<_> =
            [CandleKind::Last, CandleKind::Mark, CandleKind::Index, CandleKind::PremiumIndex].map(kline_endpoint).into();
        assert_eq!(urls.len(), 4);
        assert_eq!(kline_endpoint(CandleKind::Mark), "mark-price-kline");
    }

    #[test]
    fn symbols_that_are_not_plain_tickers_are_rejected() {
        assert!(validate_symbol("BTCUSDT").is_ok());
        for bad in ["", "BTC&USDT", "BTC USDT", "BTC/USDT", "BTCUSDT?x=1"] {
            assert!(matches!(validate_symbol(bad), Err(Error::Invalid(_))), "{bad}");
        }
        let err = Bybit::new().fetch_kind_page(CandleKind::Mark, "A&B", Interval::H1, 0, 3_600_000).unwrap_err();
        assert!(matches!(err, Error::Invalid(_)));
    }

    #[test]
    #[ignore = "hits the live Bybit API"]
    fn live_mark_index_premium_pages() {
        let start = 1_700_000_000_000 - 1_700_000_000_000 % Interval::H1.millis();
        let end = start + 10 * Interval::H1.millis();
        for kind in [CandleKind::Mark, CandleKind::Index, CandleKind::PremiumIndex] {
            let candles = Bybit::new().fetch_kind_page(kind, "BTCUSDT", Interval::H1, start, end).unwrap();
            println!("{}: {} candles, first {:?}", kind.label(), candles.len(), candles.first());
            assert_eq!(candles.len(), 10);
            assert_eq!(candles[0].ts_ms, start);
            assert!(candles.windows(2).all(|w| w[1].ts_ms - w[0].ts_ms == Interval::H1.millis()));
            assert!(candles.iter().all(|c| c.volume.is_zero()));
        }
    }

    #[test]
    #[ignore = "hits the live Bybit API"]
    fn live_fetch_one_page() {
        let start = 1_700_000_000_000 - 1_700_000_000_000 % Interval::H1.millis();
        let end = start + 10 * Interval::H1.millis();
        let candles = Bybit::new().fetch_page("BTCUSDT", Interval::H1, start, end).unwrap();
        assert_eq!(candles.len(), 10);
        assert!(candles.windows(2).all(|w| w[1].ts_ms - w[0].ts_ms == Interval::H1.millis()));
    }
}
