#!/system/bin/sh
# Run as an app (run-as dev.hayate.android sh /data/local/tmp/hy.sh [secs] [ram MB] [machine]): boots
# the app's machine (files/machines/<machine>, default Mac) under hayate-vm, disks read-only
# (writes stay in memory). Push hayate-vm, libreims_vgpu.so and m2v-tool.sh to /data/local/tmp first.
# Output: files/hy-uart.log (guest serial), files/hy-err.log (hayate-vm), files/hy-frame.ppm.
SECS=${1:-60}
RAM=${2:-2048}
MACHINE=${3:-Mac}
# run-as starts in the app's data folder.
FILES=${FILES:-$PWD/files}
# Started from adb, this shell and the VM would inherit adbd's oom_score_adj -1000: never chosen
# by lmkd or the kernel's OOM killer. With the GPU's copies of 4K surfaces (~3.7 GB in all at the
# Setup Assistant) the phone then ran out of killable memory and hard-reset twice (dropbox
# SYSTEM_LAST_KMSG_*_KP). Raising it is always allowed: under pressure the VM goes, not the phone.
echo "${HY_OOM_ADJ:-200}" > /proc/self/oom_score_adj 2>/dev/null
cd "$FILES" || exit 1
cp /data/local/tmp/hayate-vm hayate-vm && chmod 700 hayate-vm
[ -f /data/local/tmp/libreims_vgpu.so ] && cp /data/local/tmp/libreims_vgpu.so libreims_vgpu.so
export LD_LIBRARY_PATH=$FILES
export REIMS_VGPU_LAB_LOG_DIR=$FILES
# reims-vgpu's scratch (metal2vulkan's AIR files, the pipeline cache): somewhere this uid can write.
mkdir -p ../cache/hayate-tmp
export TMPDIR=$(cd ../cache/hayate-tmp && pwd)
# Shader translation tools (metal2vulkan's llvm-dis/spirv-val): forwarded to the PC through
# tools/device/m2v-bridge.py + adb reverse tcp:47011 tcp:47011 until on-device builds exist.
if [ -f /data/local/tmp/m2v-tool.sh ]; then
  cp /data/local/tmp/m2v-tool.sh m2v-tool.sh && chmod 700 m2v-tool.sh
  export METAL2VULKAN_LLVM_DIS=$PWD/m2v-tool.sh METAL2VULKAN_SPIRV_VAL=$PWD/m2v-tool.sh
fi
export REIMS_VGPU_LAB_M2V_DISK=$FILES/m2v-cache
# The GPU (pvg.rs + pvg-vk): its pipeline cache, and a screenshot of the screen every HV_PVG_SHOT_SECS.
export HV_PVG_VK_CACHE=$FILES/pvg-cache
mkdir -p "$HV_PVG_VK_CACHE"
export HV_PVG_SHOT=${HV_PVG_SHOT-$FILES/hy-shot} HV_PVG_SHOT_SECS=${HV_PVG_SHOT_SECS:-30}
# Keyboard and pointer from a named pipe (crates/hayate-vm/src/control.rs): echo 'c' > files/hy-input
[ -p hy-input ] || mkfifo hy-input
export HAYATE_INPUT=${HAYATE_INPUT:-$FILES/hy-input}
cd "machines/$MACHINE" || exit 1
ECID=$(sed -n 's/.*"ecid": *\([0-9]*\).*/\1/p' machine.json)
# HY_WRITABLE=1: the guest's writes go to the machine's files (as in the app), and a guest restart
# (PSCI SYSTEM_RESET: hayate-vm exits 3) boots again within the same SECS. Earlier boots' logs
# stay as hy-uart.N.log / hy-err.N.log.
WR=; [ -n "$HY_WRITABLE" ] && WR=--writable
END=$(( $(date +%s) + SECS )); n=0
while :; do
  LEFT=$(( END - $(date +%s) )); [ "$LEFT" -le 0 ] && break
  HAYATE_WATCHDOG=${HAYATE_WATCHDOG:-10} timeout "$LEFT" ../../hayate-vm --rom AVPBooter.vmapple2.bin --disk disk.img \
      --aux auxiliary.bin --ecid "$ECID" --ram "$RAM" $WR --boot-args "serial=3 -v" --frame ../../hy-frame.ppm > ../../hy-uart.log 2> ../../hy-err.log
  rc=$?
  echo "boot $n exit $rc"
  [ "$rc" = 3 ] && [ -n "$WR" ] || break
  mv ../../hy-uart.log ../../hy-uart.$n.log; mv ../../hy-err.log ../../hy-err.$n.log
  n=$((n + 1))
done
