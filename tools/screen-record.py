"""Records the phone's screen on the PC, over the USB cable: the phone only encodes (its video hardware), and nothing is
written to its storage, so a Mac running in Hamachi keeps its frame rate. No sound. Needs adb and Python 3, nothing else.

  python tools/screen-record.py [-o file.mp4] [--mbps 40] [--seconds 0]

Enter (or Ctrl+C, or pulling the cable) ends the recording. adb: $ADB, the PATH, or henge-android's toolchain.

Android's screenrecord sends bare H.264, without times. Each picture gets the time it arrived, put back on the display's
own clock (a picture can only have been shown at one of its refreshes), and goes into an MP4 here. The screen is recorded
when it changes, so the file has a variable frame rate, as every phone's screen recording has."""
import argparse, cmath, math, os, pathlib, re, shutil, struct, subprocess, sys, threading, time

SCALE = 90000  # the MP4's clock


def find_adb():
    here = pathlib.Path(__file__).resolve()
    tried = [os.environ.get('ADB'), shutil.which('adb')]
    tried += [str(p / 'henge-android/toolchain/platform-tools/adb.exe') for p in here.parents]
    for a in tried:
        if a and os.path.exists(a):
            return a
    sys.exit('adb not found: set ADB to its path')


def display(adb):
    """The physical id and the refresh rate of the display that is on (a foldable has two)."""
    out = subprocess.run([adb, 'shell', 'dumpsys display'], capture_output=True, text=True, encoding='utf-8', errors='replace').stdout
    if not out:
        sys.exit('no phone: is the cable in, and USB debugging allowed?')
    for m in re.finditer(r'DisplayDeviceInfo\{.*?uniqueId="local:(\d+)".*', out):
        if re.search(r'\bstate ON\b', m.group(0)):
            rates = [float(x) for x in re.findall(r'(?:fps|vsync|peakRefreshRate)=([\d.]+)', m.group(0))]
            return m.group(1), max([r for r in rates if r <= 240] or [120.0])
    return None, 120.0


class Bits:
    def __init__(self, nal):
        raw = nal.replace(b'\0\0\3', b'\0\0')
        self.v, self.n, self.p = int.from_bytes(raw, 'big'), len(raw) * 8, 0

    def u(self, n):
        self.p += n
        return self.v >> (self.n - self.p) & ((1 << n) - 1)

    def ue(self):
        z = 0
        while not self.u(1):
            z += 1
        return (1 << z) - 1 + (self.u(z) if z else 0)

    def se(self):
        k = self.ue()
        return (k + 1) // 2 if k & 1 else -(k // 2)


def picture_size(sps):
    b = Bits(sps)
    b.u(8)
    profile = b.u(8)
    b.u(16)
    b.ue()
    chroma = 1
    if profile in (100, 110, 122, 244, 44, 83, 86, 118, 128):
        chroma = b.ue()
        if chroma == 3:
            b.u(1)
        b.ue(), b.ue(), b.u(1)
        if b.u(1):  # scaling lists
            for i in range(8 if chroma != 3 else 12):
                if b.u(1):
                    last = nxt = 8
                    for _ in range(16 if i < 6 else 64):
                        if nxt:
                            nxt = (last + b.se()) % 256
                        last = nxt or last
    b.ue()
    order = b.ue()
    if order == 0:
        b.ue()
    elif order == 1:
        b.u(1), b.se(), b.se()
        for _ in range(b.ue()):
            b.se()
    b.ue(), b.u(1)
    w, h, frames = b.ue() + 1, b.ue() + 1, b.u(1)
    if not frames:
        b.u(1)
    b.u(1)
    w, h = w * 16, h * 16 * (2 - frames)
    if b.u(1):
        l, r, t, d = b.ue(), b.ue(), b.ue(), b.ue()
        cx, cy = (2 if chroma in (1, 2) else 1), (2 if chroma == 1 else 1) * (2 - frames)
        w, h = w - (l + r) * cx, h - (t + d) * cy
    return w, h


def on_refreshes(times, hz):
    """Arrival times (seconds) -> the numbers of the display's refreshes the pictures were shown at.

    A picture arrives some milliseconds after it was shown, now a little more, now less, and now and then a few of them
    late and close together. Where the refreshes lie comes from two seconds of pictures around each (so the phone's clock
    may run a little differently from this PC's); which refresh it was is the cheapest way through all of them, late
    being likelier than early, and an even step likelier than a change of it. (The weights are from a film recorded by
    the phone itself at the same time: of its even steps, 88 % of all, this finds more than nine in ten.)"""
    n, half = len(times), 60
    turn = [cmath.exp(2j * math.pi * t * hz) for t in times]
    around = sum(turn[:half])
    exact, last = [], None
    for i in range(n):
        if i + half < n:
            around += turn[i + half]
        if i > half:
            around -= turn[i - half - 1]
        phase = cmath.phase(around) / (2 * math.pi)
        if last is not None:
            phase += round(last - phase)
        last = phase
        exact.append(times[i] * hz - phase)
    ways = {(round(exact[0]), 2): (0.0, None)}  # (refresh, step before it) -> (cost, the way there)
    for e in exact[1:]:
        new, near = {}, round(e)
        for k in range(near - 9, near + 2):
            late = e - k
            miss = 0.15 * late if late > 0 else -2 * late
            for (p, step), (cost, way) in ways.items():
                if k > p:
                    c = cost + miss + (k - p != step) * 1.5 + (k - p != 2) * 0.5  # 2: 60 a second, macOS's most
                    if (k, k - p) not in new or c < new[k, k - p][0]:
                        new[k, k - p] = (c, (p, way))
        if not new:  # more pictures than refreshes: on, one by one
            (p, step), (cost, way) = min(ways.items(), key=lambda w: w[1][0])
            new[p + 1, 1] = (cost + 3, (p, way))
        ways = new
    (k, _), (_, way) = min(ways.items(), key=lambda w: w[1][0])
    out = [k]
    while way:
        out.append(way[0])
        way = way[1]
    return [k - out[-1] for k in reversed(out)]


def box(kind, *parts):
    body = b''.join(parts)
    return struct.pack('>I', 8 + len(body)) + kind + body


def full(kind, *parts, version=0, flags=0):
    return box(kind, struct.pack('>I', version << 24 | flags), *parts)


class Mp4:
    def __init__(self, path):
        self.f = open(path, 'wb')
        self.f.write(box(b'ftyp', b'isom', struct.pack('>I', 512), b'isomiso2avc1mp41'))
        self.start = self.f.tell()
        self.f.write(struct.pack('>I4sQ', 1, b'mdat', 0))
        self.sizes, self.offsets, self.keys = [], [], []
        self.sps = self.pps = None

    def add(self, nals, key):
        self.offsets.append(self.f.tell())
        data = b''.join(struct.pack('>I', len(n)) + n for n in nals)
        self.f.write(data)
        self.sizes.append(len(data))
        if key:
            self.keys.append(len(self.sizes))

    def close(self, times, end):
        f, n = self.f, len(self.sizes)
        total = f.tell() - self.start
        f.seek(self.start + 8)
        f.write(struct.pack('>Q', total))
        f.seek(0, 2)
        times = [round(t * SCALE) for t in times + [max(end, times[-1] + 1 / 60)]]
        runs = []
        for a, b in zip(times, times[1:]):
            if runs and runs[-1][1] == b - a:
                runs[-1][0] += 1
            else:
                runs.append([1, b - a])
        length, (w, h) = times[-1] - times[0], picture_size(self.sps)
        matrix = struct.pack('>9I', 0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000)
        avcc = box(b'avcC', bytes([1]) + self.sps[1:4] + b'\xff\xe1' + struct.pack('>H', len(self.sps)) + self.sps
                   + b'\x01' + struct.pack('>H', len(self.pps)) + self.pps)
        avc1 = box(b'avc1', bytes(6), struct.pack('>H', 1), bytes(16), struct.pack('>HHIIIH', w, h, 0x480000, 0x480000, 0, 1),
                   bytes(32), struct.pack('>Hh', 24, -1), avcc)
        stbl = box(b'stbl', full(b'stsd', struct.pack('>I', 1), avc1),
                   full(b'stts', struct.pack('>I', len(runs)), *(struct.pack('>II', *r) for r in runs)),
                   full(b'stss', struct.pack('>I', len(self.keys)), struct.pack('>%dI' % len(self.keys), *self.keys)),
                   full(b'stsc', struct.pack('>IIII', 1, 1, 1, 1)),
                   full(b'stsz', struct.pack('>II', 0, n), struct.pack('>%dI' % n, *self.sizes)),
                   full(b'co64', struct.pack('>I', n), struct.pack('>%dQ' % n, *self.offsets)))
        minf = box(b'minf', full(b'vmhd', bytes(8), flags=1), box(b'dinf', full(b'dref', struct.pack('>I', 1), full(b'url ', flags=1))), stbl)
        mdia = box(b'mdia', full(b'mdhd', struct.pack('>QQIQHH', 0, 0, SCALE, length, 0x55c4, 0), version=1),
                   full(b'hdlr', bytes(4), b'vide', bytes(12), b'Video\0'), minf)
        trak = box(b'trak', full(b'tkhd', struct.pack('>QQIIQ', 0, 0, 1, 0, length), bytes(8), bytes(8), matrix,
                                 struct.pack('>II', w << 16, h << 16), version=1, flags=3), mdia)
        f.write(box(b'moov', full(b'mvhd', struct.pack('>QQIQIH', 0, 0, SCALE, length, 0x10000, 0x100), bytes(10), matrix, bytes(24),
                                  struct.pack('>I', 2), version=1), trak))
        f.close()
        return w, h, length / SCALE, n


def pieces(pipe):
    """(NAL unit, when its first byte came), as they come. A unit is only whole when the next one starts."""
    buf, begun, seen = b'', None, 0
    while True:
        d = pipe.read1(1 << 20) if hasattr(pipe, 'read1') else os.read(pipe.fileno(), 1 << 20)
        now = time.perf_counter()
        if not d:
            break
        buf += d
        while True:
            i = buf.find(b'\0\0\1', seen)
            if i < 0:
                seen = max(0, len(buf) - 2)
                break
            if begun is not None:
                yield buf[:i].rstrip(b'\0'), begun
            buf, begun, seen = buf[i + 3:], now, 0
    if begun is not None and buf:
        yield buf.rstrip(b'\0'), begun


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('-o', '--out', help='the file (default: Videos/Hamachi/<date>.mp4)')
    p.add_argument('--mbps', type=int, default=40, help='the picture data, megabits a second (default 40)')
    p.add_argument('--seconds', type=int, default=0, help='stop by itself after so long')
    p.add_argument('--arrivals', help='for checking this tool: the raw arrival times go here')
    a = p.parse_args()
    adb = find_adb()
    ident, hz = display(adb)
    out = pathlib.Path(a.out) if a.out else pathlib.Path.home() / 'Videos' / 'Hamachi' / time.strftime('hamachi-%Y%m%d-%H%M%S.mp4')
    out.parent.mkdir(parents=True, exist_ok=True)
    cmd = 'screenrecord %s--bit-rate %dM --time-limit 0 --output-format=h264 -' % ('--display-id %s ' % ident if ident else '', a.mbps)
    # Its own process group: Ctrl+C here must not cut adb off before the phone's last pictures are through.
    rec = subprocess.Popen([adb, 'exec-out', cmd], stdout=subprocess.PIPE, stdin=subprocess.DEVNULL, bufsize=1 << 20,
                           creationflags=getattr(subprocess, 'CREATE_NEW_PROCESS_GROUP', 0))
    stopped = []

    def stop():
        stopped.append(time.perf_counter())
        subprocess.run([adb, 'shell', "pkill -INT -f 'screenrecord.*output-format=h26[4]'"], capture_output=True)

    print('Recording to %s\nPress Enter to stop.' % out, flush=True)
    mp4, raw = Mp4(out), []
    tty = sys.stdout.isatty()
    begun = shown = ended = None

    def write():
        nonlocal begun, shown, ended
        for nal, t in pieces(rec.stdout):
            kind = nal[0] & 31 if nal else 0
            if kind == 7:
                mp4.sps = nal
            elif kind == 8:
                mp4.pps = nal
            elif kind in (1, 5) and mp4.sps and mp4.pps:
                if begun is None:
                    begun = shown = t
                raw.append(t - begun)
                mp4.add([nal], kind == 5)
                if tty and t - shown >= 1:
                    shown = t
                    print('\r%d:%02d  %d pictures, %.0f MB ' % ((t - begun) // 60, (t - begun) % 60, len(raw), mp4.f.tell() / 1e6), end='', flush=True)
        ended = time.perf_counter()

    writer = threading.Thread(target=write, daemon=True)
    writer.start()
    if a.seconds:
        timer = threading.Timer(a.seconds, stop)
        timer.daemon = True
        timer.start()
    if sys.stdin and sys.stdin.isatty():
        threading.Thread(target=lambda: sys.stdin.readline() and stop(), daemon=True).start()  # '' is no terminal, but NUL
    while writer.is_alive():
        try:
            writer.join(0.2)
        except KeyboardInterrupt:
            stop()
    rec.wait()
    if not raw:
        mp4.f.close()
        out.unlink()
        sys.exit('nothing came from the phone (is its screen on?)')
    # The last picture stays until the end: a screen that stands still sends none.
    times = [k / hz for k in on_refreshes(raw, hz)]
    ended = min(stopped[:1] + [ended])  # the phone's side takes five seconds more to go
    w, h, secs, n = mp4.close(times, ended - begun)
    if a.arrivals:
        pathlib.Path(a.arrivals).write_text('\n'.join('%.6f %.6f' % x for x in zip(raw, times)))
    print('\n%s: %dx%d, %d:%04.1f, %d pictures (%.1f a second), %.0f MB' % (out, w, h, secs // 60, secs % 60, n, n / secs, out.stat().st_size / 1e6))


if __name__ == '__main__':
    main()
