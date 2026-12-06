//! EVM gas history (base fee, fullness, median tip) from any JSON-RPC endpoint with `eth_feeHistory`.

use std::cell::Cell;
use std::time::Duration;

use falsify_core::{Error, GasBlock, Result};
use reqwest::blocking::Client;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::store::db_err;
use crate::{Progress, Store};

const URL_VARIABLE: &str = "EVM_RPC_URL";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Most blocks asked per `eth_feeHistory` call. Providers that allow less make us halve (see `fee_history`).
const MAX_BLOCKS_PER_CALL: u64 = 1024;
const TIP_PERCENTILE: u32 = 50;

/// Any EVM JSON-RPC endpoint that supports `eth_feeHistory`.
pub struct EvmRpc {
    url: String,
    /// Largest block count the provider accepted so far; starts at the default and only shrinks.
    block_cap: Cell<u64>,
}

impl EvmRpc {
    pub fn new(url: &str) -> Self {
        Self { url: url.trim().to_string(), block_cap: Cell::new(MAX_BLOCKS_PER_CALL) }
    }

    /// Reads `EVM_RPC_URL`; friendly error naming the variable if unset.
    pub fn from_env() -> Result<Self> {
        let url = std::env::var(URL_VARIABLE).unwrap_or_default();
        if url.trim().is_empty() {
            return Err(Error::Config(format!(
                "{URL_VARIABLE} is not set. Set it to an EVM JSON-RPC endpoint, \
                 for example the free public one: {URL_VARIABLE}=https://ethereum-rpc.publicnode.com"
            )));
        }
        if !url.trim().starts_with("http://") && !url.trim().starts_with("https://") {
            return Err(Error::Config(format!("{URL_VARIABLE} must start with http:// or https://")));
        }
        Ok(Self::new(&url))
    }

    /// Up to `count` blocks ending at `newest` (None = latest), ascending. Providers cap `count`
    /// (often 1024); the caller pages. If the provider rejects the count, it is halved down to 1 and
    /// fewer blocks than asked may come back.
    pub fn fee_history(&self, newest: Option<u64>, count: u64) -> Result<Vec<GasBlock>> {
        fee_history_with(&|body| self.post(body), &self.block_cap, newest, count)
    }

    fn post(&self, body: &Value) -> Result<String> {
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent("falsify")
            .build()
            .map_err(|e| self.http_error("could not build HTTP client", e))?;
        let response = client.post(&self.url).json(body).send().map_err(|e| self.http_error("request failed", e))?;
        let status = response.status();
        let text = response.text().map_err(|e| self.http_error("could not read the response", e))?;
        // JSON-RPC errors often arrive with a 4xx status and a JSON body; let the caller read the message.
        if status.is_success() || text.trim_start().starts_with('{') {
            return Ok(text);
        }
        Err(Error::Http(format!("EVM RPC at {} answered HTTP {status}", mask_url(&self.url))))
    }

    /// reqwest errors embed the full URL, which may hold an API key, so it is always stripped.
    fn http_error(&self, what: &str, e: reqwest::Error) -> Error {
        let e = e.without_url();
        let mut reason = e.to_string();
        let mut cause = std::error::Error::source(&e);
        while let Some(inner) = cause {
            reason.push_str(&format!(": {inner}"));
            cause = inner.source();
        }
        Error::Http(format!("EVM RPC at {}: {what} ({reason})", mask_url(&self.url)))
    }
}

/// Keeps only scheme and host: the path and query of RPC URLs usually carry the API key.
pub(crate) fn mask_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return "<malformed URL>".to_string();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    let has_secret_part = rest.len() > authority.len() || authority.contains('@');
    format!("{scheme}://{host}{}", if has_secret_part { "/***" } else { "" })
}

/// Sends one JSON-RPC body and returns the raw response text.
type Transport<'a> = &'a dyn Fn(&Value) -> Result<String>;

fn fee_history_with(send: Transport, block_cap: &Cell<u64>, newest: Option<u64>, count: u64) -> Result<Vec<GasBlock>> {
    let mut ask = count.clamp(1, block_cap.get());
    loop {
        let body = fee_history_request(newest, ask);
        match parse_fee_history(&send(&body)?) {
            Ok(blocks) => return Ok(blocks),
            Err(RpcFailure::Provider(message)) if ask > 1 && looks_like_a_range_limit(&message) => {
                ask /= 2;
                block_cap.set(ask);
            }
            Err(RpcFailure::Provider(message)) => {
                return Err(Error::Http(format!("EVM RPC rejected eth_feeHistory: {message}")));
            }
            Err(RpcFailure::Unreadable(e)) => return Err(e),
        }
    }
}

fn looks_like_a_range_limit(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    ["range", "limit", "exceed", "too many", "maximum", "too large", "block count"].iter().any(|w| message.contains(w))
}

fn fee_history_request(newest: Option<u64>, count: u64) -> Value {
    let newest_block = newest.map_or_else(|| "latest".to_string(), |n| format!("{n:#x}"));
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_feeHistory",
        "params": [format!("{count:#x}"), newest_block, [TIP_PERCENTILE]],
    })
}

enum RpcFailure {
    /// The node answered with a JSON-RPC error object.
    Provider(String),
    Unreadable(Error),
}

#[derive(Deserialize)]
struct RpcResponse {
    result: Option<FeeHistory>,
    error: Option<RpcErrorBody>,
}

#[derive(Deserialize)]
struct RpcErrorBody {
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct FeeHistory {
    #[serde(rename = "oldestBlock")]
    oldest_block: String,
    #[serde(rename = "baseFeePerGas")]
    base_fee_per_gas: Vec<String>,
    #[serde(rename = "gasUsedRatio")]
    gas_used_ratio: Vec<f64>,
    #[serde(default)]
    reward: Vec<Vec<String>>,
}

fn parse_fee_history(body: &str) -> std::result::Result<Vec<GasBlock>, RpcFailure> {
    let response: RpcResponse = serde_json::from_str(body)
        .map_err(|e| RpcFailure::Unreadable(Error::Parse(format!("unexpected EVM RPC response: {e}"))))?;
    if let Some(error) = response.error {
        return Err(RpcFailure::Provider(error.message));
    }
    let history = response
        .result
        .ok_or_else(|| RpcFailure::Unreadable(Error::Parse("EVM RPC response has neither result nor error".into())))?;
    blocks_from_history(&history).map_err(RpcFailure::Unreadable)
}

fn blocks_from_history(history: &FeeHistory) -> Result<Vec<GasBlock>> {
    let oldest = hex_to_u64(&history.oldest_block)?;
    let count = history.gas_used_ratio.len();
    // baseFeePerGas has one extra entry: the base fee of the block after the newest. Drop it.
    if history.base_fee_per_gas.len() != count + 1 || history.reward.len() != count {
        return Err(Error::Parse(format!(
            "eth_feeHistory arrays disagree: {count} gasUsedRatio, {} baseFeePerGas, {} reward",
            history.base_fee_per_gas.len(),
            history.reward.len()
        )));
    }
    (0..count)
        .map(|i| {
            let tip = history.reward[i].first().map(|t| hex_to_u128(t)).transpose()?.unwrap_or(0);
            Ok(GasBlock {
                number: oldest + i as u64,
                base_fee_wei: hex_to_u128(&history.base_fee_per_gas[i])?,
                gas_used_ratio: history.gas_used_ratio[i],
                tip_p50_wei: tip,
            })
        })
        .collect()
}

fn hex_to_u128(text: &str) -> Result<u128> {
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    u128::from_str_radix(digits, 16)
        .map_err(|e| Error::Parse(format!("'{text}' is not a hex number that fits in 128 bits ({e})")))
}

fn hex_to_u64(text: &str) -> Result<u64> {
    let value = hex_to_u128(text)?;
    u64::try_from(value).map_err(|_| Error::Parse(format!("block number '{text}' does not fit in 64 bits")))
}

/// What `ensure_gas` needs from a node; a trait so paging can be tested without a network.
pub(crate) trait FeeHistorySource {
    fn fee_history(&self, newest: Option<u64>, count: u64) -> Result<Vec<GasBlock>>;
    /// Most blocks worth asking for in one call.
    fn page_blocks(&self) -> u64;
}

impl FeeHistorySource for EvmRpc {
    fn fee_history(&self, newest: Option<u64>, count: u64) -> Result<Vec<GasBlock>> {
        EvmRpc::fee_history(self, newest, count)
    }

    fn page_blocks(&self) -> u64 {
        self.block_cap.get()
    }
}

/// Makes sure the last `last_blocks` blocks of `chain` (e.g. "ethereum") are cached; only missing
/// blocks are fetched. Returns blocks newly stored.
pub fn ensure_gas(
    store: &mut Store,
    rpc: &EvmRpc,
    chain: &str,
    last_blocks: u64,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<usize> {
    ensure_gas_from(store, rpc, chain, last_blocks, on_progress)
}

pub(crate) fn ensure_gas_from(
    store: &mut Store,
    source: &dyn FeeHistorySource,
    chain: &str,
    last_blocks: u64,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<usize> {
    if last_blocks == 0 {
        return Ok(0);
    }
    let head = source.fee_history(None, 1)?;
    let latest = head.last().map(|b| b.number).ok_or_else(|| Error::Parse("EVM RPC returned no blocks".into()))?;
    let first_wanted = (latest + 1).saturating_sub(last_blocks);
    let total = (latest - first_wanted + 1) as usize;

    let mut stored = store.save_gas_blocks(chain, &head)?;
    let cached = store.gas_block_numbers(chain, first_wanted, latest)?;
    let mut done = cached.len();
    on_progress(Progress { done, total });

    for (low, high) in missing_block_ranges(first_wanted, latest, &cached).into_iter().rev() {
        let mut newest = high;
        while newest >= low {
            let count = (newest - low + 1).min(source.page_blocks());
            let page = source.fee_history(Some(newest), count)?;
            let oldest = page.first().map(|b| b.number).filter(|n| *n <= newest).ok_or_else(|| {
                Error::Parse(format!("EVM RPC returned no blocks ending at {newest}; try another endpoint"))
            })?;
            let wanted: Vec<GasBlock> = page.into_iter().filter(|b| (low..=newest).contains(&b.number)).collect();
            done += wanted.len();
            stored += store.save_gas_blocks(chain, &wanted)?;
            on_progress(Progress { done, total });
            if oldest == 0 {
                break;
            }
            newest = oldest - 1;
        }
    }
    Ok(stored)
}

/// Runs of block numbers in [first, last] missing from the sorted `present` list, ascending.
fn missing_block_ranges(first: u64, last: u64, present: &[u64]) -> Vec<(u64, u64)> {
    let mut gaps = Vec::new();
    let mut next = first;
    for &number in present {
        if number > next {
            gaps.push((next, number - 1));
        }
        next = number + 1;
    }
    if next <= last {
        gaps.push((next, last));
    }
    gaps
}

fn block_to_sql(number: u64) -> Result<i64> {
    i64::try_from(number).map_err(|_| Error::Invalid(format!("block number {number} is out of range")))
}

impl Store {
    /// The most recent `last_n` blocks cached for `chain`, ascending.
    pub fn gas_blocks(&self, chain: &str, last_n: u64) -> Result<Vec<GasBlock>> {
        let mut query = self
            .conn
            .prepare_cached(
                "SELECT number, base_fee_wei, gas_used_ratio, tip_p50_wei FROM gas_blocks
                 WHERE chain = ?1 ORDER BY number DESC LIMIT ?2",
            )
            .map_err(db_err)?;
        let limit = i64::try_from(last_n).unwrap_or(i64::MAX);
        let rows = query
            .query_map(params![chain, limit], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, f64>(2)?, row.get::<_, String>(3)?))
            })
            .map_err(db_err)?;
        let mut blocks = Vec::new();
        for row in rows {
            let (number, base_fee, gas_used_ratio, tip) = row.map_err(db_err)?;
            blocks.push(GasBlock {
                number: number as u64,
                base_fee_wei: parse_stored_wei(&base_fee)?,
                gas_used_ratio,
                tip_p50_wei: parse_stored_wei(&tip)?,
            });
        }
        blocks.reverse();
        Ok(blocks)
    }

    /// Cached block numbers of `chain` within [first, last], ascending.
    pub(crate) fn gas_block_numbers(&self, chain: &str, first: u64, last: u64) -> Result<Vec<u64>> {
        let mut query = self
            .conn
            .prepare_cached("SELECT number FROM gas_blocks WHERE chain = ?1 AND number >= ?2 AND number <= ?3 ORDER BY number")
            .map_err(db_err)?;
        let rows = query
            .query_map(params![chain, block_to_sql(first)?, block_to_sql(last)?], |row| row.get::<_, i64>(0))
            .map_err(db_err)?;
        let numbers = rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)?;
        Ok(numbers.into_iter().map(|n| n as u64).collect())
    }

    /// Stores blocks not seen before, in one transaction. Returns how many were new.
    pub(crate) fn save_gas_blocks(&mut self, chain: &str, blocks: &[GasBlock]) -> Result<usize> {
        let tx = self.conn.transaction().map_err(db_err)?;
        let mut inserted = 0;
        for block in blocks {
            inserted += tx
                .execute(
                    "INSERT OR IGNORE INTO gas_blocks (chain, number, base_fee_wei, gas_used_ratio, tip_p50_wei)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        chain,
                        block_to_sql(block.number)?,
                        block.base_fee_wei.to_string(),
                        block.gas_used_ratio,
                        block.tip_p50_wei.to_string()
                    ],
                )
                .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(inserted)
    }
}

fn parse_stored_wei(text: &str) -> Result<u128> {
    text.parse::<u128>().map_err(|e| Error::Db(format!("bad wei value '{text}' in the database: {e}")))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Three blocks (oldest 0x1312d00 = 20_000_000). The 4th baseFee belongs to the NEXT block.
    /// The second base fee, 0x3b9aca00000000000000 (about 1.8e21 wei), does not fit in a u64.
    const SAMPLE: &str = r#"{"jsonrpc":"2.0","id":1,"result":{
        "oldestBlock":"0x1312d00",
        "baseFeePerGas":["0x6fc23ac00","0x3b9aca00000000000000","0x77359400","0x59682f00"],
        "gasUsedRatio":[0.5,0.999,0.25],
        "reward":[["0x3b9aca00"],["0x0"],["0x1dcd6500"]]}}"#;

    fn parse(body: &str) -> Result<Vec<GasBlock>> {
        parse_fee_history(body).map_err(|e| match e {
            RpcFailure::Provider(m) => Error::Http(m),
            RpcFailure::Unreadable(e) => e,
        })
    }

    #[test]
    fn parses_fee_history_and_drops_the_next_blocks_base_fee() {
        let blocks = parse(SAMPLE).unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks.iter().map(|b| b.number).collect::<Vec<_>>(), vec![20_000_000, 20_000_001, 20_000_002]);
        assert_eq!(blocks[0].base_fee_wei, 30_000_000_000);
        assert_eq!(blocks[0].tip_p50_wei, 1_000_000_000);
        assert_eq!(blocks[2].base_fee_wei, 2_000_000_000);
        assert_eq!(blocks[2].gas_used_ratio, 0.25);
        assert_eq!(blocks[2].tip_p50_wei, 500_000_000);
    }

    #[test]
    fn hex_values_beyond_u64_are_kept_exactly() {
        let blocks = parse(SAMPLE).unwrap();
        assert!(blocks[1].base_fee_wei > u128::from(u64::MAX));
        assert_eq!(blocks[1].base_fee_wei, 0x3b9a_ca00_0000_0000_0000);
        assert_eq!(blocks[1].tip_p50_wei, 0);
    }

    #[test]
    fn bad_hex_gives_a_friendly_error() {
        let message = hex_to_u128("0xzz").unwrap_err().to_string();
        assert!(message.contains("0xzz") && message.contains("hex"), "{message}");
        assert!(hex_to_u128("0x").is_err());
        let too_big = format!("0x{}", "f".repeat(33));
        assert!(hex_to_u128(&too_big).is_err());
        assert!(hex_to_u64("0x10000000000000000").unwrap_err().to_string().contains("64 bits"));
    }

    #[test]
    fn mismatched_arrays_and_garbage_are_parse_errors() {
        let short = r#"{"result":{"oldestBlock":"0x1","baseFeePerGas":["0x1"],"gasUsedRatio":[0.1],"reward":[["0x1"]]}}"#;
        assert!(matches!(parse(short), Err(Error::Parse(_))));
        assert!(matches!(parse("<html>"), Err(Error::Parse(_))));
        assert!(matches!(parse(r#"{"jsonrpc":"2.0","id":1}"#), Err(Error::Parse(_))));
    }

    #[test]
    fn provider_errors_keep_their_message() {
        let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"block range too large"}}"#;
        assert!(matches!(parse_fee_history(body), Err(RpcFailure::Provider(m)) if m.contains("too large")));
    }

    #[test]
    fn request_asks_for_the_median_tip_in_hex() {
        let request = fee_history_request(Some(255), 16);
        assert_eq!(request["params"], json!(["0x10", "0xff", [50]]));
        assert_eq!(fee_history_request(None, 1)["params"][1], "latest");
    }

    /// A provider that only accepts up to `cap` blocks and says so like real ones do.
    fn capped_provider(cap: u64, asked: &RefCell<Vec<u64>>) -> impl Fn(&Value) -> Result<String> + '_ {
        move |body| {
            let count = u64::from_str_radix(body["params"][0].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
            asked.borrow_mut().push(count);
            if count > cap {
                return Ok(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"query exceeds max block range 128"}}"#.into());
            }
            Ok(SAMPLE.to_string())
        }
    }

    #[test]
    fn a_range_error_halves_the_count_until_the_provider_accepts_and_the_cap_is_remembered() {
        let asked = RefCell::new(Vec::new());
        let cap = Cell::new(MAX_BLOCKS_PER_CALL);
        let blocks = fee_history_with(&capped_provider(100, &asked), &cap, None, 1024).unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(*asked.borrow(), vec![1024, 512, 256, 128, 64]);
        assert_eq!(cap.get(), 64);

        asked.borrow_mut().clear();
        fee_history_with(&capped_provider(100, &asked), &cap, None, 1024).unwrap();
        assert_eq!(*asked.borrow(), vec![64]);
    }

    #[test]
    fn halving_stops_at_one_and_other_errors_are_not_retried() {
        let asked = RefCell::new(Vec::new());
        let err = fee_history_with(&capped_provider(0, &asked), &Cell::new(8), None, 8).unwrap_err();
        assert_eq!(*asked.borrow(), vec![8, 4, 2, 1]);
        assert!(err.to_string().contains("max block range"), "{err}");

        let calls = RefCell::new(0);
        let denied = |_: &Value| {
            *calls.borrow_mut() += 1;
            Ok(r#"{"error":{"code":-32001,"message":"invalid api key"}}"#.to_string())
        };
        assert!(fee_history_with(&denied, &Cell::new(8), None, 8).is_err());
        assert_eq!(*calls.borrow(), 1);
    }

    #[test]
    fn urls_are_masked_to_scheme_and_host() {
        assert_eq!(mask_url("https://mainnet.infura.io/v3/0123456789abcdef"), "https://mainnet.infura.io/***");
        assert_eq!(mask_url("https://eth.example.com/?apikey=SECRET"), "https://eth.example.com/***");
        assert_eq!(mask_url("https://user:SECRET@node.example.com:8545/rpc"), "https://node.example.com:8545/***");
        assert_eq!(mask_url("https://ethereum-rpc.publicnode.com"), "https://ethereum-rpc.publicnode.com");
        assert_eq!(mask_url("SECRET-without-scheme"), "<malformed URL>");
    }

    #[test]
    fn network_errors_never_contain_the_api_key() {
        let rpc = EvmRpc::new("http://127.0.0.1:1/v3/SECRETKEY123?token=SECRETKEY123");
        let message = rpc.fee_history(None, 1).unwrap_err().to_string();
        assert!(!message.contains("SECRETKEY123"), "{message}");
        assert!(message.contains("127.0.0.1"), "{message}");
        let rpc = EvmRpc::new("not a url SECRETKEY123");
        let message = rpc.fee_history(None, 1).unwrap_err().to_string();
        assert!(!message.contains("SECRETKEY123"), "{message}");
    }

    #[test]
    fn from_env_names_the_variable_and_suggests_an_endpoint() {
        // The only test that touches this variable, so it cannot race with another test.
        unsafe { std::env::remove_var(URL_VARIABLE) };
        let message = EvmRpc::from_env().err().unwrap().to_string();
        assert!(message.contains("EVM_RPC_URL") && message.contains("https://ethereum-rpc.publicnode.com"), "{message}");
        unsafe { std::env::set_var(URL_VARIABLE, "ftp://SECRET") };
        let message = EvmRpc::from_env().err().unwrap().to_string();
        assert!(!message.contains("SECRET"), "{message}");
        unsafe { std::env::set_var(URL_VARIABLE, "https://ethereum-rpc.publicnode.com") };
        assert!(EvmRpc::from_env().is_ok());
        unsafe { std::env::remove_var(URL_VARIABLE) };
    }

    /// A chain of `latest + 1` blocks (0..=latest) whose base fee equals the block number.
    struct FakeChain {
        latest: Cell<u64>,
        cap: u64,
        calls: RefCell<Vec<(Option<u64>, u64)>>,
    }

    impl FakeChain {
        fn new(latest: u64, cap: u64) -> Self {
            FakeChain { latest: Cell::new(latest), cap, calls: RefCell::new(Vec::new()) }
        }
    }

    impl FeeHistorySource for FakeChain {
        fn fee_history(&self, newest: Option<u64>, count: u64) -> Result<Vec<GasBlock>> {
            self.calls.borrow_mut().push((newest, count));
            let newest = newest.unwrap_or(self.latest.get()).min(self.latest.get());
            let count = count.min(self.cap);
            let oldest = (newest + 1).saturating_sub(count);
            Ok((oldest..=newest)
                .map(|n| GasBlock { number: n, base_fee_wei: u128::from(n) * 1_000, gas_used_ratio: 0.5, tip_p50_wei: 7 })
                .collect())
        }

        fn page_blocks(&self) -> u64 {
            self.cap
        }
    }

    fn run(store: &mut Store, chain: &FakeChain, last: u64) -> usize {
        ensure_gas_from(store, chain, "ethereum", last, &mut |_| {}).unwrap()
    }

    #[test]
    fn pages_backwards_from_the_latest_block_without_gaps_or_duplicates() {
        let mut store = Store::open_in_memory().unwrap();
        let chain = FakeChain::new(10_000, 100);
        let mut progress = Vec::new();
        let new = ensure_gas_from(&mut store, &chain, "ethereum", 250, &mut |p| progress.push((p.done, p.total))).unwrap();

        assert_eq!(new, 250);
        let stored = store.gas_blocks("ethereum", 1000).unwrap();
        assert_eq!(stored.len(), 250);
        assert_eq!((stored[0].number, stored[249].number), (9_751, 10_000));
        assert!(stored.windows(2).all(|w| w[1].number == w[0].number + 1));
        assert_eq!(stored[0].base_fee_wei, 9_751_000);
        assert_eq!(progress.last(), Some(&(250, 250)));
        // 1 probe for the head, then pages of 100, 100 and 49 (the head block is already stored)
        assert_eq!(chain.calls.borrow().len(), 4);
    }

    #[test]
    fn re_ensuring_the_same_head_stores_nothing_and_fetches_nothing_but_the_probe() {
        let mut store = Store::open_in_memory().unwrap();
        let chain = FakeChain::new(10_000, 100);
        run(&mut store, &chain, 250);
        chain.calls.borrow_mut().clear();

        assert_eq!(run(&mut store, &chain, 250), 0);
        assert_eq!(*chain.calls.borrow(), vec![(None, 1)]);
    }

    #[test]
    fn a_moved_head_fetches_only_the_new_blocks() {
        let mut store = Store::open_in_memory().unwrap();
        let chain = FakeChain::new(10_000, 100);
        run(&mut store, &chain, 250);
        chain.latest.set(10_005);
        chain.calls.borrow_mut().clear();

        assert_eq!(run(&mut store, &chain, 250), 5);
        assert_eq!(*chain.calls.borrow(), vec![(None, 1), (Some(10_004), 4)]);
        assert_eq!(store.gas_blocks("ethereum", 3).unwrap().iter().map(|b| b.number).collect::<Vec<_>>(), vec![10_003, 10_004, 10_005]);
    }

    #[test]
    fn a_hole_in_the_cache_is_refilled_alone() {
        let mut store = Store::open_in_memory().unwrap();
        let chain = FakeChain::new(1_000, 1000);
        run(&mut store, &chain, 100);
        store.conn.execute("DELETE FROM gas_blocks WHERE number BETWEEN 950 AND 960", []).unwrap();
        chain.calls.borrow_mut().clear();

        assert_eq!(run(&mut store, &chain, 100), 11);
        assert_eq!(*chain.calls.borrow(), vec![(None, 1), (Some(960), 11)]);
    }

    #[test]
    fn a_young_chain_and_zero_blocks_are_handled() {
        let mut store = Store::open_in_memory().unwrap();
        let chain = FakeChain::new(4, 100);
        assert_eq!(run(&mut store, &chain, 50), 5);
        assert_eq!(store.gas_blocks("ethereum", 50).unwrap().len(), 5);
        chain.calls.borrow_mut().clear();
        assert_eq!(run(&mut store, &chain, 0), 0);
        assert!(chain.calls.borrow().is_empty());
    }

    #[test]
    fn chains_are_stored_separately_and_u128_fees_round_trip() {
        let mut store = Store::open_in_memory().unwrap();
        let huge = GasBlock { number: 5, base_fee_wei: u128::MAX, gas_used_ratio: 0.123, tip_p50_wei: u128::from(u64::MAX) + 1 };
        store.save_gas_blocks("ethereum", std::slice::from_ref(&huge)).unwrap();
        assert_eq!(store.gas_blocks("ethereum", 10).unwrap(), vec![huge]);
        assert!(store.gas_blocks("base", 10).unwrap().is_empty());
    }

    #[test]
    fn missing_block_ranges_finds_the_holes() {
        assert_eq!(missing_block_ranges(10, 20, &[]), vec![(10, 20)]);
        assert_eq!(missing_block_ranges(10, 20, &[10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20]), vec![]);
        assert_eq!(missing_block_ranges(10, 20, &[12, 13, 18]), vec![(10, 11), (14, 17), (19, 20)]);
    }

    #[test]
    #[ignore = "hits a live public Ethereum RPC"]
    fn live_fee_history_from_publicnode() {
        let rpc = EvmRpc::new("https://ethereum-rpc.publicnode.com");
        let blocks = rpc.fee_history(None, 20).unwrap();
        println!("{} blocks, first {:?}, last {:?}", blocks.len(), blocks.first(), blocks.last());
        assert!(!blocks.is_empty() && blocks.len() <= 20);
        assert!(blocks.windows(2).all(|w| w[1].number == w[0].number + 1));
        assert!(blocks.iter().all(|b| b.base_fee_wei > 0 && (0.0..=1.0).contains(&b.gas_used_ratio)));

        let mut store = Store::open_in_memory().unwrap();
        let new = ensure_gas(&mut store, &rpc, "ethereum", 300, &mut |_| {}).unwrap();
        println!("ensure_gas stored {new}, cap now {}", rpc.block_cap.get());
        assert!(new >= 300);
        let stored = store.gas_blocks("ethereum", 300).unwrap();
        assert_eq!(stored.len(), 300);
        assert!(stored.windows(2).all(|w| w[1].number == w[0].number + 1));
    }
}
