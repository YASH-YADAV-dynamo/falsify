use super::*;

const GWEI: u128 = 1_000_000_000;

fn chain(start_fee: u128, ratios: &[f64]) -> Vec<GasBlock> {
    let mut fee = start_fee;
    ratios
        .iter()
        .enumerate()
        .map(|(i, &r)| {
            let b = GasBlock { number: i as u64, base_fee_wei: fee, gas_used_ratio: r, tip_p50_wei: GWEI / 10 };
            fee = next_base_fee(fee, r);
            b
        })
        .collect()
}

/// Fullness alternating between quiet (0.4) and busy (0.9) stretches of 50 blocks.
fn bursty(n: usize) -> Vec<f64> {
    (0..n).map(|i| if (i / 50) % 4 == 3 { 0.9 } else { 0.4 + 0.05 * ((i % 7) as f64 / 7.0) }).collect()
}

#[test]
fn exact_rule_uses_the_block_gas_limit() {
    assert_eq!(next_base_fee_exact(1_000_000_000, 30_000_000, 30_000_000), 1_125_000_000);
    assert_eq!(next_base_fee_exact(1_000_000_000, 0, 30_000_000), 875_000_000);
    assert_eq!(next_base_fee_exact(1_000_000_000, 15_000_000, 30_000_000), 1_000_000_000);
    // 60M limit, 45M used: half-way above target, +1/16.
    assert_eq!(next_base_fee_exact(1_600_000_000, 45_000_000, 60_000_000), 1_700_000_000);
    assert_eq!(next_base_fee_exact(7, 15_000_001, 30_000_000), 8);
    assert_eq!(next_base_fee_exact(1000, 1, 0), 1000);
}

#[test]
fn protocol_bounds_are_repeated_empty_and_full_blocks() {
    let history = chain(8 * GWEI, &[0.5, 0.5, 1.0]);
    let (next, low, high) = protocol_bounds(&history, 1).unwrap();
    assert_eq!((low, high), (next, next));
    let (next, low, high) = protocol_bounds(&history, 3).unwrap();
    assert_eq!(next, 9 * GWEI);
    assert_eq!(low, next_base_fee(next_base_fee(next, 0.0), 0.0));
    assert_eq!(high, next_base_fee(next_base_fee(next, 1.0), 1.0));
    assert!(protocol_bounds(&[], 3).is_err() && protocol_bounds(&history, 0).is_err());
}

#[test]
fn every_variant_stays_inside_the_protocol_bounds() {
    let history = chain(10 * GWEI, &bursty(4000));
    let cfg = GasConfig { horizon_blocks: 10, gas_units: 150_000, eth_usd: 3000.0, notional_usd: 10_000.0, sims: 100, seed: 1 };
    for variant in GasVariant::ALL {
        let e = evaluate_detailed(&history, &cfg, variant).unwrap();
        assert_eq!(e.outside_bounds, 0, "{variant:?}");
        assert!(e.burst_n > 0 && e.burst_n < e.report.n);
        assert!(e.persistence_error_pct.is_finite());
    }
    let persistence = evaluate_detailed(&history, &cfg, GasVariant::Persistence).unwrap();
    assert!((persistence.report.p50_error_pct - persistence.persistence_error_pct).abs() < 1e-9);
    let f = forecast_variant(&history, 1, GasVariant::Quantile, 10, 1).unwrap();
    assert!(f.p50_gwei == f.p99_gwei);
}

#[test]
fn quote_rule_is_zero_one_block_ahead_and_capped() {
    let calm = chain(10 * GWEI, &vec![0.5; 300]);
    let one = quote_rule(&calm, 1, 150_000, 3000.0, 1_000.0, &QuoteRule::default()).unwrap();
    assert_eq!((one.raw_bps, one.addon_bps, one.cap_bps), (0.0, 0.0, 0.0));

    let hot = chain(10 * GWEI, &vec![0.95; 60]);
    let at = |q: f64| quote_rule(&hot, 10, 150_000, 3000.0, 1_000.0, &QuoteRule { quantile: q, min_bps: 0.0 }).unwrap();
    let (p50, p75, p90) = (at(0.5), at(0.75), at(0.9));
    assert!(p50.raw_bps <= p75.raw_bps && p75.raw_bps <= p90.raw_bps);
    assert!(p90.raw_bps <= p90.cap_bps + 1e-12 && p90.cap_bps > 0.0);
    assert_eq!(p75.range_bps, (p50.raw_bps, p90.raw_bps));

    let banded = quote_rule(&hot, 10, 150_000, 3000.0, 1_000.0, &QuoteRule { quantile: 0.75, min_bps: 1e9 }).unwrap();
    assert_eq!(banded.addon_bps, 0.0);
    assert!(quote_rule(&hot, 10, 150_000, 3000.0, 0.0, &QuoteRule::default()).is_err());
}

#[test]
fn hold_raises_at_once_and_lowers_only_after_expiry() {
    let quote = |bps: f64| RuleQuote { c0_bps: 0.0, raw_bps: bps, range_bps: (0.0, 0.0), cap_bps: 9.0, dead_band_bps: 0.0, addon_bps: bps };
    let first = hold(None, 100, &quote(2.0), 5);
    assert_eq!(first, AddonHold { bps: 2.0, until_block: 105 });
    assert_eq!(hold(Some(first), 102, &quote(0.5), 5), first);
    assert_eq!(hold(Some(first), 102, &quote(3.0), 5).bps, 3.0);
    assert_eq!(hold(Some(first), 105, &quote(0.5), 5).bps, 0.5);
}
