#!/system/bin/sh
# Stand-in for metal2vulkan's llvm-dis and spirv-val on the phone: forwards to
# tools/device/m2v-bridge.py on the PC (adb reverse tcp:47011 tcp:47011). See that file.
#   llvm-dis  SRC -o OUT
#   spirv-val --target-env vulkan1.2 SPV
port=${M2V_BRIDGE_PORT:-47011}
if [ "$2" = "-o" ]; then mode=dis; src=$1; out=$3; else mode=val; eval src=\${$#}; fi
base=${TMPDIR:-/data/local/tmp}/m2v-$$
fifo=$base.f; tmp=$base.r
rm -f "$fifo"; mkfifo "$fifo" || exit 2
# adb's tunnel does not carry a half-close: if nc saw EOF on its input it would shut the stream
# before the reply came back. So this shell keeps the fifo open until nc has the whole reply.
nc 127.0.0.1 "$port" < "$fifo" > "$tmp" &
ncpid=$!
exec 3> "$fifo"
printf '%s %s\n' "$mode" "$(stat -c %s "$src")" >&3
cat "$src" >&3
wait $ncpid
exec 3>&-
rm -f "$fifo"
head=$(head -n 1 "$tmp")
rc=${head%% *}
skip=$(( ${#head} + 2 ))
case "$rc" in ''|*[!0-9]*) echo "m2v-tool: no reply from the PC bridge (port $port)" >&2; rm -f "$tmp"; exit 2;; esac
if [ "$mode" = dis ] && [ "$rc" = 0 ]; then tail -c +$skip "$tmp" > "$out"; else tail -c +$skip "$tmp" >&2; fi
rm -f "$tmp"
exit "$rc"
