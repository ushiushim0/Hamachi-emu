//! Disk images for `bdif` and virtio-blk. A disk opens read-only with its writes kept in memory
//! (an overlay of 4 KB blocks: the image on the phone may be in use by another VM, and a test run
//! must not change it), or read-write when asked.

use hayate_board::BlockDevice;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::sync::Mutex;

const BLOCK: u64 = 4096;

pub struct Disk {
    file: File,
    /// Where the guest's disk starts in the file.
    offset: u64,
    size: u64,
    /// `Some`: writes go here (block index -> contents), never to the file.
    overlay: Option<Mutex<HashMap<u64, Box<[u8]>>>>,
}

impl Disk {
    pub fn open(path: &str, offset: u64, writable: bool) -> std::io::Result<Disk> {
        let file = OpenOptions::new().read(true).write(writable).open(path)?;
        let size = file.metadata()?.len().saturating_sub(offset);
        Ok(Disk { file, offset, size, overlay: (!writable).then(|| Mutex::new(HashMap::new())) })
    }
}

impl BlockDevice for Disk {
    fn size(&self) -> u64 {
        self.size
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> bool {
        if offset.checked_add(buf.len() as u64).map_or(true, |e| e > self.size) {
            return false;
        }
        let Some(ov) = &self.overlay else {
            return self.file.read_exact_at(buf, self.offset + offset).is_ok();
        };
        let ov = ov.lock().unwrap();
        if ov.is_empty() {
            drop(ov);
            return self.file.read_exact_at(buf, self.offset + offset).is_ok();
        }
        let mut done = 0usize;
        while done < buf.len() {
            let at = offset + done as u64;
            let blk = at / BLOCK;
            let in_blk = (at % BLOCK) as usize;
            let n = (BLOCK as usize - in_blk).min(buf.len() - done);
            match ov.get(&blk) {
                Some(b) => {
                    buf[done..done + n].copy_from_slice(&b[in_blk..in_blk + n]);
                    done += n;
                }
                None => {
                    // Coalesce contiguous non-overlay blocks into a single pread.
                    let mut run = n;
                    let mut next_blk = blk + 1;
                    while done + run < buf.len() && !ov.contains_key(&next_blk) {
                        let rem = buf.len() - (done + run);
                        run += (BLOCK as usize).min(rem);
                        next_blk += 1;
                    }
                    if self.file.read_exact_at(&mut buf[done..done + run], self.offset + at).is_err() {
                        return false;
                    }
                    done += run;
                }
            }
        }
        true
    }

    fn write(&self, offset: u64, buf: &[u8]) -> bool {
        if offset.checked_add(buf.len() as u64).map_or(true, |e| e > self.size) {
            return false;
        }
        let Some(ov) = &self.overlay else {
            return self.file.write_all_at(buf, self.offset + offset).is_ok();
        };
        let mut ov = ov.lock().unwrap();
        let mut done = 0usize;
        while done < buf.len() {
            let at = offset + done as u64;
            let blk = at / BLOCK;
            let in_blk = (at % BLOCK) as usize;
            let n = (BLOCK as usize - in_blk).min(buf.len() - done);
            if !ov.contains_key(&blk) {
                let mut b = vec![0u8; BLOCK as usize].into_boxed_slice();
                let len = BLOCK.min(self.size - blk * BLOCK) as usize;
                if self.file.read_exact_at(&mut b[..len], self.offset + blk * BLOCK).is_err() {
                    return false;
                }
                ov.insert(blk, b);
            }
            ov.get_mut(&blk).unwrap()[in_blk..in_blk + n].copy_from_slice(&buf[done..done + n]);
            done += n;
        }
        true
    }
}
