//! Live check against real Ethereum headers (research brief 3.7 test 1): the predicted next base
//! fee must equal the next header's `baseFeePerGas` exactly. Needs the network, so it is ignored
//! by default. Run: cargo test -p falsify-predict --test gas_live -- --ignored --nocapture
//! Endpoint: EVM_RPC_URL, default https://ethereum-rpc.publicnode.com

use falsify_predict::gas::{next_base_fee, next_base_fee_exact};
use serde_json::{Value, json};

const BLOCKS: u64 = 200;

fn rpc(client: &reqwest::blocking::Client, url: &str, method: &str, params: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let reply: Value = client.post(url).json(&body).send().and_then(|r| r.json()).unwrap_or_else(|e| panic!("{method}: {e}"));
    reply.get("result").cloned().unwrap_or_else(|| panic!("{method}: no result in {reply}"))
}

fn hex(v: &Value, field: &str) -> u128 {
    let text = v[field].as_str().unwrap_or_else(|| panic!("missing {field}"));
    u128::from_str_radix(text.trim_start_matches("0x"), 16).unwrap_or_else(|e| panic!("{field}: {e}"))
}

#[test]
#[ignore = "needs network access to an Ethereum RPC"]
fn next_base_fee_matches_real_headers_exactly() {
    let url = std::env::var("EVM_RPC_URL").unwrap_or_else(|_| "https://ethereum-rpc.publicnode.com".into());
    let client = reqwest::blocking::Client::builder().user_agent("falsify-test").build().unwrap();
    let latest = hex(&json!({ "n": rpc(&client, &url, "eth_blockNumber", json!([])) }), "n") as u64;
    let headers: Vec<Value> = (latest - BLOCKS..=latest)
        .map(|n| rpc(&client, &url, "eth_getBlockByNumber", json!([format!("0x{n:x}"), false])))
        .collect();

    let (mut exact, mut ratio_off, mut worst_rel, mut limits) = (0, 0, 0f64, std::collections::BTreeSet::new());
    for pair in headers.windows(2) {
        let (b, next) = (hex(&pair[0], "baseFeePerGas"), hex(&pair[1], "baseFeePerGas"));
        let (used, limit) = (hex(&pair[0], "gasUsed") as u64, hex(&pair[0], "gasLimit") as u64);
        limits.insert(limit);
        let predicted = next_base_fee_exact(b, used, limit);
        assert_eq!(predicted, next, "block {}: predicted {predicted}, chain {next}", hex(&pair[0], "number"));
        exact += 1;
        let from_ratio = next_base_fee(b, used as f64 / limit as f64);
        ratio_off += usize::from(from_ratio != next);
        worst_rel = worst_rel.max((from_ratio as f64 - next as f64).abs() / next as f64);
    }
    eprintln!(
        "{exact} of {exact} next base fees exact (blocks {}..{latest}, gas limits seen {limits:?}); \
         the ratio-based rule was off in {ratio_off} blocks, worst by {worst_rel:.2e} relative",
        latest - BLOCKS
    );
}
