//! EL1 system-register fast paths (Translator::system, msr_imm_el1): translate a block of the
//! accesses xnu makes on every exception and check the emitted words with the LLVM disassembler
//! (HAYATE_OBJDUMP=path to llvm-objdump; skipped without it). The dump is printed for review.

use hayate_cpu::cache::CodeCache;
use hayate_cpu::translate::{Config, Fetch, Translator};

const CODE: [u32; 26] = [
    0xd53b4220, // mrs x0, daif
    0xd5385210, // mrs x16, esr_el1
    0xd5184023, // msr elr_el1, x3
    0xd518401f, // msr spsr_el1, xzr
    0xd5384205, // mrs x5, spsel
    0xd5186011, // msr far_el1, x17
    0xd50343df, // msr daifset, #3
    0xd50040bf, // msr spsel, #0
    0xd50041bf, // msr spsel, #1
    0xd50347ff, // msr daifclr, #7 (exit)
    0xd53be040, // mrs x0, cntvct_el0
    0xd53be051, // mrs x17, cntvct_el0
    0xd503201f, // nop
    0xd500419f, // msr pan, #1
    0xd500409f, // msr pan, #0
    0xd5384102, // mrs x2, sp_el0
    0xd5184102, // msr sp_el0, x2
    0xd5381003, // mrs x3, sctlr_el1
    0xd5384264, // mrs x4, pan
    0xd51b4223, // msr daif, x3
    0xd51b4231, // msr daif, x17
    0xd5384245, // mrs x5, currentel
    0xd5184282, // msr uao, x2
    0xd53b42a3, // mrs x3, dit
    0xd51b42b1, // msr dit, x17
    0xd65f03c0, // ret
];

struct F;
impl Fetch for F {
    fn fetch(&mut self, va: u64) -> Option<u32> {
        let i = va.checked_sub(0x1000)? / 4;
        CODE.get(i as usize).copied()
    }
}

#[test]
fn el1_sysreg_paths_disassemble() {
    let Ok(objdump) = std::env::var("HAYATE_OBJDUMP") else {
        eprintln!("HAYATE_OBJDUMP not set: skipped");
        return;
    };
    let cache = CodeCache::in_memory(1 << 20);
    let (start, _) = cache.range();
    let mut tr = Translator::new(Config { seg_log2: 27, index_bits: 20, max_insns: 64, el: 1, cache_bases: true, align_main: false, system: true }, cache);
    tr.inline_counter = true;
    tr.irq_lines = vec![0x1234_5000, 0x1234_6000];
    let mut f = F;
    for va in [0x1000u64, 0x1000 + 4 * 9] {
        tr.translate(va, &mut f).expect("translate");
    }
    tr.set_context(7, 7, 0);
    tr.translate(0x1000 + 4 * 10, &mut f).expect("translate at EL0");
    let used = tr.cache.cursor() - start;
    let words: &[u8] = unsafe { std::slice::from_raw_parts(start as *const u8, used) };
    let dir = std::env::temp_dir().join("hayate-sysinline");
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("cache.bin");
    std::fs::write(&bin, words).unwrap();
    let obj = dir.join("cache.o");
    let st = std::process::Command::new(objdump.replace("llvm-objdump", "llvm-objcopy"))
        .args(["-I", "binary", "-O", "elf64-littleaarch64", "--rename-section=.data=.text,alloc,load,readonly,code"])
        .arg(&bin)
        .arg(&obj)
        .status()
        .expect("objcopy");
    assert!(st.success());
    let out = std::process::Command::new(&objdump).args(["-d", "--mattr=+v8.6a,+lse,+pauth"]).arg(&obj).output().expect("objdump");
    let text = String::from_utf8_lossy(&out.stdout);
    eprintln!("{text}");
}
