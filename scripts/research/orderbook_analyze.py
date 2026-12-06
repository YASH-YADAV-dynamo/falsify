import json, sys, numpy as np
rows = [json.loads(l) for l in open(sys.argv[1])]
seen, R = set(), []
for r in rows:
    if r["ob_ts"] in seen: continue
    seen.add(r["ob_ts"]); R.append(r)
t = np.array([r["ob_ts"] / 1000 for r in R]); n = len(t)
f = lambda k: np.array([float(r[k]) for r in R])
mark, index, last, fr, bid1, ask1 = f("mark"), f("index"), f("last"), f("fr"), f("bid1"), f("ask1")
nft = np.array([int(r["nft"]) / 1000 for r in R])
mid = (bid1 + ask1) / 2
bps = lambda a, b: (a - b) / b * 1e4
print(f"samples {n}  span {t[-1]-t[0]:.0f}s  median dt {np.median(np.diff(t)):.2f}s  spread {np.median((ask1-bid1)/mid*1e4):.2f} bps")

# 1. how often does each series change?
for name, x in [("mark", mark), ("index", index), ("last", last), ("mid", mid)]:
    ch = np.diff(x) != 0
    print(f"  {name:5s} changes on {ch.mean()*100:5.1f}% of samples")

# 2. test Bybit's mark formula: Median(P1, P2, last)
tte = np.clip(nft - t, 0, None) / (8 * 3600)
p1 = index * (1 + fr * tte)
basis = mid - index
def ma(window):
    out = np.full(n, np.nan)
    for i in range(n):
        m = t >= t[i] - window
        if t[i] - t[0] >= window: out[i] = basis[m & (np.arange(n) <= i)].mean()
    return out
print("\nmark formula fit: median(P1, P2, last), |error| vs published mark in bps (rows where all windows available)")
ok = (t - t[0]) >= 300
res = {}
for w in (30, 60, 150, 300):
    p2 = index + ma(w)
    pred = np.median(np.vstack([p1, p2, last]), axis=0)
    e = np.abs(bps(pred, mark))[ok]
    res[w] = e
    print(f"  window {w:3d}s   median {np.median(e):5.2f}   p90 {np.percentile(e,90):5.2f}   max {e.max():5.2f}   within 0.5 bps {(e<=0.5).mean()*100:5.1f}%")
for name, pred in [("index only", index), ("P1 only", p1), ("last only", last), ("mid only", mid)]:
    e = np.abs(bps(pred, mark))[ok]
    print(f"  {name:10s}  median {np.median(e):5.2f}   p90 {np.percentile(e,90):5.2f}")
print(f"  mark - index basis: mean {np.mean(bps(mark,index)):.2f} bps, std {np.std(bps(mark,index)):.2f} bps")

# 3. forecasting mark h seconds ahead: naive vs formula inputs held, vs imbalance signal
def ahead(x, h):
    j = np.searchsorted(t, t + h)
    ok = j < n
    return np.where(ok, x[np.minimum(j, n - 1)], np.nan)
def imb(k):
    out = []
    for r in R:
        bq = sum(float(q) for _, q in r["b"][:k]); aq = sum(float(q) for _, q in r["a"][:k])
        out.append((bq - aq) / (bq + aq))
    return np.array(out)
I5, I1 = imb(5), imb(1)
bq1 = np.array([float(r["b"][0][1]) for r in R]); aq1 = np.array([float(r["a"][0][1]) for r in R])
micro = (bid1 * aq1 + ask1 * bq1) / (bq1 + aq1)
print("\nforecast mark(t+h): error in bps (median / p90 / within 5 bps)")
for h in (1, 5, 10, 30):
    y = ahead(mark, h); m = ~np.isnan(y)
    naive = np.abs(bps(y, mark))[m]
    print(f"  h={h:2d}s  mark stays put   {np.median(naive):5.2f} / {np.percentile(naive,90):5.2f} / {(naive<=5).mean()*100:5.1f}%   (n={m.sum()})")
print("\norder-book signal vs next-h mid move (bps): correlation, direction hit rate (n overlapping samples)")
for h in (1, 5, 10, 30):
    d = bps(ahead(mid, h), mid); m = ~np.isnan(d)
    for name, s in [("imbalance L1", I1), ("imbalance L5", I5), ("micro-mid", bps(micro, mid))]:
        sm = s[m]; dm = d[m]; mv = dm != 0
        c = np.corrcoef(sm, dm)[0, 1] if sm.std() > 0 and dm.std() > 0 else float("nan")
        hit = (np.sign(sm[mv & (sm != 0)]) == np.sign(dm[mv & (sm != 0)])).mean() * 100
        print(f"  h={h:2d}s {name:13s} corr {c:+.3f}   hit {hit:5.1f}%   eff-n ~{m.sum()//max(h,1)}")
