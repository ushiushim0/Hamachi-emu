//! vmapple AES engine, ported from Henge's `devices/aes.c` (QEMU `hw/vmapple/aes.c`).
//!
//! Commands are pushed 32 bits at a time into `REG_FIFO` (`+0x200`). `DATA` commands DMA
//! through AES-128/192/256 in ECB or CBC mode (no padding) using [`GuestMem`].
//! Two 16 KB (`0x4000`) MMIO windows: [`Aes`] at `0x3022_0000` and [`Aes::secondary`] at
//! `0x3023_0000` (reads as zero).

use std::sync::{Arc, Mutex};

use aes::cipher::{generic_array::GenericArray, BlockDecrypt, BlockEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};

use crate::{GuestMem, Irq, Mmio};

/// MMIO size of each AES window (16 KB).
pub const AES_SIZE: u64 = 0x4000;

const CMD_SHIFT: u32 = 28;
const CMD_KEY: u32 = 0x1;
const CMD_IV: u32 = 0x2;
const CMD_DATA: u32 = 0x5;
const CMD_STORE_IV: u32 = 0x6;
const CMD_FLAG: u32 = 0x8;

const REG_STATUS: u64 = 0x0c;
const REG_IRQ_STATUS: u64 = 0x18;
const REG_IRQ_ENABLE: u64 = 0x1c;
const REG_WATERMARK: u64 = 0x20;
const REG_Q_STATUS: u64 = 0x24;
const REG_FLAG_INFO: u64 = 0x30;
const REG_FIFO: u64 = 0x200;

const IRQ_INVALID_CMD: u32 = 1 << 2;
const IRQ_FLAG: u32 = 1 << 5;

const KEY_LENS: [usize; 4] = [16, 24, 32, 64];

#[derive(Clone, Copy, Default)]
struct AesKey {
    len: usize,
    key: [u8; 32],
}

impl AesKey {
    /// Built-in keys 1..=3 as QEMU/Henge define them: 32 bytes, first byte is the selector.
    fn builtin(sel: u32) -> Self {
        let mut key = [0u8; 32];
        key[0] = sel as u8;
        Self { len: 32, key }
    }
}

struct AesState {
    status: u32,
    q_status: u32,
    irq_status: u32,
    irq_enable: u32,
    watermark: u32,
    flag_info: u32,
    fifo: [u32; 9],
    fifo_idx: usize,
    key: [AesKey; 2],
    iv: [[u8; 16]; 4],
    encrypt: bool,
    cbc: bool,
}

impl Default for AesState {
    fn default() -> Self {
        Self {
            status: 0x3f80, // QEMU/Henge reset values
            q_status: 2,
            irq_status: 0,
            irq_enable: 0,
            watermark: 0,
            flag_info: 0,
            fifo: [0; 9],
            fifo_idx: 0,
            key: [AesKey::default(); 2],
            iv: [[0; 16]; 4],
            encrypt: false,
            cbc: false,
        }
    }
}

impl AesState {
    #[inline]
    fn has_payload(&self, words: usize) -> bool {
        self.fifo_idx >= words + 1
    }

    fn cmd_key(&mut self) -> bool {
        let cmd = self.fifo[0];
        let sel = (cmd >> 24) & 7;
        let ctx = ((cmd >> 27) & 1) as usize;
        let mode = (cmd >> 16) & 3;
        if mode > 1 {
            // Only ECB (0) and CBC (1) are modelled; drop the command.
            return true;
        }
        self.cbc = mode == 1;
        self.encrypt = ((cmd >> 20) & 1) != 0;
        if sel != 0 {
            if sel <= 3 {
                self.key[ctx] = AesKey::builtin(sel);
            }
            return true;
        }
        let len = KEY_LENS[((cmd >> 22) & 3) as usize];
        if len > self.key[ctx].key.len() {
            return true;
        }
        if !self.has_payload(len / 4) {
            return false;
        }
        for (i, word) in self.fifo[1..1 + len / 4].iter().enumerate() {
            self.key[ctx].key[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        self.key[ctx].len = len;
        true
    }

    fn cmd_iv(&mut self) -> bool {
        let ctx = ((self.fifo[0] >> 26) & 3) as usize;
        if !self.has_payload(4) {
            return false;
        }
        for (i, word) in self.fifo[1..5].iter().enumerate() {
            self.iv[ctx][i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        true
    }

    fn cmd_data(&mut self, mem: &dyn GuestMem) -> bool {
        if !self.has_payload(3) {
            return false;
        }
        let cmd = self.fifo[0];
        let key_ctx = ((cmd >> 27) & 1) as usize;
        let iv_ctx = ((cmd >> 25) & 3) as usize;
        let len = (cmd & 0xff_ffff) as usize;
        let src = (self.fifo[2] as u64) | (((self.fifo[1] as u64) << 16) & 0xffff_0000_0000);
        let dst = (self.fifo[3] as u64) | (((self.fifo[1] as u64) << 32) & 0xffff_0000_0000);

        let k = self.key[key_ctx];
        if !matches!(k.len, 16 | 24 | 32) || (len % 16) != 0 {
            return true;
        }

        let mut buf = vec![0u8; len];
        if len > 0 && !mem.read(src, &mut buf) {
            return true;
        }
        if len > 0 {
            crypt_blocks(&k.key[..k.len], self.encrypt, self.cbc, &self.iv[iv_ctx], &mut buf);
            let _ = mem.write(dst, &buf);
        }
        true
    }

    fn cmd_store_iv(&mut self, mem: &dyn GuestMem) -> bool {
        if !self.has_payload(1) {
            return false;
        }
        let cmd = self.fifo[0];
        let ctx = ((cmd >> 26) & 3) as usize;
        let addr = (self.fifo[1] as u64) | (((cmd as u64) << 32) & 0x00ff_0000_0000);
        let _ = mem.write(addr, &self.iv[ctx]);
        true
    }

    fn fifo_process(&mut self, mem: &dyn GuestMem) {
        if self.fifo_idx == 0 {
            return;
        }
        let done = match self.fifo[0] >> CMD_SHIFT {
            CMD_KEY => self.cmd_key(),
            CMD_IV => self.cmd_iv(),
            CMD_DATA => self.cmd_data(mem),
            CMD_STORE_IV => self.cmd_store_iv(mem),
            CMD_FLAG => {
                if ((self.fifo[0] >> 27) & 1) != 0 {
                    self.irq_status |= IRQ_FLAG;
                }
                self.flag_info = self.fifo[0] & 0xff;
                true
            }
            _ => {
                self.irq_status |= IRQ_INVALID_CMD;
                true
            }
        };
        if done {
            self.fifo_idx = 0;
        }
    }
}

fn crypt_with<C: BlockEncrypt + BlockDecrypt>(
    cipher: &C,
    encrypt: bool,
    cbc: bool,
    iv: &[u8; 16],
    buf: &mut [u8],
) {
    let mut chain = *iv;
    for chunk in buf.chunks_exact_mut(16) {
        let block = GenericArray::from_mut_slice(chunk);
        if cbc {
            if encrypt {
                for (b, c) in block.iter_mut().zip(chain.iter()) {
                    *b ^= *c;
                }
                cipher.encrypt_block(block);
                chain.copy_from_slice(block);
            } else {
                let mut saved = [0u8; 16];
                saved.copy_from_slice(block);
                cipher.decrypt_block(block);
                for (b, c) in block.iter_mut().zip(chain.iter()) {
                    *b ^= *c;
                }
                chain = saved;
            }
        } else if encrypt {
            cipher.encrypt_block(block);
        } else {
            cipher.decrypt_block(block);
        }
    }
}

fn crypt_blocks(key: &[u8], encrypt: bool, cbc: bool, iv: &[u8; 16], buf: &mut [u8]) {
    match key.len() {
        16 => crypt_with(&Aes128::new_from_slice(key).unwrap(), encrypt, cbc, iv, buf),
        24 => crypt_with(&Aes192::new_from_slice(key).unwrap(), encrypt, cbc, iv, buf),
        32 => crypt_with(&Aes256::new_from_slice(key).unwrap(), encrypt, cbc, iv, buf),
        _ => unreachable!(),
    }
}

/// Primary vmapple AES MMIO device (`0x3022_0000`, 16 KB).
pub struct Aes {
    mem: Arc<dyn GuestMem>,
    irq: Arc<dyn Irq>,
    state: Mutex<AesState>,
}

impl Aes {
    /// Creates an AES engine wired to `mem` for DMA and `irq` (SPI `0x12` / INTID 50 on vmapple).
    pub fn new(mem: Arc<dyn GuestMem>, irq: Arc<dyn Irq>) -> Arc<Self> {
        Arc::new(Self {
            mem,
            irq,
            state: Mutex::new(AesState::default()),
        })
    }

    /// Returns the secondary 16 KB MMIO window (`0x3023_0000` on vmapple), which reads as zero
    /// and ignores writes (matching Henge's `aes2`).
    pub fn secondary(&self) -> Arc<dyn Mmio> {
        Arc::new(AesSecondary)
    }
}

impl Mmio for Aes {
    fn read(&self, off: u64, _size: u8) -> u64 {
        let s = self.state.lock().unwrap();
        match off {
            REG_STATUS => s.status as u64,
            REG_IRQ_STATUS => s.irq_status as u64,
            REG_IRQ_ENABLE => s.irq_enable as u64,
            REG_WATERMARK => s.watermark as u64,
            REG_Q_STATUS => s.q_status as u64,
            REG_FLAG_INFO => s.flag_info as u64,
            _ => 0,
        }
    }

    fn write(&self, off: u64, value: u64, _size: u8) {
        let mut s = self.state.lock().unwrap();
        match off {
            REG_IRQ_STATUS => s.irq_status &= !(value as u32),
            REG_IRQ_ENABLE => s.irq_enable = value as u32,
            REG_FIFO => {
                if s.fifo_idx < s.fifo.len() {
                    let idx = s.fifo_idx;
                    s.fifo[idx] = value as u32;
                    s.fifo_idx += 1;
                }
                s.fifo_process(&*self.mem);
            }
            _ => return,
        }
        self.irq.set((s.irq_status & s.irq_enable) != 0);
    }

    fn name(&self) -> &str {
        "aes"
    }
}

struct AesSecondary;

impl Mmio for AesSecondary {
    fn read(&self, _off: u64, _size: u8) -> u64 {
        0
    }

    fn write(&self, _off: u64, _value: u64, _size: u8) {}

    fn name(&self) -> &str {
        "aes2"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::Gic;

    struct VecMem {
        base: u64,
        data: Mutex<Vec<u8>>,
    }

    impl VecMem {
        fn new(base: u64, size: usize) -> Arc<Self> {
            Arc::new(Self {
                base,
                data: Mutex::new(vec![0u8; size]),
            })
        }

        fn slice(&self, pa: u64, len: usize) -> Vec<u8> {
            let off = (pa - self.base) as usize;
            self.data.lock().unwrap()[off..off + len].to_vec()
        }
    }

    impl GuestMem for VecMem {
        fn read(&self, pa: u64, buf: &mut [u8]) -> bool {
            let Some(off) = pa.checked_sub(self.base) else { return false };
            let off = off as usize;
            let data = self.data.lock().unwrap();
            if off.checked_add(buf.len()).is_none_or(|end| end > data.len()) {
                return false;
            }
            buf.copy_from_slice(&data[off..off + buf.len()]);
            true
        }

        fn write(&self, pa: u64, buf: &[u8]) -> bool {
            let Some(off) = pa.checked_sub(self.base) else { return false };
            let off = off as usize;
            let mut data = self.data.lock().unwrap();
            if off.checked_add(buf.len()).is_none_or(|end| end > data.len()) {
                return false;
            }
            data[off..off + buf.len()].copy_from_slice(buf);
            true
        }

        fn host_ptr(&self, _pa: u64, _len: u64) -> Option<*mut u8> {
            None
        }
    }

    fn push(aes: &Aes, word: u32) {
        aes.write(REG_FIFO, word as u64, 4);
    }

    #[test]
    fn fips197_aes128_ecb_and_flag_irq() {
        let base = 0x7000_0000u64;
        let mem = VecMem::new(base, 0x10000);
        let gic = Gic::new(1);
        let aes = Aes::new(mem.clone(), gic.line(50));

        // Reset values (matches Henge/QEMU).
        assert_eq!(aes.read(REG_STATUS, 4), 0x3f80);
        assert_eq!(aes.read(REG_Q_STATUS, 4), 2);
        assert_eq!(aes.secondary().read(0x0, 4), 0);

        // FIPS-197 Appendix C.1: AES-128, key 000102..0f, plaintext 00112233..ff.
        let src = base + 0x1000;
        let dst = base + 0x1100;
        let pt: [u8; 16] = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
            0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        ];
        let ct: [u8; 16] = [
            0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30,
            0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4, 0xc5, 0x5a,
        ];
        assert!(mem.write(src, &pt));

        // KEY: ctx 0, AES-128 (len bits=0), encrypt (bit 20), ECB (mode=0).
        push(&aes, (CMD_KEY << CMD_SHIFT) | (1 << 20));
        for i in 0..4u32 {
            push(&aes, 0x0302_0100u32 + 0x0404_0404 * i);
        }
        // DATA: 16 bytes, high address bits 0.
        push(&aes, (CMD_DATA << CMD_SHIFT) | 16);
        push(&aes, 0);
        push(&aes, src as u32);
        push(&aes, dst as u32);
        assert_eq!(mem.slice(dst, 16), ct);

        // Decrypt back to plaintext in-place (src == dst).
        push(&aes, CMD_KEY << CMD_SHIFT);
        for i in 0..4u32 {
            push(&aes, 0x0302_0100u32 + 0x0404_0404 * i);
        }
        push(&aes, (CMD_DATA << CMD_SHIFT) | 16);
        push(&aes, 0);
        push(&aes, dst as u32);
        push(&aes, dst as u32);
        assert_eq!(mem.slice(dst, 16), pt);

        // FLAG command with interrupt raises SPI 0x12 (INTID 50).
        aes.write(REG_IRQ_ENABLE, IRQ_FLAG as u64, 4);
        push(&aes, (CMD_FLAG << CMD_SHIFT) | (1 << 27) | 0x42);
        assert!(gic.spi_level(50));
        assert_eq!(aes.read(REG_FLAG_INFO, 4), 0x42);
        aes.write(REG_IRQ_STATUS, IRQ_FLAG as u64, 4);
        assert!(!gic.spi_level(50));
    }

    #[test]
    fn nist_aes128_cbc_store_iv_builtin_key_and_invalid_cmd() {
        // Test high >4 GiB physical addresses too (top bits packed in fifo[1]).
        let base = 0x1_0000_0000u64;
        let mem = VecMem::new(base, 0x10000);
        let gic = Gic::new(1);
        let aes = Aes::new(mem.clone(), gic.line(50));

        // NIST SP 800-38A F.2.1 CBC-AES128.Encrypt (2 blocks).
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6,
            0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let iv: [u8; 16] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
            0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
        ];
        let pt: [u8; 32] = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96,
            0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17, 0x2a,
            0xae, 0x2d, 0x8a, 0x57, 0x1e, 0x03, 0xac, 0x9c,
            0x9e, 0xb7, 0x6f, 0xac, 0x45, 0xaf, 0x8e, 0x51,
        ];
        let ct: [u8; 32] = [
            0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46,
            0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9, 0x19, 0x7d,
            0x50, 0x86, 0xcb, 0x9b, 0x50, 0x72, 0x19, 0xee,
            0x95, 0xdb, 0x11, 0x3a, 0x91, 0x76, 0x78, 0xb2,
        ];

        let src = base + 0x2000;
        let dst = base + 0x2100;
        let iv_out = base + 0x2200;
        assert!(mem.write(src, &pt));

        // Load IV into ctx 2.
        push(&aes, (CMD_IV << CMD_SHIFT) | (2 << 26));
        for chunk in iv.chunks_exact(4) {
            push(&aes, u32::from_le_bytes(chunk.try_into().unwrap()));
        }

        // STORE_IV from ctx 2 to iv_out (high byte of addr in cmd[7:0]).
        push(
            &aes,
            (CMD_STORE_IV << CMD_SHIFT) | (2 << 26) | (((iv_out >> 32) & 0xff) as u32),
        );
        push(&aes, iv_out as u32);
        assert_eq!(mem.slice(iv_out, 16), iv);

        // KEY: ctx 1, AES-128, encrypt, CBC (mode=1).
        push(&aes, (CMD_KEY << CMD_SHIFT) | (1 << 27) | (1 << 20) | (1 << 16));
        for chunk in key.chunks_exact(4) {
            push(&aes, u32::from_le_bytes(chunk.try_into().unwrap()));
        }

        // DATA: key_ctx=1, iv_ctx=2, 32 bytes; src_hi in bits 31..16, dst_hi in bits 15..0.
        let hi_word = ((((src >> 32) & 0xffff) << 16) | ((dst >> 32) & 0xffff)) as u32;
        push(&aes, (CMD_DATA << CMD_SHIFT) | (1 << 27) | (2 << 25) | 32);
        push(&aes, hi_word);
        push(&aes, src as u32);
        push(&aes, dst as u32);
        assert_eq!(mem.slice(dst, 32), ct);

        // CBC decrypt back.
        push(&aes, (CMD_KEY << CMD_SHIFT) | (1 << 27) | (1 << 16));
        for chunk in key.chunks_exact(4) {
            push(&aes, u32::from_le_bytes(chunk.try_into().unwrap()));
        }
        let dec = base + 0x2300;
        let hi_word = ((((dst >> 32) & 0xffff) << 16) | ((dec >> 32) & 0xffff)) as u32;
        push(&aes, (CMD_DATA << CMD_SHIFT) | (1 << 27) | (2 << 25) | 32);
        push(&aes, hi_word);
        push(&aes, dst as u32);
        push(&aes, dec as u32);
        assert_eq!(mem.slice(dec, 32), pt);

        // Built-in key selector 2 (AES-256 with key[0]=2) round-trips cleanly.
        push(&aes, (CMD_KEY << CMD_SHIFT) | (2 << 24) | (1 << 20));
        let hi_word = ((((src >> 32) & 0xffff) << 16) | ((dst >> 32) & 0xffff)) as u32;
        push(&aes, (CMD_DATA << CMD_SHIFT) | 16);
        push(&aes, hi_word);
        push(&aes, src as u32);
        push(&aes, dst as u32);
        assert_ne!(mem.slice(dst, 16), pt[..16]);

        push(&aes, (CMD_KEY << CMD_SHIFT) | (2 << 24));
        let hi_word = ((((dst >> 32) & 0xffff) << 16) | ((dec >> 32) & 0xffff)) as u32;
        push(&aes, (CMD_DATA << CMD_SHIFT) | 16);
        push(&aes, hi_word);
        push(&aes, dst as u32);
        push(&aes, dec as u32);
        assert_eq!(mem.slice(dec, 16), pt[..16]);

        // Invalid command sets IRQ_INVALID_CMD.
        aes.write(REG_IRQ_ENABLE, IRQ_INVALID_CMD as u64, 4);
        push(&aes, 0xf << CMD_SHIFT);
        assert_eq!(aes.read(REG_IRQ_STATUS, 4) & IRQ_INVALID_CMD as u64, IRQ_INVALID_CMD as u64);
        assert!(gic.spi_level(50));
    }
}
