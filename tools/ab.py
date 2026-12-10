# A/B on the phone: native, hayate with base caching off (A) and on (B).
# Each round runs the three in alternating order with a pause between runs (the core's clock and
# temperature drift; a fixed order biases whichever runs later). Reports, per benchmark, the median
# over rounds of time / intloop time *of the same process run*: intloop translates to the same code
# as native, so it measures the clock that run got. Checks every checksum against native.
# usage: python ab.py [cpu mask] [rounds]
import os, subprocess, sys, collections, math, statistics

ADB = os.environ.get("ADB", "adb")
cpu = sys.argv[1] if len(sys.argv) > 1 else "80"
rounds = int(sys.argv[2]) if len(sys.argv) > 2 else 6
cmds = {
    "N": "taskset %s ./hbench" % cpu,
    "A": "HAYATE_NOCACHE=1 taskset %s ./hayate-run ./hbench 2>/dev/null" % cpu,
    "B": "taskset %s ./hayate-run ./hbench 2>/dev/null" % cpu,
}
parts = []
for r in range(rounds):
    for m in (["N", "A", "B"] if r % 2 == 0 else ["N", "B", "A"]):
        parts.append("echo %s; sleep 2; %s" % (m, cmds[m]))
out = subprocess.run([ADB, "shell", "cd /data/local/tmp && " + "; ".join(parts)], capture_output=True, text=True).stdout

runs = collections.defaultdict(list)  # mode -> list of {bench: (ns, checksum)}
cur = None
for line in out.splitlines():
    line = line.strip()
    if line in cmds:
        cur = line
        runs[cur].append({})
        continue
    p = line.split("\t")
    if len(p) == 3 and cur:
        runs[cur][-1][p[0]] = (int(p[1]), p[2])

benches = list(runs["N"][0])
ref = runs["N"][0]
bad = [(m, b) for m in "AB" for r in runs[m] for b in benches if r.get(b, (0, None))[1] != ref[b][1]]
for m, b in sorted(set(bad)):
    print("CHECKSUM MISMATCH", m, b)


def norm(m, b):
    return statistics.median(r[b][0] / r["intloop"][0] for r in runs[m] if b in r and "intloop" in r)


def best(m, b):
    return min(r[b][0] for r in runs[m] if b in r) / 1e6


g = {"A": 0.0, "B": 0.0}
print("%-9s %9s %9s %9s   %s" % ("bench", "native", "off", "on", "normalized by intloop: off/native on/native on/off"))
for b in benches:
    n, a, c = norm("N", b), norm("A", b), norm("B", b)
    print("%-9s %9.1f %9.1f %9.1f   %.2fx %.2fx %.3f" % (b, best("N", b), best("A", b), best("B", b), a / n, c / n, c / a))
    if b != "intloop":
        g["A"] += math.log(a / n)
        g["B"] += math.log(c / n)
k = len(benches) - 1
print("geomean (excluding intloop, normalized): off %.3fx  on %.3fx" % (math.exp(g["A"] / k), math.exp(g["B"] / k)))
