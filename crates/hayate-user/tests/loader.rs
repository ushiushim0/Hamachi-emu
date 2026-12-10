use std::collections::HashMap;

use hayate_mem::walk::{asid, walk, Fault, Regs};
use hayate_user::{
    load_elf, setup_stack, AuxvInfo, ElfError, PageTables, Perms, Ram, VecRam, AT_ENTRY, AT_HWCAP,
    AT_HWCAP2, AT_NULL, AT_PAGESZ, AT_PHDR, AT_PHENT, AT_PHNUM, AT_RANDOM, PAGE_SIZE,
    PIE_LOAD_BASE, STACK_BOTTOM, STACK_TOP,
};

const RAM_PA: u64 = 0x8000_0000;

/// Read `len` bytes from guest virtual memory by walking `regs` one byte/page at a time.
fn read_guest_va(ram: &VecRam, regs: &Regs, mut va: u64, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut written = 0;
    while written < len {
        let m = walk(ram, regs, va).unwrap_or_else(|f| panic!("walk failed at {va:#x}: {f:?}"));
        let page_rem = (PAGE_SIZE - (va & (PAGE_SIZE - 1))) as usize;
        let chunk = page_rem.min(len - written);
        ram.read(m.pa, &mut out[written..written + chunk]).unwrap();
        va += chunk as u64;
        written += chunk;
    }
    out
}

fn read_guest_u64(ram: &VecRam, regs: &Regs, va: u64) -> u64 {
    let b = read_guest_va(ram, regs, va, 8);
    u64::from_le_bytes(b.try_into().unwrap())
}

fn read_guest_cstr(ram: &VecRam, regs: &Regs, mut va: u64) -> String {
    let mut bytes = Vec::new();
    loop {
        let b = read_guest_va(ram, regs, va, 1)[0];
        if b == 0 {
            break;
        }
        bytes.push(b);
        va += 1;
    }
    String::from_utf8(bytes).unwrap()
}

// --- (a) Page tables + hayate_mem::walk::walk ---

#[test]
fn page_tables_walk_permissions_and_fault_levels() {
    let mut ram = VecRam::new(RAM_PA, 1024 * 1024).unwrap();
    let mut pt = PageTables::new(&mut ram).unwrap();

    let pa_rx = ram.alloc_page().unwrap();
    let pa_ro = ram.alloc_page().unwrap();
    let pa_rw0 = ram.alloc_page().unwrap();
    let pa_rw1 = ram.alloc_page().unwrap();

    // Map three distinct ranges across the 47-bit TTBR0 space.
    let va_rx = 0x0040_0000u64;
    let va_ro = 0x0040_4000u64; // same L1 & L2 as va_rx, next L3 entry
    let va_rw = 0x4_0000_0000u64; // distinct L1 & L2, 2 contiguous pages

    pt.map(&mut ram, va_rx, pa_rx, PAGE_SIZE, Perms::RX).unwrap();
    pt.map(&mut ram, va_ro, pa_ro, PAGE_SIZE, Perms::RO).unwrap();
    // Map two separate physical pages at va_rw and va_rw + PAGE_SIZE.
    pt.map(&mut ram, va_rw, pa_rw0, PAGE_SIZE, Perms::RW).unwrap();
    pt.map(&mut ram, va_rw + PAGE_SIZE, pa_rw1, PAGE_SIZE, Perms::RW).unwrap();

    let regs = pt.regs();
    assert_eq!(asid(&regs), 1);
    assert_eq!(regs.ttbr0 >> 48, 1);

    // Verify RX page (EL0 R+X, no W; EL1 R, no W, no X because PXN=1; nG=1).
    let m_rx = walk(&ram, &regs, va_rx + 0x123).unwrap();
    assert_eq!(m_rx.pa, pa_rx + 0x123);
    assert_eq!(m_rx.size_log2, 14);
    assert!(m_rx.el0_read && !m_rx.el0_write && m_rx.el0_exec);
    assert!(m_rx.el1_read && !m_rx.el1_write && !m_rx.el1_exec);
    assert!(m_rx.non_global);

    // Verify RO page (EL0 R only; PXN=1; UXN=1).
    let m_ro = walk(&ram, &regs, va_ro + 0x3fff).unwrap();
    assert_eq!(m_ro.pa, pa_ro + 0x3fff);
    assert!(m_ro.el0_read && !m_ro.el0_write && !m_ro.el0_exec);
    assert!(m_ro.el1_read && !m_ro.el1_write && !m_ro.el1_exec);
    assert!(m_ro.non_global);

    // Verify RW pages (EL0 R+W, no X; PXN=1).
    let m_rw0 = walk(&ram, &regs, va_rw + 0x40).unwrap();
    assert_eq!(m_rw0.pa, pa_rw0 + 0x40);
    assert!(m_rw0.el0_read && m_rw0.el0_write && !m_rw0.el0_exec);
    assert!(m_rw0.el1_read && m_rw0.el1_write && !m_rw0.el1_exec);
    assert!(m_rw0.non_global);

    let m_rw1 = walk(&ram, &regs, va_rw + PAGE_SIZE + 0x80).unwrap();
    assert_eq!(m_rw1.pa, pa_rw1 + 0x80);
    assert!(m_rw1.el0_read && m_rw1.el0_write && !m_rw1.el0_exec);

    // Unmapped L1 index -> Translation fault at level 1.
    // L1 covers bits [46:36] (64 GiB per L1 entry). va_rx is in L1[0], va_rw is in L1[0].
    let unmapped_l1 = 1u64 << 36;
    assert_eq!(walk(&ram, &regs, unmapped_l1), Err(Fault::Translation { level: 1 }));

    // Same L1 (0) as va_rx, unmapped L2 index -> Translation fault at level 2.
    // L2 covers bits [35:25] (32 MiB per L2 entry).
    let unmapped_l2 = 1u64 << 25;
    assert_eq!(walk(&ram, &regs, unmapped_l2), Err(Fault::Translation { level: 2 }));

    // Same L1 & L2 as va_rx, unmapped L3 index -> Translation fault at level 3.
    let unmapped_l3 = va_ro + PAGE_SIZE;
    assert_eq!(walk(&ram, &regs, unmapped_l3), Err(Fault::Translation { level: 3 }));

    // Outside 47-bit TTBR0 range -> AddressSize fault.
    assert_eq!(walk(&ram, &regs, 1u64 << 47), Err(Fault::AddressSize));
    // Upper half (TTBR1) disabled by EPD1 -> AddressSize fault.
    assert_eq!(walk(&ram, &regs, 0xffff_0000_0000_0000), Err(Fault::AddressSize));
}

// --- (b) Hand-built ELF loading ---

struct TestPhdr {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_filesz: u64,
    p_memsz: u64,
}

/// Build a minimal valid 64-bit little-endian AArch64 ELF image.
fn build_elf(e_type: u16, e_entry: u64, phdrs: &[TestPhdr], payload: &[u8], payload_off: usize) -> Vec<u8> {
    let ehdr_size = 64usize;
    let phent_size = 56usize;
    let phoff = ehdr_size;
    let total_len = (phoff + phdrs.len() * phent_size).max(payload_off + payload.len());
    let mut buf = vec![0u8; total_len];

    // e_ident
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // ELFCLASS64
    buf[5] = 1; // ELFDATA2LSB
    buf[6] = 1; // EV_CURRENT
    // e_type, e_machine, e_version
    buf[16..18].copy_from_slice(&e_type.to_le_bytes());
    buf[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    // e_entry, e_phoff
    buf[24..32].copy_from_slice(&e_entry.to_le_bytes());
    buf[32..40].copy_from_slice(&(phoff as u64).to_le_bytes());
    // e_ehsize, e_phentsize, e_phnum
    buf[52..54].copy_from_slice(&(ehdr_size as u16).to_le_bytes());
    buf[54..56].copy_from_slice(&(phent_size as u16).to_le_bytes());
    buf[56..58].copy_from_slice(&(phdrs.len() as u16).to_le_bytes());

    for (i, ph) in phdrs.iter().enumerate() {
        let o = phoff + i * phent_size;
        buf[o..o + 4].copy_from_slice(&ph.p_type.to_le_bytes());
        buf[o + 4..o + 8].copy_from_slice(&ph.p_flags.to_le_bytes());
        buf[o + 8..o + 16].copy_from_slice(&ph.p_offset.to_le_bytes());
        buf[o + 16..o + 24].copy_from_slice(&ph.p_vaddr.to_le_bytes());
        buf[o + 24..o + 32].copy_from_slice(&ph.p_vaddr.to_le_bytes());
        buf[o + 32..o + 40].copy_from_slice(&ph.p_filesz.to_le_bytes());
        buf[o + 40..o + 48].copy_from_slice(&ph.p_memsz.to_le_bytes());
        buf[o + 48..o + 56].copy_from_slice(&0x1000u64.to_le_bytes());
    }

    buf[payload_off..payload_off + payload.len()].copy_from_slice(payload);
    buf
}

#[test]
fn load_et_exec_with_bss_and_shared_16k_page_merges_perms() {
    let mut ram = VecRam::new(RAM_PA, 2 * 1024 * 1024).unwrap();
    let mut pt = PageTables::new(&mut ram).unwrap();

    // Two segments that share the 16 KB page at 0x40_0000:
    // - Segment 1 (RX): file [0..0x200] mapped at VA 0x40_0000 (includes ELF header + phdrs + code)
    // - Segment 2 (RW): file [0x200..0x210] mapped at VA 0x40_3ff0 with memsz = 0x100
    //   (spans across the 16 KB boundary from 0x40_3ff0 into 0x40_4000, with BSS tail!)
    let mut payload = vec![0u8; 0x110];
    // Put a couple of AArch64 instructions at file offset 0x100 (VA 0x40_0100):
    // mov x0, #42 (0xd280_0540); ret (0xd65f_03c0)
    payload[0..4].copy_from_slice(&0xd280_0540u32.to_le_bytes());
    payload[4..8].copy_from_slice(&0xd65f_03c0u32.to_le_bytes());
    // Put initialized data at file offset 0x200 (VA 0x40_3ff0..0x40_4000)
    let data_bytes = b"HAYATE-DATA-1234";
    payload[0x100..0x110].copy_from_slice(data_bytes);

    let phdrs = [
        TestPhdr {
            p_type: 1, // PT_LOAD
            p_flags: 4 | 1, // PF_R | PF_X
            p_offset: 0,
            p_vaddr: 0x40_0000,
            p_filesz: 0x200,
            p_memsz: 0x200,
        },
        TestPhdr {
            p_type: 1, // PT_LOAD
            p_flags: 4 | 2, // PF_R | PF_W
            p_offset: 0x200,
            p_vaddr: 0x40_3ff0,
            p_filesz: 0x10,
            p_memsz: 0x100,
        },
    ];
    let elf = build_elf(2 /* ET_EXEC */, 0x40_0100, &phdrs, &payload, 0x100);
    let loaded = load_elf(&mut ram, &mut pt, &elf).unwrap();

    assert_eq!(loaded.entry, 0x40_0100);
    assert_eq!(loaded.phdr_va, 0x40_0040);
    assert_eq!(loaded.phent, 56);
    assert_eq!(loaded.phnum, 2);
    assert_eq!(loaded.brk, 0x40_8000);

    let regs = pt.regs();

    // Verify code bytes through walk.
    let code = read_guest_va(&ram, &regs, 0x40_0100, 8);
    assert_eq!(u32::from_le_bytes(code[0..4].try_into().unwrap()), 0xd280_0540);
    assert_eq!(u32::from_le_bytes(code[4..8].try_into().unwrap()), 0xd65f_03c0);

    // Page 0x40_0000 is shared by RX and RW segments -> merged permissions must be RWX.
    let m_shared = walk(&ram, &regs, 0x40_0100).unwrap();
    assert!(m_shared.el0_read && m_shared.el0_write && m_shared.el0_exec);
    assert!(!m_shared.el1_exec);

    // Page 0x40_4000 is only in the RW segment -> must be RW (non-exec).
    let m_data = walk(&ram, &regs, 0x40_4000).unwrap();
    assert!(m_data.el0_read && m_data.el0_write && !m_data.el0_exec);

    // Initialized data at 0x40_3ff0..0x40_4000 matches, and BSS at 0x40_4000..0x40_40f0 is zero.
    assert_eq!(read_guest_va(&ram, &regs, 0x40_3ff0, 16), data_bytes);
    assert_eq!(read_guest_va(&ram, &regs, 0x40_4000, 0xf0), vec![0u8; 0xf0]);
}

#[test]
fn load_static_pie_relocates_to_pie_load_base_and_refuses_pt_interp() {
    let mut ram = VecRam::new(RAM_PA, 2 * 1024 * 1024).unwrap();
    let mut pt = PageTables::new(&mut ram).unwrap();

    let code = [0x1fu8, 0x20, 0x03, 0xd5]; // nop
    let phdrs = [TestPhdr {
        p_type: 1, // PT_LOAD
        p_flags: 4 | 1, // PF_R | PF_X
        p_offset: 0,
        p_vaddr: 0,
        p_filesz: 0x104,
        p_memsz: 0x104,
    }];
    let pie = build_elf(3 /* ET_DYN */, 0x100, &phdrs, &code, 0x100);
    let loaded = load_elf(&mut ram, &mut pt, &pie).unwrap();

    assert_eq!(loaded.entry, PIE_LOAD_BASE + 0x100);
    assert_eq!(loaded.phdr_va, PIE_LOAD_BASE + 64);
    assert_eq!(loaded.brk, PIE_LOAD_BASE + PAGE_SIZE);

    let regs = pt.regs();
    assert_eq!(read_guest_va(&ram, &regs, loaded.entry, 4), code);
    let m = walk(&ram, &regs, loaded.entry).unwrap();
    assert!(m.el0_read && !m.el0_write && m.el0_exec);

    // An ELF with PT_INTERP must be rejected.
    let phdrs_interp = [
        TestPhdr {
            p_type: 3, // PT_INTERP
            p_flags: 4,
            p_offset: 0x100,
            p_vaddr: 0x100,
            p_filesz: 4,
            p_memsz: 4,
        },
        TestPhdr {
            p_type: 1,
            p_flags: 4 | 1,
            p_offset: 0,
            p_vaddr: 0,
            p_filesz: 0x104,
            p_memsz: 0x104,
        },
    ];
    let dyn_elf = build_elf(3, 0x100, &phdrs_interp, &code, 0x100);
    assert_eq!(load_elf(&mut ram, &mut pt, &dyn_elf), Err(ElfError::HasInterpreter));
}

// --- (c) Stack layout ---

#[test]
fn setup_stack_writes_linux_argc_argv_envp_auxv_layout() {
    // 8 MB stack + room for page tables -> 12 MB RAM.
    let mut ram = VecRam::new(RAM_PA, 12 * 1024 * 1024).unwrap();
    let mut pt = PageTables::new(&mut ram).unwrap();

    let argv = ["./hayate-bench", "--rounds", "5"];
    let envp = ["HOME=/data/local/tmp", "LANG=C"];
    let custom_random = *b"0123456789abcdef";
    let auxv_in = AuxvInfo {
        phdr: 0x40_0040,
        phent: 56,
        phnum: 4,
        entry: 0x40_0100,
        hwcap: 0x1234_5678,
        hwcap2: 0x9abc_def0,
        random: Some(custom_random),
        extra: vec![(31 /* AT_EXECFN */, 0x40_0200)],
    };

    let sp = setup_stack(&mut ram, &mut pt, &argv, &envp, &auxv_in).unwrap();
    assert_eq!(sp & 15, 0, "initial SP must be 16-byte aligned");
    assert!(sp >= STACK_BOTTOM && sp < STACK_TOP);

    let regs = pt.regs();

    // Check stack page permissions at both ends of the 8 MB mapping.
    for va in [STACK_BOTTOM, sp, STACK_TOP - PAGE_SIZE] {
        let m = walk(&ram, &regs, va).unwrap();
        assert!(m.el0_read && m.el0_write && !m.el0_exec && !m.el1_exec);
    }
    // Just below STACK_BOTTOM and at STACK_TOP must be unmapped.
    assert!(walk(&ram, &regs, STACK_BOTTOM - PAGE_SIZE).is_err());
    assert!(walk(&ram, &regs, STACK_TOP).is_err());

    // Parse back argc, argv, envp, auxv from guest memory via walk.
    let mut cur = sp;
    let argc = read_guest_u64(&ram, &regs, cur);
    cur += 8;
    assert_eq!(argc as usize, argv.len());

    let mut parsed_argv = Vec::new();
    for _ in 0..argc {
        let ptr = read_guest_u64(&ram, &regs, cur);
        cur += 8;
        assert!(ptr >= STACK_BOTTOM && ptr < STACK_TOP);
        parsed_argv.push(read_guest_cstr(&ram, &regs, ptr));
    }
    assert_eq!(parsed_argv, argv);
    assert_eq!(read_guest_u64(&ram, &regs, cur), 0, "argv must be NULL-terminated");
    cur += 8;

    let mut parsed_envp = Vec::new();
    loop {
        let ptr = read_guest_u64(&ram, &regs, cur);
        cur += 8;
        if ptr == 0 {
            break;
        }
        assert!(ptr >= STACK_BOTTOM && ptr < STACK_TOP);
        parsed_envp.push(read_guest_cstr(&ram, &regs, ptr));
    }
    assert_eq!(parsed_envp, envp);

    let mut parsed_auxv = HashMap::new();
    loop {
        let kind = read_guest_u64(&ram, &regs, cur);
        let val = read_guest_u64(&ram, &regs, cur + 8);
        cur += 16;
        if kind == AT_NULL {
            assert_eq!(val, 0);
            break;
        }
        parsed_auxv.insert(kind, val);
    }

    assert_eq!(parsed_auxv.get(&AT_PHDR), Some(&auxv_in.phdr));
    assert_eq!(parsed_auxv.get(&AT_PHENT), Some(&auxv_in.phent));
    assert_eq!(parsed_auxv.get(&AT_PHNUM), Some(&auxv_in.phnum));
    assert_eq!(parsed_auxv.get(&AT_PAGESZ), Some(&PAGE_SIZE));
    assert_eq!(parsed_auxv.get(&AT_ENTRY), Some(&auxv_in.entry));
    assert_eq!(parsed_auxv.get(&AT_HWCAP), Some(&auxv_in.hwcap));
    assert_eq!(parsed_auxv.get(&AT_HWCAP2), Some(&auxv_in.hwcap2));
    assert_eq!(parsed_auxv.get(&31), Some(&0x40_0200));

    let random_va = *parsed_auxv.get(&AT_RANDOM).expect("AT_RANDOM missing");
    assert!(random_va >= STACK_BOTTOM && random_va + 16 <= STACK_TOP);
    assert_eq!(read_guest_va(&ram, &regs, random_va, 16), custom_random);
}

#[test]
fn setup_stack_keeps_16_byte_alignment_for_even_and_odd_counts() {
    for argc in 0..=3 {
        let mut ram = VecRam::new(RAM_PA, 12 * 1024 * 1024).unwrap();
        let mut pt = PageTables::new(&mut ram).unwrap();
        let argv: Vec<&str> = (0..argc).map(|_| "arg").collect();
        let sp = setup_stack(&mut ram, &mut pt, &argv, &["K=V"], &AuxvInfo::default()).unwrap();
        assert_eq!(sp & 15, 0, "SP not 16-byte aligned for argc={argc}");
        assert_eq!(read_guest_u64(&ram, &pt.regs(), sp), argc as u64);
    }
}
