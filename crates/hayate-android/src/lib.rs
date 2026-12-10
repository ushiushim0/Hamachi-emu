//! libhayate.so: the Hayate app's engine (android/). JNI for `dev.hayate.android.Native`: start the
//! virtual Mac (hayate_vm::run on its own thread), show the GPU's frames on the app's Surface, and
//! carry keys, pointer and wheel to the guest's virtio keyboard and mouse.
#![cfg(target_os = "android")]

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::Mutex;

type JEnv = *mut *const *const c_void;
type JObj = *mut c_void;

/// JNINativeInterface slots this file uses.
const NEW_STRING_UTF: usize = 167;
const GET_STRING_UTF_CHARS: usize = 169;
const RELEASE_STRING_UTF_CHARS: usize = 170;

unsafe fn jfn(env: JEnv, slot: usize) -> *const c_void {
    *(*env).add(slot)
}

unsafe fn jstr(env: JEnv, s: JObj) -> String {
    if s.is_null() {
        return String::new();
    }
    let get: unsafe extern "C" fn(JEnv, JObj, *mut u8) -> *const c_char = std::mem::transmute(jfn(env, GET_STRING_UTF_CHARS));
    let rel: unsafe extern "C" fn(JEnv, JObj, *const c_char) = std::mem::transmute(jfn(env, RELEASE_STRING_UTF_CHARS));
    let p = get(env, s, std::ptr::null_mut());
    let out = CStr::from_ptr(p).to_string_lossy().into_owned();
    rel(env, s, p);
    out
}

unsafe fn new_jstr(env: JEnv, s: &str) -> JObj {
    let new: unsafe extern "C" fn(JEnv, *const c_char) -> JObj = std::mem::transmute(jfn(env, NEW_STRING_UTF));
    let c = CString::new(s.replace('\0', "")).unwrap();
    new(env, c.as_ptr())
}

#[repr(C)]
struct NativeWindowBuffer {
    width: i32,
    height: i32,
    stride: i32,
    format: i32,
    bits: *mut c_void,
    reserved: [u32; 6],
}

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_fromSurface(env: JEnv, surface: JObj) -> *mut c_void;
    fn ANativeWindow_release(w: *mut c_void);
    fn ANativeWindow_setBuffersGeometry(w: *mut c_void, width: i32, height: i32, format: i32) -> i32;
    fn ANativeWindow_lock(w: *mut c_void, out: *mut NativeWindowBuffer, dirty: *mut c_void) -> i32;
    fn ANativeWindow_unlockAndPost(w: *mut c_void) -> i32;
}

#[link(name = "log")]
extern "C" {
    fn __android_log_write(prio: i32, tag: *const c_char, text: *const c_char) -> i32;
}

fn log(s: &str) {
    let c = CString::new(s.replace('\0', "")).unwrap();
    unsafe { __android_log_write(4, c"hayate".as_ptr(), c.as_ptr()) };
}

struct Window(*mut c_void);
unsafe impl Send for Window {}

/// The app's Surface, when it has one.
static WINDOW: Mutex<Option<Window>> = Mutex::new(None);
/// 0 not started, 1 running, 2 the engine stopped (see the log).
static STATE: AtomicI32 = AtomicI32::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);
/// The guest's serial console: its last lines, for the app's status line.
static SERIAL: Mutex<(Vec<u8>, Vec<String>)> = Mutex::new((Vec::new(), Vec::new()));
/// The serial console also goes to `<machine>/../../hayate-serial.log`.
static SERIAL_FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);

fn draw(px: &[u8], w: u32, h: u32) {
    let guard = WINDOW.lock().unwrap();
    let Some(win) = guard.as_ref() else { return };
    unsafe {
        ANativeWindow_setBuffersGeometry(win.0, w as i32, h as i32, 1 /* RGBA_8888 */);
        let mut b: NativeWindowBuffer = std::mem::zeroed();
        if ANativeWindow_lock(win.0, &mut b, std::ptr::null_mut()) != 0 {
            return;
        }
        let cw = (w as usize).min(b.width as usize);
        let ch = (h as usize).min(b.height as usize);
        for y in 0..ch {
            let src = &px[y * w as usize * 4..][..cw * 4];
            let dst = std::slice::from_raw_parts_mut((b.bits as *mut u8).add(y * b.stride as usize * 4), cw * 4);
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
        }
        ANativeWindow_unlockAndPost(win.0);
    }
    FRAMES.fetch_add(1, Ordering::Relaxed);
}

fn serial_byte(b: u8) {
    if let Some(f) = SERIAL_FILE.lock().unwrap().as_mut() {
        use std::io::Write;
        let _ = f.write_all(&[b]);
    }
    let mut s = SERIAL.lock().unwrap();
    if b == b'\n' {
        let line = String::from_utf8_lossy(&s.0).into_owned();
        s.0.clear();
        s.1.push(line);
        if s.1.len() > 200 {
            s.1.drain(..100);
        }
    } else if b != b'\r' && s.0.len() < 512 {
        s.0.push(b);
    }
}

/// `start(machineDir, ramMb, bootArgs, gpuLib, width, height, widthMm, heightMm)`: boots the Mac in
/// `machineDir` (AVPBooter.vmapple2.bin, auxiliary.bin, disk.img, machine.json) with a display of
/// `width` x `height` (the app's window's shape; `widthMm`/`heightMm` non-zero: the panel's size, for
/// HiDPI); the guest's writes go to its files. When the Mac shuts
/// down or restarts, `state()` says so (4 / 3) and the engine stops there: the activity restarts the
/// app for a restart (a new process, a fresh engine).
/// Returns 0 when started, -1 when already running, -2 when files are missing.
#[no_mangle]
pub unsafe extern "C" fn Java_dev_hayate_android_Native_start(
    env: JEnv,
    _cls: JObj,
    dir: JObj,
    ram_mb: i32,
    boot_args: JObj,
    gpu_lib: JObj,
    width: i32,
    height: i32,
    width_mm: i32,
    height_mm: i32,
) -> i32 {
    let dir = jstr(env, dir);
    let boot_args = jstr(env, boot_args);
    let gpu_lib = jstr(env, gpu_lib);
    if STATE.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return -1;
    }
    let p = |f: &str| format!("{dir}/{f}");
    for f in ["AVPBooter.vmapple2.bin", "auxiliary.bin", "disk.img", "machine.json"] {
        if !std::path::Path::new(&p(f)).exists() {
            log(&format!("missing {}", p(f)));
            STATE.store(0, Ordering::Release);
            return -2;
        }
    }
    // The engine's stderr and the serial console to files beside the machines (run-as can read them).
    let files = std::path::Path::new(&dir).parent().and_then(|m| m.parent()).map(|f| f.to_path_buf()).unwrap_or_default();
    if let Ok(f) = std::fs::File::create(files.join("hayate-err.log")) {
        use std::os::fd::IntoRawFd;
        libc::dup2(f.into_raw_fd(), 2);
    }
    *SERIAL_FILE.lock().unwrap() = std::fs::File::create(files.join("hayate-serial.log")).ok();
    // reims-vgpu's scratch (metal2vulkan's AIR files, the Vulkan pipeline cache) goes to TMPDIR,
    // which an app has to name: the app's cache folder.
    if let Some(data) = files.parent() {
        let tmp = data.join("cache").join("hayate-tmp");
        let _ = std::fs::create_dir_all(&tmp);
        std::env::set_var("TMPDIR", &tmp);
    }
    // reims-vgpu's logs and its shader translation cache (by default beside the executable,
    // /system/bin, which an app cannot write): the files folder.
    if std::env::var_os("REIMS_VGPU_LAB_LOG_DIR").is_none() {
        std::env::set_var("REIMS_VGPU_LAB_LOG_DIR", &files);
    }
    if std::env::var_os("REIMS_VGPU_LAB_M2V_DISK").is_none() {
        std::env::set_var("REIMS_VGPU_LAB_M2V_DISK", files.join("m2v-cache"));
    }
    // pvg-vk's (the Android GPU's) Vulkan pipeline cache, kept across runs.
    if std::env::var_os("HV_PVG_VK_CACHE").is_none() {
        let cache = files.join("pvg-cache");
        let _ = std::fs::create_dir_all(&cache);
        std::env::set_var("HV_PVG_VK_CACHE", cache);
    }
    // metal2vulkan runs llvm-dis and spirv-val as programs. An app may only run files from its
    // native library folder, so they ship there as lib*.so (for now libm2vtool.so, which forwards
    // to tools/device/m2v-bridge.py on a PC over adb reverse).
    if let Some(libdir) = std::path::Path::new(&gpu_lib).parent() {
        for (var, names) in [
            ("METAL2VULKAN_LLVM_DIS", ["libllvm_dis.so", "libm2vtool.so"]),
            ("METAL2VULKAN_SPIRV_VAL", ["libspirv_val.so", "libm2vtool.so"]),
        ] {
            if std::env::var_os(var).is_some() {
                continue;
            }
            if let Some(t) = names.iter().map(|n| libdir.join(n)).find(|t| t.exists()) {
                log(&format!("{var}={}", t.display()));
                std::env::set_var(var, t);
            }
        }
    }
    // The display: the one mode macOS is offered, and the pointer's range.
    if width > 0 && height > 0 {
        hayate_vm::pvg::set_display(width as u32, height as u32, width_mm.max(0) as u32, height_mm.max(0) as u32);
        hayate_vm::input::set_screen(width as u32, height as u32);
        log(&format!("display {width}x{height} ({width_mm}x{height_mm} mm)"));
    }
    let json = std::fs::read_to_string(p("machine.json")).unwrap_or_default();
    let ecid = json
        .split("\"ecid\"")
        .nth(1)
        .and_then(|r| r.trim_start_matches([':', ' ']).split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(0);
    let mut o = hayate_vm::Options::default();
    o.rom = Some(p("AVPBooter.vmapple2.bin"));
    o.aux = Some(p("auxiliary.bin"));
    o.disk = Some(p("disk.img"));
    o.writable_disks = true;
    let _ = hayate_vm::POWER_HOOK.set(power);
    o.ecid = ecid;
    o.ram_mb = ram_mb.max(1024) as u64;
    o.boot_args = Some(boot_args).filter(|s| !s.is_empty());
    o.gpu_lib = Some(gpu_lib).filter(|s| !s.is_empty());
    o.serial = Some(Box::new(serial_byte));
    o.frame_sink = Some(Box::new(|px: &[u8], w: u32, h: u32| draw(px, w, h)));
    log(&format!("starting the Mac in {dir} (ecid {ecid}, {} MB)", o.ram_mb));
    std::thread::Builder::new()
        .name("hayate-vcpu".into())
        .stack_size(16 << 20)
        .spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hayate_vm::run(o)));
            if let Err(e) = r {
                let m = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                log(&format!("the engine stopped: {m}"));
                serial_byte(b'\n');
                for b in format!("[hayate] the engine stopped: {m}\n").bytes() {
                    serial_byte(b);
                }
            }
            STATE.store(2, Ordering::Release);
        })
        .expect("vcpu thread");
    0
}

/// `setEnv("NAME=value;NAME=value")` before `start` (debugging from adb: the activity's "env" extra).
#[no_mangle]
pub unsafe extern "C" fn Java_dev_hayate_android_Native_setEnv(env: JEnv, _cls: JObj, words: JObj) {
    for w in jstr(env, words).split(';') {
        if let Some((k, v)) = w.split_once('=') {
            if !k.trim().is_empty() {
                std::env::set_var(k.trim(), v);
                log(&format!("env {}={v}", k.trim()));
            }
        }
    }
}

/// The Surface frames go to (null: none).
#[no_mangle]
pub unsafe extern "C" fn Java_dev_hayate_android_Native_setSurface(env: JEnv, _cls: JObj, surface: JObj) {
    let next = if surface.is_null() { None } else { Some(Window(ANativeWindow_fromSurface(env, surface))) };
    // The GPU (pvg) draws to the window itself: it lets go of the old one before that is released.
    #[cfg(target_os = "android")]
    hayate_vm::pvg::set_app_window(next.as_ref().map_or(0, |w| w.0 as usize));
    let prev = std::mem::replace(&mut *WINDOW.lock().unwrap(), next);
    if let Some(w) = prev {
        ANativeWindow_release(w.0);
    }
    if let Some(g) = hayate_vm::GPU.get() {
        // Show the last frame again on the new surface.
        g.set_sink(Some(Box::new(|px: &[u8], w: u32, h: u32| draw(px, w, h))));
    }
}

fn input() -> Option<&'static std::sync::Arc<hayate_vm::input::Input>> {
    hayate_vm::INPUT.get()
}

/// A key by its Linux evdev code.
#[no_mangle]
pub extern "C" fn Java_dev_hayate_android_Native_key(_env: JEnv, _cls: JObj, code: i32, down: u8) {
    if let Some(i) = input() {
        i.key(code as u16, down != 0);
    }
}

/// The pointer to `(x, y)` of the Mac's screen (a touch).
#[no_mangle]
pub extern "C" fn Java_dev_hayate_android_Native_pointerTo(_env: JEnv, _cls: JObj, x: i32, y: i32) {
    if let Some(i) = input() {
        i.pointer_to(x, y);
    }
}

/// The pointer moved by `(dx, dy)` of the Mac's pixels (the trackpad, a mouse).
#[no_mangle]
pub extern "C" fn Java_dev_hayate_android_Native_pointerBy(_env: JEnv, _cls: JObj, dx: i32, dy: i32) {
    if let Some(i) = input() {
        i.pointer_by(dx, dy);
    }
}

/// `button`: 0 left, 1 right, 2 middle.
#[no_mangle]
pub extern "C" fn Java_dev_hayate_android_Native_mouseButton(_env: JEnv, _cls: JObj, button: i32, down: u8) {
    if let Some(i) = input() {
        i.button(button.clamp(0, 2) as u8, down != 0);
    }
}

#[no_mangle]
pub extern "C" fn Java_dev_hayate_android_Native_wheel(_env: JEnv, _cls: JObj, vertical: i32, horizontal: i32) {
    if let Some(i) = input() {
        i.wheel(vertical, horizontal);
    }
}

/// The Mac's power button, pressed briefly.
#[no_mangle]
pub extern "C" fn Java_dev_hayate_android_Native_powerButton(_env: JEnv, _cls: JObj) {
    if let Some(g) = hayate_vm::GPIO.get() {
        g.pulse_power_button();
    }
}

/// The guest turned itself off (`reset` false) or asked for a restart: say so and stop here.
fn power(reset: bool) {
    log(if reset { "the Mac restarts" } else { "the Mac shut down" });
    STATE.store(if reset { 3 } else { 4 }, Ordering::Release);
    loop {
        std::thread::park();
    }
}

/// 0 not started, 1 running, 2 stopped, 3 the Mac asked for a restart, 4 the Mac shut down.
#[no_mangle]
pub extern "C" fn Java_dev_hayate_android_Native_state(_env: JEnv, _cls: JObj) -> i32 {
    STATE.load(Ordering::Acquire)
}

/// Frames shown so far.
#[no_mangle]
pub extern "C" fn Java_dev_hayate_android_Native_frames(_env: JEnv, _cls: JObj) -> i64 {
    #[cfg(target_os = "android")]
    let gpu = hayate_vm::pvg::PVG.get().map_or(0, |p| p.frames());
    #[cfg(not(target_os = "android"))]
    let gpu = 0;
    (FRAMES.load(Ordering::Relaxed) + gpu) as i64
}

/// The serial console's last `n` lines.
#[no_mangle]
pub unsafe extern "C" fn Java_dev_hayate_android_Native_console(env: JEnv, _cls: JObj, n: i32) -> JObj {
    let s = SERIAL.lock().unwrap();
    let k = s.1.len().saturating_sub(n.max(0) as usize);
    let mut text = s.1[k..].join("\n");
    if !s.0.is_empty() {
        text.push('\n');
        text.push_str(&String::from_utf8_lossy(&s.0));
    }
    new_jstr(env, &text)
}
