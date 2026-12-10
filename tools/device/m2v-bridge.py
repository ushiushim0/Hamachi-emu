"""Runs metal2vulkan's two external tools (llvm-dis, spirv-val) on this PC for the phone.

reims-vgpu translates the guest's Metal (AIR bitcode) shaders with metal2vulkan, which shells out
to `llvm-dis` and `spirv-val`. Android has neither, so every draw failed and the screen stayed
black. Until on-device builds of the two tools exist, the phone runs tools/device/m2v-tool.sh
(as METAL2VULKAN_LLVM_DIS / METAL2VULKAN_SPIRV_VAL), which sends the input here over
`adb reverse tcp:47011 tcp:47011`; this runs the NDK's host tools and sends back the result.

Protocol (one request per connection): "<dis|val> <len>\n" + len bytes of input.
Reply: "<exit code> <len>\n" + len bytes (dis: the .ll text on success, else stderr; val: output).
"""
import os, socket, subprocess, sys, tempfile, threading

NDK = os.environ.get("ANDROID_NDK_HOME", "")
LLVM_DIS = os.path.join(NDK, r"toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-dis.exe")
SPIRV_VAL = os.path.join(NDK, r"shader-tools\windows-x86_64\spirv-val.exe")
PORT = int(os.environ.get("M2V_BRIDGE_PORT", "47011"))
count = {"dis": 0, "val": 0, "fail": 0}


def recv_exact(c, n):
    buf = bytearray()
    while len(buf) < n:
        b = c.recv(min(1 << 20, n - len(buf)))
        if not b:
            raise EOFError("short input")
        buf += b
    return bytes(buf)


def handle(c):
    try:
        head = b""
        while not head.endswith(b"\n"):
            b = c.recv(1)
            if not b:
                return
            head += b
        mode, n = head.decode().split()
        print(f"m2v-bridge: {mode} {n}", flush=True) if os.environ.get("M2V_BRIDGE_VERBOSE") else None
        data = recv_exact(c, int(n))
        with tempfile.TemporaryDirectory(prefix="m2v-") as d:
            src = os.path.join(d, "in.air" if mode == "dis" else "in.spv")
            with open(src, "wb") as f:
                f.write(data)
            if mode == "dis":
                out = os.path.join(d, "out.ll")
                p = subprocess.run([LLVM_DIS, src, "-o", out], capture_output=True, timeout=120)
                body = open(out, "rb").read().replace(b"\r\n", b"\n") if p.returncode == 0 else p.stderr
            elif mode == "val":
                p = subprocess.run([SPIRV_VAL, "--target-env", "vulkan1.2", src],
                                   capture_output=True, timeout=600)
                body = p.stdout + p.stderr
            else:
                return
        count[mode] += 1
        if p.returncode:
            count["fail"] += 1
            sys.stderr.write(f"{mode} rc={p.returncode}: {body[:300]!r}\n")
        c.sendall(f"{p.returncode} {len(body)}\n".encode() + body)
        total = count["dis"] + count["val"]
        if total % 25 == 0:
            print(f"m2v-bridge: {count}", flush=True)
    except Exception as e:  # keep serving
        sys.stderr.write(f"m2v-bridge: {e!r}\n")
    finally:
        c.close()


def serve(s):
    while True:
        c, _ = s.accept()
        threading.Thread(target=handle, args=(c,), daemon=True).start()


def main():
    # adb's reverse tunnel may connect to localhost as either 127.0.0.1 or ::1: listen on both.
    socks = []
    for fam, addr in ((socket.AF_INET, "127.0.0.1"), (socket.AF_INET6, "::1")):
        try:
            s = socket.socket(fam)
            s.bind((addr, PORT))
            s.listen(64)
            socks.append(s)
        except OSError as e:
            sys.stderr.write(f"m2v-bridge: {addr}: {e}\n")
    print(f"m2v-bridge on localhost:{PORT} ({len(socks)} sockets)", flush=True)
    for s in socks[1:]:
        threading.Thread(target=serve, args=(s,), daemon=True).start()
    serve(socks[0])


if __name__ == "__main__":
    main()
