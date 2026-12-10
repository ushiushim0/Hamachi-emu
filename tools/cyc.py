# Cycle-count comparison on the phone: user-mode cpu-cycles and instructions (simpleperf stat) of
# each hbench benchmark run alone, natively and under hayate-run in two configurations. Cycles do not
# depend on the clock the core happened to run at (the wall-clock comparison in ab.py swings by
# +-5% between identical builds); instructions show the translator's dynamic expansion directly.
# Process totals include start-up (translation is a few ms; the benchmarks run 50-1200 ms).
# usage: python cyc.py [rounds] [envA] [envB]   e.g. python cyc.py 3 HAYATE_NOCACHE=1 ""
import os, subprocess, sys, collections, statistics, math, re

ADB = os.environ.get("ADB", "adb")
rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 3
env_a = sys.argv[2] if len(sys.argv) > 2 else "HAYATE_NOCACHE=1"
env_b = sys.argv[3] if len(sys.argv) > 3 else ""
benches = ["intloop", "fib", "sieve", "qsort", "memcpy", "ptrchase", "interp", "matmul", "crc32", "strops"]
stat = "simpleperf stat -e cpu-cycles:u,instructions:u"
cmds = {"N": "%s taskset 80 ./hbench %%s" % stat,
        "A": "%s %s taskset 80 ./hayate-run ./hbench %%s" % (env_a, stat),
        "B": "%s %s taskset 80 ./hayate-run ./hbench %%s" % (env_b, stat)}
res = collections.defaultdict(list)  # (mode, bench) -> [(cycles, insns)]
for r in range(rounds):
    parts = []
    for b in benches:
        for m in (["N", "A", "B"] if r % 2 == 0 else ["N", "B", "A"]):
            parts.append("echo @ %s %s; %s 2>&1" % (m, b, cmds[m] % b))
    out = subprocess.run([ADB, "shell", "cd /data/local/tmp && " + "; ".join(parts)], capture_output=True, text=True).stdout
    cur, cyc = None, None
    for line in out.splitlines():
        if line.startswith("@ "):
            cur = tuple(line.split()[1:3])
            continue
        mm = re.match(r"\s*([\d,]+)\s+(cpu-cycles|instructions):u", line)
        if mm and cur:
            v = int(mm.group(1).replace(",", ""))
            if mm.group(2) == "cpu-cycles":
                cyc = v
            else:
                res[cur].append((cyc, v))

print("A = [%s]  B = [%s]" % (env_a or "default", env_b or "default"))
print("%-9s %8s %8s %8s | %6s %6s %6s | %6s %6s" % ("bench", "nat Mcy", "A Mcy", "B Mcy", "A/nat", "B/nat", "B/A", "insA/n", "insB/n"))
g = collections.Counter()
for b in benches:
    med = {m: (statistics.median(c for c, _ in res[(m, b)]), statistics.median(i for _, i in res[(m, b)])) for m in "NAB"}
    n, a, c = med["N"], med["A"], med["B"]
    print("%-9s %8.0f %8.0f %8.0f | %6.3f %6.3f %6.3f | %6.2f %6.2f" % (b, n[0] / 1e6, a[0] / 1e6, c[0] / 1e6, a[0] / n[0], c[0] / n[0], c[0] / a[0], a[1] / n[1], c[1] / n[1]))
    g["A"] += math.log(a[0] / n[0])
    g["B"] += math.log(c[0] / n[0])
print("geomean cycles vs native: A %.3fx  B %.3fx" % (math.exp(g["A"] / len(benches)), math.exp(g["B"] / len(benches))))
