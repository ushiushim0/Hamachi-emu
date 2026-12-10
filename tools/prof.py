# Attribute simpleperf samples in the code cache to guest traces.
# usage: python prof.py <report.txt from `simpleperf report --sort vaddr_in_file -n`> <tracemap>
import sys, bisect, collections, re
rep, tmap = sys.argv[1], sys.argv[2]
traces = sorted((int(h, 16), int(n) * 4, g) for g, h, n in (l.split() for l in open(tmap)))
starts = [t[0] for t in traces]
per = collections.Counter(); total = 0
for line in open(rep):
    m = re.match(r"\s*([\d.]+)%\s+(\d+)\s+(0x[0-9a-f]+|[0-9a-f]+)\s*$", line)
    if not m:
        continue
    n, a = int(m.group(2)), int(m.group(3), 16)
    total += n
    i = bisect.bisect_right(starts, a) - 1
    if i >= 0 and a < traces[i][0] + traces[i][1]:
        per[traces[i][2]] += n
    else:
        per["(outside)"] += n
for g, n in per.most_common(15):
    print("%-12s %8d %5.1f%%" % (g, n, 100.0 * n / max(total, 1)))
