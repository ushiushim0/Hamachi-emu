//! Words added to the macOS kernel's command line (Henge's android/host/debug.c, for debugging):
//! iBoot hands the kernel only the boot-args it allows, so the kernel's console never reaches the
//! UART. A thread watches guest RAM for XNU's arm64 `boot_args` ({u16 Revision, u16 Version, u64
//! virtBase, physBase, memSize, topOfKernelData, ..., char CommandLine[608] at 0x6c}) between iBoot
//! writing it and the kernel reading it, and appends the words. Nothing signed is touched.

use crate::ram::{VmRam, RAM_PA};
use std::sync::Arc;

const LINE: usize = 608;

fn find(ram: &VmRam, from: u64) -> Option<u64> {
    let limit = ram.ram_size.min(1 << 30);
    let mut off = from;
    while off + 0x1000 <= limit {
        let p = ram.host(RAM_PA + off, 0x20)?;
        let h0 = unsafe { std::ptr::read_volatile(p as *const u16) };
        if (2..=3).contains(&h0) {
            let (h1, q1, q2, q3) = unsafe {
                (
                    std::ptr::read_volatile((p as *const u16).add(1)),
                    std::ptr::read_volatile((p as *const u64).add(1)),
                    std::ptr::read_volatile((p as *const u64).add(2)),
                    std::ptr::read_volatile((p as *const u64).add(3)),
                )
            };
            if (1..=3).contains(&h1) && q1 >> 40 == 0xfffffe && q2 >= RAM_PA && q2 < RAM_PA + ram.ram_size && q3 != 0 && q3 <= ram.ram_size {
                return Some(off);
            }
        }
        off += 0x4000;
    }
    None
}

pub fn spawn(ram: Arc<VmRam>, extra: String) {
    std::thread::spawn(move || {
        let mut hint = None;
        let mut patched_at: Option<std::time::Instant> = None;
        loop {
            let off = match hint {
                Some(h) => {
                    let hit = find(&ram, h).filter(|&o| o == h);
                    if hit.is_none() && patched_at.is_some() {
                        // XNU has consumed and overwritten/freed boot_args: stop scanning forever.
                        return;
                    }
                    hit.or_else(|| find(&ram, 0))
                }
                None => find(&ram, 0),
            };
            if let Some(off) = off {
                hint = Some(off);
                if let Some(p) = ram.host(RAM_PA + off + 0x6c, LINE as u64) {
                    let line = unsafe { std::slice::from_raw_parts_mut(p, LINE) };
                    let n = line.iter().position(|&c| c == 0).unwrap_or(LINE);
                    let was = String::from_utf8_lossy(&line[..n]).into_owned();
                    if n < LINE && !was.contains(&extra) && n + 1 + extra.len() < LINE {
                        let new = if n > 0 { format!("{was} {extra}") } else { extra.clone() };
                        line[..new.len()].copy_from_slice(new.as_bytes());
                        line[new.len()] = 0;
                        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
                        eprintln!("hayate-vm: kernel command line \"{was}\" -> \"{new}\" (boot_args at {:#x})", RAM_PA + off);
                        patched_at = Some(std::time::Instant::now());
                    } else if was.contains(&extra) && patched_at.is_none() {
                        patched_at = Some(std::time::Instant::now());
                    }
                }
            }
            if let Some(t) = patched_at {
                if t.elapsed() >= std::time::Duration::from_secs(3) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            } else {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }
    });
}
