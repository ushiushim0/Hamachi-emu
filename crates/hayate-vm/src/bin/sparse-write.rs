//! `sparse-write FILE < data`: stdin to FILE, seeking over all-zero 64 KB blocks so the copy stays
//! sparse (a disk image piped between two apps' private folders: `run-as A cat | run-as B sparse-write`).
use std::io::{Read, Seek, SeekFrom, Write};

fn main() {
    let path = std::env::args().nth(1).expect("usage: sparse-write FILE < data");
    let mut out = std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(&path).expect("open output");
    let mut inp = std::io::stdin().lock();
    let mut buf = vec![0u8; 1 << 16];
    let (mut pos, mut data) = (0u64, 0u64);
    loop {
        let mut n = 0;
        while n < buf.len() {
            match inp.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => panic!("read: {e}"),
            }
        }
        if n == 0 {
            break;
        }
        if buf[..n].iter().all(|&b| b == 0) {
            out.seek(SeekFrom::Current(n as i64)).unwrap();
        } else {
            out.write_all(&buf[..n]).expect("write");
            data += n as u64;
        }
        pos += n as u64;
        if n < buf.len() {
            break;
        }
    }
    out.set_len(pos).expect("set length");
    eprintln!("sparse-write: {pos} bytes, {data} written");
}
