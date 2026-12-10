//! Translate code from a real binary without running it and check every emitted word with the
//! LLVM disassembler (HAYATE_OBJDUMP=path to llvm-objdump; the test is skipped without it).
//! HAYATE_DUMP_ELF overrides the binary (default: bench-guest/out/hbench).

use hayate_cpu::cache::CodeCache;
use hayate_cpu::translate::{Config, Fetch, Translator};
use std::collections::BTreeMap;

struct Elf {
    /// (vaddr, bytes) of executable PT_LOAD segments
    segs: Vec<(u64, Vec<u8>)>,
    entry: u64,
}

fn load(path: &str) -> Elf {
    let b = std::fs::read(path).expect("binary");
    let u16_ = |o: usize| u16::from_le_bytes(b[o..o + 2].try_into().unwrap()) as usize;
    let u32_ = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let u64_ = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let (phoff, phent, phnum) = (u64_(32) as usize, u16_(54), u16_(56));
    let mut segs = Vec::new();
    for i in 0..phnum {
        let p = phoff + i * phent;
        if u32_(p) == 1 && u32_(p + 4) & 1 != 0 {
            let (off, va, filesz) = (u64_(p + 8) as usize, u64_(p + 16), u64_(p + 32) as usize);
            segs.push((va, b[off..off + filesz].to_vec()));
        }
    }
    Elf { segs, entry: u64_(24) }
}

struct F<'a>(&'a Elf);
impl Fetch for F<'_> {
    fn fetch(&mut self, va: u64) -> Option<u32> {
        for (base, bytes) in &self.0.segs {
            if va >= *base && va + 4 <= base + bytes.len() as u64 {
                let o = (va - base) as usize;
                return Some(u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()));
            }
        }
        None
    }
}

#[test]
fn translations_disassemble_cleanly() {
    let Ok(objdump) = std::env::var("HAYATE_OBJDUMP") else {
        eprintln!("HAYATE_OBJDUMP not set: skipped");
        return;
    };
    let path = std::env::var("HAYATE_DUMP_ELF").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../bench-guest/out/hbench").into());
    let elf = load(&path);
    let cache = CodeCache::in_memory(16 << 20);
    let (start, _) = cache.range();
    let mut tr = Translator::new(Config { seg_log2: 27, index_bits: 20, max_insns: 64, el: 0, cache_bases: std::env::var_os("HAYATE_NOCACHE").is_none(), align_main: false, system: false }, cache);
    // Translate a trace at every 4th instruction of the text (a stand-in for every block start).
    let mut f = F(&elf);
    let mut traces = BTreeMap::new();
    for (base, bytes) in elf.segs.clone() {
        let mut va = base;
        while va < base + bytes.len() as u64 {
            if let Ok(t) = tr.translate(va, &mut f) {
                traces.insert(t.indirect, t);
            }
            va += std::env::var("HAYATE_DUMP_STEP").ok().and_then(|s| s.parse().ok()).unwrap_or(16);
        }
    }
    let _ = elf.entry;
    let used = tr.cache.cursor() - start;
    let words: &[u8] = unsafe { std::slice::from_raw_parts(start as *const u8, used) };
    let dir = std::env::temp_dir().join("hayate-dump");
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("cache.bin");
    std::fs::write(&bin, words).unwrap();
    // Wrap the raw words in an ELF object (llvm-objcopy next to llvm-objdump), then disassemble.
    let objcopy = objdump.replace("llvm-objdump", "llvm-objcopy");
    let obj = dir.join("cache.o");
    let st = std::process::Command::new(&objcopy)
        .args(["-I", "binary", "-O", "elf64-littleaarch64", "--rename-section=.data=.text,alloc,load,readonly,code"])
        .arg(&bin)
        .arg(&obj)
        .status()
        .expect("objcopy");
    assert!(st.success(), "objcopy failed");
    let out = std::process::Command::new(&objdump)
        .args(["-d", "--mattr=+v8.6a,+lse,+pauth,+bti,+rcpc,+rcpc-immo"])
        .arg(&obj)
        .output()
        .expect("objdump");
    assert!(out.status.success(), "objdump: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.lines().count() > used / 16, "objdump printed too little");
    std::fs::write(dir.join("cache.txt"), text.as_bytes()).unwrap();
    let index: String = traces.values().map(|t| format!("{:x} {:x} {}
", t.guest, t.indirect - 8 - start, t.host_words)).collect();
    std::fs::write(dir.join("traces.txt"), index).unwrap();
    // Each trace starts with its guest VA as 8 bytes of data: not instructions.
    let literals: std::collections::HashSet<usize> =
        traces.values().flat_map(|t| [t.indirect - 8 - start, t.indirect - 4 - start]).collect();
    let bad: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("<unknown>") || l.contains(".inst"))
        .filter(|l| {
            let a = l.trim().split(':').next().and_then(|h| usize::from_str_radix(h, 16).ok());
            !a.is_some_and(|a| literals.contains(&a))
        })
        .collect();
    eprintln!("{} traces, {} bytes, dump in {}", traces.len(), used, dir.display());
    assert!(bad.is_empty(), "{} undecodable words, e.g. {:?}", bad.len(), &bad[..bad.len().min(10)]);
}
