//! `hayate-vm <kernel.elf>` or `hayate-vm --rom AVPBooter.vmapple2.bin --disk disk.img --aux
//! auxiliary.bin --ecid N [--ram MB] [--aux-offset BYTES] [--writable]`: see the library.

fn main() {
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")))]
    {
        let mut o = hayate_vm::Options::default();
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut i = 0;
        while i < args.len() {
            let val = |i: usize| args.get(i + 1).cloned().unwrap_or_else(|| panic!("{} needs a value", args[i]));
            match args[i].as_str() {
                "--rom" => o.rom = Some(val(i)),
                "--disk" => o.disk = Some(val(i)),
                "--aux" => o.aux = Some(val(i)),
                "--ecid" => o.ecid = val(i).parse().expect("ecid"),
                "--ram" => o.ram_mb = val(i).parse().expect("ram"),
                "--aux-offset" => o.aux_offset = val(i).parse().expect("aux offset"),
                "--boot-args" => o.boot_args = Some(val(i)),
                "--gpu-lib" => o.gpu_lib = Some(val(i)).filter(|p| p != "none"),
                // --frame out.ppm: the GPU's frames (every 30th) as a PPM.
                "--frame" => o.frame_sink = Some(hayate_vm::gpu::ppm_sink(val(i), 30)),
                "--writable" => {
                    o.writable_disks = true;
                    i += 1;
                    continue;
                }
                a if !a.starts_with("--") => {
                    o.elf = Some(a.to_string());
                    i += 1;
                    continue;
                }
                a => panic!("unknown option {a}"),
            }
            i += 2;
        }
        if o.elf.is_none() && o.rom.is_none() {
            eprintln!("usage: hayate-vm <kernel.elf> | --rom AVPBooter --disk disk.img --aux auxiliary.bin --ecid N [--ram MB]");
            std::process::exit(2);
        }
        hayate_vm::run(o);
    }
    #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android"))))]
    eprintln!("hayate-vm needs an AArch64 Linux/Android host");
}
