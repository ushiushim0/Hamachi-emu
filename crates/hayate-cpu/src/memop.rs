//! Software emulation of a single AArch64 load/store instruction (the MMIO slow path).
//!
//! When translated code faults on device memory, the dispatcher invokes [`emulate`] with the
//! faulting guest instruction word, its guest PC, the full vCPU register state in [`Cpu`], and a
//! [`MemOps`] implementation that routes guest virtual accesses to RAM or devices.

use hayate_asm::dec::{AddrMode, AtomicOp, Insn, MemKind, MemOp};
use hayate_asm::MemExtend;

use crate::state::Cpu;

/// Where the emulated access goes. `va` is the guest virtual address; the implementation translates
/// and routes it (RAM or a device). Sizes: 1, 2, 4, 8, 16 bytes. Little-endian values.
pub trait MemOps {
    fn read(&mut self, va: u64, size: usize) -> Result<u128, MemFault>;
    fn write(&mut self, va: u64, size: usize, value: u128) -> Result<(), MemFault>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemFault {
    pub va: u64,
    pub write: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmuError {
    Unsupported(u32),
    Fault(MemFault),
}

impl From<MemFault> for EmuError {
    #[inline]
    fn from(f: MemFault) -> Self {
        Self::Fault(f)
    }
}

/// Execute the load/store `insn` (fetched from guest PC `pc`) on `cpu`: register reads/writes,
/// base writeback, sign/zero extension, SIMD&FP register writes (zeroing the upper bits of the
/// vector register for scalar loads). Does not advance `cpu.pc`. On a fault nothing is written back.
pub fn emulate(cpu: &mut Cpu, insn: u32, pc: u64, mem: &mut dyn MemOps) -> Result<(), EmuError> {
    let Insn::Mem(op) = hayate_asm::decode(insn) else {
        return Err(EmuError::Unsupported(insn));
    };

    match op.kind {
        MemKind::Prefetch { .. } => Ok(()),
        MemKind::Single | MemKind::Ordered { .. } => emu_single(cpu, &op, pc, mem),
        MemKind::Pair { .. } => emu_pair(cpu, &op, pc, mem),
        MemKind::Exclusive { pair: false } => emu_excl_single(cpu, &op, mem),
        MemKind::Exclusive { pair: true } => emu_excl_pair(cpu, &op, mem),
        MemKind::Atomic(aop) => emu_atomic(cpu, &op, aop, mem),
        MemKind::PacLoad { .. } | MemKind::SimdStruct(_) => Err(EmuError::Unsupported(insn)),
    }
}

#[inline]
fn read_base(cpu: &Cpu, rn: u8) -> u64 {
    if rn == 31 {
        cpu.sp
    } else {
        cpu.x[rn as usize]
    }
}

#[inline]
fn write_base(cpu: &mut Cpu, rn: u8, val: u64) {
    if rn == 31 {
        cpu.sp = val;
    } else {
        cpu.x[rn as usize] = val;
    }
}

#[inline]
fn read_gpr(cpu: &Cpu, r: u8) -> u64 {
    if r == 31 {
        0
    } else {
        cpu.x[r as usize]
    }
}

#[inline]
fn write_gpr(cpu: &mut Cpu, r: u8, val: u64) {
    if r < 31 {
        cpu.x[r as usize] = val;
    }
}

#[inline]
fn mask_u128(val: u128, size: usize) -> u128 {
    match size {
        1 => val & 0xff,
        2 => val & 0xffff,
        4 => val & 0xffff_ffff,
        8 => val & 0xffff_ffff_ffff_ffff,
        16 => val,
        _ => unreachable!("invalid access size {size}"),
    }
}

#[inline]
fn mask_u64(size: usize) -> u64 {
    match size {
        1 => 0xff,
        2 => 0xffff,
        4 => 0xffff_ffff,
        8 => u64::MAX,
        _ => unreachable!("invalid GPR access size {size}"),
    }
}

#[inline]
fn sign_extend_u64(val: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((val as i64) << shift) >> shift
}

#[inline]
fn extend_loaded_gpr(raw: u128, size: usize, signed: bool, dst_64: bool) -> u64 {
    if !signed {
        return mask_u128(raw, size) as u64;
    }
    let s64 = match size {
        1 => (raw as u8) as i8 as i64,
        2 => (raw as u16) as i16 as i64,
        4 => (raw as u32) as i32 as i64,
        _ => unreachable!("invalid signed load size {size}"),
    };
    if dst_64 {
        s64 as u64
    } else {
        // Sign-extend to 32-bit W register, zeroing upper 32 bits of the 64-bit register.
        (s64 as u32) as u64
    }
}

/// Compute `(effective_address, optional_writeback_value)`.
fn resolve_addr(cpu: &Cpu, op: &MemOp, pc: u64) -> (u64, Option<u64>) {
    match op.addr {
        AddrMode::Base => (read_base(cpu, op.rn.unwrap()), None),
        AddrMode::ImmOffset(off) => {
            let base = read_base(cpu, op.rn.unwrap());
            (base.wrapping_add(off as i64 as u64), None)
        }
        AddrMode::PreIndex(off) => {
            let base = read_base(cpu, op.rn.unwrap());
            let ea = base.wrapping_add(off as i64 as u64);
            (ea, Some(ea))
        }
        AddrMode::PostIndex(off) => {
            let base = read_base(cpu, op.rn.unwrap());
            let wb = base.wrapping_add(off as i64 as u64);
            (base, Some(wb))
        }
        AddrMode::RegOffset {
            rm, extend, shift, ..
        } => {
            let base = read_base(cpu, op.rn.unwrap());
            let idx = read_gpr(cpu, rm);
            let ext = match extend {
                MemExtend::Uxtw => (idx as u32) as u64,
                MemExtend::Lsl | MemExtend::Sxtx => idx,
                MemExtend::Sxtw => ((idx as u32) as i32 as i64) as u64,
            };
            let ea = base.wrapping_add(ext.wrapping_shl(shift as u32));
            (ea, None)
        }
        AddrMode::Literal(off) => (pc.wrapping_add(off as i64 as u64), None),
        AddrMode::PostIndexReg(_) => unreachable!("PostIndexReg is SIMD-structure only"),
    }
}

fn emu_single(cpu: &mut Cpu, op: &MemOp, pc: u64, mem: &mut dyn MemOps) -> Result<(), EmuError> {
    let (ea, wb) = resolve_addr(cpu, op, pc);
    let size = op.elem_size as usize;

    if op.is_load {
        let raw = mem.read(ea, size)?;
        if op.fp {
            cpu.v[op.rt as usize] = mask_u128(raw, size);
        } else {
            let val = extend_loaded_gpr(raw, size, op.signed, op.dst_64);
            write_gpr(cpu, op.rt, val);
        }
    } else {
        let val = if op.fp {
            mask_u128(cpu.v[op.rt as usize], size)
        } else {
            mask_u128(read_gpr(cpu, op.rt) as u128, size)
        };
        mem.write(ea, size, val)?;
    }

    if let (Some(rn), Some(wb_addr)) = (op.rn, wb) {
        write_base(cpu, rn, wb_addr);
    }
    Ok(())
}

fn emu_pair(cpu: &mut Cpu, op: &MemOp, pc: u64, mem: &mut dyn MemOps) -> Result<(), EmuError> {
    let (ea, wb) = resolve_addr(cpu, op, pc);
    let size = op.elem_size as usize;
    let ea2 = ea.wrapping_add(size as u64);
    let rt = op.rt;
    let rt2 = op.rt2.unwrap();

    if op.is_load {
        let raw1 = mem.read(ea, size)?;
        let raw2 = mem.read(ea2, size)?;
        if op.fp {
            cpu.v[rt as usize] = mask_u128(raw1, size);
            cpu.v[rt2 as usize] = mask_u128(raw2, size);
        } else {
            write_gpr(cpu, rt, extend_loaded_gpr(raw1, size, op.signed, op.dst_64));
            write_gpr(cpu, rt2, extend_loaded_gpr(raw2, size, op.signed, op.dst_64));
        }
    } else {
        let (v1, v2) = if op.fp {
            (
                mask_u128(cpu.v[rt as usize], size),
                mask_u128(cpu.v[rt2 as usize], size),
            )
        } else {
            (
                mask_u128(read_gpr(cpu, rt) as u128, size),
                mask_u128(read_gpr(cpu, rt2) as u128, size),
            )
        };
        mem.write(ea, size, v1)?;
        mem.write(ea2, size, v2)?;
    }

    if let (Some(rn), Some(wb_addr)) = (op.rn, wb) {
        write_base(cpu, rn, wb_addr);
    }
    Ok(())
}

fn emu_excl_single(cpu: &mut Cpu, op: &MemOp, mem: &mut dyn MemOps) -> Result<(), EmuError> {
    let ea = read_base(cpu, op.rn.unwrap());
    let size = op.elem_size as usize;

    if op.is_load {
        let raw = mem.read(ea, size)?;
        write_gpr(cpu, op.rt, mask_u128(raw, size) as u64);
    } else {
        let val = mask_u128(read_gpr(cpu, op.rt) as u128, size);
        mem.write(ea, size, val)?;
        write_gpr(cpu, op.rs.unwrap(), 0);
    }
    Ok(())
}

fn emu_excl_pair(cpu: &mut Cpu, op: &MemOp, mem: &mut dyn MemOps) -> Result<(), EmuError> {
    let ea = read_base(cpu, op.rn.unwrap());
    let size = op.elem_size as usize;
    let ea2 = ea.wrapping_add(size as u64);
    let rt = op.rt;
    let rt2 = op.rt2.unwrap();

    if op.is_load {
        let raw1 = mem.read(ea, size)?;
        let raw2 = mem.read(ea2, size)?;
        write_gpr(cpu, rt, mask_u128(raw1, size) as u64);
        write_gpr(cpu, rt2, mask_u128(raw2, size) as u64);
    } else {
        let v1 = mask_u128(read_gpr(cpu, rt) as u128, size);
        let v2 = mask_u128(read_gpr(cpu, rt2) as u128, size);
        mem.write(ea, size, v1)?;
        mem.write(ea2, size, v2)?;
        write_gpr(cpu, op.rs.unwrap(), 0);
    }
    Ok(())
}

fn emu_atomic(
    cpu: &mut Cpu,
    op: &MemOp,
    aop: AtomicOp,
    mem: &mut dyn MemOps,
) -> Result<(), EmuError> {
    let ea = read_base(cpu, op.rn.unwrap());
    let rs = op.rs.unwrap();
    let rt = op.rt;

    match aop {
        AtomicOp::Casp => {
            let elem_size = op.elem_size as usize;
            let total_size = elem_size * 2;
            let bits = (elem_size * 8) as u32;
            let elem_mask = mask_u64(elem_size);
            let rs2 = rs + 1;
            let rt2 = rt + 1;

            let cmp_lo = (read_gpr(cpu, rs) & elem_mask) as u128;
            let cmp_hi = (read_gpr(cpu, rs2) & elem_mask) as u128;
            let compare = cmp_lo | (cmp_hi << bits);

            let new_lo = (read_gpr(cpu, rt) & elem_mask) as u128;
            let new_hi = (read_gpr(cpu, rt2) & elem_mask) as u128;
            let new_val = new_lo | (new_hi << bits);

            let old = mask_u128(mem.read(ea, total_size)?, total_size);
            if old == compare {
                mem.write(ea, total_size, new_val)?;
            }
            write_gpr(cpu, rs, (old as u64) & elem_mask);
            write_gpr(cpu, rs2, ((old >> bits) as u64) & elem_mask);
            Ok(())
        }
        AtomicOp::Cas => {
            let size = op.elem_size as usize;
            let mask = mask_u64(size);
            let compare = read_gpr(cpu, rs) & mask;
            let new_val = read_gpr(cpu, rt) & mask;

            let old = mask_u128(mem.read(ea, size)?, size) as u64;
            if old == compare {
                mem.write(ea, size, new_val as u128)?;
            }
            write_gpr(cpu, rs, old);
            Ok(())
        }
        _ => {
            let size = op.elem_size as usize;
            let bits = (size * 8) as u32;
            let mask = mask_u64(size);
            let src = read_gpr(cpu, rs);

            let old = mask_u128(mem.read(ea, size)?, size) as u64;
            let new_val = match aop {
                AtomicOp::Add => old.wrapping_add(src) & mask,
                AtomicOp::Clr => (old & !src) & mask,
                AtomicOp::Eor => (old ^ src) & mask,
                AtomicOp::Set => (old | src) & mask,
                AtomicOp::Smax => {
                    let a = sign_extend_u64(old, bits);
                    let b = sign_extend_u64(src, bits);
                    (a.max(b) as u64) & mask
                }
                AtomicOp::Smin => {
                    let a = sign_extend_u64(old, bits);
                    let b = sign_extend_u64(src, bits);
                    (a.min(b) as u64) & mask
                }
                AtomicOp::Umax => old.max(src & mask),
                AtomicOp::Umin => old.min(src & mask),
                AtomicOp::Swp => src & mask,
                AtomicOp::Cas | AtomicOp::Casp => unreachable!(),
            };
            mem.write(ea, size, new_val as u128)?;
            write_gpr(cpu, rt, old);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use hayate_asm::enc;
    use hayate_asm::{MemExtend, B, D, H, Q, S, SP, W, WZR, X, XZR};

    use super::*;

    #[derive(Default)]
    struct TestMem {
        bytes: HashMap<u64, u8>,
        fault_reads: HashSet<u64>,
        fault_writes: HashSet<u64>,
        ops: Vec<(u64, usize, bool)>,
    }

    impl TestMem {
        fn store_le(&mut self, va: u64, size: usize, val: u128) {
            for i in 0..size {
                self.bytes
                    .insert(va.wrapping_add(i as u64), ((val >> (i * 8)) & 0xff) as u8);
            }
        }

        fn load_le(&self, va: u64, size: usize) -> u128 {
            let mut out = 0u128;
            for i in 0..size {
                let b = *self.bytes.get(&va.wrapping_add(i as u64)).unwrap_or(&0);
                out |= (b as u128) << (i * 8);
            }
            out
        }
    }

    impl MemOps for TestMem {
        fn read(&mut self, va: u64, size: usize) -> Result<u128, MemFault> {
            assert!(matches!(size, 1 | 2 | 4 | 8 | 16));
            self.ops.push((va, size, false));
            for i in 0..size {
                let a = va.wrapping_add(i as u64);
                if self.fault_reads.contains(&a) {
                    return Err(MemFault { va: a, write: false });
                }
            }
            Ok(self.load_le(va, size))
        }

        fn write(&mut self, va: u64, size: usize, value: u128) -> Result<(), MemFault> {
            assert!(matches!(size, 1 | 2 | 4 | 8 | 16));
            self.ops.push((va, size, true));
            for i in 0..size {
                let a = va.wrapping_add(i as u64);
                if self.fault_writes.contains(&a) {
                    return Err(MemFault { va: a, write: true });
                }
            }
            self.store_le(va, size, value);
            Ok(())
        }
    }

    // Hand-assembled helpers for encodings not exposed by `hayate_asm::enc`.

    fn enc_unpriv(size: u32, opc: u32, imm9: i16, rn: u8, rt: u8) -> u32 {
        (size << 30)
            | (0b111_0_00 << 24)
            | (opc << 22)
            | (((imm9 as u32) & 0x1ff) << 12)
            | (0b10 << 10)
            | ((rn as u32) << 5)
            | (rt as u32)
    }

    fn enc_ldapr(size: u32, rn: u8, rt: u8) -> u32 {
        (size << 30)
            | (0b111_0_00_1_0_1 << 21)
            | (31 << 16)
            | (1 << 15)
            | (0b100 << 12)
            | ((rn as u32) << 5)
            | (rt as u32)
    }

    fn enc_ldapur_stlur(size: u32, opc: u32, imm9: i16, rn: u8, rt: u8) -> u32 {
        (size << 30)
            | (0b011_0_01 << 24)
            | (opc << 22)
            | (((imm9 as u32) & 0x1ff) << 12)
            | ((rn as u32) << 5)
            | (rt as u32)
    }

    fn enc_excl_pair(
        is_64: bool,
        is_load: bool,
        ordered: bool,
        rs: u8,
        rt2: u8,
        rn: u8,
        rt: u8,
    ) -> u32 {
        let size = if is_64 { 0b11 } else { 0b10 };
        (size << 30)
            | (0b001000 << 24)
            | (u32::from(is_load) << 22)
            | (1 << 21)
            | ((rs as u32) << 16)
            | (u32::from(ordered) << 15)
            | ((rt2 as u32) << 10)
            | ((rn as u32) << 5)
            | (rt as u32)
    }

    fn enc_lse_rmw(size: u32, a: bool, r: bool, o3: bool, opc: u32, rs: u8, rn: u8, rt: u8) -> u32 {
        (size << 30)
            | (0b111_0_00 << 24)
            | (u32::from(a) << 23)
            | (u32::from(r) << 22)
            | (1 << 21)
            | ((rs as u32) << 16)
            | (u32::from(o3) << 15)
            | (opc << 12)
            | ((rn as u32) << 5)
            | (rt as u32)
    }

    fn enc_cas(size: u32, a: bool, r: bool, rs: u8, rn: u8, rt: u8) -> u32 {
        (size << 30)
            | (0b001000_1 << 23)
            | (u32::from(a) << 22)
            | (1 << 21)
            | ((rs as u32) << 16)
            | (u32::from(r) << 15)
            | (31 << 10)
            | ((rn as u32) << 5)
            | (rt as u32)
    }

    fn enc_casp(is_64: bool, a: bool, r: bool, rs: u8, rn: u8, rt: u8) -> u32 {
        let size = if is_64 { 0b01 } else { 0b00 };
        (size << 30)
            | (0b001000_0 << 23)
            | (u32::from(a) << 22)
            | (1 << 21)
            | ((rs as u32) << 16)
            | (u32::from(r) << 15)
            | (31 << 10)
            | ((rn as u32) << 5)
            | (rt as u32)
    }

    #[test]
    fn single_unsigned_offset_gpr_sizes_and_extensions() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        cpu.pc = 0x4000;
        cpu.x[1] = 0x1000;
        cpu.x[0] = u64::MAX;

        // Store/load 8-byte X
        cpu.x[2] = 0x1122_3344_5566_7788;
        emulate(&mut cpu, enc::str_uimm(X(2), X(1), 16).unwrap(), 0x4000, &mut mem).unwrap();
        emulate(&mut cpu, enc::ldr_uimm(X(0), X(1), 16).unwrap(), 0x4000, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x1122_3344_5566_7788);
        assert_eq!(cpu.pc, 0x4000);

        // Store/load 4-byte W (zero-extends to 64-bit, clearing upper 32 bits)
        cpu.x[0] = u64::MAX;
        cpu.x[2] = 0xFFFF_FFFF_89AB_CDEF;
        emulate(&mut cpu, enc::str_uimm(W(2), X(1), 8).unwrap(), 0x4000, &mut mem).unwrap();
        emulate(&mut cpu, enc::ldr_uimm(W(0), X(1), 8).unwrap(), 0x4000, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x0000_0000_89AB_CDEF);

        // LDRSW X (sign-extends 32-bit negative to 64-bit)
        emulate(&mut cpu, enc::ldrsw_uimm(X(0), X(1), 8).unwrap(), 0x4000, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFFFF_FFFF_89AB_CDEF);

        // Store/load 2-byte H: unsigned, signed to W (upper 32 cleared), signed to X
        cpu.x[2] = 0xDEAD_8001;
        emulate(&mut cpu, enc::strh_uimm(W(2), X(1), 2).unwrap(), 0x4000, &mut mem).unwrap();
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc::ldrh_uimm(W(0), X(1), 2).unwrap(), 0x4000, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x0000_0000_0000_8001);
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc::ldrsh_uimm(W(0), X(1), 2).unwrap(), 0x4000, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x0000_0000_FFFF_8001);
        cpu.x[0] = 0;
        emulate(&mut cpu, enc::ldrsh_uimm(X(0), X(1), 2).unwrap(), 0x4000, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFFFF_FFFF_FFFF_8001);

        // Store/load 1-byte B: unsigned, signed to W, signed to X
        cpu.x[2] = 0x1234_0085;
        emulate(&mut cpu, enc::strb_uimm(W(2), X(1), 1).unwrap(), 0x4000, &mut mem).unwrap();
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc::ldrb_uimm(W(0), X(1), 1).unwrap(), 0x4000, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x85);
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc::ldrsb_uimm(W(0), X(1), 1).unwrap(), 0x4000, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x0000_0000_FFFF_FF85);
        cpu.x[0] = 0;
        emulate(&mut cpu, enc::ldrsb_uimm(X(0), X(1), 1).unwrap(), 0x4000, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFFFF_FFFF_FFFF_FF85);
    }

    #[test]
    fn single_unscaled_pre_and_post_index() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        cpu.x[1] = 0x2000;

        // STUR / LDUR with negative unscaled offset
        cpu.x[2] = 0xCAFE_BABE_1234_5678;
        emulate(&mut cpu, enc::stur(X(2), X(1), -13).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(mem.load_le(0x2000 - 13, 8), 0xCAFE_BABE_1234_5678);
        emulate(&mut cpu, enc::ldur(X(3), X(1), -13).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[3], 0xCAFE_BABE_1234_5678);
        assert_eq!(cpu.x[1], 0x2000); // no writeback

        // LDURSB / LDURSH / LDURSW negative offsets
        mem.store_le(0x2000 - 1, 1, 0xFE);
        emulate(&mut cpu, enc::ldursb(X(4), X(1), -1).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[4], (-2i64) as u64);
        emulate(&mut cpu, enc::ldursb(W(4), X(1), -1).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[4], 0xFFFF_FFFE);

        // Pre-index STR/LDR
        cpu.x[1] = 0x3000;
        cpu.x[5] = 0xA5A5_5A5A_1111_2222;
        emulate(&mut cpu, enc::str_pre(X(5), X(1), -8).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[1], 0x2FF8);
        assert_eq!(mem.load_le(0x2FF8, 8), 0xA5A5_5A5A_1111_2222);

        // Post-index LDR
        emulate(&mut cpu, enc::ldr_post(X(6), X(1), 16).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[6], 0xA5A5_5A5A_1111_2222);
        assert_eq!(cpu.x[1], 0x3008);

        // Pre-index fault must NOT write back Rn or Rt
        mem.fault_reads.insert(0x3010);
        cpu.x[7] = 0xDEAD;
        let err = emulate(&mut cpu, enc::ldr_pre(X(7), X(1), 8).unwrap(), 0, &mut mem);
        assert_eq!(err, Err(EmuError::Fault(MemFault { va: 0x3010, write: false })));
        assert_eq!(cpu.x[1], 0x3008);
        assert_eq!(cpu.x[7], 0xDEAD);

        // Post-index write fault must NOT write back Rn
        mem.fault_writes.insert(0x3008);
        let err = emulate(&mut cpu, enc::str_post(X(5), X(1), 8).unwrap(), 0, &mut mem);
        assert_eq!(err, Err(EmuError::Fault(MemFault { va: 0x3008, write: true })));
        assert_eq!(cpu.x[1], 0x3008);
    }

    #[test]
    fn single_register_offset_extends_and_scaling() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        cpu.x[1] = 0x10000;

        // UXTW unscaled & scaled (upper 32 bits ignored, shift after 64-bit zero-extend)
        cpu.x[2] = 0xFFFF_FFFF_0000_0003;
        mem.store_le(0x10003, 8, 0x1111);
        mem.store_le(0x10018, 8, 0x2222);
        emulate(&mut cpu, enc::ldr_reg(X(0), X(1), W(2), MemExtend::Uxtw, false).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x1111);
        emulate(&mut cpu, enc::ldr_reg(X(0), X(1), W(2), MemExtend::Uxtw, true).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x2222);

        // LSL unscaled & scaled
        cpu.x[2] = 5;
        mem.store_le(0x10005, 4, 0x3333_4444);
        mem.store_le(0x10014, 4, 0x5555_6666);
        emulate(&mut cpu, enc::ldr_reg(W(0), X(1), X(2), MemExtend::Lsl, false).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x3333_4444);
        emulate(&mut cpu, enc::ldr_reg(W(0), X(1), X(2), MemExtend::Lsl, true).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x5555_6666);

        // SXTW negative 32-bit index (upper 32 bits ignored)
        cpu.x[2] = 0x1234_5678_FFFF_FFFE; // low 32 = -2
        mem.store_le(0x10000 - 2, 2, 0x8002);
        mem.store_le(0x10000 - 4, 2, 0x8004);
        emulate(&mut cpu, enc::ldrsh_reg(X(0), X(1), W(2), MemExtend::Sxtw, false).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFFFF_FFFF_FFFF_8002);
        emulate(&mut cpu, enc::ldrsh_reg(X(0), X(1), W(2), MemExtend::Sxtw, true).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFFFF_FFFF_FFFF_8004);

        // SXTX negative 64-bit index scaled for Q (16B -> shift 4)
        cpu.x[2] = (-2i64) as u64;
        let qval = 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210u128;
        mem.store_le(0x10000 - 32, 16, qval);
        emulate(&mut cpu, enc::ldr_reg(Q(7), X(1), X(2), MemExtend::Sxtx, true).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.v[7], qval);

        // Rm == 31 is XZR/WZR (= 0), NOT SP!
        cpu.sp = 0x9999_0000;
        mem.store_le(0x10000, 8, 0xFACE_B00C);
        emulate(&mut cpu, enc::ldr_reg(X(0), X(1), XZR, MemExtend::Lsl, true).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFACE_B00C);
    }

    #[test]
    fn literal_loads_and_prefetch_noop() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        let pc = 0x8000u64;

        mem.store_le(pc + 64, 4, 0x8000_0001);
        mem.store_le(pc - 16, 8, 0x0102_0304_0506_0708);
        mem.store_le(pc + 32, 16, 0xAAAA_BBBB_CCCC_DDDD_1111_2222_3333_4444);

        // LDR W literal (zero-extends)
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc::ldr_lit(W(0), 64).unwrap(), pc, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x0000_0000_8000_0001);

        // LDRSW X literal (sign-extends)
        emulate(&mut cpu, enc::ldrsw_lit(X(1), 64).unwrap(), pc, &mut mem).unwrap();
        assert_eq!(cpu.x[1], 0xFFFF_FFFF_8000_0001);

        // LDR X literal with negative offset
        emulate(&mut cpu, enc::ldr_lit(X(2), -16).unwrap(), pc, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0x0102_0304_0506_0708);

        // LDR S/D/Q literal (zeroes upper bits for S and D)
        cpu.v[3] = u128::MAX;
        emulate(&mut cpu, enc::ldr_lit(S(3), 64).unwrap(), pc, &mut mem).unwrap();
        assert_eq!(cpu.v[3], 0x8000_0001);

        cpu.v[4] = u128::MAX;
        emulate(&mut cpu, enc::ldr_lit(D(4), -16).unwrap(), pc, &mut mem).unwrap();
        assert_eq!(cpu.v[4], 0x0102_0304_0506_0708);

        emulate(&mut cpu, enc::ldr_lit(Q(31), 32).unwrap(), pc, &mut mem).unwrap();
        assert_eq!(cpu.v[31], 0xAAAA_BBBB_CCCC_DDDD_1111_2222_3333_4444);

        // PRFM literal / uimm / reg / PRFUM are all no-ops (even if target address would fault)
        let prev_ops = mem.ops.len();
        mem.fault_reads.insert(pc + 128);
        // PRFM PLDL1KEEP, #128 (literal): opc=11, 011, V=0, 00, imm19=32, prfop=0
        let prfm_lit = (0b11 << 30) | (0b011000 << 24) | (32 << 5);
        emulate(&mut cpu, prfm_lit, pc, &mut mem).unwrap();
        // PRFM PLDL1KEEP, [X0, #8] (uimm)
        emulate(&mut cpu, 0xF980_0400, pc, &mut mem).unwrap();
        // PRFM PLDL1KEEP, [X0, X1] (reg offset)
        emulate(&mut cpu, 0xF8A1_6800, pc, &mut mem).unwrap();
        // PRFUM PLDL1KEEP, [X0, #-8] (unscaled)
        emulate(&mut cpu, 0xF89F_8000, pc, &mut mem).unwrap();
        assert_eq!(mem.ops.len(), prev_ops);
    }

    #[test]
    fn unprivileged_ldtr_sttr_family() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        cpu.x[1] = 0x5000;

        // STTR X2, [X1, #-8] / LDTR X0, [X1, #-8]
        cpu.x[2] = 0xABCD_EF01_2345_6789;
        emulate(&mut cpu, enc_unpriv(0b11, 0b00, -8, 1, 2), 0, &mut mem).unwrap();
        emulate(&mut cpu, enc_unpriv(0b11, 0b01, -8, 1, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xABCD_EF01_2345_6789);

        // STTRB / LDTRB / LDTRSB (W & X)
        cpu.x[2] = 0x90;
        emulate(&mut cpu, enc_unpriv(0b00, 0b00, 3, 1, 2), 0, &mut mem).unwrap();
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc_unpriv(0b00, 0b01, 3, 1, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x90);
        emulate(&mut cpu, enc_unpriv(0b00, 0b11, 3, 1, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x0000_0000_FFFF_FF90);
        emulate(&mut cpu, enc_unpriv(0b00, 0b10, 3, 1, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFFFF_FFFF_FFFF_FF90);

        // STTRH / LDTRH / LDTRSH (W & X)
        cpu.x[2] = 0x8010;
        emulate(&mut cpu, enc_unpriv(0b01, 0b00, 4, 1, 2), 0, &mut mem).unwrap();
        emulate(&mut cpu, enc_unpriv(0b01, 0b01, 4, 1, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x8010);
        emulate(&mut cpu, enc_unpriv(0b01, 0b11, 4, 1, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x0000_0000_FFFF_8010);
        emulate(&mut cpu, enc_unpriv(0b01, 0b10, 4, 1, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFFFF_FFFF_FFFF_8010);

        // STTR W / LDTR W / LDTRSW X
        cpu.x[2] = 0x8000_1234;
        emulate(&mut cpu, enc_unpriv(0b10, 0b00, 8, 1, 2), 0, &mut mem).unwrap();
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc_unpriv(0b10, 0b01, 8, 1, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x0000_0000_8000_1234);
        emulate(&mut cpu, enc_unpriv(0b10, 0b10, 8, 1, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFFFF_FFFF_8000_1234);
    }

    #[test]
    fn single_simd_fp_all_sizes_zero_upper_bits() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        cpu.sp = 0x6000;

        // B (1B)
        cpu.v[0] = 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FF5A;
        emulate(&mut cpu, enc::str_uimm(B(0), SP, 1).unwrap(), 0, &mut mem).unwrap();
        cpu.v[1] = u128::MAX;
        emulate(&mut cpu, enc::ldr_uimm(B(1), SP, 1).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.v[1], 0x5A);

        // H (2B)
        cpu.v[2] = 0xFFFF_FFFF_ABCD;
        emulate(&mut cpu, enc::stur(H(2), SP, -2).unwrap(), 0, &mut mem).unwrap();
        cpu.v[3] = u128::MAX;
        emulate(&mut cpu, enc::ldur(H(3), SP, -2).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.v[3], 0xABCD);

        // S (4B) pre-index with SP writeback
        cpu.v[4] = 0x9999_0000_1234_5678;
        emulate(&mut cpu, enc::str_pre(S(4), SP, -4).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.sp, 0x5FFC);
        cpu.v[5] = u128::MAX;
        emulate(&mut cpu, enc::ldr_post(S(5), SP, 4).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.v[5], 0x1234_5678);
        assert_eq!(cpu.sp, 0x6000);

        // D (8B)
        cpu.v[6] = 0xFFFF_0000_1122_3344_5566_7788u128;
        emulate(&mut cpu, enc::str_uimm(D(6), SP, 8).unwrap(), 0, &mut mem).unwrap();
        cpu.v[7] = u128::MAX;
        emulate(&mut cpu, enc::ldr_uimm(D(7), SP, 8).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.v[7], 0x1122_3344_5566_7788);

        // Q (16B) using V31
        let q = 0xDEAD_BEEF_CAFE_BABE_0123_4567_89AB_CDEFu128;
        cpu.v[31] = q;
        emulate(&mut cpu, enc::str_uimm(Q(31), SP, 16).unwrap(), 0, &mut mem).unwrap();
        cpu.v[30] = 0;
        emulate(&mut cpu, enc::ldr_uimm(Q(30), SP, 16).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.v[30], q);
    }

    #[test]
    fn reg31_sp_base_and_xzr_data() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        cpu.sp = 0x7000;

        // STR XZR, [SP, #-8]! -> stores 0 at 0x6FF8 and updates SP to 0x6FF8
        mem.store_le(0x6FF8, 8, 0xFFFF_FFFF_FFFF_FFFF);
        emulate(&mut cpu, enc::str_pre(XZR, SP, -8).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.sp, 0x6FF8);
        assert_eq!(mem.load_le(0x6FF8, 8), 0);

        // LDR XZR, [SP], #8 -> reads 0x6FF8, discards into XZR, updates SP to 0x7000
        mem.store_le(0x6FF8, 8, 0x1234_5678_9ABC_DEF0);
        emulate(&mut cpu, enc::ldr_post(XZR, SP, 8).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.sp, 0x7000);

        // STRB WZR, [SP] -> stores 0 byte
        mem.store_le(0x7000, 1, 0xAA);
        emulate(&mut cpu, enc::strb_uimm(WZR, SP, 0).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(mem.load_le(0x7000, 1), 0);
    }

    #[test]
    fn pair_gpr_and_simd_all_modes_and_fault_rollback() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        cpu.sp = 0x9000;

        // STP X pre-index with SP
        cpu.x[1] = 0x1111_2222_3333_4444;
        cpu.x[2] = 0x5555_6666_7777_8888;
        emulate(&mut cpu, enc::stp_pre(X(1), X(2), SP, -16).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.sp, 0x8FF0);
        assert_eq!(mem.load_le(0x8FF0, 8), cpu.x[1] as u128);
        assert_eq!(mem.load_le(0x8FF8, 8), cpu.x[2] as u128);

        // LDP X post-index with SP
        emulate(&mut cpu, enc::ldp_post(X(3), X(4), SP, 16).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.sp, 0x9000);
        assert_eq!(cpu.x[3], 0x1111_2222_3333_4444);
        assert_eq!(cpu.x[4], 0x5555_6666_7777_8888);

        // STP/LDP W (zero-extends) & LDPSW (sign-extends)
        cpu.x[5] = 0xFFFF_FFFF_8000_0001;
        cpu.x[6] = 0xFFFF_FFFF_7FFF_FFFF;
        emulate(&mut cpu, enc::stp(W(5), W(6), SP, 8).unwrap(), 0, &mut mem).unwrap();
        cpu.x[7] = u64::MAX;
        cpu.x[8] = u64::MAX;
        emulate(&mut cpu, enc::ldp(W(7), W(8), SP, 8).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[7], 0x0000_0000_8000_0001);
        assert_eq!(cpu.x[8], 0x0000_0000_7FFF_FFFF);

        emulate(&mut cpu, enc::ldpsw(X(7), X(8), SP, 8).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[7], 0xFFFF_FFFF_8000_0001);
        assert_eq!(cpu.x[8], 0x0000_0000_7FFF_FFFF);

        // LDPSW pre/post writeback
        cpu.x[9] = 0x9000;
        emulate(&mut cpu, enc::ldpsw_pre(X(7), X(8), X(9), 8).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[9], 0x9008);
        assert_eq!(cpu.x[7], 0xFFFF_FFFF_8000_0001);
        emulate(&mut cpu, enc::ldpsw_post(X(7), XZR, X(9), -8).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[9], 0x9000);

        // LDNP / STNP (GPR W/X + SIMD S/D/Q)
        cpu.x[13] = 0xDEAD_BEEF_1234_5678;
        cpu.x[14] = 0xCAFE_BABE_9ABC_DEF0;
        emulate(&mut cpu, enc::stnp(W(13), W(14), SP, 48).unwrap(), 0, &mut mem).unwrap();
        cpu.x[15] = u64::MAX;
        cpu.x[16] = u64::MAX;
        emulate(&mut cpu, enc::ldnp(W(15), W(16), SP, 48).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[15], 0x1234_5678);
        assert_eq!(cpu.x[16], 0x9ABC_DEF0);

        emulate(&mut cpu, enc::stnp(X(13), XZR, SP, 64).unwrap(), 0, &mut mem).unwrap();
        cpu.x[15] = 0;
        cpu.x[16] = u64::MAX;
        emulate(&mut cpu, enc::ldnp(X(15), X(16), SP, 64).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[15], 0xDEAD_BEEF_1234_5678);
        assert_eq!(cpu.x[16], 0);

        cpu.v[1] = 0xAAAA_BBBB_1111_2222;
        cpu.v[2] = 0xCCCC_DDDD_3333_4444;
        emulate(&mut cpu, enc::stnp(S(1), S(2), SP, 16).unwrap(), 0, &mut mem).unwrap();
        cpu.v[3] = u128::MAX;
        cpu.v[4] = u128::MAX;
        emulate(&mut cpu, enc::ldnp(S(3), S(4), SP, 16).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.v[3], 0x1111_2222);
        assert_eq!(cpu.v[4], 0x3333_4444);

        emulate(&mut cpu, enc::stnp(D(1), D(2), SP, 32).unwrap(), 0, &mut mem).unwrap();
        cpu.v[5] = u128::MAX;
        cpu.v[6] = u128::MAX;
        emulate(&mut cpu, enc::ldnp(D(5), D(6), SP, 32).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.v[5], 0xAAAA_BBBB_1111_2222);
        assert_eq!(cpu.v[6], 0xCCCC_DDDD_3333_4444);

        let nq1 = 0x0102_0304_0506_0708_090A_0B0C_0D0E_0F10u128;
        let nq2 = 0x1112_1314_1516_1718_191A_1B1C_1D1E_1F20u128;
        cpu.v[20] = nq1;
        cpu.v[21] = nq2;
        emulate(&mut cpu, enc::stnp(Q(20), Q(21), SP, 96).unwrap(), 0, &mut mem).unwrap();
        emulate(&mut cpu, enc::ldnp(Q(22), Q(23), SP, 96).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.v[22], nq1);
        assert_eq!(cpu.v[23], nq2);

        // Q pair (32 bytes total = two 16-byte accesses) with pre/post writeback
        let q1 = 0x1111_2222_3333_4444_5555_6666_7777_8888u128;
        let q2 = 0x9999_AAAA_BBBB_CCCC_DDDD_EEEE_FFFF_0000u128;
        cpu.v[30] = q1;
        cpu.v[31] = q2;
        emulate(&mut cpu, enc::stp_pre(Q(30), Q(31), SP, -32).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.sp, 0x8FE0);
        cpu.v[10] = 0;
        cpu.v[11] = 0;
        emulate(&mut cpu, enc::ldp_post(Q(10), Q(11), SP, 32).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.sp, 0x9000);
        assert_eq!(cpu.v[10], q1);
        assert_eq!(cpu.v[11], q2);

        // Fault on 2nd read of LDP must NOT modify Rt, Rt2, or Rn!
        cpu.x[10] = 0x9000;
        cpu.x[11] = 0xAAAA;
        cpu.x[12] = 0xBBBB;
        mem.fault_reads.insert(0x9008);
        let err = emulate(&mut cpu, enc::ldp_post(X(11), X(12), X(10), 16).unwrap(), 0, &mut mem);
        assert_eq!(err, Err(EmuError::Fault(MemFault { va: 0x9008, write: false })));
        assert_eq!(cpu.x[10], 0x9000);
        assert_eq!(cpu.x[11], 0xAAAA);
        assert_eq!(cpu.x[12], 0xBBBB);
    }

    #[test]
    fn ordered_ldar_stlr_ldapr_ldapur_stlur() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        cpu.sp = 0xA000;

        // STLRB/LDARB, STLRH/LDARH, STLR/LDAR W & X
        cpu.x[1] = 0x1234_5678_9ABC_DEF5;
        emulate(&mut cpu, enc::stlrb(W(1), SP).unwrap(), 0, &mut mem).unwrap();
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc::ldarb(W(0), SP).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xF5);

        emulate(&mut cpu, enc::stlrh(W(1), SP).unwrap(), 0, &mut mem).unwrap();
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc::ldarh(W(0), SP).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xDEF5);

        emulate(&mut cpu, enc::stlr(W(1), SP).unwrap(), 0, &mut mem).unwrap();
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc::ldar(W(0), SP).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x9ABC_DEF5);

        emulate(&mut cpu, enc::stlr(X(1), SP).unwrap(), 0, &mut mem).unwrap();
        cpu.x[0] = 0;
        emulate(&mut cpu, enc::ldar(X(0), SP).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x1234_5678_9ABC_DEF5);

        // LDAPR (B, H, W, X)
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc_ldapr(0b00, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xF5);
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc_ldapr(0b01, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xDEF5);
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc_ldapr(0b10, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x9ABC_DEF5);
        cpu.x[0] = 0;
        emulate(&mut cpu, enc_ldapr(0b11, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x1234_5678_9ABC_DEF5);

        // STLUR / LDAPUR (all sizes: B, H, W, X, plus signed variants with negative unscaled imm9)
        cpu.x[2] = 0x1122_3344_8000_8080;
        emulate(&mut cpu, enc_ldapur_stlur(0b00, 0b00, -1, 31, 2), 0, &mut mem).unwrap();
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc_ldapur_stlur(0b00, 0b01, -1, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x80);

        emulate(&mut cpu, enc_ldapur_stlur(0b01, 0b00, -2, 31, 2), 0, &mut mem).unwrap();
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc_ldapur_stlur(0b01, 0b01, -2, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x8080);

        emulate(&mut cpu, enc_ldapur_stlur(0b11, 0b00, -16, 31, 2), 0, &mut mem).unwrap();
        cpu.x[0] = 0;
        emulate(&mut cpu, enc_ldapur_stlur(0b11, 0b01, -16, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x1122_3344_8000_8080);

        emulate(&mut cpu, enc_ldapur_stlur(0b10, 0b00, -4, 31, 2), 0, &mut mem).unwrap();
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc_ldapur_stlur(0b10, 0b01, -4, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x0000_0000_8000_8080);
        // LDAPURSW X
        emulate(&mut cpu, enc_ldapur_stlur(0b10, 0b10, -4, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFFFF_FFFF_8000_8080);
        // LDAPURSB W & X on low byte 0x80
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc_ldapur_stlur(0b00, 0b11, -4, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x0000_0000_FFFF_FF80);
        emulate(&mut cpu, enc_ldapur_stlur(0b00, 0b10, -4, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFFFF_FFFF_FFFF_FF80);
        // LDAPURSH W & X on low halfword 0x8080
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc_ldapur_stlur(0b01, 0b11, -4, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x0000_0000_FFFF_8080);
        emulate(&mut cpu, enc_ldapur_stlur(0b01, 0b10, -4, 31, 0), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xFFFF_FFFF_FFFF_8080);
    }

    #[test]
    fn exclusive_single_and_pair() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        cpu.x[1] = 0xB000;

        // STXR/LDXR/LDAXR/STLXR (B, H, W, X)
        cpu.x[2] = 0xF0E1_D2C3_B4A5_9687;
        cpu.x[3] = u64::MAX;
        emulate(&mut cpu, enc::stxrb(W(3), W(2), X(1)).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[3], 0); // status = 0 (upper 32 bits cleared too)
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc::ldxrb(W(0), X(1)).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x87);

        cpu.x[3] = 1;
        emulate(&mut cpu, enc::stlxrh(W(3), W(2), X(1)).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[3], 0);
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc::ldaxrh(W(0), X(1)).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0x9687);

        cpu.x[3] = 99;
        emulate(&mut cpu, enc::stxr(W(3), W(2), X(1)).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[3], 0);
        cpu.x[0] = u64::MAX;
        emulate(&mut cpu, enc::ldxr(W(0), X(1)).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xB4A5_9687);

        cpu.x[3] = 99;
        emulate(&mut cpu, enc::stlxr(W(3), X(2), X(1)).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[3], 0);
        emulate(&mut cpu, enc::ldaxr(X(0), X(1)).unwrap(), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[0], 0xF0E1_D2C3_B4A5_9687);

        // Status reg WZR discards status cleanly; write fault does NOT modify Ws
        emulate(&mut cpu, enc::stxr(WZR, W(2), X(1)).unwrap(), 0, &mut mem).unwrap();
        mem.fault_writes.insert(0xB000);
        cpu.x[3] = 7;
        let err = emulate(&mut cpu, enc::stxr(W(3), X(2), X(1)).unwrap(), 0, &mut mem);
        assert_eq!(err, Err(EmuError::Fault(MemFault { va: 0xB000, write: true })));
        assert_eq!(cpu.x[3], 7);
        mem.fault_writes.clear();

        // Exclusive pair: STXP / LDXP / STLXP / LDAXP (32-bit and 64-bit)
        cpu.x[4] = 0x1111_2222_3333_4444;
        cpu.x[5] = 0x5555_6666_7777_8888;
        cpu.x[6] = 42;
        emulate(&mut cpu, enc_excl_pair(true, false, true, 6, 5, 1, 4), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[6], 0);
        emulate(&mut cpu, enc_excl_pair(true, true, true, 31, 8, 1, 7), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[7], 0x1111_2222_3333_4444);
        assert_eq!(cpu.x[8], 0x5555_6666_7777_8888);

        // 32-bit pair (zero-extends)
        cpu.x[6] = 1;
        emulate(&mut cpu, enc_excl_pair(false, false, false, 6, 5, 1, 4), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[6], 0);
        cpu.x[7] = u64::MAX;
        cpu.x[8] = u64::MAX;
        emulate(&mut cpu, enc_excl_pair(false, true, false, 31, 8, 1, 7), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[7], 0x3333_4444);
        assert_eq!(cpu.x[8], 0x7777_8888);

        // LDXP fault on 2nd element leaves Rt and Rt2 unchanged
        mem.fault_reads.insert(0xB008);
        cpu.x[7] = 0x1234;
        cpu.x[8] = 0x5678;
        let err = emulate(&mut cpu, enc_excl_pair(true, true, false, 31, 8, 1, 7), 0, &mut mem);
        assert_eq!(err, Err(EmuError::Fault(MemFault { va: 0xB008, write: false })));
        assert_eq!(cpu.x[7], 0x1234);
        assert_eq!(cpu.x[8], 0x5678);

        // STXP fault on 2nd element leaves status reg Ws unchanged
        mem.fault_writes.insert(0xB008);
        cpu.x[6] = 55;
        let err = emulate(&mut cpu, enc_excl_pair(true, false, false, 6, 5, 1, 4), 0, &mut mem);
        assert_eq!(err, Err(EmuError::Fault(MemFault { va: 0xB008, write: true })));
        assert_eq!(cpu.x[6], 55);
    }

    #[test]
    fn lse_atomics_rmw_all_ops_and_sizes() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        cpu.sp = 0xC000;

        // LDADD (8B, A=1, R=1)
        mem.store_le(0xC000, 8, 100);
        cpu.x[1] = 25;
        emulate(&mut cpu, enc_lse_rmw(0b11, true, true, false, 0b000, 1, 31, 2), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 100);
        assert_eq!(mem.load_le(0xC000, 8), 125);

        // STADD alias (Rt = 31 -> XZR, does not touch SP)
        emulate(&mut cpu, enc_lse_rmw(0b11, false, true, false, 0b000, 1, 31, 31), 0, &mut mem).unwrap();
        assert_eq!(cpu.sp, 0xC000);
        assert_eq!(mem.load_le(0xC000, 8), 150);

        // LDCLR (4B)
        mem.store_le(0xC000, 4, 0xFF00_F0F0);
        cpu.x[1] = 0x0F00_00F0;
        cpu.x[2] = u64::MAX;
        emulate(&mut cpu, enc_lse_rmw(0b10, false, false, false, 0b001, 1, 31, 2), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0xFF00_F0F0);
        assert_eq!(mem.load_le(0xC000, 4), 0xF000_F000);

        // LDEOR (2B)
        mem.store_le(0xC000, 2, 0xAAAA);
        cpu.x[1] = 0x0F0F;
        emulate(&mut cpu, enc_lse_rmw(0b01, true, false, false, 0b010, 1, 31, 2), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0xAAAA);
        assert_eq!(mem.load_le(0xC000, 2), 0xA5A5);

        // LDSET (1B)
        mem.store_le(0xC000, 1, 0x10);
        cpu.x[1] = 0x05;
        emulate(&mut cpu, enc_lse_rmw(0b00, false, true, false, 0b011, 1, 31, 2), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0x10);
        assert_eq!(mem.load_le(0xC000, 1), 0x15);

        // LDSMAX / LDSMIN (1B signed: -2 = 0xFE vs +1 = 0x01)
        mem.store_le(0xC000, 1, 0xFE);
        cpu.x[1] = 0x01;
        emulate(&mut cpu, enc_lse_rmw(0b00, false, false, false, 0b100, 1, 31, 2), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0xFE); // old value zero-extended
        assert_eq!(mem.load_le(0xC000, 1), 0x01); // max(-2, 1) = 1

        cpu.x[1] = 0xFE; // -2
        emulate(&mut cpu, enc_lse_rmw(0b00, false, false, false, 0b101, 1, 31, 2), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0x01);
        assert_eq!(mem.load_le(0xC000, 1), 0xFE); // min(1, -2) = -2

        // LDUMAX / LDUMIN (1B unsigned: 0xFE > 0x01)
        cpu.x[1] = 0x01;
        emulate(&mut cpu, enc_lse_rmw(0b00, false, false, false, 0b110, 1, 31, 2), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0xFE);
        assert_eq!(mem.load_le(0xC000, 1), 0xFE); // umax(254, 1) = 254

        emulate(&mut cpu, enc_lse_rmw(0b00, false, false, false, 0b111, 1, 31, 2), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0xFE);
        assert_eq!(mem.load_le(0xC000, 1), 0x01); // umin(254, 1) = 1

        // LDSMAX/LDSMIN on 4B & 8B negative values
        mem.store_le(0xC000, 4, 0xFFFF_FFF0); // -16i32
        cpu.x[1] = 0x0000_0005; // +5i32
        emulate(&mut cpu, enc_lse_rmw(0b10, false, false, false, 0b100, 1, 31, 2), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0xFFFF_FFF0);
        assert_eq!(mem.load_le(0xC000, 4), 5);

        mem.store_le(0xC000, 8, (-100i64) as u64 as u128);
        cpu.x[1] = (-200i64) as u64;
        emulate(&mut cpu, enc_lse_rmw(0b11, false, false, false, 0b101, 1, 31, 2), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], (-100i64) as u64);
        assert_eq!(mem.load_le(0xC000, 8), (-200i64) as u64 as u128);

        // SWPB, SWPH, SWP W, SWP X (including Rs == Rt)
        mem.store_le(0xC000, 1, 0xAB);
        cpu.x[5] = 0xFF34;
        cpu.x[6] = u64::MAX;
        emulate(&mut cpu, enc_lse_rmw(0b00, false, false, true, 0b000, 5, 31, 6), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[6], 0xAB);
        assert_eq!(mem.load_le(0xC000, 1), 0x34);

        mem.store_le(0xC000, 2, 0xBEEF);
        cpu.x[5] = 0xCAFE;
        cpu.x[6] = u64::MAX;
        emulate(&mut cpu, enc_lse_rmw(0b01, false, false, true, 0b000, 5, 31, 6), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[6], 0xBEEF);
        assert_eq!(mem.load_le(0xC000, 2), 0xCAFE);

        mem.store_le(0xC000, 4, 0x1122_3344);
        cpu.x[5] = 0x5566_7788;
        cpu.x[6] = u64::MAX;
        emulate(&mut cpu, enc_lse_rmw(0b10, false, false, true, 0b000, 5, 31, 6), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[6], 0x1122_3344);
        assert_eq!(mem.load_le(0xC000, 4), 0x5566_7788);

        mem.store_le(0xC000, 8, 0xAAAA_BBBB_CCCC_DDDD);
        cpu.x[5] = 0x1234_5678_9ABC_DEF0;
        emulate(&mut cpu, enc_lse_rmw(0b11, true, true, true, 0b000, 5, 31, 5), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[5], 0xAAAA_BBBB_CCCC_DDDD);
        assert_eq!(mem.load_le(0xC000, 8), 0x1234_5678_9ABC_DEF0);

        // Write fault on RMW leaves Rt untouched
        mem.fault_writes.insert(0xC000);
        cpu.x[6] = 0xBEEF;
        let err = emulate(&mut cpu, enc_lse_rmw(0b11, false, false, false, 0b000, 5, 31, 6), 0, &mut mem);
        assert_eq!(err, Err(EmuError::Fault(MemFault { va: 0xC000, write: true })));
        assert_eq!(cpu.x[6], 0xBEEF);
    }

    #[test]
    fn lse_cas_and_casp() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();
        cpu.x[1] = 0xD000;

        // CASB match
        mem.store_le(0xD000, 1, 0x42);
        cpu.x[2] = 0xFFFF_FFFF_FFFF_FF42; // low byte matches 0x42
        cpu.x[3] = 0x99;
        emulate(&mut cpu, enc_cas(0b00, true, true, 2, 1, 3), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0x42); // zero-extended old value
        assert_eq!(mem.load_le(0xD000, 1), 0x99);

        // CASB mismatch -> must NOT perform a write
        let ops_before = mem.ops.len();
        cpu.x[2] = 0x11;
        cpu.x[3] = 0x77;
        emulate(&mut cpu, enc_cas(0b00, false, false, 2, 1, 3), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0x99);
        assert_eq!(mem.load_le(0xD000, 1), 0x99);
        assert_eq!(mem.ops.len(), ops_before + 1); // only read, no write

        // CASH, CAS W, CAS X match
        mem.store_le(0xD000, 2, 0x1234);
        cpu.x[2] = 0x1234;
        cpu.x[3] = 0x5678;
        emulate(&mut cpu, enc_cas(0b01, false, true, 2, 1, 3), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0x1234);
        assert_eq!(mem.load_le(0xD000, 2), 0x5678);

        mem.store_le(0xD000, 4, 0x1234_5678);
        cpu.x[2] = 0xFFFF_FFFF_1234_5678; // high 32 bits ignored in 32-bit compare
        cpu.x[3] = 0x9ABC_DEF0;
        emulate(&mut cpu, enc_cas(0b10, true, true, 2, 1, 3), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0x0000_0000_1234_5678); // upper 32 bits cleared
        assert_eq!(mem.load_le(0xD000, 4), 0x9ABC_DEF0);

        // CAS with Rs = XZR (compare against 0) and Rn = SP
        cpu.sp = 0xD000;
        mem.store_le(0xD000, 8, 0);
        cpu.x[3] = 0xCAFE_BABE;
        emulate(&mut cpu, enc_cas(0b11, false, false, 31, 31, 3), 0, &mut mem).unwrap();
        assert_eq!(cpu.sp, 0xD000);
        assert_eq!(mem.load_le(0xD000, 8), 0xCAFE_BABE);

        mem.store_le(0xD000, 8, 0x1111_2222_3333_4444);
        cpu.x[2] = 0x1111_2222_3333_4444;
        cpu.x[3] = 0x5555_6666_7777_8888;
        emulate(&mut cpu, enc_cas(0b11, true, false, 2, 1, 3), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[2], 0x1111_2222_3333_4444);
        assert_eq!(mem.load_le(0xD000, 8), 0x5555_6666_7777_8888);

        // CASP 32-bit (8B) match & mismatch
        mem.store_le(0xD000, 8, 0x2222_2222_1111_1111);
        cpu.x[4] = 0xFFFF_FFFF_1111_1111;
        cpu.x[5] = 0xFFFF_FFFF_2222_2222;
        cpu.x[6] = 0x3333_3333;
        cpu.x[7] = 0x4444_4444;
        emulate(&mut cpu, enc_casp(false, true, true, 4, 1, 6), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[4], 0x1111_1111);
        assert_eq!(cpu.x[5], 0x2222_2222);
        assert_eq!(mem.load_le(0xD000, 8), 0x4444_4444_3333_3333);

        // CASP 64-bit (16B) mismatch
        mem.store_le(0xD000, 16, 0xBBBB_BBBB_BBBB_BBBB_AAAA_AAAA_AAAA_AAAAu128);
        cpu.x[4] = 0xAAAA_AAAA_AAAA_AAAA;
        cpu.x[5] = 0x0; // mismatch in hi half
        cpu.x[6] = 0x1;
        cpu.x[7] = 0x2;
        emulate(&mut cpu, enc_casp(true, false, false, 4, 1, 6), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[4], 0xAAAA_AAAA_AAAA_AAAA);
        assert_eq!(cpu.x[5], 0xBBBB_BBBB_BBBB_BBBB);
        assert_eq!(
            mem.load_le(0xD000, 16),
            0xBBBB_BBBB_BBBB_BBBB_AAAA_AAAA_AAAA_AAAAu128
        );

        // CASP 64-bit with Rs = 30 (so Rs+1 = 31 = XZR) and Rt = 30 (Rt+1 = XZR)
        mem.store_le(0xD000, 16, 0x0000_0000_0000_0000_1234_5678_9ABC_DEF0u128);
        cpu.x[30] = 0x1234_5678_9ABC_DEF0;
        cpu.sp = 0xDEAD_BEEF; // must NOT be touched even though rs+1 == 31!
        emulate(&mut cpu, enc_casp(true, true, true, 30, 1, 6), 0, &mut mem).unwrap();
        assert_eq!(cpu.x[30], 0x1234_5678_9ABC_DEF0);
        assert_eq!(cpu.sp, 0xDEAD_BEEF);
        assert_eq!(mem.load_le(0xD000, 16), (2u128 << 64) | 1u128);

        // Write fault on CASP match leaves Rs/Rs+1 untouched
        mem.fault_writes.insert(0xD000);
        cpu.x[4] = 1;
        cpu.x[5] = 2;
        let err = emulate(&mut cpu, enc_casp(true, false, false, 4, 1, 6), 0, &mut mem);
        assert_eq!(err, Err(EmuError::Fault(MemFault { va: 0xD000, write: true })));
        assert_eq!(cpu.x[4], 1);
        assert_eq!(cpu.x[5], 2);
    }

    #[test]
    fn unsupported_instructions_return_err() {
        let mut cpu = Cpu::default();
        let mut mem = TestMem::default();

        for insn in [
            0xD50B_7420, // DC ZVA, X0
            0x8B02_0020, // ADD X0, X1, X2
            0x1400_0000, // B #0
            0x0000_0000, // UDF #0
            0xF820_0420, // LDRAA X0, [X1]
            0x4C40_7020, // LD1 {V0.16B}, [X1]
            0x4821_7C20, // unallocated CASP with odd Rs
        ] {
            assert_eq!(
                emulate(&mut cpu, insn, 0x1000, &mut mem),
                Err(EmuError::Unsupported(insn)),
                "insn {insn:#010x}"
            );
        }
        assert!(mem.ops.is_empty());
    }
}
