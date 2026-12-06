import json, time, sys, urllib.request
SYM = sys.argv[1]; SECS = int(sys.argv[2]); OUT = sys.argv[3]
BASE = "https://api.bybit.com/v5/market/"
def get(path):
    req = urllib.request.Request(BASE + path, headers={"User-Agent": "falsify-research"})
    with urllib.request.urlopen(req, timeout=5) as r:
        return json.loads(r.read())
end = time.time() + SECS; n = 0; errs = 0
with open(OUT, "w") as f:
    while time.time() < end:
        t0 = time.time()
        try:
            ob = get(f"orderbook?category=linear&symbol={SYM}&limit=50")["result"]
            tk = get(f"tickers?category=linear&symbol={SYM}")["result"]["list"][0]
            f.write(json.dumps({"t": time.time(), "ob_ts": ob["ts"], "b": ob["b"][:25], "a": ob["a"][:25],
                "mark": tk["markPrice"], "index": tk["indexPrice"], "last": tk["lastPrice"],
                "fr": tk["fundingRate"], "nft": tk["nextFundingTime"], "bid1": tk["bid1Price"], "ask1": tk["ask1Price"]}) + "\n")
            n += 1
        except Exception as e:
            errs += 1
            time.sleep(1)
        time.sleep(max(0, 0.5 - (time.time() - t0)))
print("samples", n, "errors", errs)
