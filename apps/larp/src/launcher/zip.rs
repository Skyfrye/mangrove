//! A small zip reader and writer for the Saves page: backups, exported saves and imports. Entries are
//! stored raw or deflated (flate2 does the deflate); no zip64, no encryption, no spanning, which is
//! all a save's few files need. Written with entries' names in forward-slash form.

use std::io::{Read, Write};
use std::path::Path;

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;

/// The largest file of an archive this reader unpacks: a save's data files are a few MB.
const MAX_ENTRY: u32 = 512 << 20;
/// A zip of saves larger than this, or holding more than this unpacked, is refused before anything is
/// read into memory or written (a zip from elsewhere is not trusted to be what it says).
const MAX_ZIP: u64 = 2 << 30;
const MAX_TOTAL: u64 = 4 << 30;

/// One file of an archive being read.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    method: u16,
    crc: u32,
    csize: u32,
    size: u32,
    offset: u32,
    /// The central directory's "version made by" (its high byte the system: 3 Unix) and external
    /// attributes (on Unix the file's mode in the high 16 bits), for [`Entry::is_symlink`].
    made_by: u16,
    external: u32,
}

impl Entry {
    /// What the entry holds unpacked, as the archive says.
    pub fn size(&self) -> u64 {
        u64::from(self.size)
    }

    /// A symbolic link (a Unix zip's entry with the link mode): its bytes are a path, never unpacked.
    pub fn is_symlink(&self) -> bool {
        self.made_by >> 8 == 3 && (self.external >> 16) & 0o170000 == 0o120000
    }

    /// A folder's entry (its name ends in `/`).
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

/// An archive's bytes and its entries.
pub struct Archive {
    bytes: Vec<u8>,
    pub entries: Vec<Entry>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

impl Archive {
    pub fn open(path: &Path) -> Result<Archive, String> {
        let len = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
        if len > MAX_ZIP {
            return Err(format!("{}: {} MB is too large for a zip of saves", path.display(), len >> 20));
        }
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Archive::parse(bytes)
    }

    pub fn parse(bytes: Vec<u8>) -> Result<Archive, String> {
        let bad = || "not a zip file (or one this reader cannot take)".to_owned();
        // The end-of-central-directory record: the last 22 bytes plus a comment of up to 64 KiB.
        let from = bytes.len().saturating_sub(22 + 65535);
        let eocd = (from..=bytes.len().saturating_sub(22)).rev().find(|&i| bytes.get(i..i + 4) == Some(&[0x50, 0x4b, 0x05, 0x06])).ok_or_else(bad)?;
        let count = u16_at(&bytes, eocd + 10).ok_or_else(bad)? as usize;
        let mut at = u32_at(&bytes, eocd + 16).ok_or_else(bad)? as usize;
        let mut entries = Vec::new();
        for _ in 0..count {
            if u32_at(&bytes, at) != Some(0x0201_4b50) {
                return Err(bad());
            }
            let made_by = u16_at(&bytes, at + 4).ok_or_else(bad)?;
            let method = u16_at(&bytes, at + 10).ok_or_else(bad)?;
            let crc = u32_at(&bytes, at + 16).ok_or_else(bad)?;
            let csize = u32_at(&bytes, at + 20).ok_or_else(bad)?;
            let size = u32_at(&bytes, at + 24).ok_or_else(bad)?;
            let (n, m, k) = (u16_at(&bytes, at + 28).ok_or_else(bad)? as usize, u16_at(&bytes, at + 30).ok_or_else(bad)? as usize, u16_at(&bytes, at + 32).ok_or_else(bad)? as usize);
            let external = u32_at(&bytes, at + 38).ok_or_else(bad)?;
            let offset = u32_at(&bytes, at + 42).ok_or_else(bad)?;
            let name = String::from_utf8_lossy(bytes.get(at + 46..at + 46 + n).ok_or_else(bad)?).replace('\\', "/");
            entries.push(Entry { name, method, crc, csize, size, offset, made_by, external });
            at += 46 + n + m + k;
        }
        let total: u64 = entries.iter().map(|e| u64::from(e.size)).sum();
        if total > MAX_TOTAL {
            return Err(format!("the zip unpacks to {} MB, too much for saves", total >> 20));
        }
        Ok(Archive { bytes, entries })
    }

    /// The entry's bytes, checked against its CRC.
    pub fn read(&self, e: &Entry) -> Result<Vec<u8>, String> {
        let at = e.offset as usize;
        let bad = || format!("{}: damaged", e.name);
        if u32_at(&self.bytes, at) != Some(0x0403_4b50) {
            return Err(bad());
        }
        let (n, m) = (u16_at(&self.bytes, at + 26).ok_or_else(bad)? as usize, u16_at(&self.bytes, at + 28).ok_or_else(bad)? as usize);
        let data = self.bytes.get(at + 30 + n + m..at + 30 + n + m + e.csize as usize).ok_or_else(bad)?;
        if e.size > MAX_ENTRY {
            return Err(format!("{}: too large for a save ({} MB)", e.name, e.size >> 20));
        }
        let out = match e.method {
            0 => data.to_vec(),
            8 => {
                // Never more than the entry says it holds (a crafted zip could inflate without end).
                let mut out = Vec::with_capacity((e.size as usize).min(1 << 24));
                DeflateDecoder::new(data).take(u64::from(e.size) + 1).read_to_end(&mut out).map_err(|_| bad())?;
                if out.len() != e.size as usize {
                    return Err(bad());
                }
                out
            }
            m => return Err(format!("{}: compression method {m} is not supported", e.name)),
        };
        let mut crc = flate2::Crc::new();
        crc.update(&out);
        if crc.sum() != e.crc {
            return Err(bad());
        }
        Ok(out)
    }
}

/// An archive being written to memory, then to a file with [`Writer::finish`].
#[derive(Default)]
pub struct Writer {
    out: Vec<u8>,
    central: Vec<u8>,
    count: u16,
}

impl Writer {
    pub fn new() -> Writer {
        Writer::default()
    }

    pub fn add(&mut self, name: &str, data: &[u8]) {
        self.add_as(name, data, 20, 0);
    }

    /// A symbolic link as a Unix zip holds one (the link's target as its bytes): the tests' made-up
    /// zips.
    #[cfg(test)]
    pub fn add_symlink(&mut self, name: &str, target: &str) {
        self.add_as(name, target.as_bytes(), (3 << 8) | 20, 0o120777 << 16);
    }

    fn add_as(&mut self, name: &str, data: &[u8], made_by: u16, external: u32) {
        let name = name.replace('\\', "/");
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let crc = crc.sum();
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        let packed = enc.write_all(data).and_then(|()| enc.finish()).ok().filter(|p| p.len() < data.len());
        let (method, body): (u16, &[u8]) = match &packed {
            Some(p) => (8, p),
            None => (0, data),
        };
        let offset = self.out.len() as u32;
        let nb = name.as_bytes();
        // Local header. 0x0800: the name is UTF-8.
        self.out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        for v in [20u16, 0x0800, method, 0, 0x21] {
            self.out.extend_from_slice(&v.to_le_bytes());
        }
        for v in [crc, body.len() as u32, data.len() as u32] {
            self.out.extend_from_slice(&v.to_le_bytes());
        }
        self.out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        self.out.extend_from_slice(&0u16.to_le_bytes());
        self.out.extend_from_slice(nb);
        self.out.extend_from_slice(body);
        // Central directory entry.
        let c = &mut self.central;
        c.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        for v in [made_by, 20, 0x0800, method, 0, 0x21] {
            c.extend_from_slice(&v.to_le_bytes());
        }
        for v in [crc, body.len() as u32, data.len() as u32] {
            c.extend_from_slice(&v.to_le_bytes());
        }
        c.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        for v in [0u16, 0, 0, 0] {
            c.extend_from_slice(&v.to_le_bytes());
        }
        c.extend_from_slice(&external.to_le_bytes());
        c.extend_from_slice(&offset.to_le_bytes());
        c.extend_from_slice(nb);
        self.count += 1;
    }

    pub fn finish_bytes(mut self) -> Vec<u8> {
        let start = self.out.len() as u32;
        let size = self.central.len() as u32;
        self.out.extend_from_slice(&self.central);
        self.out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        for v in [0u16, 0, self.count, self.count] {
            self.out.extend_from_slice(&v.to_le_bytes());
        }
        self.out.extend_from_slice(&size.to_le_bytes());
        self.out.extend_from_slice(&start.to_le_bytes());
        self.out.extend_from_slice(&0u16.to_le_bytes());
        self.out
    }

    /// Writes the archive as `path` (through a `.part` file, so a file is never half written).
    pub fn finish(self, path: &Path) -> Result<(), String> {
        let part = path.with_extension("zip.part");
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(&part, self.finish_bytes()).map_err(|e| format!("{}: {e}", part.display()))?;
        // The rename replaces a file of that name in one step (no moment without either).
        std::fs::rename(&part, path).map_err(|e| {
            let _ = std::fs::remove_file(&part);
            format!("{}: {e}", path.display())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_reads_back() {
        let mut w = Writer::new();
        let big: Vec<u8> = (0..5000u32).map(|i| (i % 7) as u8).collect();
        w.add("a/v1/manifest", b"hello");
        w.add("a\\v1\\0", &big);
        w.add("empty", b"");
        let a = Archive::parse(w.finish_bytes()).unwrap();
        assert_eq!(a.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["a/v1/manifest", "a/v1/0", "empty"]);
        assert_eq!(a.read(&a.entries[0]).unwrap(), b"hello");
        assert_eq!(a.read(&a.entries[1]).unwrap(), big);
        assert!(a.read(&a.entries[2]).unwrap().is_empty());
        assert!(Archive::parse(b"nope".to_vec()).is_err());
    }
}
