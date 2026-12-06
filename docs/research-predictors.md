# Research brief: mark price, liquidation and gas predictors

Audience: the engineer implementing `crates/predict` (mark.rs, liq.rs, gas.rs). Goal: honest, testable
reference models, not maximal accuracy. Every claim has a source in the reference list ([n]) or is marked
**unverified** (my reasoning or something I could not confirm from a primary source in this session).
Numbers marked **derived** are arithmetic from stated assumptions, not empirical results.

Cross-cutting rules that apply to all three predictors:

1. Always report a naive baseline next to the model (mark: "mark stays put"; liquidation: Brownian
   reflection with EWMA sigma; gas: "base fee stays at the deterministic next-block value").
2. Every fit is causal: parameters at time t use only data with close time <= t. Refit on a schedule
   (rolling or expanding window); never standardise with full-sample statistics.
3. Report point accuracy *and* interval calibration (coverage + width) *by volatility regime*.
   A model that is good on average and silent about its bad regimes is not honest.
4. Prefer log space: mark returns in bps of log price, gas in log base fee.

---------------------------------------------------------------------------------------------------

## 1. MARK PRICE forecast

### 1.1 What Bybit's mark price is (official docs [B1])

USDT perpetuals:

```
Mark   = Median(P1, P2, Last)
P1     = Index * (1 + FundingRate_last * TimeUntilFunding_hours / 8)
P2     = Index + MA_2.5min[(Bid1 + Ask1)/2 - Index]      # sampled every second over 2.5 minutes
Fallback: if index is abnormal or the MA lacks data, Mark = Last traded price.
```

- The 2.5-minute window is from the help-centre article [B1]. Bybit's "Derivatives Overview" page says
  a 5-minute window [B2]. **Conflict unresolved**: make the window a config parameter, default 2.5 min.
- The `/8` assumes 8 h funding. Bybit funding intervals vary per symbol and switch to hourly when the
  rate hits its cap [B4]; how P1 is scaled for 1 h/4 h intervals is **unverified**.
- Index = weighted spot price across several spot venues [B3].
- Mark (not last) triggers liquidation and drives unrealised PnL [B1, B5].
- Funding: `F = clamp(P + clamp(I - P, -0.05%, +0.05%), lower, upper)`, P = time-weighted average premium
  index, premium index = `[max(0, ImpactBid - Index) - max(0, Index - ImpactAsk)] / Index`, I = 0.01% per 8 h
  (0% for some pairs); P and I recomputed each minute as an N-hour TWAP [B4]. Funding limits may change
  without notice [B4].

Decomposition used throughout (log space, bps):

```
m_t = ln(Mark_t), x_t = ln(Index_t), b_t = 1e4 * (m_t - x_t)      # "mark basis" in bps
m_{t+h} - m_t = (x_{t+h} - x_t) + (b_{t+h} - b_t) / 1e4
```

- **Index part: treat as a martingale.** It is a spot composite; cross-venue common order flow explains
  about 80% of bitcoin returns [P3]; nothing in candles reliably predicts it (see 1.4).
- **Basis part: partially predictable.** (a) The MA term is a 2.5-minute moving average, so at h = 1 min
  roughly 60% of the next window is already in the past (**derived**; you only see it through 1m mark/index
  candles, not the per-second mid). (b) P1's funding term decays deterministically to 0 as funding time
  approaches. (c) The perp-spot gap mean-reverts because funding and arbitrage pull it back [P1].
  (d) The median switches between P1, P2 and Last, which creates kinks: in calm markets Mark often equals
  P2 (**unverified**, check empirically: compute share of bars where mark is closest to each candidate).
- Consequence: forecast skill must be reported **separately for the basis component** (where skill is
  plausible) and for the total mark move (dominated by the index martingale).

### 1.2 Literature that matters

- **Funding/basis theory**: He, Manela, Ross, von Wachter [P1] derive no-arbitrage perp prices with funding;
  crypto deviations are much larger than in FX, comove across coins, shrink over time; implied arbitrage
  has high Sharpe. Supports modelling the basis as mean-reverting, with level depending on funding.
- **Basis half-life**: one recent preprint reports hourly AR(1) ~0.72 (half-life ~2 h) for venue premia
  on Hyperliquid and warns that "serially uncorrelated basis" findings were artefacts of stale spot [P2].
  Single non-peer-reviewed source: estimate your own half-life per symbol, do not hard-code.
- **Price discovery**: BitMEX derivatives lead major spot exchanges at 1-minute resolution [P4]; so the
  perp last price vs index gap is the one candle-available signal with a published rationale for
  predicting index moves. Cross-venue arbitrage gaps are large and recurrent, larger across countries [P3].
- **Order-book features (not available from candles)**: microprice (mid adjusted by queue imbalance and
  spread, a better short-term predictor than mid or weighted mid [P5]); order-flow imbalance (OFI).
  Reported out-of-sample R^2 for OFI on BTC/USDT short horizons: ~0.1-1%, unstable across samples and
  sensitive to pipeline bugs [P6]. Jumps in bitcoin cluster and are predicted by order-flow imbalance and
  spread widening [P7]. **From candles you have none of these**: no queue sizes, no signed volume (Bybit
  mark/index klines have no volume field at all [B6]), no intrabar order. You do have OHLC ranges
  (useful for volatility) and last-vs-index gap.
- **Volatility**: HAR-RV [P8] is the standard realised-vol forecaster; in bitcoin, plain HAR with lagged RV
  is hard to beat one step ahead [P9]; jump/semivariance extensions help at some horizons only [P9, P10].

### 1.3 Reference models, in implementation order

**M0 - random walk (mandatory baseline).** `mark_hat_{t+h} = mark_t`. Every report shows it.

**M1 - structural: index martingale + AR(1) basis.** Cheapest model with a reason to work.

```
b_t = 1e4 * ln(Mark_t / Index_t)               # use bar closes with identical close timestamps
fit on rolling window W (e.g. 7 days of 1m bars, refit every 60 bars), OLS:
    b_{t+1} = c + phi * b_t + e_t
mu = c / (1 - phi);  half_life_bars = ln 2 / -ln(phi)  (only if 0 < phi < 1, else fall back to M0)
b_hat_{t+h} = mu + phi^h * (b_t - mu)
mark_hat_{t+h} = Index_t * exp(b_hat_{t+h} / 1e4)
```

Optional add-ons (each must earn its place with a Clark-West test vs M1, see 1.5):
- Funding term: regressor `f_t = FundingRate_last * TimeUntilFunding_h / 8 * 1e4` (bps) known exactly
  in advance for t+h; include `f_{t+h} - f_t` as a deterministic regressor.
- Lead-lag: `g_t = 1e4 * ln(Last_t / Index_t) - b_t` (last-vs-mark gap) as a predictor of index returns
  `x_{t+h} - x_t` (perps lead spot [P4]). Expect a small, regime-dependent coefficient.
- Kalman variant: if mark/index closes are noisy or slightly asynchronous, model
  `b_t = s_t + v_t` (observation noise R) with `s_{t+1} = mu + phi (s_t - mu) + w_t` (process noise Q);
  scalar Kalman filter, estimate (mu, phi, Q, R) by maximum likelihood on the training window. Use only if
  M1 residuals show MA(1) structure (negative lag-1 autocorrelation of diff residuals). Cost: O(1) per bar.

**M2 - ridge on returns (the existing model), constrained.** Target: `y = 1e4 * (m_{t+h} - m_t)`, never
the price level. Features (all known at t): `b_t`, `b_t - b_{t-1}`, `f_t`, `g_t`, index returns over
1/5/15 bars, Parkinson vol (below), minute-of-day sin/cos. Standardise features with the training
window's mean/sd only. Choose the ridge penalty by time-ordered CV inside the training window (purge h bars
between folds). Report M2 only as "skill over M1"; if Clark-West does not reject, display M1.

### 1.4 Forecast bands (the more valuable output)

The point forecast barely beats M0 for the index part; the band is what a market maker uses.

Variance model, in order:

1. **EWMA (RiskMetrics form)** on 1m log returns r (bps): `s2_t = lam * s2_{t-1} + (1 - lam) * r_t^2`.
   RiskMetrics' 0.94 is for daily data; for 1m bars pick by half-life: `lam = 2^(-1/HL)`, HL = 60-240 bars
   (**unverified** choice; tune by QLIKE on a validation window). Horizon: `sigma_h = sqrt(h * s2_t)`.
2. **Range-based input**: use candle high/low (they carry intrabar information close-to-close lacks).
   Parkinson: `s2_P = (ln(H/L))^2 / (4 ln 2)` per bar; feed `s2_P` instead of `r^2` into EWMA or HAR.
3. **Intraday seasonality**: crypto volatility has strong time-of-day patterns (funding times, US open)
   (**unverified** for Bybit specifically; measure it). Multiplier `s(tod) = median |r| at that
   minute-of-day over the past 14-30 days / overall median |r|`, causal.
4. **HAR-RV** [P8] at intraday scale: `RV^{(k)}_t` = sum of squared 1m returns over the last k bars;
   regress `ln RV^{(H)}_{t+H}` on `ln RV^{(60)}, ln RV^{(240)}, ln RV^{(1440)}` (1 h, 4 h, 1 d); log form keeps
   forecasts positive. Fit by OLS on a rolling window, refit daily. GARCH(1,1) is an acceptable alternative
   but HAR is simpler, linear and does at least as well in bitcoin studies [P9].

Interval construction (calibrated, distribution-free):

```
standardised error   z_s = e_s / sigma_h(s)        where e_s = realised - forecast (bps), known at s+h
score                S_s = |z_s|
q_t(alpha_t) = empirical (1 - alpha_t) quantile of {S_s : s+h <= t, s in last N=2000 forecasts}
band_t = point_t +/- q_t(alpha_t) * sigma_h(t)
ACI update (Gibbs & Candes [P11]), applied when outcome of forecast made at t-h arrives:
    err = 1 if realised outside band else 0
    alpha_{t+1} = alpha_t + gamma * (alpha - err),   gamma ~ 0.005 (paper's choice), clip alpha_t to [0.001, 0.5]
```

- This is studentised split conformal [P12] plus ACI; conformal PID control [P13] generalises ACI with
  integral/derivative terms if ACI reacts too slowly. For asymmetric bands use conformalised quantile
  regression (CQR [P14]): fit quantile regressions for the alpha/2 and 1-alpha/2 quantiles (pinball loss),
  then conformalise the residual.
- With h > 1 the label for forecast t arrives at t+h: queue forecasts and update ACI only when their outcome
  is known. Never use an error whose outcome is in the future.
- Time-series dependence breaks exchangeability, so the guarantee is ACI's long-run average coverage,
  not per-bar coverage [P11, P15]. Show conditional coverage by regime anyway.

### 1.5 Evaluation

- **Loss in bps with heavy tails**: RMSE is dominated by a few jump minutes; report RMSE, MAE, median AE and
  the 99th percentile AE; report losses by regime (terciles of ex-ante sigma, not of realised moves,
  which would leak). Also report normalised error `e / sigma_h` (should look ~ unit scale).
- **Diebold-Mariano** [P16] on loss differential `d_t = L(e_M0) - L(e_M1)`: HAC (Newey-West) variance with
  lag >= h-1 because overlapping h-step forecasts are MA(h-1); apply the Harvey-Leybourne-Newbold
  small-sample correction [P17]. Use DM for non-nested comparisons.
- **Clark-West** [P18] for nested comparisons (M0 nested in M1 nested in M2): adjusted
  `f_t = e_small^2 - (e_large^2 - (yhat_small - yhat_large)^2)`; one-sided t-test with HAC. Plain DM is
  undersized for nested models (small-model MSE wins in finite samples even when the large model is right).
- **Giacomini-White** [P19] tests conditional predictive ability under rolling-window estimation; useful to
  ask "is M1 better *in high-volatility regimes*" (condition on the regime indicator).
- **Intervals**: empirical coverage vs nominal, mean width, interval (Winkler) score [P20]
  `W = (U - L) + (2/alpha)(L - y)1{y<L} + (2/alpha)(y - U)1{y>U}`; Kupiec/Christoffersen tests on the hit
  sequence (**unverified** reference not re-fetched; standard VaR backtests).
- Out-of-sample R^2 vs M0: `R2_os = 1 - sum e_M^2 / sum e_M0^2`.

### 1.6 Honest expectations

Random-walk RMSE is roughly sigma * sqrt(h). Per-minute sigma from annualised vol V:
`sigma_1m = V / sqrt(525600) * 1e4` bps (**derived**, 24/7 market):

| annual vol | 1m | 5m | 15m |
|---|---|---|---|
| 40% (calm BTC) | 5.5 bps | 12 bps | 21 bps |
| 60% (ETH-like) | 8.3 bps | 18.5 bps | 32 bps |
| 100% (alts / stress) | 14 bps | 31 bps | 53 bps |

- From candles, expect OOS R^2 on total mark returns of ~0-1% (OFI, which you do not have, gets ~0.1-1%
  [P6]); RMSE improvement ~ 1 - sqrt(1 - R^2) < 0.5% (**derived**). "Within a few bps" at 1m is achievable
  only in calm regimes and only because sigma_1m is itself a few bps, not because of model skill.
- Skill concentrates in the basis component: report `R2_os` on `b_{t+h}` alone; there M1 should beat
  "basis stays put" clearly when the half-life is shorter than h (**unverified**, test per symbol).
- Breaks: volatility spikes (sigma x3-10), basis blow-outs, funding caps/interval switch to hourly [B4],
  index source outages (mark falls back to last [B1]), listing days, exchange incidents. Bands
  under-cover for the first bars of a spike until EWMA/ACI catch up; show the user a "regime: stressed,
  bands unreliable" flag when realised |z| > 4 in the last N bars or sigma_t > 3x its 30-day median.

### 1.7 Tests with known answers (synthetic)

1. Simulate index as GBM with GARCH(1,1) or two-regime vol at 1s resolution; basis as OU with known
   (mu, kappa, sd); mark from the exact median formula with a synthetic funding term; aggregate to 1m OHLC.
   Oracle forecast = `Index_t * exp((mu + phi^h (b_t - mu))/1e4)`. Check M1 recovers phi within CI, its
   RMSE ~ oracle RMSE, and M2 does not beat the oracle.
2. Pure random walk input: M1/M2 must not show DM/CW significance more than ~alpha of the time across
   100 seeds (size test).
3. Look-ahead canary: add a feature equal to the future return; the pipeline must flag `R2_os > 0.2` as
   "impossible - check for leakage". Shift-by-one test: shifting all features one bar into the future must
   *improve* results; if results are unchanged, the alignment is already leaking.
4. Coverage: with known Gaussian errors, 90% bands must cover 89-91% over 1e5 draws; with Student-t(3)
   errors, Gaussian bands must under-cover in the tails while conformal bands stay at nominal.
5. ACI: inject a vol step change x3; coverage over the next 500 bars must recover to nominal; plain split
   conformal must not.

### 1.8 Beginner mistakes worth a CLI "lesson"

- R^2 on price levels (~0.9999 for any model). Always score returns or bps errors vs random walk.
- Kline timestamps are *start* times [B6]; the newest kline is unclosed. Drop it and align on close time.
- Joining mark/index/last on bars where one series has a gap; forward-filling hides missing data.
- Full-sample standardisation, CV with shuffled folds, or overlapping h-step forecasts tested as if
  independent (t-stats inflated by up to ~sqrt(h)).
- Using DM for nested models (use Clark-West).
- Reporting unconditional 90% coverage while stressed regimes cover 60%.
- Treating mark as last: liquidations use mark, which can differ from last by the basis.

---------------------------------------------------------------------------------------------------

## 2. LIQUIDATION price and trigger probability

### 2.1 Venue mechanics (Bybit, official)

- Trigger: liquidation is triggered when **mark** reaches the liquidation price [B1, B5].
- Since 2 Sept 2025 (rolled out gradually) maintenance margin uses mark price, initial margin in isolated
  mode still uses entry price [B7].
- Isolated margin, USDT linear, long (from [B7], checked against Bybit's worked example: 1 BTC at 40,000,
  50x, MMR 0.5%, taker 0.055%, extra margin 3,000 -> 36,380.25 [B5]):

```
LP_long = [E*Q - E*Q/Lev - X/(1 - fee_taker) - MMD] / [Q * (1 - MMR)]
E entry price, Q size, Lev leverage, X extra margin added, MMD maintenance-margin deduction (tier), MMR tier rate
```

- Short: by symmetry `[E*Q + E*Q/Lev + X/(1 + fee) + MMD] / [Q*(1 + MMR)]` - **unverified**, the article
  states a short-side formula exists [B7] but I could not extract it; copy it from the page and unit-test
  against a Bybit example. Simple textbook approximation (no fees, no tiers):
  `LP_long ~ E(1 - 1/Lev)/(1 - MMR)`, `LP_short ~ E(1 + 1/Lev)/(1 + MMR)`.
- Risk-limit tiers: MMR (and MMD) rise with position value [B8]; with MM on mark, position value moves with
  mark so the tier can change near liquidation (**unverified** effect size).
- Cross / portfolio margin: liquidation depends on the whole account; a per-position LP is not defined.
  The CLI should refuse or label it "isolated-equivalent approximation".
- After liquidation: insurance fund absorbs losses beyond bankruptcy price; if insufficient, ADL closes
  profitable opposite positions by ranking [B9, B10]. ADL is a separate risk (a winning position can be
  closed), not covered by a touch probability.

### 2.2 Touch probability: theory

Let `d = |ln(LP / Mark_t)|` (log distance, > 0), sigma = per-bar log-vol, h bars, mu = per-bar drift
**towards** the barrier.

```
Brownian, mu = 0 (reflection principle):     P = 2 * Phi(-d / (sigma*sqrt(h)))
Brownian with drift mu (towards barrier):     P = Phi((-d + mu h)/(sigma sqrt h)) + exp(2 mu d / sigma^2) * Phi((-d - mu h)/(sigma sqrt h))
Discrete monitoring every Delta bars (BGK [P21]): replace d by d + beta*sigma*sqrt(Delta), beta = -zeta(1/2)/sqrt(2 pi) ~ 0.5826
```

When each version over/understates (vs the truth the user cares about: a continuously monitored mark):

- Bybit's mark updates continuously (exact cadence **unverified**, ~1 s), so the *continuous* formula is the
  right target. Discrete monitoring (e.g. only checking 1m closes) misses crossings between checks, so
  the close-only touch rate is *lower*; BGK predicts that lower rate by shifting the barrier away. Use BGK
  only to predict what a close-only backtest will observe, or if the code itself monitors discretely.
- Evaluate touches on **mark-price kline high/low** [B6], not closes, or you undercount touches and wrongly
  conclude the model overstates risk.
- Constant sigma is the biggest error source: volatility clusters, so unconditional sigma understates in
  stressed regimes and overstates in calm ones. Use conditional sigma (EWMA/HAR, section 1.4).
- Fat tails / jumps: for barriers several sigma away, Gaussian reflection understates; for barriers inside
  ~1 sigma it can overstate (same variance, more mass in the centre) (**derived** from kurtosis argument;
  check with simulation test 3 below). Under jumps the path can gap through the barrier (overshoot),
  which matters for bankruptcy/insurance losses, not for the touch indicator. Bitcoin jumps are frequent
  and cluster [P7].
- Jump-diffusion: Merton [P22] (normal jumps; no closed-form first passage, use Monte Carlo); Kou [P23]
  double-exponential jumps admit analytic first-passage Laplace transforms [P24] (needs numerical inversion,
  e.g. Gaver-Stehfest; not worth it here).
- Drift: a 1m-candle point forecast drift is mostly noise (section 1.6). Use mu = 0 unless the mark model
  passes Clark-West; then include the *basis* drift only.
- The existing code feeds the point forecast's distance into `2*Phi(-d/sigma)` with sigma from horizon-end
  band quantiles. That mixes a terminal-distribution sigma with a path formula; it is fine if sigma is the
  per-horizon diffusion scale, but replace the "max of p90/p99-implied sigma" heuristic with an explicit
  model (below) so calibration can be tested.

### 2.3 Recommended methods, in order

**L0 - reflection with conditional sigma (baseline).** `P = 2 Phi(-d / (sigma_t * s(tod) * sqrt(h)))`,
sigma_t from EWMA of Parkinson variance. Closed form, O(1).

**L1 - filtered historical simulation of paths (recommended main method).** Barone-Adesi style FHS [P25]
with block resampling to keep intrabar extremes and short-range clustering:

```
history (causal, last N = 30 days of 1m mark candles):
    sigma_{s-1}  = EWMA sigma known before bar s
    z_c = ln(C_s/C_{s-1}) / sigma_{s-1}
    z_hi = ln(H_s/C_{s-1}) / sigma_{s-1},  z_lo = ln(L_s/C_{s-1}) / sigma_{s-1}
    store triplets (z_c, z_hi, z_lo) per bar
simulate M = 10_000 paths of h bars:
    draw a random start index, take h consecutive triplets (block bootstrap)
    path level after k bars: y_k = sum_{j<k} sigma_t * z_c_j ;  bar max = y_k + sigma_t * z_hi_k, min likewise
    touched if any bar min <= -d (long) or max >= +d (short)
P = touched / M ;  standard error sqrt(P(1-P)/M) - display it
```

- Captures fat tails, jumps, intrabar excursions and short-range clustering without a parametric model.
  Scaling by *current* sigma_t gives regime sensitivity. Cost: M*h operations; for h <= 240 and 10k paths
  this is ~2.4M ops per position, cacheable per (symbol, h) since only d differs: simulate once, store
  the distribution of path minima/maxima, then P(d) = empirical survival function evaluated at d for
  every position (one sort, O(log M) per position). Use common random numbers for stable ladders.
- Limits: cannot produce events larger than history scaled by sigma_t; keep N >= 30 days and show a
  "tail beyond sample" warning when d > max simulated excursion (report P < 1/M, not 0).

**L2 - Student-t calibrated reflection (cheap analytic cross-check).** Fit nu on standardised 1m returns
(MLE, typically small, **unverified** value); compute P by Monte Carlo once per nu over a grid of
normalised distances `d / (sigma sqrt h)` and store a lookup table; interpolate. Useful as a smooth
fallback when history is short.

### 2.4 Leverage / cascade signals (conditions, not events)

- Funding extremes, rapid OI build-ups and basis blow-outs mark *fragile conditions*; recent work on seven
  BTC perp liquidation cascades finds early-warning signals are event-heterogeneous [P26], and a cascade
  study concludes "leverage is the fuel, not the fire alarm": no scalar pre-cascade measure graded
  severity [P27]. OI is systematically misquoted by some large venues [P28]. Liquidation-level data feeds
  have been reduced (Binance per-event dumps discontinued) [P26].
- Use: a regime flag ("funding > 3x 30-day median, OI +X% in 24 h: tail risk elevated, touch
  probabilities may be understated") that widens sigma (e.g. use the 99th pct of recent sigma), never a
  per-position cascade prediction. Oct 2025 is the canonical stress test: tens of billions liquidated
  across venues (industry estimates, **unverified** exact figure).

### 2.5 Evaluation and expectations

- Event study on history: for each time t and a grid of synthetic barriers at normalised distances
  k = 0.5, 1, 1.5, 2, 3, 4 (in sigma*sqrt(h)) on both sides, record predicted P and realised touch
  (mark high/low over the next h bars). Score with Brier score, log score, and a reliability diagram
  (10 bins, show counts). Compare L1 vs L0 with a DM test on Brier differences (HAC, overlapping windows).
- Honest expectations (**unverified**, to be measured): L0 well-calibrated near 1-2 sigma in calm
  regimes, under-predicting far-barrier touches (3-4 sigma) and in vol spikes; L1 should fix most of the
  far-barrier bias but lags at the start of new regimes.
- Display: P with its Monte Carlo SE, the sigma regime, distance in sigma units, "tail beyond history"
  flags, and that touch != loss (partial liquidation tiers, the user may add margin, ADL is separate).

### 2.6 Tests with known answers

1. Simulate Brownian paths with 60 substeps per bar, build OHLC: L0 continuous formula must match the
   high/low touch rate within MC error; close-only touch rate must match BGK-corrected formula.
2. Drift formula vs simulation with known mu.
3. Merton jump-diffusion (e.g. lambda = 2 jumps/day, jump sd 1%) at matched total variance: L0 must
   under-predict far-barrier touches; L1 trained on the same process must be within 2 SE.
4. GARCH paths: L0 with unconditional sigma miscalibrated by vol tercile; with EWMA sigma less so.
5. Liquidation formula: reproduce Bybit's worked example to the cent (36,380.25) [B5]; monotonicity
   (more leverage -> LP closer to entry; more extra margin -> further); LP_long < E < LP_short.

### 2.7 Beginner mistakes (lessons)

- Using last price instead of mark; using entry-price MM after Sept 2025 [B7].
- Ignoring fees and risk-limit tiers (LP shifts by tens of bps at high leverage) (**derived** from the
  formula: at 50x, 0.055% fee is ~3% of the 2% margin).
- `P(end beyond barrier)` instead of `P(touch)`: understates by up to 2x for driftless diffusion.
- Validating on 1m closes (misses intrabar touches).
- Reading a probability as a prediction of one event; calibration is a property of many forecasts.
- Treating a cascade indicator as timing information.

---------------------------------------------------------------------------------------------------

## 3. GAS forecast for on-chain quoting

### 3.1 Mechanism (EIP-1559 [E1])

```
target_n = gasLimit_n // 2                      (ELASTICITY_MULTIPLIER = 2)
u_n = gasUsed_n / target_n                       in [0, 2]
if gasUsed > target: b_{n+1} = b_n + max(b_n*(gasUsed-target)//target//8, 1)
if gasUsed < target: b_{n+1} = b_n - b_n*(target-gasUsed)//target//8
(integer division; increase floored at 1 wei; BASE_FEE_MAX_CHANGE_DENOMINATOR = 8)
k blocks ahead: ln b_{n+k} = ln b_{n+1} + sum_{i=1..k-1} ln(1 + (u_{n+i} - 1)/8)
hard bounds: b_{n+1} * 0.875^(k-1) <= b_{n+k} <= b_{n+1} * 1.125^(k-1)
```

- Next-block base fee is **exactly** known from the current header; k > 1 needs a distribution of future
  fullness. 1.125^6 ~ 2.03 (**derived**), which is why wallets' "maxFee = 2 x baseFee + tip" survives ~6
  full blocks.
- Gas limit is not constant: validators raised it 36M -> 45M (July 2025) -> 60M (Nov 2025) [E7]. Always use
  each block's own `gasLimit` (eth_feeHistory's `gasUsedRatio` is gasUsed/gasLimit, so `u = 2 * ratio`).
- Horizon is in blocks; wall-clock maps via 12 s slots with occasional missed slots (a missed slot means
  no block, so no base-fee step) (**unverified** frequency; measure from timestamps).
- User pays `min(maxFee, base + maxPriorityFee)` per gas; base fee is burned, tip goes to the proposer
  [P31, E1].

### 3.2 Literature

- Roughgarden [P29]: EIP-1559 is incentive-compatible for users except during rapidly increasing demand,
  exactly the regime that matters for "gas is rising" quotes.
- Leonardos et al. [P30]: base-fee dynamics converge for small step sizes but can be unstable or formally
  chaotic for larger step-size/demand parameters; do not expect a smooth, stationary series.
- Reijsbergen et al. [P32]: one month post-launch, block sizes oscillate sharply short-term and the base
  fee adapts slowly to demand surges (NFT drops); i.e. in bursts u ~ 2 for many blocks.
- Liu et al. [P31] (CCS 2022): EIP-1559 made fees easier to estimate and cut waiting times, did not lower
  fee levels; waiting times are significantly higher when ETH price volatility is high, which links the
  gas predictor to the mark-volatility predictor.
- Stochastic properties: conditions for stationarity of base fees studied in [P33] (abstract only read).
- Forecasting papers: Butler & Crane compare hybrid/CNN/attention LSTMs for 5-minute block minimum gas
  price, abstract reports no numeric errors and no naive baseline [P34]; Molina & Roccatagliata forecast
  the 90%-inclusion-within-1-hour minimum tip, MAPE < 5% (abstract) [P35]. **I found no peer-reviewed
  study reporting multi-block EIP-1559 base-fee forecast accuracy against a persistence baseline.**
  Treat persistence as the bar to beat and publish your own comparison.

### 3.3 Reference models, in order

**G0 - persistence.** `b_hat_{n+k} = b_{n+1}` (exact next-block value), all k. Point baseline.

**G1 - stationary block bootstrap of fullness (upgrade of the existing simulator).** Resample `u` runs
from the last W blocks (W ~ 600-7200 = 2 h-1 day) using the Politis-Romano stationary bootstrap [P36]
(geometric block lengths, mean L), apply the exact integer update rule, read quantiles of `b_{n+k}`.
Choose L by the autocorrelation of u (e.g. L = smallest lag where |acf| < 0.1, typically tens of blocks
in bursts, **unverified**). Condition on regime: draw starting blocks whose trailing-10 mean of u is close
to the current one (the existing `context_sum` idea). Cheap and exact in mechanism; captures bursts only
if bursts are in the window.

**G2 - direct quantile regression on log change (fast, calibratable).** For each horizon k in {5, 25, 75}
(1, 5, 15 min):

```
target  y = ln(b_{n+k} / b_{n+1})
x = [1, mean u last 5, mean u last 25, mean u last 100, ln(b_n / median b over last 300 blocks),
     ln(b_n / median b over last 7200 blocks), sin/cos hour-of-day, realised ETH 1m vol (optional)]
fit tau in {0.1, 0.5, 0.9} by pinball loss on a rolling 7-30 day window, refit hourly
clip predictions to the hard bounds; enforce monotone quantiles (sort)
then ACI (section 1.4) on the 0.9 quantile for coverage
```

The "fee relative to its own median" term encodes demand mean-reversion: high fees price out demand and
blocks drop below target (**unverified** strength; that is what the coefficient measures).

**G3 - two-state regime model (optional).** Markov chain over {normal, burst} with burst defined as
u > 1.8; emission distribution of u per state from history; transition probabilities by counting
(causal). Monte Carlo as in G1. An HMM (Hamilton [P37]) adds latent states but rarely pays for its
complexity here (**unverified**).

### 3.4 Priority tip and L2s (brief)

- Tip is separate, noisier, set by users/searchers; MEV-related payments can also bypass the tip field
  [P38]. Estimate it from `eth_feeHistory` `rewardPercentiles` (e.g. 25/50/75) over the last 20 blocks;
  forecast as a rolling empirical quantile, not a regression. Include it in the quote as its own line.
- L2 (OP Stack): `totalFee = operatorFee + gasUsed*(baseFee + priorityFee) + l1Fee`, Ecotone
  `l1Fee = compressedSize * (16*baseFeeScalar*l1BaseFee + blobBaseFeeScalar*blobBaseFee)` (Fjord uses a
  FastLZ size estimate) [E5]. So L2 quotes need L1 base fee *and* blob base fee forecasts.
- Blob base fee (EIP-4844 [E2]): `blobBaseFee = fake_exponential(1, excess_blob_gas, UPDATE_FRACTION)`,
  `excess' = max(0, excess + blobGasUsed - target)`; per-block multiplicative change is
  `exp((used - target)/UPDATE_FRACTION)`. Parameters have changed: Pectra target/max 6/9 blobs, fraction
  5,007,716 [E3]; Fusaka BPO forks raised target/max to 10/15 then 14/21 [E6]; EIP-7918 floors the blob fee
  relative to execution base fee (reserve = BLOB_BASE_COST * baseFee, BLOB_BASE_COST = 2^13) [E4]. Read
  parameters per block/fork from config; never hard-code. Blob fee often sits near its floor and spikes
  in bursts (**unverified**; measure).

### 3.5 The "add N bps when gas rises" rule

Definitions: G = gas units of the hedge/settlement tx, P = ETH/USD, Q = quote notional USD.

```
cost_bps(fee) = G * fee_wei * 1e-18 * P / Q * 1e4
already priced:  C0 = cost_bps(b_{n+1} + tip_50)                    # in the quote today
k = expected blocks until our tx lands (quote validity + inclusion delay)
forecast:        q50, q90 of b_{n+k} from G1/G2;  tip_75 from feeHistory
add-on:          N = max(0, cost_bps(q_p + tip_75) - C0)          p = 0.75 default, desk-configurable
dead band:       apply only if N >= max(0.25 bps, 0.5 * (cost_bps(q90) - cost_bps(q50)))   (no flicker)
hysteresis:      once raised, keep N for at least k blocks
hard cap:        N_max = cost_bps(b_{n+1} * 1.125^(k-1) + tip_75) - C0   (protocol bound, cannot be exceeded
                 by base fee; tip can)
display:         N with [N_q50, N_q90] and N_max, plus regime (burst/normal) and model coverage so far
```

Why defensible: (1) the next block is exact, so N = 0 when k = 1 except tip risk; (2) quantile choice is
an explicit risk preference rather than a hidden threshold; (3) the hard cap is provable from the
protocol, so the worst case is always shown; (4) dead band + hysteresis stop quote churn from noise.
For small notional the add-on is dominated by gas; for large notional it rounds to zero - show both.
The existing heuristics (`RISING_FULLNESS = 0.55`, +3% jump) should become outputs of G1/G2 quantiles.

### 3.6 Evaluation, expectations, failure modes

- Score in log space: pinball loss for q10/q50/q90, coverage of the 80% interval, MAE of `ln b`, all vs G0,
  split by regime (trailing mean u > 1.5 = burst). DM/GW tests on pinball loss differences (HAC lag >= k).
  Avoid MAPE as the headline: asymmetric and exploding when fees are near the floor.
- Expectations (**unverified**, measure): k = 1 exact; at k = 5-25, persistence is strong in calm periods;
  model value is in the upper quantile during bursts. In-sample bursts (mints, airdrops, liquidation
  waves coinciding with ETH crashes [P31]) begin without warning in public data; the first blocks of a
  burst will exceed q90 regardless of model - show "burst onset: forecast lagging".
- Failure modes to display: gas-limit changes, fork parameter changes (blob params), missed slots,
  private orderflow (public mempool understates demand, **unverified**), and RPC returning
  reorged/uncle data.

### 3.7 Tests with known answers

1. **Header replay**: for 1,000+ real consecutive mainnet headers, predicted `next_base_fee` must equal the
   next header's `baseFeePerGas` exactly (integer arithmetic, real gasLimit). Include a block across a
   gas-limit change.
2. Unit cases (exist): full block +12.5%, empty -12.5%, target unchanged, +1 wei floor.
3. Synthetic two-state Markov fullness with known transition matrix: compute the true distribution of
   `b_{n+k}` by exact Monte Carlo; G1/G2 q90 coverage must be 88-92% overall and reported per state.
4. Bound test: no forecast quantile outside `[0.875^(k-1), 1.125^(k-1)] * b_{n+1}`.
5. Blob fee: reproduce `fake_exponential` test vectors from EIP-4844 [E2]; verify parameter switch at fork.
6. Quote rule: N = 0 when k = 1 and tip constant; N monotone in p; N <= N_max + tip term.

### 3.8 Beginner mistakes (lessons)

- `gasUsedRatio` is vs gas *limit*; target is half of it.
- Hard-coding 30M gas limit or 4844 blob parameters.
- Modelling fee levels with a Gaussian random walk (use logs; changes are bounded multiplicatively).
- Forgetting the tip, or the L1 data/blob fee on L2s.
- Horizon in seconds without converting to blocks (missed slots).
- Claiming accuracy from calm periods; bursts are where quotes lose money.

---------------------------------------------------------------------------------------------------

## 4. What to implement first (ordered by value / effort)

1. Header-replay test proving `next_base_fee` matches real mainnet headers exactly, using per-block gasLimit.
2. Mark M1 (index martingale + rolling AR(1) basis) as the default point model, with M0 always shown and
   skill reported separately for the basis component.
3. Bands: EWMA of Parkinson variance x time-of-day factor, studentised conformal + ACI, coverage by regime.
4. Evaluation module: DM with HAC lag h-1 + HLN, Clark-West for nested models, interval score, coverage.
5. Liquidation L1 (FHS block bootstrap of mark OHLC triplets, cached survival curve) replacing the
   p90/p99-implied sigma, with L0 reflection as baseline and the 36,380.25 Bybit example as a unit test.
6. Touch-calibration report (Brier, reliability diagram vs mark high/low) on a grid of synthetic barriers.
7. Gas G2 quantile regression on log change + ACI, and the quote rule with dead band, hysteresis and the
   1.125^(k-1) hard cap.
8. Regime flags (stressed vol, funding/OI extremes, gas burst onset) surfaced as warnings, never as
   event predictions.

---------------------------------------------------------------------------------------------------

## 5. References

Bybit (official; formulas can change without notice - re-check before release)
- [B1] Mark Price (Perpetual & Expiry): https://www.bybit.com/en/help-center/article/Mark-Price-Calculation-Perpetual-Contracts
- [B2] Derivatives Overview (states 5-min basis MA): https://www.bybit.com/en/announcement-info/contract-summarize/
- [B3] Index Price Calculation: https://www.bybit.com/en/help-center/article/Index-Price-Calculation
- [B4] Introduction to Funding Rate / Funding fee calculation: https://www.bybit.com/en/help-center/article/Introduction-to-Funding-Rate , https://www.bybit.com/en/help-center/article/Funding-fee-calculation
- [B5] Liquidation Price (USDT contract): https://www.bybit.com/en/help-center/article/Liquidation-Price-USDT-Contract
- [B6] API v5 mark-price kline: https://bybit-exchange.github.io/docs/v5/market/mark-kline (index/premium-index klines in same section)
- [B7] New margin calculation (MM on mark, from 2 Sept 2025): https://www.bybit.com/en/help-center/article/Understanding-the-Adjustment-and-Impact-of-the-New-Margin-Calculation ; isolated LP (UTA): https://www.bybit.com/en/help-center/article/Liquidation-Price-Calculation-under-Isolated-Mode-Unified-Trading-Account
- [B8] Risk limit: https://www.bybit.com/en/help-center/article/Risk-Limit-Perpetual-and-Futures
- [B9] ADL: https://www.bybit.com/en/help-center/article/Auto-Deleveraging-ADL
- [B10] Insurance fund: https://www.bybit.com/en/help-center/article/Insurance-Fund

Ethereum
- [E1] EIP-1559: https://eips.ethereum.org/EIPS/eip-1559
- [E2] EIP-4844: https://eips.ethereum.org/EIPS/eip-4844
- [E3] EIP-7691 (blob target/max 6/9): https://eips.ethereum.org/EIPS/eip-7691
- [E4] EIP-7918 (blob fee floor): https://eips.ethereum.org/EIPS/eip-7918
- [E5] OP Stack fees: https://docs.optimism.io/stack/transactions/fees
- [E6] Fusaka / BPO forks: https://blog.ethereum.org/2025/11/06/fusaka-mainnet-announcement , https://eips.ethereum.org/EIPS/eip-7892
- [E7] Gas limit 60M (EIP-7935; validator signalling): https://eips.ethereum.org/EIPS/eip-7935 , https://www.theblock.co/news/ecosystems/2025-11-27-ethereum-block-gas-limit-fusaka-380687

Papers
- [P1] He, Manela, Ross, von Wachter, Fundamentals of Perpetual Futures: https://arxiv.org/abs/2212.06888
- [P2] Basis-Only Funding Is Not Dividend Fair (preprint, half-life evidence): https://arxiv.org/abs/2610.22839
- [P3] Makarov & Schoar (2020), Trading and arbitrage in cryptocurrency markets, JFE 135(2): https://doi.org/10.1016/j.jfineco.2019.07.001 (open: https://eprints.lse.ac.uk/100409)
- [P4] Alexander, Choi, Park, Sohn (2020), BitMEX bitcoin derivatives: price discovery..., J. Futures Markets 40(1): https://ideas.repec.org/a/wly/jfutmk/v40y2020i1p23-43.html
- [P5] Stoikov (2018), The micro-price, Quantitative Finance 18(12): https://ideas.repec.org/a/taf/quantf/v18y2018i12p1959-1966.html
- [P6] Schmalz, Order Flow Imbalance and Short-Horizon BTC/USDT Returns (SSRN): https://papers.ssrn.com/sol3/papers.cfm?abstract_id=7227998
- [P7] Scaillet, Treccani, Trevisan (2020), High-frequency jump analysis of the bitcoin market, JFEC 18(2): https://arxiv.org/abs/1704.08175
- [P8] Corsi (2009), A simple approximate long-memory model of realized volatility, JFEC 7(2) (not re-fetched): https://doi.org/10.1093/jjfinec/nbp001
- [P9] Bitcoin HAR forecasting (plain HAR hard to beat one step ahead): https://arxiv.org/abs/1912.05228
- [P10] HAR-type models for Bitcoin (jumps/semivariance): https://eprints.nottingham.ac.uk/57681 , https://pmc.ncbi.nlm.nih.gov/articles/PMC8207820
- [P11] Gibbs & Candes (2021), Adaptive conformal inference under distribution shift: https://arxiv.org/abs/2106.00170
- [P12] Angelopoulos & Bates, A Gentle Introduction to Conformal Prediction: https://arxiv.org/abs/2107.07511
- [P13] Angelopoulos, Candes, Tibshirani (2023), Conformal PID control for time series: https://arxiv.org/abs/2307.16895
- [P14] Romano, Patterson, Candes (2019), Conformalized quantile regression (not re-fetched): https://arxiv.org/abs/1905.03222
- [P15] Stocker et al. (2025), A Gentle Introduction to Conformal Time Series Forecasting: https://arxiv.org/abs/2511.13608
- [P16] Diebold & Mariano (1995), Comparing predictive accuracy, JBES 13(3) (not re-fetched): https://doi.org/10.1080/07350015.1995.10524599
- [P17] Harvey, Leybourne, Newbold (1997), Testing the equality of prediction mean squared errors, IJF 13(2) (not re-fetched): https://doi.org/10.1016/S0169-2070(96)00719-4
- [P18] Clark & West (2007), Approximately normal tests for equal predictive accuracy in nested models (NBER t0326): https://www.nber.org/papers/t0326
- [P19] Giacomini & White (2006), Tests of conditional predictive ability, Econometrica 74(6) (not re-fetched): https://doi.org/10.1111/j.1468-0262.2006.00718.x
- [P20] Gneiting & Raftery (2007), Strictly proper scoring rules, JASA 102 (not re-fetched): https://doi.org/10.1198/016214506000001437
- [P21] Broadie, Glasserman, Kou (1997), A continuity correction for discrete barrier options, Math. Finance 7(4): https://ideas.repec.org/a/bla/mathfi/v7y1997i4p325-349.html
- [P22] Merton (1976), Option pricing when underlying stock returns are discontinuous, JFE 3 (not re-fetched): https://doi.org/10.1016/0304-405X(76)90022-2
- [P23] Kou (2002), A jump-diffusion model for option pricing, Management Science 48(8) (not re-fetched): https://doi.org/10.1287/mnsc.48.8.1086.166
- [P24] Kou & Wang (2003), First passage times of a jump diffusion process, Adv. Appl. Prob. 35: https://www.dam.brown.edu/people/huiwang/research/kou_wang_jump.pdf
- [P25] Barone-Adesi, Giannopoulos, Vosper (1999), VaR without correlations for portfolios of derivative securities, J. Futures Markets 19 (filtered historical simulation; not re-fetched)
- [P26] Early-warning signals across seven crypto-perp liquidation cascades (preprint): https://arxiv.org/abs/2607.27070
- [P27] Measuring the engine of a liquidation cascade (preprint): https://arxiv.org/abs/2608.03616
- [P28] Reconciling Open Interest with Traded Volume in Perpetual Swaps: https://arxiv.org/abs/2310.14973
- [P29] Roughgarden, Transaction Fee Mechanism Design for the Ethereum Blockchain: https://arxiv.org/abs/2012.00854
- [P30] Leonardos et al. (2021), Dynamical Analysis of the EIP-1559 Ethereum Fee Market: https://arxiv.org/abs/2102.10567
- [P31] Liu et al. (2022), Empirical Analysis of EIP-1559 (CCS'22): https://arxiv.org/abs/2201.05574
- [P32] Reijsbergen et al. (2021), Transaction Fees on a Honeymoon: https://arxiv.org/abs/2110.04753
- [P33] Stochastic Properties of EIP-1559 Basefees: https://arxiv.org/abs/2105.03521
- [P34] Butler & Crane (2023), Blockchain Transaction Fee Forecasting: https://arxiv.org/abs/2305.08105
- [P35] Molina & Roccatagliata (2024), SoK: mechanism design and the Ethereum fee market (Elgar Companion): https://ideas.repec.org/h/elg/eechap/22115_11.html
- [P36] Politis & Romano (1994), The stationary bootstrap, JASA 89 (not re-fetched): https://doi.org/10.1080/01621459.1994.10476870
- [P37] Hamilton (1989), A new approach to the economic analysis of nonstationary time series, Econometrica 57 (not re-fetched): https://doi.org/10.2307/1912559
- [P38] Blockchains, MEV and the knapsack problem: a primer: https://arxiv.org/abs/2403.19077

"Not re-fetched" = standard reference cited from knowledge; bibliographic details not re-checked in this
session. Preprints from 2025-2026 ([P2], [P26], [P27]) are not peer-reviewed; use them as hypotheses.
