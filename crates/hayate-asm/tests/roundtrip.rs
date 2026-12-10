//! Round-trip tests verifying `dec::decode(enc::*(..))` recovers every operand
//! across loads/stores, branches, system instructions, and verifies data-processing
//! instructions classify as `Insn::Plain`.

use hayate_asm::dec::{
    decode, AddrMode, BarrierKind, BranchOp, ExceptionKind, HintKind, Insn, MemKind, PacAuth, SysOp,
};
use hayate_asm::enc;
use hayate_asm::{
    BarrierOp, BtiTarget, Cond, Extend, MemExtend, Shift, SysReg, B, D, H, Q, S, SP, W, WSP, WZR,
    X, XZR,
};

#[test]
fn roundtrip_single_loads_and_stores() {
    // Unsigned scaled immediate across GPR + SIMD/FP
    let w = enc::ldr_uimm(X(5), SP, 0x108).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.kind, MemKind::Single);
            assert_eq!(m.rt, 5);
            assert_eq!(m.rn, Some(31));
            assert_eq!(m.access_size, 8);
            assert_eq!(m.elem_size, 8);
            assert_eq!(m.elem_count, 1);
            assert!(!m.fp && m.dst_64 && !m.signed && m.is_load && !m.is_store && !m.writeback);
            assert_eq!(m.addr, AddrMode::ImmOffset(0x108));
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::str_uimm(Q(31), X(12), 0x30).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.kind, MemKind::Single);
            assert_eq!(m.rt, 31);
            assert_eq!(m.rn, Some(12));
            assert_eq!(m.access_size, 16);
            assert!(m.fp && m.is_store && !m.is_load && !m.writeback);
            assert_eq!(m.addr, AddrMode::ImmOffset(0x30));
        }
        other => panic!("unexpected {other:?}"),
    }

    // Unscaled, pre-index, post-index
    let w = enc::ldur(D(7), X(2), -256).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.rt, 7);
            assert_eq!(m.rn, Some(2));
            assert_eq!(m.access_size, 8);
            assert!(m.fp && m.is_load && !m.writeback);
            assert_eq!(m.addr, AddrMode::ImmOffset(-256));
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::str_pre(S(14), SP, -16).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.rt, 14);
            assert_eq!(m.rn, Some(31));
            assert_eq!(m.access_size, 4);
            assert!(m.fp && m.is_store && m.writeback);
            assert_eq!(m.addr, AddrMode::PreIndex(-16));
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::ldr_post(H(1), X(9), 255).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.rt, 1);
            assert_eq!(m.rn, Some(9));
            assert_eq!(m.access_size, 2);
            assert!(m.fp && m.is_load && m.writeback);
            assert_eq!(m.addr, AddrMode::PostIndex(255));
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::stur(B(20), X(3), -1).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.rt, 20);
            assert_eq!(m.rn, Some(3));
            assert_eq!(m.access_size, 1);
            assert!(m.fp && m.is_store && !m.writeback);
            assert_eq!(m.addr, AddrMode::ImmOffset(-1));
        }
        other => panic!("unexpected {other:?}"),
    }

    // Sub-word and signed forms
    let w = enc::ldrsb_uimm(X(4), X(1), 17).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!((m.rt, m.rn, m.access_size), (4, Some(1), 1));
            assert!(m.signed && m.dst_64 && m.is_load && !m.fp);
            assert_eq!(m.addr, AddrMode::ImmOffset(17));
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::ldrsh_post(W(6), SP, -2).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!((m.rt, m.rn, m.access_size), (6, Some(31), 2));
            assert!(m.signed && !m.dst_64 && m.is_load && m.writeback);
            assert_eq!(m.addr, AddrMode::PostIndex(-2));
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::ldrsw_reg(X(8), X(10), W(11), MemExtend::Sxtw, true).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!((m.rt, m.rn, m.rm, m.access_size), (8, Some(10), Some(11), 4));
            assert!(m.signed && m.dst_64 && m.is_load);
            assert_eq!(
                m.addr,
                AddrMode::RegOffset {
                    rm: 11,
                    extend: MemExtend::Sxtw,
                    shift: 2,
                    scaled: true,
                }
            );
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::str_reg(Q(2), X(4), X(5), MemExtend::Lsl, true).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!((m.rt, m.rn, m.rm, m.access_size), (2, Some(4), Some(5), 16));
            assert!(m.fp && m.is_store);
            assert_eq!(
                m.addr,
                AddrMode::RegOffset {
                    rm: 5,
                    extend: MemExtend::Lsl,
                    shift: 4,
                    scaled: true,
                }
            );
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn roundtrip_pairs_literals_exclusives_ordered() {
    // Pairs: W, X, S, D, Q, LDPSW, LDNP/STNP
    let w = enc::stp_pre(X(29), X(30), SP, -16).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.kind, MemKind::Pair { non_temporal: false });
            assert_eq!((m.rt, m.rt2, m.rn), (29, Some(30), Some(31)));
            assert_eq!((m.access_size, m.elem_size, m.elem_count), (16, 8, 2));
            assert!(m.is_store && m.writeback && m.dst_64 && !m.fp);
            assert_eq!(m.addr, AddrMode::PreIndex(-16));
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::ldp_post(Q(0), Q(1), X(8), 32).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.kind, MemKind::Pair { non_temporal: false });
            assert_eq!((m.rt, m.rt2, m.rn), (0, Some(1), Some(8)));
            assert_eq!((m.access_size, m.elem_size, m.elem_count), (32, 16, 2));
            assert!(m.is_load && m.writeback && m.fp);
            assert_eq!(m.addr, AddrMode::PostIndex(32));
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::ldpsw(X(2), X(3), X(4), -256).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.kind, MemKind::Pair { non_temporal: false });
            assert_eq!((m.access_size, m.elem_size, m.elem_count), (8, 4, 2));
            assert!(m.is_load && m.signed && m.dst_64 && !m.writeback);
            assert_eq!(m.addr, AddrMode::ImmOffset(-256));
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::ldnp(W(1), W(2), X(3), 252).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.kind, MemKind::Pair { non_temporal: true });
            assert_eq!((m.access_size, m.elem_size, m.elem_count), (8, 4, 2));
            assert_eq!(m.addr, AddrMode::ImmOffset(252));
        }
        other => panic!("unexpected {other:?}"),
    }

    // Literals
    let w = enc::ldr_lit(X(16), -4096).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.kind, MemKind::Single);
            assert_eq!((m.rt, m.rn, m.access_size), (16, None, 8));
            assert!(m.is_load && m.dst_64 && !m.fp);
            assert_eq!(m.addr, AddrMode::Literal(-4096));
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::ldr_lit(Q(10), 1024).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!((m.rt, m.rn, m.access_size), (10, None, 16));
            assert!(m.is_load && m.fp);
            assert_eq!(m.addr, AddrMode::Literal(1024));
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::ldrsw_lit(X(5), -12).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!((m.rt, m.rn, m.access_size), (5, None, 4));
            assert!(m.is_load && m.signed && m.dst_64);
            assert_eq!(m.addr, AddrMode::Literal(-12));
        }
        other => panic!("unexpected {other:?}"),
    }

    // Exclusives & acquire/release
    let w = enc::ldaxr(X(1), X(2)).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.kind, MemKind::Exclusive { pair: false });
            assert_eq!((m.rt, m.rn, m.rs, m.access_size), (1, Some(2), None, 8));
            assert!(m.is_load && !m.is_store && m.acquire && !m.release);
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::stlxr(W(0), W(1), SP).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.kind, MemKind::Exclusive { pair: false });
            assert_eq!((m.rt, m.rn, m.rs, m.access_size), (1, Some(31), Some(0), 4));
            assert!(!m.is_load && m.is_store && !m.acquire && m.release);
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::ldar(X(7), X(8)).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.kind, MemKind::Ordered { rcpc: false });
            assert_eq!((m.rt, m.rn, m.access_size), (7, Some(8), 8));
            assert!(m.is_load && !m.is_store && m.acquire && !m.release);
        }
        other => panic!("unexpected {other:?}"),
    }

    let w = enc::stlrb(W(3), X(4)).unwrap();
    match decode(w) {
        Insn::Mem(m) => {
            assert_eq!(m.kind, MemKind::Ordered { rcpc: false });
            assert_eq!((m.rt, m.rn, m.access_size), (3, Some(4), 1));
            assert!(!m.is_load && m.is_store && !m.acquire && m.release);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn roundtrip_branches_and_patch() {
    for &off in &[-134_217_728i64, -4, 0, 4, 134_217_724] {
        assert_eq!(decode(enc::b(off).unwrap()), Insn::Branch(BranchOp::B { offset: off }));
        assert_eq!(decode(enc::bl(off).unwrap()), Insn::Branch(BranchOp::Bl { offset: off }));
    }

    for cond_bits in 0..=15u8 {
        let cond = Cond::from_bits(cond_bits);
        let w = enc::b_cond(cond, -1048576).unwrap();
        assert_eq!(
            decode(w),
            Insn::Branch(BranchOp::BCond {
                cond,
                offset: -1048576
            })
        );
        let patched = enc::patch_branch(w, 1048572).unwrap();
        assert_eq!(
            decode(patched),
            Insn::Branch(BranchOp::BCond {
                cond,
                offset: 1048572
            })
        );
    }

    assert_eq!(
        decode(enc::cbz(W(19), -64).unwrap()),
        Insn::Branch(BranchOp::Cbz {
            rt: 19,
            is_64: false,
            nonzero: false,
            offset: -64
        })
    );
    assert_eq!(
        decode(enc::cbnz(XZR, 256).unwrap()),
        Insn::Branch(BranchOp::Cbz {
            rt: 31,
            is_64: true,
            nonzero: true,
            offset: 256
        })
    );
    assert_eq!(
        decode(enc::tbz(X(5), 63, -32768).unwrap()),
        Insn::Branch(BranchOp::Tbz {
            rt: 5,
            bit: 63,
            nonzero: false,
            offset: -32768
        })
    );
    assert_eq!(
        decode(enc::tbnz(W(2), 31, 32764).unwrap()),
        Insn::Branch(BranchOp::Tbz {
            rt: 2,
            bit: 31,
            nonzero: true,
            offset: 32764
        })
    );

    assert_eq!(
        decode(enc::br(X(16)).unwrap()),
        Insn::Branch(BranchOp::Br {
            rn: 16,
            pac: PacAuth::None
        })
    );
    assert_eq!(
        decode(enc::blr(X(8)).unwrap()),
        Insn::Branch(BranchOp::Blr {
            rn: 8,
            pac: PacAuth::None
        })
    );
    assert_eq!(
        decode(enc::ret_lr()),
        Insn::Branch(BranchOp::Ret {
            rn: 30,
            pac: PacAuth::None
        })
    );
}

#[test]
fn roundtrip_system_and_plain_dp() {
    assert_eq!(
        decode(enc::nop()),
        Insn::Sys(SysOp::Hint {
            imm7: 0,
            kind: HintKind::Nop
        })
    );
    for (target, imm7) in [
        (BtiTarget::None, 32),
        (BtiTarget::C, 34),
        (BtiTarget::J, 36),
        (BtiTarget::Jc, 38),
    ] {
        assert_eq!(
            decode(enc::bti(target)),
            Insn::Sys(SysOp::Hint {
                imm7,
                kind: HintKind::Bti(target)
            })
        );
    }
    assert_eq!(
        decode(enc::hint(25).unwrap()),
        Insn::Sys(SysOp::Hint {
            imm7: 25,
            kind: HintKind::Paciasp
        })
    );
    assert_eq!(
        decode(enc::dmb(BarrierOp::ISH).unwrap()),
        Insn::Sys(SysOp::Barrier {
            kind: BarrierKind::Dmb,
            op: BarrierOp::ISH
        })
    );
    assert_eq!(
        decode(enc::dsb(BarrierOp::SY).unwrap()),
        Insn::Sys(SysOp::Barrier {
            kind: BarrierKind::Dsb,
            op: BarrierOp::SY
        })
    );
    assert_eq!(
        decode(enc::isb(BarrierOp::SY).unwrap()),
        Insn::Sys(SysOp::Barrier {
            kind: BarrierKind::Isb,
            op: BarrierOp::SY
        })
    );
    assert_eq!(
        decode(enc::svc(0x80)),
        Insn::Sys(SysOp::Exception {
            kind: ExceptionKind::Svc,
            imm16: 0x80
        })
    );
    assert_eq!(
        decode(enc::brk(0x1234)),
        Insn::Sys(SysOp::Exception {
            kind: ExceptionKind::Brk,
            imm16: 0x1234
        })
    );
    assert_eq!(
        decode(enc::mrs_nzcv(X(9)).unwrap()),
        Insn::Sys(SysOp::Mrs {
            rt: 9,
            sysreg: SysReg::NZCV
        })
    );
    assert_eq!(
        decode(enc::msr(SysReg::TPIDR_EL0, X(10)).unwrap()),
        Insn::Sys(SysOp::MsrReg {
            rt: 10,
            sysreg: SysReg::TPIDR_EL0
        })
    );

    // Data processing instructions decode as Insn::Plain
    let dp_words = [
        enc::add_imm(X(0), SP, 16, false).unwrap(),
        enc::subs_imm(WZR, WSP, 4, true).unwrap(),
        enc::movz(X(1), 0xBEEF, 16).unwrap(),
        enc::and_imm(X(2), X(3), 0xFF00_FF00_FF00_FF00).unwrap(),
        enc::ubfx(X(4), X(5), 8, 12).unwrap(),
        enc::adr(X(6), -100).unwrap(),
        enc::adrp(X(7), 8192).unwrap(),
        enc::add_shifted(X(0), X(1), X(2), Shift::Asr, 5).unwrap(),
        enc::sub_ext(X(0), SP, W(1), Extend::Sxtw, 2).unwrap(),
        enc::bic_shifted(X(0), X(1), X(2), Shift::Ror, 7).unwrap(),
        enc::lslv(X(0), X(1), X(2)).unwrap(),
        enc::madd(X(0), X(1), X(2), X(3)).unwrap(),
        enc::umulh(X(0), X(1), X(2)).unwrap(),
        enc::sdiv(W(0), W(1), W(2)).unwrap(),
        enc::csel(X(0), X(1), X(2), Cond::Lt).unwrap(),
        enc::ccmp_imm(X(0), 15, 4, Cond::Ne).unwrap(),
        enc::clz(X(0), X(1)).unwrap(),
        enc::rbit(W(0), W(1)).unwrap(),
        enc::rev(X(0), X(1)).unwrap(),
    ];
    for w in dp_words {
        assert_eq!(decode(w), Insn::Plain, "expected Plain for {w:#010x}");
    }
}
