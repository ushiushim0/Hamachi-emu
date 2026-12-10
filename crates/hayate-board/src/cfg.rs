//! vmapple configuration device, ported from Henge's `devices/cfg.c` (QEMU `hw/vmapple/cfg.c`).
//!
//! Layout is pinned to QEMU's `VMAppleCfg` struct in the first 64 KB (`CFG_SIZE`). The backing
//! buffer spans the full 1 MB (`CFG_WINDOW`) so iBootStage2's writes up to `+0xffff8` succeed
//! whether mapped as a single 1 MB MMIO window or split into 64 KB MMIO + 960 KB RAM.
//! Reads from `0x38..0x3c` (`rnd`) return fresh random data on every read (matching Henge's
//! fix for AVPBooter's word-at-a-time RNG reads).

use std::sync::{Arc, Mutex};

use crate::Mmio;

/// Size of the config MMIO window (64 KB).
pub const CFG_SIZE: u64 = 0x10000;

/// Full 1 MB region the guest treats as memory starting at `VMAPPLE_CONFIG` (`0x0040_0000`).
pub const CFG_WINDOW: u64 = 0x10_0000;

/// Parameters used to populate the vmapple configuration region (matches `HvCfgParams`).
#[derive(Clone, Debug, Default)]
pub struct CfgParams {
    pub nr_cpus: u32,
    pub ecid: u64,
    pub ram_size: u64,
    pub run_installer1: u32,
    pub run_installer2: u32,
    pub rnd: u32,
    pub mac_en0: [u8; 6],
    pub mac_en1: [u8; 6],
    pub mac_wifi0: [u8; 6],
    pub mac_bt0: [u8; 6],
    /// Defaults to `"1234"` when `None`.
    pub serial: Option<String>,
    /// Defaults to `"VM0001"` when `None`.
    pub model: Option<String>,
    /// Defaults to `"Apple M1 (Virtual)"` when `None`.
    pub soc_name: Option<String>,
    /// Nonzero: `rnd` (`+0x38`) uses Henge's xorshift64 sequence for reproducible runs.
    /// Zero: uses the host CSPRNG (`getrandom`).
    pub seed: u64,
}

struct CfgState {
    mem: Vec<u8>,
    rng_state: u64,
}

fn put_u32(mem: &mut [u8], off: usize, v: u32) {
    mem[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_u64(mem: &mut [u8], off: usize, v: u64) {
    mem[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn put_str(mem: &mut [u8], off: usize, s: &str) {
    let bytes = s.as_bytes();
    let n = bytes.len().min(31);
    mem[off..off + 32].fill(0);
    mem[off..off + n].copy_from_slice(&bytes[..n]);
}

/// vmapple configuration MMIO device (`0x0040_0000`).
pub struct Cfg {
    state: Mutex<CfgState>,
}

impl Cfg {
    /// Creates a new vmapple configuration device initialized from `params`.
    pub fn new(params: &CfgParams) -> Arc<Self> {
        let mut mem = vec![0u8; CFG_WINDOW as usize];
        let nr_cpus = if params.nr_cpus != 0 { params.nr_cpus } else { 1 };

        put_u32(&mut mem, 0x000, 2); // version
        put_u32(&mut mem, 0x004, nr_cpus);
        put_u32(&mut mem, 0x008, 1); // unk1
        put_u32(&mut mem, 0x00c, 1); // unk2
        put_u32(&mut mem, 0x010, 0x20); // unk3
        put_u32(&mut mem, 0x014, 0); // unk4
        put_u64(&mut mem, 0x018, params.ecid);
        put_u64(&mut mem, 0x020, params.ram_size);
        put_u32(&mut mem, 0x028, params.run_installer1);
        put_u32(&mut mem, 0x02c, 1); // unk5
        put_u32(&mut mem, 0x030, 1); // unk6
        put_u32(&mut mem, 0x034, params.run_installer2);
        put_u32(&mut mem, 0x038, params.rnd);
        put_u32(&mut mem, 0x03c, 0); // unk7

        mem[0x040..0x046].copy_from_slice(&params.mac_en0);
        mem[0x048..0x04e].copy_from_slice(&params.mac_en1);
        mem[0x050..0x056].copy_from_slice(&params.mac_wifi0);
        mem[0x058..0x05e].copy_from_slice(&params.mac_bt0);

        for i in 0..nr_cpus.min(0x80) {
            put_u32(&mut mem, 0x100 + (i as usize) * 4, i);
        }

        put_str(&mut mem, 0x500, params.serial.as_deref().unwrap_or("1234"));
        put_str(&mut mem, 0x520, "D/A"); // unk8
        put_str(&mut mem, 0x540, params.model.as_deref().unwrap_or("VM0001"));
        // 0x560..0x580: unk9 (zero)
        put_u32(&mut mem, 0x580, 1); // unk10
        put_str(
            &mut mem,
            0x584,
            params.soc_name.as_deref().unwrap_or("Apple M1 (Virtual)"),
        );

        Arc::new(Self {
            state: Mutex::new(CfgState {
                mem,
                rng_state: params.seed,
            }),
        })
    }

    /// Overrides a 32-bit word inside the first 64 KB (equivalent to Henge's `HV_CFG_POKE`).
    pub fn poke(&self, off: u64, value: u32) {
        if off + 4 <= CFG_SIZE {
            let mut s = self.state.lock().unwrap();
            put_u32(&mut s.mem, off as usize, value);
        }
    }
}

impl Mmio for Cfg {
    fn read(&self, off: u64, size: u8) -> u64 {
        let mut s = self.state.lock().unwrap();
        if (0x38..0x3c).contains(&off) {
            let r = if s.rng_state != 0 {
                let mut x = s.rng_state;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                s.rng_state = x;
                x
            } else {
                let mut buf = [0u8; 8];
                let _ = getrandom::getrandom(&mut buf);
                u64::from_le_bytes(buf)
            };
            return if size >= 4 {
                (r as u32) as u64
            } else {
                r & ((1u64 << (size as u32 * 8)) - 1)
            };
        }
        let n = (size as usize).min(8);
        let start = off as usize;
        if start.checked_add(n).is_none_or(|end| end > s.mem.len()) {
            return 0;
        }
        let mut bytes = [0u8; 8];
        bytes[..n].copy_from_slice(&s.mem[start..start + n]);
        u64::from_le_bytes(bytes)
    }

    fn write(&self, off: u64, value: u64, size: u8) {
        let mut s = self.state.lock().unwrap();
        let n = (size as usize).min(8);
        let start = off as usize;
        if start.checked_add(n).is_none_or(|end| end > s.mem.len()) {
            return;
        }
        let bytes = value.to_le_bytes();
        s.mem[start..start + n].copy_from_slice(&bytes[..n]);
    }

    fn name(&self) -> &str {
        "cfg"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_cstr(cfg: &Cfg, off: u64, max_len: usize) -> String {
        let mut out = Vec::new();
        for i in 0..max_len {
            let b = cfg.read(off + i as u64, 1) as u8;
            if b == 0 {
                break;
            }
            out.push(b);
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn layout_defaults_and_scratch() {
        let ram_size = 384u64 << 20;
        let cfg = Cfg::new(&CfgParams {
            nr_cpus: 4,
            ecid: 0x1234_5678_9abc_def0,
            ram_size,
            mac_en0: [2, 0, 0, 0x12, 0x34, 0x56],
            ..CfgParams::default()
        });

        assert_eq!(cfg.read(0x000, 4), 2); // version
        assert_eq!(cfg.read(0x004, 4), 4); // nr_cpus
        assert_eq!(cfg.read(0x008, 4), 1); // unk1
        assert_eq!(cfg.read(0x00c, 4), 1); // unk2
        assert_eq!(cfg.read(0x010, 4), 0x20); // unk3
        assert_eq!(cfg.read(0x018, 8), 0x1234_5678_9abc_def0); // ecid
        assert_eq!(cfg.read(0x020, 8), ram_size); // ram_size
        assert_eq!(cfg.read(0x02c, 4), 1); // unk5
        assert_eq!(cfg.read(0x030, 4), 1); // unk6
        assert_eq!(cfg.read(0x040 + 5, 1), 0x56); // mac_en0[5]

        for i in 0..4u64 {
            assert_eq!(cfg.read(0x100 + i * 4, 4), i);
        }
        assert_eq!(read_cstr(&cfg, 0x500, 32), "1234");
        assert_eq!(read_cstr(&cfg, 0x520, 32), "D/A");
        assert_eq!(read_cstr(&cfg, 0x540, 32), "VM0001");
        assert_eq!(cfg.read(0x580, 4), 1);
        assert_eq!(read_cstr(&cfg, 0x584, 32), "Apple M1 (Virtual)");

        // Scratch area and tail of 1 MB window are writable.
        cfg.write(0x3ac, 0x29_0001, 4);
        assert_eq!(cfg.read(0x3ac, 4), 0x29_0001);
        cfg.write(CFG_WINDOW - 8, 0xdead_beef_cafe_babe, 8);
        assert_eq!(cfg.read(CFG_WINDOW - 8, 8), 0xdead_beef_cafe_babe);
    }

    #[test]
    fn rnd_register_seeded_and_unseeded() {
        let seeded1 = Cfg::new(&CfgParams {
            seed: 0x1234_5678,
            ..CfgParams::default()
        });
        let seeded2 = Cfg::new(&CfgParams {
            seed: 0x1234_5678,
            ..CfgParams::default()
        });
        let a1 = seeded1.read(0x38, 4);
        let a2 = seeded1.read(0x38, 4);
        assert_ne!(a1, a2);
        assert_eq!(a1, seeded2.read(0x38, 4));
        assert_eq!(a2, seeded2.read(0x38, 4));

        // Verify exact xorshift64 match against Henge.
        let mut x = 0x1234_5678u64;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        assert_eq!(a1, (x as u32) as u64);

        let random = Cfg::new(&CfgParams::default());
        let r1 = random.read(0x38, 4);
        let r2 = random.read(0x38, 4);
        let r3 = random.read(0x38, 4);
        assert!(r1 != r2 || r2 != r3);
    }
}
