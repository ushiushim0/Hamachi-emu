//! Golden test against an external AArch64 assembler (`clang` + `llvm-objdump`).
//!
//! `tests/golden.s` lists one instruction per line spanning every encoder function
//! (with edge cases) and every decoder class (including decode-only classes such as
//! LSE atomics, unprivileged loads/stores, SIMD structure ops, PAC branches, and
//! system instructions).
//!
//! When `tests/golden.txt` (lines of `HEX<TAB>assembly`) is present,
//! `golden_against_assembler` verifies:
//! - `enc` reproduces the exact 32-bit word for every encodable line, and
//! - `dec::decode` recovers the exact `Insn` and operands for every line.
//!
//! When `tests/golden.txt` is absent, `golden_against_assembler` prints a skip
//! message and returns cleanly. `golden_s_matches_manifest` always runs to keep
//! `golden.s` and the test manifest in lockstep.

use std::fs;
use std::path::PathBuf;

use hayate_asm::dec::{
    decode, AddrMode, AtomicOp, BarrierKind, BranchOp, EretPac, ExceptionKind, HintKind, Insn,
    MemKind, MemOp, PStateField, PacAuth, SimdStructInfo, SysOp,
};
use hayate_asm::enc;
use hayate_asm::{
    BarrierOp, BtiTarget, Cond, Extend, MemExtend, Shift, SysReg, B, D, H, Q, S, SP, W, WSP, WZR,
    X, XZR,
};

struct Case {
    asm: &'static str,
    enc: Option<u32>,
    dec: Insn,
}

fn enc_plain(asm: &'static str, word: u32) -> Case {
    Case {
        asm,
        enc: Some(word),
        dec: Insn::Plain,
    }
}

fn enc_checked(asm: &'static str, word: u32, dec: Insn) -> Case {
    Case {
        asm,
        enc: Some(word),
        dec,
    }
}

fn dec_only(asm: &'static str, dec: Insn) -> Case {
    Case {
        asm,
        enc: None,
        dec,
    }
}

fn mem_single(
    rt: u8,
    rn: Option<u8>,
    size: u8,
    fp: bool,
    dst_64: bool,
    signed: bool,
    is_load: bool,
    addr: AddrMode,
) -> Insn {
    let rm = match addr {
        AddrMode::RegOffset { rm, .. } => Some(rm),
        _ => None,
    };
    let writeback = matches!(addr, AddrMode::PreIndex(_) | AddrMode::PostIndex(_));
    Insn::Mem(MemOp {
        kind: MemKind::Single,
        rt,
        rt2: None,
        rs: None,
        rn,
        rm,
        access_size: size,
        elem_size: size,
        elem_count: 1,
        fp,
        dst_64,
        signed,
        is_load,
        is_store: !is_load,
        acquire: false,
        release: false,
        unprivileged: false,
        prefetch: false,
        writeback,
        addr,
    })
}

fn mem_unpriv(
    rt: u8,
    rn: u8,
    size: u8,
    dst_64: bool,
    signed: bool,
    is_load: bool,
    offset: i32,
) -> Insn {
    Insn::Mem(MemOp {
        kind: MemKind::Single,
        rt,
        rt2: None,
        rs: None,
        rn: Some(rn),
        rm: None,
        access_size: size,
        elem_size: size,
        elem_count: 1,
        fp: false,
        dst_64,
        signed,
        is_load,
        is_store: !is_load,
        acquire: false,
        release: false,
        unprivileged: true,
        prefetch: false,
        writeback: false,
        addr: AddrMode::ImmOffset(offset),
    })
}

fn mem_pair(
    rt: u8,
    rt2: u8,
    rn: u8,
    elem_size: u8,
    fp: bool,
    dst_64: bool,
    signed: bool,
    is_load: bool,
    non_temporal: bool,
    addr: AddrMode,
) -> Insn {
    let writeback = matches!(addr, AddrMode::PreIndex(_) | AddrMode::PostIndex(_));
    Insn::Mem(MemOp {
        kind: MemKind::Pair { non_temporal },
        rt,
        rt2: Some(rt2),
        rs: None,
        rn: Some(rn),
        rm: None,
        access_size: elem_size * 2,
        elem_size,
        elem_count: 2,
        fp,
        dst_64,
        signed,
        is_load,
        is_store: !is_load,
        acquire: false,
        release: false,
        unprivileged: false,
        prefetch: false,
        writeback,
        addr,
    })
}

fn mem_excl(
    rt: u8,
    rt2: Option<u8>,
    rs: Option<u8>,
    rn: u8,
    elem_size: u8,
    dst_64: bool,
    is_load: bool,
    acq_rel: bool,
) -> Insn {
    let pair = rt2.is_some();
    let count = if pair { 2 } else { 1 };
    Insn::Mem(MemOp {
        kind: MemKind::Exclusive { pair },
        rt,
        rt2,
        rs,
        rn: Some(rn),
        rm: None,
        access_size: elem_size * count,
        elem_size,
        elem_count: count,
        fp: false,
        dst_64,
        signed: false,
        is_load,
        is_store: !is_load,
        acquire: is_load && acq_rel,
        release: !is_load && acq_rel,
        unprivileged: false,
        prefetch: false,
        writeback: false,
        addr: AddrMode::Base,
    })
}

fn mem_ordered(
    rt: u8,
    rn: u8,
    size: u8,
    dst_64: bool,
    signed: bool,
    is_load: bool,
    rcpc: bool,
    addr: AddrMode,
) -> Insn {
    Insn::Mem(MemOp {
        kind: MemKind::Ordered { rcpc },
        rt,
        rt2: None,
        rs: None,
        rn: Some(rn),
        rm: None,
        access_size: size,
        elem_size: size,
        elem_count: 1,
        fp: false,
        dst_64,
        signed,
        is_load,
        is_store: !is_load,
        acquire: is_load,
        release: !is_load,
        unprivileged: false,
        prefetch: false,
        writeback: false,
        addr,
    })
}

fn mem_atomic(
    op: AtomicOp,
    rs: u8,
    rt: u8,
    rn: u8,
    elem_size: u8,
    dst_64: bool,
    acquire: bool,
    release: bool,
) -> Insn {
    let is_casp = op == AtomicOp::Casp;
    let count = if is_casp { 2 } else { 1 };
    Insn::Mem(MemOp {
        kind: MemKind::Atomic(op),
        rt,
        rt2: if is_casp { Some(rt + 1) } else { None },
        rs: Some(rs),
        rn: Some(rn),
        rm: None,
        access_size: elem_size * count,
        elem_size,
        elem_count: count,
        fp: false,
        dst_64,
        signed: false,
        is_load: true,
        is_store: true,
        acquire,
        release,
        unprivileged: false,
        prefetch: false,
        writeback: false,
        addr: AddrMode::Base,
    })
}

fn mem_pac(rt: u8, rn: u8, key_b: bool, addr: AddrMode) -> Insn {
    let writeback = matches!(addr, AddrMode::PreIndex(_));
    Insn::Mem(MemOp {
        kind: MemKind::PacLoad { key_b },
        rt,
        rt2: None,
        rs: None,
        rn: Some(rn),
        rm: None,
        access_size: 8,
        elem_size: 8,
        elem_count: 1,
        fp: false,
        dst_64: true,
        signed: false,
        is_load: true,
        is_store: false,
        acquire: false,
        release: false,
        unprivileged: false,
        prefetch: false,
        writeback,
        addr,
    })
}

fn mem_simd(
    rt: u8,
    rn: u8,
    is_load: bool,
    info: SimdStructInfo,
    addr: AddrMode,
) -> Insn {
    let total_bytes = if info.lane.is_some() || info.replicate {
        info.structure_elements * info.elem_size
    } else {
        info.reg_count * if info.q { 16 } else { 8 }
    };
    let elem_count = total_bytes / info.elem_size;
    let rm = match addr {
        AddrMode::PostIndexReg(r) => Some(r),
        _ => None,
    };
    let writeback = matches!(addr, AddrMode::PostIndex(_) | AddrMode::PostIndexReg(_));
    Insn::Mem(MemOp {
        kind: MemKind::SimdStruct(info),
        rt,
        rt2: None,
        rs: None,
        rn: Some(rn),
        rm,
        access_size: total_bytes,
        elem_size: info.elem_size,
        elem_count,
        fp: true,
        dst_64: false,
        signed: false,
        is_load,
        is_store: !is_load,
        acquire: false,
        release: false,
        unprivileged: false,
        prefetch: false,
        writeback,
        addr,
    })
}

fn mem_prefetch(prfop: u8, rn: Option<u8>, addr: AddrMode) -> Insn {
    let rm = match addr {
        AddrMode::RegOffset { rm, .. } => Some(rm),
        _ => None,
    };
    Insn::Mem(MemOp {
        kind: MemKind::Prefetch { prfop },
        rt: prfop,
        rt2: None,
        rs: None,
        rn,
        rm,
        access_size: 0,
        elem_size: 0,
        elem_count: 0,
        fp: false,
        dst_64: false,
        signed: false,
        is_load: false,
        is_store: false,
        acquire: false,
        release: false,
        unprivileged: false,
        prefetch: true,
        writeback: false,
        addr,
    })
}

fn cases() -> Vec<Case> {
    vec![
        // ==================== 1. Data Processing (Immediate) ====================
        enc_plain("add x0, x1, #0", enc::add_imm(X(0), X(1), 0, false).unwrap()),
        enc_plain("add x2, sp, #4095", enc::add_imm(X(2), SP, 4095, false).unwrap()),
        enc_plain("add sp, sp, #16, lsl #12", enc::add_imm(SP, SP, 16, true).unwrap()),
        enc_plain("add w3, wsp, #255", enc::add_imm(W(3), WSP, 255, false).unwrap()),
        enc_plain("add wsp, w4, #1, lsl #12", enc::add_imm(WSP, W(4), 1, true).unwrap()),
        enc_plain("adds x5, x6, #42", enc::adds_imm(X(5), X(6), 42, false).unwrap()),
        enc_plain("adds xzr, sp, #4095, lsl #12", enc::adds_imm(XZR, SP, 4095, true).unwrap()),
        enc_plain("adds wzr, w7, #0", enc::adds_imm(WZR, W(7), 0, false).unwrap()),
        enc_plain("sub x8, sp, #64", enc::sub_imm(X(8), SP, 64, false).unwrap()),
        enc_plain("sub sp, sp, #4095, lsl #12", enc::sub_imm(SP, SP, 4095, true).unwrap()),
        enc_plain("sub w9, w10, #100", enc::sub_imm(W(9), W(10), 100, false).unwrap()),
        enc_plain("subs x11, x12, #7, lsl #12", enc::subs_imm(X(11), X(12), 7, true).unwrap()),
        enc_plain("subs xzr, x13, #1", enc::subs_imm(XZR, X(13), 1, false).unwrap()),
        enc_plain("subs wzr, wsp, #12, lsl #12", enc::subs_imm(WZR, WSP, 12, true).unwrap()),
        // MOVZ / MOVN / MOVK (all hw shifts)
        enc_plain("movz x0, #0", enc::movz(X(0), 0, 0).unwrap()),
        enc_plain("movz x1, #0x1234", enc::movz(X(1), 0x1234, 0).unwrap()),
        enc_plain("movz x2, #0x5678, lsl #16", enc::movz(X(2), 0x5678, 16).unwrap()),
        enc_plain("movz x3, #0x9abc, lsl #32", enc::movz(X(3), 0x9ABC, 32).unwrap()),
        enc_plain("movz x4, #0xdef0, lsl #48", enc::movz(X(4), 0xDEF0, 48).unwrap()),
        enc_plain("movz w5, #0xffff", enc::movz(W(5), 0xFFFF, 0).unwrap()),
        enc_plain("movz w6, #0x4321, lsl #16", enc::movz(W(6), 0x4321, 16).unwrap()),
        enc_plain("movn x7, #0", enc::movn(X(7), 0, 0).unwrap()),
        enc_plain("movn x8, #0x1111, lsl #16", enc::movn(X(8), 0x1111, 16).unwrap()),
        enc_plain("movn x9, #0x2222, lsl #32", enc::movn(X(9), 0x2222, 32).unwrap()),
        enc_plain("movn x10, #0x3333, lsl #48", enc::movn(X(10), 0x3333, 48).unwrap()),
        enc_plain("movn w11, #0xaaaa", enc::movn(W(11), 0xAAAA, 0).unwrap()),
        enc_plain("movn w12, #0x5555, lsl #16", enc::movn(W(12), 0x5555, 16).unwrap()),
        enc_plain("movk x13, #0x0001", enc::movk(X(13), 0x0001, 0).unwrap()),
        enc_plain("movk x14, #0x0002, lsl #16", enc::movk(X(14), 0x0002, 16).unwrap()),
        enc_plain("movk x15, #0x0003, lsl #32", enc::movk(X(15), 0x0003, 32).unwrap()),
        enc_plain("movk x16, #0x0004, lsl #48", enc::movk(X(16), 0x0004, 48).unwrap()),
        enc_plain("movk w17, #0xbeef", enc::movk(W(17), 0xBEEF, 0).unwrap()),
        enc_plain("movk w18, #0xcafe, lsl #16", enc::movk(W(18), 0xCAFE, 16).unwrap()),
        // Logical immediate (element sizes 2, 4, 8, 16, 32, 64 + wrapping)
        enc_plain("and x0, x1, #0x5555555555555555", enc::and_imm(X(0), X(1), 0x5555_5555_5555_5555).unwrap()),
        enc_plain("and x2, x3, #0x3333333333333333", enc::and_imm(X(2), X(3), 0x3333_3333_3333_3333).unwrap()),
        enc_plain("and sp, x4, #0xfffffffffffffff0", enc::and_imm(SP, X(4), !0xFu64).unwrap()),
        enc_plain("and w5, w6, #0x0f0f0f0f", enc::and_imm(W(5), W(6), 0x0F0F_0F0F).unwrap()),
        enc_plain("orr x7, xzr, #0x00ff00ff00ff00ff", enc::orr_imm(X(7), XZR, 0x00FF_00FF_00FF_00FF).unwrap()),
        enc_plain("orr x8, x9, #0x8000000000000001", enc::orr_imm(X(8), X(9), 0x8000_0000_0000_0001).unwrap()),
        enc_plain("orr w10, wzr, #0xffff0000", enc::orr_imm(W(10), WZR, 0xFFFF_0000).unwrap()),
        enc_plain("eor x11, x12, #0x0000ffffffff0000", enc::eor_imm(X(11), X(12), 0x0000_FFFF_FFFF_0000).unwrap()),
        enc_plain("eor w13, w14, #0x80000003", enc::eor_imm(W(13), W(14), 0x8000_0003).unwrap()),
        enc_plain("ands xzr, x15, #0x1", enc::ands_imm(XZR, X(15), 1).unwrap()),
        enc_plain("ands w16, w17, #0x7fffffff", enc::ands_imm(W(16), W(17), 0x7FFF_FFFF).unwrap()),
        // Bitfield: SBFM, BFM, UBFM, UBFX, SBFX, LSL, LSR, ASR
        enc_plain("sbfm x0, x1, #4, #19", enc::sbfm(X(0), X(1), 4, 19).unwrap()),
        enc_plain("sbfm w2, w3, #0, #7", enc::sbfm(W(2), W(3), 0, 7).unwrap()),
        enc_plain("bfm x4, x5, #60, #3", enc::bfm(X(4), X(5), 60, 3).unwrap()),
        enc_plain("ubfm x6, x7, #8, #23", enc::ubfm(X(6), X(7), 8, 23).unwrap()),
        enc_plain("ubfm w8, w9, #31, #30", enc::ubfm(W(8), W(9), 31, 30).unwrap()),
        enc_plain("ubfx x10, x11, #12, #20", enc::ubfx(X(10), X(11), 12, 20).unwrap()),
        enc_plain("ubfx w12, w13, #5, #11", enc::ubfx(W(12), W(13), 5, 11).unwrap()),
        enc_plain("sbfx x14, x15, #16, #8", enc::sbfx(X(14), X(15), 16, 8).unwrap()),
        enc_plain("sbfx w16, w17, #3, #13", enc::sbfx(W(16), W(17), 3, 13).unwrap()),
        enc_plain("lsl x18, x19, #0", enc::lsl_imm(X(18), X(19), 0).unwrap()),
        enc_plain("lsl x18, x19, #1", enc::lsl_imm(X(18), X(19), 1).unwrap()),
        enc_plain("lsl x18, x19, #63", enc::lsl_imm(X(18), X(19), 63).unwrap()),
        enc_plain("lsl w20, w21, #15", enc::lsl_imm(W(20), W(21), 15).unwrap()),
        enc_plain("lsr x22, x23, #0", enc::lsr_imm(X(22), X(23), 0).unwrap()),
        enc_plain("lsr x22, x23, #32", enc::lsr_imm(X(22), X(23), 32).unwrap()),
        enc_plain("lsr w24, w25, #31", enc::lsr_imm(W(24), W(25), 31).unwrap()),
        enc_plain("asr x26, x27, #12", enc::asr_imm(X(26), X(27), 12).unwrap()),
        enc_plain("asr w28, w29, #7", enc::asr_imm(W(28), W(29), 7).unwrap()),
        // PC-rel addressing: ADR / ADRP
        enc_plain("adr x0, .", enc::adr(X(0), 0).unwrap()),
        enc_plain("adr x1, .+123", enc::adr(X(1), 123).unwrap()),
        enc_plain("adr x2, .-456", enc::adr(X(2), -456).unwrap()),
        enc_plain("adr x3, .+1048575", enc::adr(X(3), 1_048_575).unwrap()),
        enc_plain("adr x4, .-1048576", enc::adr(X(4), -1_048_576).unwrap()),
        enc_plain("adrp x5, #0", enc::adrp(X(5), 0).unwrap()),
        enc_plain("adrp x6, #4096", enc::adrp(X(6), 4096).unwrap()),
        enc_plain("adrp x7, #-4096", enc::adrp(X(7), -4096).unwrap()),
        enc_plain("adrp x8, #1048576", enc::adrp(X(8), 1_048_576).unwrap()),

        // ==================== 2. Data Processing (Register) ====================
        // Add/Sub shifted register
        enc_plain("add x0, x1, x2", enc::add_shifted(X(0), X(1), X(2), Shift::Lsl, 0).unwrap()),
        enc_plain("add x3, x4, x5, lsl #12", enc::add_shifted(X(3), X(4), X(5), Shift::Lsl, 12).unwrap()),
        enc_plain("add x6, x7, x8, lsr #63", enc::add_shifted(X(6), X(7), X(8), Shift::Lsr, 63).unwrap()),
        enc_plain("add w9, w10, w11, asr #31", enc::add_shifted(W(9), W(10), W(11), Shift::Asr, 31).unwrap()),
        enc_plain("adds x12, x13, x14, lsl #3", enc::adds_shifted(X(12), X(13), X(14), Shift::Lsl, 3).unwrap()),
        enc_plain("adds w15, w16, w17, lsr #4", enc::adds_shifted(W(15), W(16), W(17), Shift::Lsr, 4).unwrap()),
        enc_plain("sub x18, x19, x20, asr #5", enc::sub_shifted(X(18), X(19), X(20), Shift::Asr, 5).unwrap()),
        enc_plain("sub w21, w22, w23, lsl #1", enc::sub_shifted(W(21), W(22), W(23), Shift::Lsl, 1).unwrap()),
        enc_plain("subs xzr, x24, x25, lsr #2", enc::subs_shifted(XZR, X(24), X(25), Shift::Lsr, 2).unwrap()),
        enc_plain("subs wzr, w26, w27", enc::subs_shifted(WZR, W(26), W(27), Shift::Lsl, 0).unwrap()),
        // Add/Sub extended register
        enc_plain("add x0, sp, w1, uxtb", enc::add_ext(X(0), SP, W(1), Extend::Uxtb, 0).unwrap()),
        enc_plain("add x2, x3, w4, uxth #1", enc::add_ext(X(2), X(3), W(4), Extend::Uxth, 1).unwrap()),
        enc_plain("add sp, x5, w6, uxtw #2", enc::add_ext(SP, X(5), W(6), Extend::Uxtw, 2).unwrap()),
        enc_plain("add x7, sp, x8, uxtx #3", enc::add_ext(X(7), SP, X(8), Extend::Uxtx, 3).unwrap()),
        enc_plain("adds x9, sp, w10, sxtb #4", enc::adds_ext(X(9), SP, W(10), Extend::Sxtb, 4).unwrap()),
        enc_plain("sub x11, sp, w12, sxth #2", enc::sub_ext(X(11), SP, W(12), Extend::Sxth, 2).unwrap()),
        enc_plain("sub x13, x14, w15, sxtw #3", enc::sub_ext(X(13), X(14), W(15), Extend::Sxtw, 3).unwrap()),
        enc_plain("subs xzr, sp, x16, sxtx #4", enc::subs_ext(XZR, SP, X(16), Extend::Sxtx, 4).unwrap()),
        enc_plain("add w17, wsp, w18, sxtw #1", enc::add_ext(W(17), WSP, W(18), Extend::Sxtw, 1).unwrap()),
        enc_plain("subs wzr, wsp, w19, uxtb #0", enc::subs_ext(WZR, WSP, W(19), Extend::Uxtb, 0).unwrap()),
        // Logical shifted register
        enc_plain("and x0, x1, x2, lsl #1", enc::and_shifted(X(0), X(1), X(2), Shift::Lsl, 1).unwrap()),
        enc_plain("and w3, w4, w5, ror #7", enc::and_shifted(W(3), W(4), W(5), Shift::Ror, 7).unwrap()),
        enc_plain("bic x6, x7, x8, lsr #8", enc::bic_shifted(X(6), X(7), X(8), Shift::Lsr, 8).unwrap()),
        enc_plain("bic w9, w10, w11, asr #9", enc::bic_shifted(W(9), W(10), W(11), Shift::Asr, 9).unwrap()),
        enc_plain("orr x12, xzr, x13", enc::orr_shifted(X(12), XZR, X(13), Shift::Lsl, 0).unwrap()),
        enc_plain("orr x14, x15, x16, ror #63", enc::orr_shifted(X(14), X(15), X(16), Shift::Ror, 63).unwrap()),
        enc_plain("orn x17, x18, x19, asr #10", enc::orn_shifted(X(17), X(18), X(19), Shift::Asr, 10).unwrap()),
        enc_plain("orn w20, wzr, w21", enc::orn_shifted(W(20), WZR, W(21), Shift::Lsl, 0).unwrap()),
        enc_plain("eor x22, x23, x24, lsl #11", enc::eor_shifted(X(22), X(23), X(24), Shift::Lsl, 11).unwrap()),
        enc_plain("eon x25, x26, x27, lsr #12", enc::eon_shifted(X(25), X(26), X(27), Shift::Lsr, 12).unwrap()),
        enc_plain("ands xzr, x28, x29, ror #13", enc::ands_shifted(XZR, X(28), X(29), Shift::Ror, 13).unwrap()),
        enc_plain("bics w0, w1, w2, lsl #31", enc::bics_shifted(W(0), W(1), W(2), Shift::Lsl, 31).unwrap()),
        // DP 2-source
        enc_plain("udiv x0, x1, x2", enc::udiv(X(0), X(1), X(2)).unwrap()),
        enc_plain("udiv w3, w4, w5", enc::udiv(W(3), W(4), W(5)).unwrap()),
        enc_plain("sdiv x6, x7, x8", enc::sdiv(X(6), X(7), X(8)).unwrap()),
        enc_plain("sdiv w9, w10, w11", enc::sdiv(W(9), W(10), W(11)).unwrap()),
        enc_plain("lslv x12, x13, x14", enc::lslv(X(12), X(13), X(14)).unwrap()),
        enc_plain("lslv w15, w16, w17", enc::lslv(W(15), W(16), W(17)).unwrap()),
        enc_plain("lsrv x18, x19, x20", enc::lsrv(X(18), X(19), X(20)).unwrap()),
        enc_plain("lsrv w21, w22, w23", enc::lsrv(W(21), W(22), W(23)).unwrap()),
        enc_plain("asrv x24, x25, x26", enc::asrv(X(24), X(25), X(26)).unwrap()),
        enc_plain("asrv w27, w28, w29", enc::asrv(W(27), W(28), W(29)).unwrap()),
        enc_plain("rorv x0, x1, x2", enc::rorv(X(0), X(1), X(2)).unwrap()),
        enc_plain("rorv w3, w4, w5", enc::rorv(W(3), W(4), W(5)).unwrap()),
        // DP 3-source
        enc_plain("madd x0, x1, x2, x3", enc::madd(X(0), X(1), X(2), X(3)).unwrap()),
        enc_plain("madd w4, w5, w6, wzr", enc::madd(W(4), W(5), W(6), WZR).unwrap()),
        enc_plain("msub x7, x8, x9, x10", enc::msub(X(7), X(8), X(9), X(10)).unwrap()),
        enc_plain("msub w11, w12, w13, w14", enc::msub(W(11), W(12), W(13), W(14)).unwrap()),
        enc_plain("smulh x15, x16, x17", enc::smulh(X(15), X(16), X(17)).unwrap()),
        enc_plain("umulh x18, x19, x20", enc::umulh(X(18), X(19), X(20)).unwrap()),
        // Conditional select
        enc_plain("csel x0, x1, x2, eq", enc::csel(X(0), X(1), X(2), Cond::Eq).unwrap()),
        enc_plain("csel w3, w4, w5, ne", enc::csel(W(3), W(4), W(5), Cond::Ne).unwrap()),
        enc_plain("csinc x6, x7, x8, cs", enc::csinc(X(6), X(7), X(8), Cond::Cs).unwrap()),
        enc_plain("csinc w9, wzr, wzr, lt", enc::csinc(W(9), WZR, WZR, Cond::Lt).unwrap()),
        enc_plain("csinv x10, x11, x12, ge", enc::csinv(X(10), X(11), X(12), Cond::Ge).unwrap()),
        enc_plain("csinv w13, w14, w15, hi", enc::csinv(W(13), W(14), W(15), Cond::Hi).unwrap()),
        enc_plain("csneg x16, x17, x18, le", enc::csneg(X(16), X(17), X(18), Cond::Le).unwrap()),
        enc_plain("csneg w19, w20, w21, mi", enc::csneg(W(19), W(20), W(21), Cond::Mi).unwrap()),
        // Conditional compare
        enc_plain("ccmp x0, x1, #0, eq", enc::ccmp_reg(X(0), X(1), 0, Cond::Eq).unwrap()),
        enc_plain("ccmp w2, w3, #15, ne", enc::ccmp_reg(W(2), W(3), 15, Cond::Ne).unwrap()),
        enc_plain("ccmn x4, x5, #4, gt", enc::ccmn_reg(X(4), X(5), 4, Cond::Gt).unwrap()),
        enc_plain("ccmn w6, w7, #9, ls", enc::ccmn_reg(W(6), W(7), 9, Cond::Ls).unwrap()),
        enc_plain("ccmp x8, #0, #2, pl", enc::ccmp_imm(X(8), 0, 2, Cond::Pl).unwrap()),
        enc_plain("ccmp w9, #31, #12, vs", enc::ccmp_imm(W(9), 31, 12, Cond::Vs).unwrap()),
        enc_plain("ccmn x10, #15, #5, vc", enc::ccmn_imm(X(10), 15, 5, Cond::Vc).unwrap()),
        enc_plain("ccmn w11, #7, #1, cc", enc::ccmn_imm(W(11), 7, 1, Cond::Cc).unwrap()),
        // DP 1-source
        enc_plain("clz x0, x1", enc::clz(X(0), X(1)).unwrap()),
        enc_plain("clz w2, w3", enc::clz(W(2), W(3)).unwrap()),
        enc_plain("cls x4, x5", enc::cls(X(4), X(5)).unwrap()),
        enc_plain("rbit x6, x7", enc::rbit(X(6), X(7)).unwrap()),
        enc_plain("rbit w8, w9", enc::rbit(W(8), W(9)).unwrap()),
        enc_plain("rev x10, x11", enc::rev(X(10), X(11)).unwrap()),
        enc_plain("rev w12, w13", enc::rev(W(12), W(13)).unwrap()),
        enc_plain("rev16 x14, x15", enc::rev16(X(14), X(15)).unwrap()),
        enc_plain("rev16 w16, w17", enc::rev16(W(16), W(17)).unwrap()),
        enc_plain("rev32 x18, x19", enc::rev32(X(18), X(19)).unwrap()),
        // MRS / MSR
        enc_checked("mrs x0, nzcv", enc::mrs_nzcv(X(0)).unwrap(), Insn::Sys(SysOp::Mrs { rt: 0, sysreg: SysReg::NZCV })),
        enc_checked("msr nzcv, x1", enc::msr_nzcv(X(1)).unwrap(), Insn::Sys(SysOp::MsrReg { rt: 1, sysreg: SysReg::NZCV })),
        enc_checked("mrs x2, tpidr_el0", enc::mrs(X(2), SysReg::TPIDR_EL0).unwrap(), Insn::Sys(SysOp::Mrs { rt: 2, sysreg: SysReg::TPIDR_EL0 })),
        enc_checked("msr tpidr_el0, x3", enc::msr(SysReg::TPIDR_EL0, X(3)).unwrap(), Insn::Sys(SysOp::MsrReg { rt: 3, sysreg: SysReg::TPIDR_EL0 })),
        enc_checked("mrs x4, fpcr", enc::mrs(X(4), SysReg::FPCR).unwrap(), Insn::Sys(SysOp::Mrs { rt: 4, sysreg: SysReg::FPCR })),
        enc_checked("msr spsr_el1, x5", enc::msr(SysReg::SPSR_EL1, X(5)).unwrap(), Insn::Sys(SysOp::MsrReg { rt: 5, sysreg: SysReg::SPSR_EL1 })),
        enc_checked("mrs x6, s2_0_c0_c0_0", enc::mrs(X(6), SysReg::new(2, 0, 0, 0, 0)).unwrap(), Insn::Sys(SysOp::Mrs { rt: 6, sysreg: SysReg::new(2, 0, 0, 0, 0) })),

        // ==================== 3. Loads & Stores (Encodable) ====================
        // Unsigned scaled immediate (GPR + SIMD)
        enc_checked("ldr x0, [x1]", enc::ldr_uimm(X(0), X(1), 0).unwrap(), mem_single(0, Some(1), 8, false, true, false, true, AddrMode::ImmOffset(0))),
        enc_checked("ldr x2, [sp, #32760]", enc::ldr_uimm(X(2), SP, 32760).unwrap(), mem_single(2, Some(31), 8, false, true, false, true, AddrMode::ImmOffset(32760))),
        enc_checked("str x3, [x4, #8]", enc::str_uimm(X(3), X(4), 8).unwrap(), mem_single(3, Some(4), 8, false, true, false, false, AddrMode::ImmOffset(8))),
        enc_checked("ldr w5, [x6, #16380]", enc::ldr_uimm(W(5), X(6), 16380).unwrap(), mem_single(5, Some(6), 4, false, false, false, true, AddrMode::ImmOffset(16380))),
        enc_checked("str wzr, [sp, #4]", enc::str_uimm(WZR, SP, 4).unwrap(), mem_single(31, Some(31), 4, false, false, false, false, AddrMode::ImmOffset(4))),
        enc_checked("ldrb w7, [x8, #4095]", enc::ldrb_uimm(W(7), X(8), 4095).unwrap(), mem_single(7, Some(8), 1, false, false, false, true, AddrMode::ImmOffset(4095))),
        enc_checked("strb w9, [x10, #1]", enc::strb_uimm(W(9), X(10), 1).unwrap(), mem_single(9, Some(10), 1, false, false, false, false, AddrMode::ImmOffset(1))),
        enc_checked("ldrh w11, [x12, #8190]", enc::ldrh_uimm(W(11), X(12), 8190).unwrap(), mem_single(11, Some(12), 2, false, false, false, true, AddrMode::ImmOffset(8190))),
        enc_checked("strh w13, [sp, #2]", enc::strh_uimm(W(13), SP, 2).unwrap(), mem_single(13, Some(31), 2, false, false, false, false, AddrMode::ImmOffset(2))),
        enc_checked("ldrsb x14, [x15, #3]", enc::ldrsb_uimm(X(14), X(15), 3).unwrap(), mem_single(14, Some(15), 1, false, true, true, true, AddrMode::ImmOffset(3))),
        enc_checked("ldrsb w16, [x17, #5]", enc::ldrsb_uimm(W(16), X(17), 5).unwrap(), mem_single(16, Some(17), 1, false, false, true, true, AddrMode::ImmOffset(5))),
        enc_checked("ldrsh x18, [x19, #6]", enc::ldrsh_uimm(X(18), X(19), 6).unwrap(), mem_single(18, Some(19), 2, false, true, true, true, AddrMode::ImmOffset(6))),
        enc_checked("ldrsh w20, [x21, #10]", enc::ldrsh_uimm(W(20), X(21), 10).unwrap(), mem_single(20, Some(21), 2, false, false, true, true, AddrMode::ImmOffset(10))),
        enc_checked("ldrsw x22, [x23, #12]", enc::ldrsw_uimm(X(22), X(23), 12).unwrap(), mem_single(22, Some(23), 4, false, true, true, true, AddrMode::ImmOffset(12))),
        enc_checked("ldr b0, [x1, #7]", enc::ldr_uimm(B(0), X(1), 7).unwrap(), mem_single(0, Some(1), 1, true, false, false, true, AddrMode::ImmOffset(7))),
        enc_checked("str b31, [sp, #0]", enc::str_uimm(B(31), SP, 0).unwrap(), mem_single(31, Some(31), 1, true, false, false, false, AddrMode::ImmOffset(0))),
        enc_checked("ldr h1, [x2, #14]", enc::ldr_uimm(H(1), X(2), 14).unwrap(), mem_single(1, Some(2), 2, true, false, false, true, AddrMode::ImmOffset(14))),
        enc_checked("str h2, [x3, #2]", enc::str_uimm(H(2), X(3), 2).unwrap(), mem_single(2, Some(3), 2, true, false, false, false, AddrMode::ImmOffset(2))),
        enc_checked("ldr s3, [x4, #28]", enc::ldr_uimm(S(3), X(4), 28).unwrap(), mem_single(3, Some(4), 4, true, false, false, true, AddrMode::ImmOffset(28))),
        enc_checked("str s4, [sp, #4]", enc::str_uimm(S(4), SP, 4).unwrap(), mem_single(4, Some(31), 4, true, false, false, false, AddrMode::ImmOffset(4))),
        enc_checked("ldr d5, [x6, #56]", enc::ldr_uimm(D(5), X(6), 56).unwrap(), mem_single(5, Some(6), 8, true, false, false, true, AddrMode::ImmOffset(56))),
        enc_checked("str d6, [x7, #8]", enc::str_uimm(D(6), X(7), 8).unwrap(), mem_single(6, Some(7), 8, true, false, false, false, AddrMode::ImmOffset(8))),
        enc_checked("ldr q7, [x8, #65520]", enc::ldr_uimm(Q(7), X(8), 65520).unwrap(), mem_single(7, Some(8), 16, true, false, false, true, AddrMode::ImmOffset(65520))),
        enc_checked("str q31, [sp, #16]", enc::str_uimm(Q(31), SP, 16).unwrap(), mem_single(31, Some(31), 16, true, false, false, false, AddrMode::ImmOffset(16))),
        // Unscaled immediate (LDUR / STUR)
        enc_checked("ldur x0, [x1, #-256]", enc::ldur(X(0), X(1), -256).unwrap(), mem_single(0, Some(1), 8, false, true, false, true, AddrMode::ImmOffset(-256))),
        enc_checked("stur x2, [sp, #255]", enc::stur(X(2), SP, 255).unwrap(), mem_single(2, Some(31), 8, false, true, false, false, AddrMode::ImmOffset(255))),
        enc_checked("ldur w3, [x4, #-1]", enc::ldur(W(3), X(4), -1).unwrap(), mem_single(3, Some(4), 4, false, false, false, true, AddrMode::ImmOffset(-1))),
        enc_checked("stur w5, [x6, #3]", enc::stur(W(5), X(6), 3).unwrap(), mem_single(5, Some(6), 4, false, false, false, false, AddrMode::ImmOffset(3))),
        enc_checked("ldurb w7, [x8, #-17]", enc::ldurb(W(7), X(8), -17).unwrap(), mem_single(7, Some(8), 1, false, false, false, true, AddrMode::ImmOffset(-17))),
        enc_checked("sturb w9, [x10, #19]", enc::sturb(W(9), X(10), 19).unwrap(), mem_single(9, Some(10), 1, false, false, false, false, AddrMode::ImmOffset(19))),
        enc_checked("ldurh w11, [x12, #-3]", enc::ldurh(W(11), X(12), -3).unwrap(), mem_single(11, Some(12), 2, false, false, false, true, AddrMode::ImmOffset(-3))),
        enc_checked("sturh w13, [x14, #5]", enc::sturh(W(13), X(14), 5).unwrap(), mem_single(13, Some(14), 2, false, false, false, false, AddrMode::ImmOffset(5))),
        enc_checked("ldursb x15, [x16, #-8]", enc::ldursb(X(15), X(16), -8).unwrap(), mem_single(15, Some(16), 1, false, true, true, true, AddrMode::ImmOffset(-8))),
        enc_checked("ldursb w17, [x18, #9]", enc::ldursb(W(17), X(18), 9).unwrap(), mem_single(17, Some(18), 1, false, false, true, true, AddrMode::ImmOffset(9))),
        enc_checked("ldursh x19, [x20, #-10]", enc::ldursh(X(19), X(20), -10).unwrap(), mem_single(19, Some(20), 2, false, true, true, true, AddrMode::ImmOffset(-10))),
        enc_checked("ldursh w21, [x22, #11]", enc::ldursh(W(21), X(22), 11).unwrap(), mem_single(21, Some(22), 2, false, false, true, true, AddrMode::ImmOffset(11))),
        enc_checked("ldursw x23, [x24, #-12]", enc::ldursw(X(23), X(24), -12).unwrap(), mem_single(23, Some(24), 4, false, true, true, true, AddrMode::ImmOffset(-12))),
        enc_checked("ldur b1, [x2, #-5]", enc::ldur(B(1), X(2), -5).unwrap(), mem_single(1, Some(2), 1, true, false, false, true, AddrMode::ImmOffset(-5))),
        enc_checked("stur h2, [x3, #-6]", enc::stur(H(2), X(3), -6).unwrap(), mem_single(2, Some(3), 2, true, false, false, false, AddrMode::ImmOffset(-6))),
        enc_checked("ldur s3, [x4, #-7]", enc::ldur(S(3), X(4), -7).unwrap(), mem_single(3, Some(4), 4, true, false, false, true, AddrMode::ImmOffset(-7))),
        enc_checked("stur d4, [x5, #-8]", enc::stur(D(4), X(5), -8).unwrap(), mem_single(4, Some(5), 8, true, false, false, false, AddrMode::ImmOffset(-8))),
        enc_checked("ldur q5, [x6, #-16]", enc::ldur(Q(5), X(6), -16).unwrap(), mem_single(5, Some(6), 16, true, false, false, true, AddrMode::ImmOffset(-16))),
        // Pre-indexed and post-indexed
        enc_checked("ldr x0, [x1, #16]!", enc::ldr_pre(X(0), X(1), 16).unwrap(), mem_single(0, Some(1), 8, false, true, false, true, AddrMode::PreIndex(16))),
        enc_checked("str x2, [sp, #-16]!", enc::str_pre(X(2), SP, -16).unwrap(), mem_single(2, Some(31), 8, false, true, false, false, AddrMode::PreIndex(-16))),
        enc_checked("ldr w3, [x4], #4", enc::ldr_post(W(3), X(4), 4).unwrap(), mem_single(3, Some(4), 4, false, false, false, true, AddrMode::PostIndex(4))),
        enc_checked("str w5, [x6], #-8", enc::str_post(W(5), X(6), -8).unwrap(), mem_single(5, Some(6), 4, false, false, false, false, AddrMode::PostIndex(-8))),
        enc_checked("ldrb w7, [x8, #1]!", enc::ldrb_pre(W(7), X(8), 1).unwrap(), mem_single(7, Some(8), 1, false, false, false, true, AddrMode::PreIndex(1))),
        enc_checked("strb w9, [x10], #1", enc::strb_post(W(9), X(10), 1).unwrap(), mem_single(9, Some(10), 1, false, false, false, false, AddrMode::PostIndex(1))),
        enc_checked("ldrh w11, [x12, #-2]!", enc::ldrh_pre(W(11), X(12), -2).unwrap(), mem_single(11, Some(12), 2, false, false, false, true, AddrMode::PreIndex(-2))),
        enc_checked("strh w13, [x14], #2", enc::strh_post(W(13), X(14), 2).unwrap(), mem_single(13, Some(14), 2, false, false, false, false, AddrMode::PostIndex(2))),
        enc_checked("ldrsb x15, [x16, #1]!", enc::ldrsb_pre(X(15), X(16), 1).unwrap(), mem_single(15, Some(16), 1, false, true, true, true, AddrMode::PreIndex(1))),
        enc_checked("ldrsh w17, [x18], #2", enc::ldrsh_post(W(17), X(18), 2).unwrap(), mem_single(17, Some(18), 2, false, false, true, true, AddrMode::PostIndex(2))),
        enc_checked("ldrsw x19, [x20, #-4]!", enc::ldrsw_pre(X(19), X(20), -4).unwrap(), mem_single(19, Some(20), 4, false, true, true, true, AddrMode::PreIndex(-4))),
        enc_checked("ldr q0, [x1, #16]!", enc::ldr_pre(Q(0), X(1), 16).unwrap(), mem_single(0, Some(1), 16, true, false, false, true, AddrMode::PreIndex(16))),
        enc_checked("str d1, [sp], #8", enc::str_post(D(1), SP, 8).unwrap(), mem_single(1, Some(31), 8, true, false, false, false, AddrMode::PostIndex(8))),
        enc_checked("ldr s2, [x3, #-4]!", enc::ldr_pre(S(2), X(3), -4).unwrap(), mem_single(2, Some(3), 4, true, false, false, true, AddrMode::PreIndex(-4))),
        enc_checked("str h3, [x4], #2", enc::str_post(H(3), X(4), 2).unwrap(), mem_single(3, Some(4), 2, true, false, false, false, AddrMode::PostIndex(2))),
        enc_checked("ldr b4, [x5], #1", enc::ldr_post(B(4), X(5), 1).unwrap(), mem_single(4, Some(5), 1, true, false, false, true, AddrMode::PostIndex(1))),
        // Register offset
        enc_checked("ldr x0, [x1, x2]", enc::ldr_reg(X(0), X(1), X(2), MemExtend::Lsl, false).unwrap(), mem_single(0, Some(1), 8, false, true, false, true, AddrMode::RegOffset { rm: 2, extend: MemExtend::Lsl, shift: 0, scaled: false })),
        enc_checked("ldr x3, [x4, x5, lsl #3]", enc::ldr_reg(X(3), X(4), X(5), MemExtend::Lsl, true).unwrap(), mem_single(3, Some(4), 8, false, true, false, true, AddrMode::RegOffset { rm: 5, extend: MemExtend::Lsl, shift: 3, scaled: true })),
        enc_checked("str w6, [sp, w7, uxtw #2]", enc::str_reg(W(6), SP, W(7), MemExtend::Uxtw, true).unwrap(), mem_single(6, Some(31), 4, false, false, false, false, AddrMode::RegOffset { rm: 7, extend: MemExtend::Uxtw, shift: 2, scaled: true })),
        enc_checked("ldr w8, [x9, w10, sxtw]", enc::ldr_reg(W(8), X(9), W(10), MemExtend::Sxtw, false).unwrap(), mem_single(8, Some(9), 4, false, false, false, true, AddrMode::RegOffset { rm: 10, extend: MemExtend::Sxtw, shift: 0, scaled: false })),
        enc_checked("str x11, [x12, x13, sxtx #3]", enc::str_reg(X(11), X(12), X(13), MemExtend::Sxtx, true).unwrap(), mem_single(11, Some(12), 8, false, true, false, false, AddrMode::RegOffset { rm: 13, extend: MemExtend::Sxtx, shift: 3, scaled: true })),
        enc_checked("ldrb w14, [x15, x16, lsl #0]", enc::ldrb_reg(W(14), X(15), X(16), MemExtend::Lsl, true).unwrap(), mem_single(14, Some(15), 1, false, false, false, true, AddrMode::RegOffset { rm: 16, extend: MemExtend::Lsl, shift: 0, scaled: true })),
        enc_checked("strh w17, [x18, w19, sxtw #1]", enc::strh_reg(W(17), X(18), W(19), MemExtend::Sxtw, true).unwrap(), mem_single(17, Some(18), 2, false, false, false, false, AddrMode::RegOffset { rm: 19, extend: MemExtend::Sxtw, shift: 1, scaled: true })),
        enc_checked("ldrsb x20, [x21, w22, uxtw]", enc::ldrsb_reg(X(20), X(21), W(22), MemExtend::Uxtw, false).unwrap(), mem_single(20, Some(21), 1, false, true, true, true, AddrMode::RegOffset { rm: 22, extend: MemExtend::Uxtw, shift: 0, scaled: false })),
        enc_checked("ldrsh w23, [x24, x25, sxtx #1]", enc::ldrsh_reg(W(23), X(24), X(25), MemExtend::Sxtx, true).unwrap(), mem_single(23, Some(24), 2, false, false, true, true, AddrMode::RegOffset { rm: 25, extend: MemExtend::Sxtx, shift: 1, scaled: true })),
        enc_checked("ldrsw x26, [x27, w28, sxtw #2]", enc::ldrsw_reg(X(26), X(27), W(28), MemExtend::Sxtw, true).unwrap(), mem_single(26, Some(27), 4, false, true, true, true, AddrMode::RegOffset { rm: 28, extend: MemExtend::Sxtw, shift: 2, scaled: true })),
        enc_checked("ldr q0, [x1, x2, lsl #4]", enc::ldr_reg(Q(0), X(1), X(2), MemExtend::Lsl, true).unwrap(), mem_single(0, Some(1), 16, true, false, false, true, AddrMode::RegOffset { rm: 2, extend: MemExtend::Lsl, shift: 4, scaled: true })),
        enc_checked("str d1, [x2, w3, uxtw #3]", enc::str_reg(D(1), X(2), W(3), MemExtend::Uxtw, true).unwrap(), mem_single(1, Some(2), 8, true, false, false, false, AddrMode::RegOffset { rm: 3, extend: MemExtend::Uxtw, shift: 3, scaled: true })),
        enc_checked("ldr s2, [x3, x4, sxtx #2]", enc::ldr_reg(S(2), X(3), X(4), MemExtend::Sxtx, true).unwrap(), mem_single(2, Some(3), 4, true, false, false, true, AddrMode::RegOffset { rm: 4, extend: MemExtend::Sxtx, shift: 2, scaled: true })),
        enc_checked("str h3, [x4, x5, lsl #1]", enc::str_reg(H(3), X(4), X(5), MemExtend::Lsl, true).unwrap(), mem_single(3, Some(4), 2, true, false, false, false, AddrMode::RegOffset { rm: 5, extend: MemExtend::Lsl, shift: 1, scaled: true })),
        enc_checked("ldr b4, [x5, x6]", enc::ldr_reg(B(4), X(5), X(6), MemExtend::Lsl, false).unwrap(), mem_single(4, Some(5), 1, true, false, false, true, AddrMode::RegOffset { rm: 6, extend: MemExtend::Lsl, shift: 0, scaled: false })),
        // Pairs: LDP / STP / LDPSW / LDNP / STNP
        enc_checked("ldp x0, x1, [sp]", enc::ldp(X(0), X(1), SP, 0).unwrap(), mem_pair(0, 1, 31, 8, false, true, false, true, false, AddrMode::ImmOffset(0))),
        enc_checked("stp x29, x30, [sp, #-16]!", enc::stp_pre(X(29), X(30), SP, -16).unwrap(), mem_pair(29, 30, 31, 8, false, true, false, false, false, AddrMode::PreIndex(-16))),
        enc_checked("ldp x29, x30, [sp], #16", enc::ldp_post(X(29), X(30), SP, 16).unwrap(), mem_pair(29, 30, 31, 8, false, true, false, true, false, AddrMode::PostIndex(16))),
        enc_checked("stp x2, x3, [x4, #504]", enc::stp(X(2), X(3), X(4), 504).unwrap(), mem_pair(2, 3, 4, 8, false, true, false, false, false, AddrMode::ImmOffset(504))),
        enc_checked("ldp x5, x6, [x7, #-512]", enc::ldp(X(5), X(6), X(7), -512).unwrap(), mem_pair(5, 6, 7, 8, false, true, false, true, false, AddrMode::ImmOffset(-512))),
        enc_checked("ldp w8, w9, [x10, #-256]", enc::ldp(W(8), W(9), X(10), -256).unwrap(), mem_pair(8, 9, 10, 4, false, false, false, true, false, AddrMode::ImmOffset(-256))),
        enc_checked("stp w11, w12, [x13, #252]!", enc::stp_pre(W(11), W(12), X(13), 252).unwrap(), mem_pair(11, 12, 13, 4, false, false, false, false, false, AddrMode::PreIndex(252))),
        enc_checked("ldp w14, w15, [x16], #-4", enc::ldp_post(W(14), W(15), X(16), -4).unwrap(), mem_pair(14, 15, 16, 4, false, false, false, true, false, AddrMode::PostIndex(-4))),
        enc_checked("ldp s0, s1, [x2, #8]", enc::ldp(S(0), S(1), X(2), 8).unwrap(), mem_pair(0, 1, 2, 4, true, false, false, true, false, AddrMode::ImmOffset(8))),
        enc_checked("stp d2, d3, [sp, #-16]!", enc::stp_pre(D(2), D(3), SP, -16).unwrap(), mem_pair(2, 3, 31, 8, true, false, false, false, false, AddrMode::PreIndex(-16))),
        enc_checked("ldp q4, q5, [x6, #1008]", enc::ldp(Q(4), Q(5), X(6), 1008).unwrap(), mem_pair(4, 5, 6, 16, true, false, false, true, false, AddrMode::ImmOffset(1008))),
        enc_checked("stp q6, q7, [x8], #-1024", enc::stp_post(Q(6), Q(7), X(8), -1024).unwrap(), mem_pair(6, 7, 8, 16, true, false, false, false, false, AddrMode::PostIndex(-1024))),
        enc_checked("ldpsw x0, x1, [x2, #-12]", enc::ldpsw(X(0), X(1), X(2), -12).unwrap(), mem_pair(0, 1, 2, 4, false, true, true, true, false, AddrMode::ImmOffset(-12))),
        enc_checked("ldpsw x3, x4, [x5, #8]!", enc::ldpsw_pre(X(3), X(4), X(5), 8).unwrap(), mem_pair(3, 4, 5, 4, false, true, true, true, false, AddrMode::PreIndex(8))),
        enc_checked("ldpsw x6, x7, [x8], #16", enc::ldpsw_post(X(6), X(7), X(8), 16).unwrap(), mem_pair(6, 7, 8, 4, false, true, true, true, false, AddrMode::PostIndex(16))),
        enc_checked("ldnp x9, x10, [x11, #64]", enc::ldnp(X(9), X(10), X(11), 64).unwrap(), mem_pair(9, 10, 11, 8, false, true, false, true, true, AddrMode::ImmOffset(64))),
        enc_checked("stnp q12, q13, [x14, #-32]", enc::stnp(Q(12), Q(13), X(14), -32).unwrap(), mem_pair(12, 13, 14, 16, true, false, false, false, true, AddrMode::ImmOffset(-32))),
        // Literal loads
        enc_checked("ldr x0, .+64", enc::ldr_lit(X(0), 64).unwrap(), mem_single(0, None, 8, false, true, false, true, AddrMode::Literal(64))),
        enc_checked("ldr w1, .-32", enc::ldr_lit(W(1), -32).unwrap(), mem_single(1, None, 4, false, false, false, true, AddrMode::Literal(-32))),
        enc_checked("ldrsw x2, .+128", enc::ldrsw_lit(X(2), 128).unwrap(), mem_single(2, None, 4, false, true, true, true, AddrMode::Literal(128))),
        enc_checked("ldr s3, .-16", enc::ldr_lit(S(3), -16).unwrap(), mem_single(3, None, 4, true, false, false, true, AddrMode::Literal(-16))),
        enc_checked("ldr d4, .+256", enc::ldr_lit(D(4), 256).unwrap(), mem_single(4, None, 8, true, false, false, true, AddrMode::Literal(256))),
        enc_checked("ldr q5, .-1024", enc::ldr_lit(Q(5), -1024).unwrap(), mem_single(5, None, 16, true, false, false, true, AddrMode::Literal(-1024))),
        // Exclusives & Acquire/Release
        enc_checked("ldxr x0, [x1]", enc::ldxr(X(0), X(1)).unwrap(), mem_excl(0, None, None, 1, 8, true, true, false)),
        enc_checked("ldxr w2, [sp]", enc::ldxr(W(2), SP).unwrap(), mem_excl(2, None, None, 31, 4, false, true, false)),
        enc_checked("ldxrb w3, [x4]", enc::ldxrb(W(3), X(4)).unwrap(), mem_excl(3, None, None, 4, 1, false, true, false)),
        enc_checked("ldxrh w5, [x6]", enc::ldxrh(W(5), X(6)).unwrap(), mem_excl(5, None, None, 6, 2, false, true, false)),
        enc_checked("ldaxr x7, [x8]", enc::ldaxr(X(7), X(8)).unwrap(), mem_excl(7, None, None, 8, 8, true, true, true)),
        enc_checked("ldaxrb w9, [x10]", enc::ldaxrb(W(9), X(10)).unwrap(), mem_excl(9, None, None, 10, 1, false, true, true)),
        enc_checked("ldaxrh w11, [x12]", enc::ldaxrh(W(11), X(12)).unwrap(), mem_excl(11, None, None, 12, 2, false, true, true)),
        enc_checked("stxr w0, x1, [x2]", enc::stxr(W(0), X(1), X(2)).unwrap(), mem_excl(1, None, Some(0), 2, 8, true, false, false)),
        enc_checked("stxr w3, w4, [sp]", enc::stxr(W(3), W(4), SP).unwrap(), mem_excl(4, None, Some(3), 31, 4, false, false, false)),
        enc_checked("stxrb w5, w6, [x7]", enc::stxrb(W(5), W(6), X(7)).unwrap(), mem_excl(6, None, Some(5), 7, 1, false, false, false)),
        enc_checked("stxrh w8, w9, [x10]", enc::stxrh(W(8), W(9), X(10)).unwrap(), mem_excl(9, None, Some(8), 10, 2, false, false, false)),
        enc_checked("stlxr w11, x12, [x13]", enc::stlxr(W(11), X(12), X(13)).unwrap(), mem_excl(12, None, Some(11), 13, 8, true, false, true)),
        enc_checked("stlxrb w14, w15, [x16]", enc::stlxrb(W(14), W(15), X(16)).unwrap(), mem_excl(15, None, Some(14), 16, 1, false, false, true)),
        enc_checked("stlxrh w17, w18, [x19]", enc::stlxrh(W(17), W(18), X(19)).unwrap(), mem_excl(18, None, Some(17), 19, 2, false, false, true)),
        enc_checked("ldar x0, [x1]", enc::ldar(X(0), X(1)).unwrap(), mem_ordered(0, 1, 8, true, false, true, false, AddrMode::Base)),
        enc_checked("ldar w2, [sp]", enc::ldar(W(2), SP).unwrap(), mem_ordered(2, 31, 4, false, false, true, false, AddrMode::Base)),
        enc_checked("ldarb w3, [x4]", enc::ldarb(W(3), X(4)).unwrap(), mem_ordered(3, 4, 1, false, false, true, false, AddrMode::Base)),
        enc_checked("ldarh w5, [x6]", enc::ldarh(W(5), X(6)).unwrap(), mem_ordered(5, 6, 2, false, false, true, false, AddrMode::Base)),
        enc_checked("stlr x7, [x8]", enc::stlr(X(7), X(8)).unwrap(), mem_ordered(7, 8, 8, true, false, false, false, AddrMode::Base)),
        enc_checked("stlr w9, [x10]", enc::stlr(W(9), X(10)).unwrap(), mem_ordered(9, 10, 4, false, false, false, false, AddrMode::Base)),
        enc_checked("stlrb w11, [x12]", enc::stlrb(W(11), X(12)).unwrap(), mem_ordered(11, 12, 1, false, false, false, false, AddrMode::Base)),
        enc_checked("stlrh w13, [x14]", enc::stlrh(W(13), X(14)).unwrap(), mem_ordered(13, 14, 2, false, false, false, false, AddrMode::Base)),

        // ==================== 4. Loads & Stores (Decode-Only) ====================
        // Unprivileged LDTR / STTR
        dec_only("ldtr x0, [x1, #8]", mem_unpriv(0, 1, 8, true, false, true, 8)),
        dec_only("sttr x2, [sp, #-16]", mem_unpriv(2, 31, 8, true, false, false, -16)),
        dec_only("ldtr w3, [x4, #4]", mem_unpriv(3, 4, 4, false, false, true, 4)),
        dec_only("sttr w5, [x6, #-4]", mem_unpriv(5, 6, 4, false, false, false, -4)),
        dec_only("ldtrb w7, [x8, #1]", mem_unpriv(7, 8, 1, false, false, true, 1)),
        dec_only("sttrb w9, [x10, #-1]", mem_unpriv(9, 10, 1, false, false, false, -1)),
        dec_only("ldtrh w11, [x12, #2]", mem_unpriv(11, 12, 2, false, false, true, 2)),
        dec_only("sttrh w13, [x14, #-2]", mem_unpriv(13, 14, 2, false, false, false, -2)),
        dec_only("ldtrsb x15, [x16, #3]", mem_unpriv(15, 16, 1, true, true, true, 3)),
        dec_only("ldtrsb w17, [x18, #-3]", mem_unpriv(17, 18, 1, false, true, true, -3)),
        dec_only("ldtrsh x19, [x20, #6]", mem_unpriv(19, 20, 2, true, true, true, 6)),
        dec_only("ldtrsh w21, [x22, #-6]", mem_unpriv(21, 22, 2, false, true, true, -6)),
        dec_only("ldtrsw x23, [x24, #12]", mem_unpriv(23, 24, 4, true, true, true, 12)),
        // Exclusive pairs: LDXP / LDAXP / STXP / STLXP
        dec_only("ldxp x0, x1, [x2]", mem_excl(0, Some(1), None, 2, 8, true, true, false)),
        dec_only("ldaxp w3, w4, [sp]", mem_excl(3, Some(4), None, 31, 4, false, true, true)),
        dec_only("stxp w5, x6, x7, [x8]", mem_excl(6, Some(7), Some(5), 8, 8, true, false, false)),
        dec_only("stlxp w9, w10, w11, [x12]", mem_excl(10, Some(11), Some(9), 12, 4, false, false, true)),
        // RCPC & RCPC2: LDAPR, LDAPUR, STLUR
        dec_only("ldapr x0, [x1]", mem_ordered(0, 1, 8, true, false, true, true, AddrMode::Base)),
        dec_only("ldapr w2, [x3]", mem_ordered(2, 3, 4, false, false, true, true, AddrMode::Base)),
        dec_only("ldaprb w4, [x5]", mem_ordered(4, 5, 1, false, false, true, true, AddrMode::Base)),
        dec_only("ldaprh w6, [x7]", mem_ordered(6, 7, 2, false, false, true, true, AddrMode::Base)),
        dec_only("ldapur x0, [x1, #-8]", mem_ordered(0, 1, 8, true, false, true, true, AddrMode::ImmOffset(-8))),
        dec_only("ldapur w2, [x3, #12]", mem_ordered(2, 3, 4, false, false, true, true, AddrMode::ImmOffset(12))),
        dec_only("ldapurb w4, [x5, #-1]", mem_ordered(4, 5, 1, false, false, true, true, AddrMode::ImmOffset(-1))),
        dec_only("ldapurh w6, [x7, #2]", mem_ordered(6, 7, 2, false, false, true, true, AddrMode::ImmOffset(2))),
        dec_only("ldapursb x8, [x9, #-3]", mem_ordered(8, 9, 1, true, true, true, true, AddrMode::ImmOffset(-3))),
        dec_only("ldapursh w10, [x11, #4]", mem_ordered(10, 11, 2, false, true, true, true, AddrMode::ImmOffset(4))),
        dec_only("ldapursw x12, [x13, #-16]", mem_ordered(12, 13, 4, true, true, true, true, AddrMode::ImmOffset(-16))),
        dec_only("stlur x14, [x15, #24]", mem_ordered(14, 15, 8, true, false, false, true, AddrMode::ImmOffset(24))),
        dec_only("stlur w16, [x17, #-4]", mem_ordered(16, 17, 4, false, false, false, true, AddrMode::ImmOffset(-4))),
        dec_only("stlurb w18, [x19, #1]", mem_ordered(18, 19, 1, false, false, false, true, AddrMode::ImmOffset(1))),
        dec_only("stlurh w20, [x21, #-2]", mem_ordered(20, 21, 2, false, false, false, true, AddrMode::ImmOffset(-2))),
        // LSE Atomics: LDADD, LDCLR, LDEOR, LDSET, LDSMAX, LDSMIN, LDUMAX, LDUMIN, SWP, CAS, CASP
        dec_only("ldadd x0, x1, [x2]", mem_atomic(AtomicOp::Add, 0, 1, 2, 8, true, false, false)),
        dec_only("ldadda w3, w4, [x5]", mem_atomic(AtomicOp::Add, 3, 4, 5, 4, false, true, false)),
        dec_only("ldaddl w6, w7, [x8]", mem_atomic(AtomicOp::Add, 6, 7, 8, 4, false, false, true)),
        dec_only("ldaddal x9, x10, [sp]", mem_atomic(AtomicOp::Add, 9, 10, 31, 8, true, true, true)),
        dec_only("ldaddb w11, w12, [x13]", mem_atomic(AtomicOp::Add, 11, 12, 13, 1, false, false, false)),
        dec_only("ldaddalh w14, w15, [x16]", mem_atomic(AtomicOp::Add, 14, 15, 16, 2, false, true, true)),
        dec_only("ldclr x0, x1, [x2]", mem_atomic(AtomicOp::Clr, 0, 1, 2, 8, true, false, false)),
        dec_only("ldclral w3, w4, [x5]", mem_atomic(AtomicOp::Clr, 3, 4, 5, 4, false, true, true)),
        dec_only("ldeor x6, x7, [x8]", mem_atomic(AtomicOp::Eor, 6, 7, 8, 8, true, false, false)),
        dec_only("ldeora w9, w10, [x11]", mem_atomic(AtomicOp::Eor, 9, 10, 11, 4, false, true, false)),
        dec_only("ldset x12, x13, [x14]", mem_atomic(AtomicOp::Set, 12, 13, 14, 8, true, false, false)),
        dec_only("ldsetl w15, w16, [x17]", mem_atomic(AtomicOp::Set, 15, 16, 17, 4, false, false, true)),
        dec_only("ldsmax x0, x1, [x2]", mem_atomic(AtomicOp::Smax, 0, 1, 2, 8, true, false, false)),
        dec_only("ldsminal w3, w4, [x5]", mem_atomic(AtomicOp::Smin, 3, 4, 5, 4, false, true, true)),
        dec_only("ldumax x6, x7, [x8]", mem_atomic(AtomicOp::Umax, 6, 7, 8, 8, true, false, false)),
        dec_only("lduminalb w9, w10, [x11]", mem_atomic(AtomicOp::Umin, 9, 10, 11, 1, false, true, true)),
        dec_only("swp x0, x1, [x2]", mem_atomic(AtomicOp::Swp, 0, 1, 2, 8, true, false, false)),
        dec_only("swpa w3, w4, [x5]", mem_atomic(AtomicOp::Swp, 3, 4, 5, 4, false, true, false)),
        dec_only("swplh w6, w7, [x8]", mem_atomic(AtomicOp::Swp, 6, 7, 8, 2, false, false, true)),
        dec_only("swpalb w9, w10, [x11]", mem_atomic(AtomicOp::Swp, 9, 10, 11, 1, false, true, true)),
        dec_only("cas x0, x1, [x2]", mem_atomic(AtomicOp::Cas, 0, 1, 2, 8, true, false, false)),
        dec_only("casa w3, w4, [x5]", mem_atomic(AtomicOp::Cas, 3, 4, 5, 4, false, true, false)),
        dec_only("caslh w6, w7, [x8]", mem_atomic(AtomicOp::Cas, 6, 7, 8, 2, false, false, true)),
        dec_only("casalb w9, w10, [x11]", mem_atomic(AtomicOp::Cas, 9, 10, 11, 1, false, true, true)),
        dec_only("casp x0, x1, x2, x3, [x4]", mem_atomic(AtomicOp::Casp, 0, 2, 4, 8, true, false, false)),
        dec_only("caspal x6, x7, x8, x9, [sp]", mem_atomic(AtomicOp::Casp, 6, 8, 31, 8, true, true, true)),
        dec_only("caspa w10, w11, w12, w13, [x14]", mem_atomic(AtomicOp::Casp, 10, 12, 14, 4, false, true, false)),
        dec_only("caspl w16, w17, w18, w19, [x20]", mem_atomic(AtomicOp::Casp, 16, 18, 20, 4, false, false, true)),
        // PAC loads: LDRAA / LDRAB
        dec_only("ldraa x0, [x1, #16]", mem_pac(0, 1, false, AddrMode::ImmOffset(16))),
        dec_only("ldraa x2, [x3, #-24]!", mem_pac(2, 3, false, AddrMode::PreIndex(-24))),
        dec_only("ldrab x4, [sp, #4088]", mem_pac(4, 31, true, AddrMode::ImmOffset(4088))),
        dec_only("ldrab x5, [x6, #-4096]!", mem_pac(5, 6, true, AddrMode::PreIndex(-4096))),
        // SIMD structure loads/stores (multiple, single, replicate, post-index)
        dec_only("ld1 {v0.16b}, [x1]", mem_simd(0, 1, true, SimdStructInfo { structure_elements: 1, reg_count: 1, elem_size: 1, q: true, lane: None, replicate: false }, AddrMode::Base)),
        dec_only("ld1 {v1.8h, v2.8h}, [x3], #32", mem_simd(1, 3, true, SimdStructInfo { structure_elements: 1, reg_count: 2, elem_size: 2, q: true, lane: None, replicate: false }, AddrMode::PostIndex(32))),
        dec_only("st1 {v3.2s, v4.2s, v5.2s}, [x6], x7", mem_simd(3, 6, false, SimdStructInfo { structure_elements: 1, reg_count: 3, elem_size: 4, q: false, lane: None, replicate: false }, AddrMode::PostIndexReg(7))),
        dec_only("ld1 {v0.1d, v1.1d, v2.1d, v3.1d}, [x4]", mem_simd(0, 4, true, SimdStructInfo { structure_elements: 1, reg_count: 4, elem_size: 8, q: false, lane: None, replicate: false }, AddrMode::Base)),
        dec_only("ld2 {v4.4s, v5.4s}, [x8], #32", mem_simd(4, 8, true, SimdStructInfo { structure_elements: 2, reg_count: 2, elem_size: 4, q: true, lane: None, replicate: false }, AddrMode::PostIndex(32))),
        dec_only("st2 {v6.8b, v7.8b}, [x9]", mem_simd(6, 9, false, SimdStructInfo { structure_elements: 2, reg_count: 2, elem_size: 1, q: false, lane: None, replicate: false }, AddrMode::Base)),
        dec_only("ld3 {v8.4h, v9.4h, v10.4h}, [x10], x11", mem_simd(8, 10, true, SimdStructInfo { structure_elements: 3, reg_count: 3, elem_size: 2, q: false, lane: None, replicate: false }, AddrMode::PostIndexReg(11))),
        dec_only("st3 {v12.2d, v13.2d, v14.2d}, [x12], #48", mem_simd(12, 12, false, SimdStructInfo { structure_elements: 3, reg_count: 3, elem_size: 8, q: true, lane: None, replicate: false }, AddrMode::PostIndex(48))),
        dec_only("ld4 {v16.16b, v17.16b, v18.16b, v19.16b}, [x13], #64", mem_simd(16, 13, true, SimdStructInfo { structure_elements: 4, reg_count: 4, elem_size: 1, q: true, lane: None, replicate: false }, AddrMode::PostIndex(64))),
        dec_only("st4 {v20.2s, v21.2s, v22.2s, v23.2s}, [sp]", mem_simd(20, 31, false, SimdStructInfo { structure_elements: 4, reg_count: 4, elem_size: 4, q: false, lane: None, replicate: false }, AddrMode::Base)),
        dec_only("ld1 {v0.b}[15], [x1]", mem_simd(0, 1, true, SimdStructInfo { structure_elements: 1, reg_count: 1, elem_size: 1, q: true, lane: Some(15), replicate: false }, AddrMode::Base)),
        dec_only("st2 {v2.h, v3.h}[5], [x4], #4", mem_simd(2, 4, false, SimdStructInfo { structure_elements: 2, reg_count: 2, elem_size: 2, q: true, lane: Some(5), replicate: false }, AddrMode::PostIndex(4))),
        dec_only("ld3 {v5.s, v6.s, v7.s}[2], [x8], x9", mem_simd(5, 8, true, SimdStructInfo { structure_elements: 3, reg_count: 3, elem_size: 4, q: true, lane: Some(2), replicate: false }, AddrMode::PostIndexReg(9))),
        dec_only("st4 {v10.d, v11.d, v12.d, v13.d}[1], [x14], #32", mem_simd(10, 14, false, SimdStructInfo { structure_elements: 4, reg_count: 4, elem_size: 8, q: true, lane: Some(1), replicate: false }, AddrMode::PostIndex(32))),
        dec_only("ld1r {v0.16b}, [x1], #1", mem_simd(0, 1, true, SimdStructInfo { structure_elements: 1, reg_count: 1, elem_size: 1, q: true, lane: None, replicate: true }, AddrMode::PostIndex(1))),
        dec_only("ld2r {v2.4h, v3.4h}, [x4]", mem_simd(2, 4, true, SimdStructInfo { structure_elements: 2, reg_count: 2, elem_size: 2, q: false, lane: None, replicate: true }, AddrMode::Base)),
        dec_only("ld3r {v5.4s, v6.4s, v7.4s}, [x8], x9", mem_simd(5, 8, true, SimdStructInfo { structure_elements: 3, reg_count: 3, elem_size: 4, q: true, lane: None, replicate: true }, AddrMode::PostIndexReg(9))),
        dec_only("ld4r {v10.2d, v11.2d, v12.2d, v13.2d}, [x14], #32", mem_simd(10, 14, true, SimdStructInfo { structure_elements: 4, reg_count: 4, elem_size: 8, q: true, lane: None, replicate: true }, AddrMode::PostIndex(32))),
        // Prefetch: PRFM / PRFUM
        dec_only("prfm pldl1keep, [x0, #64]", mem_prefetch(0, Some(0), AddrMode::ImmOffset(64))),
        dec_only("prfm pstl1strm, [x1, x2, lsl #3]", mem_prefetch(17, Some(1), AddrMode::RegOffset { rm: 2, extend: MemExtend::Lsl, shift: 3, scaled: true })),
        dec_only("prfm pldl2keep, .+32", mem_prefetch(2, None, AddrMode::Literal(32))),
        dec_only("prfum pldl1keep, [x3, #-16]", mem_prefetch(0, Some(3), AddrMode::ImmOffset(-16))),

        // ==================== 5. Branches (Encodable + PAC Decode-Only) ====================
        enc_checked("b .", enc::b(0).unwrap(), Insn::Branch(BranchOp::B { offset: 0 })),
        enc_checked("b .+16", enc::b(16).unwrap(), Insn::Branch(BranchOp::B { offset: 16 })),
        enc_checked("b .-64", enc::b(-64).unwrap(), Insn::Branch(BranchOp::B { offset: -64 })),
        enc_checked("b .+134217724", enc::b(134_217_724).unwrap(), Insn::Branch(BranchOp::B { offset: 134_217_724 })),
        enc_checked("b .-134217728", enc::b(-134_217_728).unwrap(), Insn::Branch(BranchOp::B { offset: -134_217_728 })),
        enc_checked("bl .+256", enc::bl(256).unwrap(), Insn::Branch(BranchOp::Bl { offset: 256 })),
        enc_checked("bl .-1024", enc::bl(-1024).unwrap(), Insn::Branch(BranchOp::Bl { offset: -1024 })),
        enc_checked("b.eq .+12", enc::b_cond(Cond::Eq, 12).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Eq, offset: 12 })),
        enc_checked("b.ne .-12", enc::b_cond(Cond::Ne, -12).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Ne, offset: -12 })),
        enc_checked("b.cs .+20", enc::b_cond(Cond::Cs, 20).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Cs, offset: 20 })),
        enc_checked("b.cc .-20", enc::b_cond(Cond::Cc, -20).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Cc, offset: -20 })),
        enc_checked("b.mi .+24", enc::b_cond(Cond::Mi, 24).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Mi, offset: 24 })),
        enc_checked("b.pl .-24", enc::b_cond(Cond::Pl, -24).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Pl, offset: -24 })),
        enc_checked("b.vs .+28", enc::b_cond(Cond::Vs, 28).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Vs, offset: 28 })),
        enc_checked("b.vc .-28", enc::b_cond(Cond::Vc, -28).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Vc, offset: -28 })),
        enc_checked("b.hi .+32", enc::b_cond(Cond::Hi, 32).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Hi, offset: 32 })),
        enc_checked("b.ls .-32", enc::b_cond(Cond::Ls, -32).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Ls, offset: -32 })),
        enc_checked("b.ge .+36", enc::b_cond(Cond::Ge, 36).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Ge, offset: 36 })),
        enc_checked("b.lt .-36", enc::b_cond(Cond::Lt, -36).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Lt, offset: -36 })),
        enc_checked("b.gt .+40", enc::b_cond(Cond::Gt, 40).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Gt, offset: 40 })),
        enc_checked("b.le .-40", enc::b_cond(Cond::Le, -40).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Le, offset: -40 })),
        enc_checked("b.al .+1048572", enc::b_cond(Cond::Al, 1_048_572).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Al, offset: 1_048_572 })),
        enc_checked("b.nv .-1048576", enc::b_cond(Cond::Nv, -1_048_576).unwrap(), Insn::Branch(BranchOp::BCond { cond: Cond::Nv, offset: -1_048_576 })),
        enc_checked("cbz x0, .+64", enc::cbz(X(0), 64).unwrap(), Insn::Branch(BranchOp::Cbz { rt: 0, is_64: true, nonzero: false, offset: 64 })),
        enc_checked("cbz w1, .-64", enc::cbz(W(1), -64).unwrap(), Insn::Branch(BranchOp::Cbz { rt: 1, is_64: false, nonzero: false, offset: -64 })),
        enc_checked("cbnz x2, .+1048572", enc::cbnz(X(2), 1_048_572).unwrap(), Insn::Branch(BranchOp::Cbz { rt: 2, is_64: true, nonzero: true, offset: 1_048_572 })),
        enc_checked("cbnz w3, .-1048576", enc::cbnz(W(3), -1_048_576).unwrap(), Insn::Branch(BranchOp::Cbz { rt: 3, is_64: false, nonzero: true, offset: -1_048_576 })),
        enc_checked("tbz w4, #0, .+16", enc::tbz(W(4), 0, 16).unwrap(), Insn::Branch(BranchOp::Tbz { rt: 4, bit: 0, nonzero: false, offset: 16 })),
        enc_checked("tbz w5, #31, .-16", enc::tbz(W(5), 31, -16).unwrap(), Insn::Branch(BranchOp::Tbz { rt: 5, bit: 31, nonzero: false, offset: -16 })),
        enc_checked("tbnz x6, #32, .+32764", enc::tbnz(X(6), 32, 32_764).unwrap(), Insn::Branch(BranchOp::Tbz { rt: 6, bit: 32, nonzero: true, offset: 32_764 })),
        enc_checked("tbnz x7, #63, .-32768", enc::tbnz(X(7), 63, -32_768).unwrap(), Insn::Branch(BranchOp::Tbz { rt: 7, bit: 63, nonzero: true, offset: -32_768 })),
        enc_checked("br x16", enc::br(X(16)).unwrap(), Insn::Branch(BranchOp::Br { rn: 16, pac: PacAuth::None })),
        enc_checked("blr x8", enc::blr(X(8)).unwrap(), Insn::Branch(BranchOp::Blr { rn: 8, pac: PacAuth::None })),
        enc_checked("ret", enc::ret_lr(), Insn::Branch(BranchOp::Ret { rn: 30, pac: PacAuth::None })),
        enc_checked("ret x9", enc::ret(X(9)).unwrap(), Insn::Branch(BranchOp::Ret { rn: 9, pac: PacAuth::None })),
        // PAC branches (decode-only)
        dec_only("braa x0, x1", Insn::Branch(BranchOp::Br { rn: 0, pac: PacAuth::KeyA(1) })),
        dec_only("brab x2, sp", Insn::Branch(BranchOp::Br { rn: 2, pac: PacAuth::KeyB(31) })),
        dec_only("braaz x3", Insn::Branch(BranchOp::Br { rn: 3, pac: PacAuth::KeyAZ })),
        dec_only("brabz x4", Insn::Branch(BranchOp::Br { rn: 4, pac: PacAuth::KeyBZ })),
        dec_only("blraa x5, x6", Insn::Branch(BranchOp::Blr { rn: 5, pac: PacAuth::KeyA(6) })),
        dec_only("blrab x7, sp", Insn::Branch(BranchOp::Blr { rn: 7, pac: PacAuth::KeyB(31) })),
        dec_only("blraaz x8", Insn::Branch(BranchOp::Blr { rn: 8, pac: PacAuth::KeyAZ })),
        dec_only("blrabz x9", Insn::Branch(BranchOp::Blr { rn: 9, pac: PacAuth::KeyBZ })),
        dec_only("retaa", Insn::Branch(BranchOp::Ret { rn: 30, pac: PacAuth::KeyAZ })),
        dec_only("retab", Insn::Branch(BranchOp::Ret { rn: 30, pac: PacAuth::KeyBZ })),

        // ==================== 6. System, Barriers, Hints, Exceptions ====================
        enc_checked("nop", enc::nop(), Insn::Sys(SysOp::Hint { imm7: 0, kind: HintKind::Nop })),
        enc_checked("hint #0", enc::hint(0).unwrap(), Insn::Sys(SysOp::Hint { imm7: 0, kind: HintKind::Nop })),
        enc_checked("hint #1", enc::hint(1).unwrap(), Insn::Sys(SysOp::Hint { imm7: 1, kind: HintKind::Yield })),
        enc_checked("hint #25", enc::hint(25).unwrap(), Insn::Sys(SysOp::Hint { imm7: 25, kind: HintKind::Paciasp })),
        enc_checked("hint #127", enc::hint(127).unwrap(), Insn::Sys(SysOp::Hint { imm7: 127, kind: HintKind::Other })),
        enc_checked("bti", enc::bti(BtiTarget::None), Insn::Sys(SysOp::Hint { imm7: 32, kind: HintKind::Bti(BtiTarget::None) })),
        enc_checked("bti c", enc::bti(BtiTarget::C), Insn::Sys(SysOp::Hint { imm7: 34, kind: HintKind::Bti(BtiTarget::C) })),
        enc_checked("bti j", enc::bti(BtiTarget::J), Insn::Sys(SysOp::Hint { imm7: 36, kind: HintKind::Bti(BtiTarget::J) })),
        enc_checked("bti jc", enc::bti(BtiTarget::Jc), Insn::Sys(SysOp::Hint { imm7: 38, kind: HintKind::Bti(BtiTarget::Jc) })),
        enc_checked("dmb oshld", enc::dmb(BarrierOp::OSHLD).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::OSHLD })),
        enc_checked("dmb oshst", enc::dmb(BarrierOp::OSHST).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::OSHST })),
        enc_checked("dmb osh", enc::dmb(BarrierOp::OSH).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::OSH })),
        enc_checked("dmb nshld", enc::dmb(BarrierOp::NSHLD).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::NSHLD })),
        enc_checked("dmb nshst", enc::dmb(BarrierOp::NSHST).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::NSHST })),
        enc_checked("dmb nsh", enc::dmb(BarrierOp::NSH).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::NSH })),
        enc_checked("dmb ishld", enc::dmb(BarrierOp::ISHLD).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::ISHLD })),
        enc_checked("dmb ishst", enc::dmb(BarrierOp::ISHST).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::ISHST })),
        enc_checked("dmb ish", enc::dmb(BarrierOp::ISH).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::ISH })),
        enc_checked("dmb ld", enc::dmb(BarrierOp::LD).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::LD })),
        enc_checked("dmb st", enc::dmb(BarrierOp::ST).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::ST })),
        enc_checked("dmb sy", enc::dmb(BarrierOp::SY).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dmb, op: BarrierOp::SY })),
        enc_checked("dsb ish", enc::dsb(BarrierOp::ISH).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dsb, op: BarrierOp::ISH })),
        enc_checked("dsb sy", enc::dsb(BarrierOp::SY).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Dsb, op: BarrierOp::SY })),
        enc_checked("isb", enc::isb(BarrierOp::SY).unwrap(), Insn::Sys(SysOp::Barrier { kind: BarrierKind::Isb, op: BarrierOp::SY })),
        enc_checked("svc #0", enc::svc(0), Insn::Sys(SysOp::Exception { kind: ExceptionKind::Svc, imm16: 0 })),
        enc_checked("svc #0x80", enc::svc(0x80), Insn::Sys(SysOp::Exception { kind: ExceptionKind::Svc, imm16: 0x80 })),
        enc_checked("hvc #1", enc::hvc(1), Insn::Sys(SysOp::Exception { kind: ExceptionKind::Hvc, imm16: 1 })),
        enc_checked("smc #2", enc::smc(2), Insn::Sys(SysOp::Exception { kind: ExceptionKind::Smc, imm16: 2 })),
        enc_checked("brk #0xf000", enc::brk(0xF000), Insn::Sys(SysOp::Exception { kind: ExceptionKind::Brk, imm16: 0xF000 })),
        enc_checked("hlt #0xffff", enc::hlt(0xFFFF), Insn::Sys(SysOp::Exception { kind: ExceptionKind::Hlt, imm16: 0xFFFF })),
        // Decode-only system instructions
        dec_only("yield", Insn::Sys(SysOp::Hint { imm7: 1, kind: HintKind::Yield })),
        dec_only("wfe", Insn::Sys(SysOp::Hint { imm7: 2, kind: HintKind::Wfe })),
        dec_only("wfi", Insn::Sys(SysOp::Hint { imm7: 3, kind: HintKind::Wfi })),
        dec_only("sev", Insn::Sys(SysOp::Hint { imm7: 4, kind: HintKind::Sev })),
        dec_only("sevl", Insn::Sys(SysOp::Hint { imm7: 5, kind: HintKind::Sevl })),
        dec_only("xpaclri", Insn::Sys(SysOp::Hint { imm7: 7, kind: HintKind::Xpaclri })),
        dec_only("csdb", Insn::Sys(SysOp::Hint { imm7: 20, kind: HintKind::Csdb })),
        dec_only("paciaz", Insn::Sys(SysOp::Hint { imm7: 24, kind: HintKind::Paciaz })),
        dec_only("paciasp", Insn::Sys(SysOp::Hint { imm7: 25, kind: HintKind::Paciasp })),
        dec_only("pacibz", Insn::Sys(SysOp::Hint { imm7: 26, kind: HintKind::Pacibz })),
        dec_only("pacibsp", Insn::Sys(SysOp::Hint { imm7: 27, kind: HintKind::Pacibsp })),
        dec_only("autiaz", Insn::Sys(SysOp::Hint { imm7: 28, kind: HintKind::Autiaz })),
        dec_only("autiasp", Insn::Sys(SysOp::Hint { imm7: 29, kind: HintKind::Autiasp })),
        dec_only("autibz", Insn::Sys(SysOp::Hint { imm7: 30, kind: HintKind::Autibz })),
        dec_only("autibsp", Insn::Sys(SysOp::Hint { imm7: 31, kind: HintKind::Autibsp })),
        dec_only("clrex", Insn::Sys(SysOp::Clrex { crm: 15 })),
        dec_only("clrex #7", Insn::Sys(SysOp::Clrex { crm: 7 })),
        dec_only("sb", Insn::Sys(SysOp::Barrier { kind: BarrierKind::Sb, op: BarrierOp(0) })),
        dec_only("eret", Insn::Sys(SysOp::Eret { pac: EretPac::None })),
        dec_only("eretaa", Insn::Sys(SysOp::Eret { pac: EretPac::KeyA })),
        dec_only("eretab", Insn::Sys(SysOp::Eret { pac: EretPac::KeyB })),
        // MSR (immediate) PSTATE fields
        dec_only("msr spsel, #1", Insn::Sys(SysOp::MsrImm { field: PStateField::SpSel, imm4: 1 })),
        dec_only("msr daifset, #15", Insn::Sys(SysOp::MsrImm { field: PStateField::DaifSet, imm4: 15 })),
        dec_only("msr daifclr, #2", Insn::Sys(SysOp::MsrImm { field: PStateField::DaifClr, imm4: 2 })),
        dec_only("msr uao, #1", Insn::Sys(SysOp::MsrImm { field: PStateField::Uao, imm4: 1 })),
        dec_only("msr pan, #1", Insn::Sys(SysOp::MsrImm { field: PStateField::Pan, imm4: 1 })),
        dec_only("msr ssbs, #1", Insn::Sys(SysOp::MsrImm { field: PStateField::Ssbs, imm4: 1 })),
        dec_only("msr dit, #1", Insn::Sys(SysOp::MsrImm { field: PStateField::Dit, imm4: 1 })),
        dec_only("msr tco, #0", Insn::Sys(SysOp::MsrImm { field: PStateField::Tco, imm4: 0 })),
        // SYS / SYSL (DC, IC, AT, TLBI)
        dec_only("dc zva, x0", Insn::Sys(SysOp::Sys { op1: 3, crn: 7, crm: 4, op2: 1, rt: 0 })),
        dec_only("dc civac, x1", Insn::Sys(SysOp::Sys { op1: 3, crn: 7, crm: 14, op2: 1, rt: 1 })),
        dec_only("ic iallu", Insn::Sys(SysOp::Sys { op1: 0, crn: 7, crm: 5, op2: 0, rt: 31 })),
        dec_only("ic ivau, x2", Insn::Sys(SysOp::Sys { op1: 3, crn: 7, crm: 5, op2: 1, rt: 2 })),
        dec_only("at s1e0r, x3", Insn::Sys(SysOp::Sys { op1: 0, crn: 7, crm: 8, op2: 2, rt: 3 })),
        dec_only("tlbi vmalle1is", Insn::Sys(SysOp::Sys { op1: 0, crn: 8, crm: 3, op2: 0, rt: 31 })),
        dec_only("tlbi vae1is, x4", Insn::Sys(SysOp::Sys { op1: 0, crn: 8, crm: 3, op2: 1, rt: 4 })),
        dec_only("sysl x5, #3, c7, c4, #1", Insn::Sys(SysOp::Sysl { op1: 3, crn: 7, crm: 4, op2: 1, rt: 5 })),
        // FlagM / FlagM2 (treated as Plain)
        dec_only("cfinv", Insn::Plain),
        dec_only("xaflag", Insn::Plain),
        dec_only("axflag", Insn::Plain),
    ]
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn parse_golden_s_instructions(src: &str) -> Vec<String> {
    src.lines()
        .map(|l| l.split("//").next().unwrap_or("").trim())
        .filter(|l| !l.is_empty() && !l.starts_with('.'))
        .map(|l| l.to_string())
        .collect()
}

#[test]
fn golden_s_matches_manifest() {
    let path = manifest_dir().join("tests").join("golden.s");
    let src = fs::read_to_string(&path).expect("tests/golden.s must exist");
    let insns = parse_golden_s_instructions(&src);
    let manifest = cases();
    assert_eq!(
        insns.len(),
        manifest.len(),
        "golden.s instruction count ({}) != manifest count ({})",
        insns.len(),
        manifest.len()
    );
    for (i, (s_line, case)) in insns.iter().zip(manifest.iter()).enumerate() {
        assert_eq!(s_line, case.asm, "line mismatch at instruction #{i}");
        if let Some(word) = case.enc {
            assert_eq!(
                decode(word),
                case.dec,
                "self round-trip mismatch at #{i} ({})",
                case.asm
            );
        }
    }
}

#[test]
fn golden_against_assembler() {
    let path = manifest_dir().join("tests").join("golden.txt");
    if !path.exists() {
        eprintln!(
            "skipping golden_against_assembler: {} not found \
             (generate from tests/golden.s with clang + llvm-objdump as `HEX\\tassembly`)",
            path.display()
        );
        return;
    }

    let text = fs::read_to_string(&path).expect("failed to read tests/golden.txt");
    let rows: Vec<(u32, &str)> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("//"))
        .enumerate()
        .map(|(line_no, line)| {
            let (hex_str, asm_str) = line.split_once('\t').unwrap_or_else(|| {
                panic!("golden.txt line {}: expected `HEX<TAB>assembly`, got `{line}`", line_no + 1)
            });
            let hex_clean = hex_str
                .trim()
                .trim_start_matches("0x")
                .trim_start_matches("0X");
            let word = u32::from_str_radix(hex_clean, 16).unwrap_or_else(|e| {
                panic!("golden.txt line {}: invalid hex `{hex_str}`: {e}", line_no + 1)
            });
            (word, asm_str.trim())
        })
        .collect();

    let manifest = cases();
    assert_eq!(
        rows.len(),
        manifest.len(),
        "golden.txt has {} instructions, expected {} (from golden.s)",
        rows.len(),
        manifest.len()
    );

    let mut enc_checked_count = 0usize;
    let mut dec_checked_count = 0usize;

    for (i, ((word, asm_col), case)) in rows.iter().zip(manifest.iter()).enumerate() {
        if let Some(enc_word) = case.enc {
            assert_eq!(
                enc_word, *word,
                "ENC mismatch at #{i} (`{}` / objdump `{asm_col}`): \
                 enc produced {enc_word:#010x}, assembler produced {word:#010x}",
                case.asm
            );
            enc_checked_count += 1;
        }
        let decoded = decode(*word);
        assert_eq!(
            decoded, case.dec,
            "DEC mismatch at #{i} (`{}` / objdump `{asm_col}`, word={word:#010x})",
            case.asm
        );
        dec_checked_count += 1;
    }

    eprintln!(
        "golden_against_assembler PASSED: {enc_checked_count} enc + {dec_checked_count} dec verified"
    );
}
