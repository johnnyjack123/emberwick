//! The files the setup installs, appended to the setup program.
//!
//! `emberwick-setup.exe` = stub (the setup program as linked) + payload. The stub finds
//! its payload right after the last section of its own PE image. So one stub
//! serves every payload without a rebuild, and the stub alone (without payload)
//! is the uninstaller that stays in the install folder.
//!
//! Layout, little endian:
//!
//! ```text
//! MAGIC (8) | u32 FORMAT | u32 index length | index | packed files in index order
//! index = u32 n, n × (str key, str value)        metadata (arch, versions)
//!         u32 n, n × (str name, u64 size, u64 packed size, [u8; 32] SHA-256)
//! str   = u16 byte length + UTF-8
//! ```
//!
//! Every file is its own Brotli stream: files pack in parallel and extract one at a
//! time, and the SHA-256 of the unpacked bytes is checked before a file is used.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use emberwick_core::files::{self, OpenMode};

use sha2::{Digest, Sha256};

pub const MAGIC: &[u8; 8] = b"SETUPPAK";
pub const FORMAT: u32 = 1;

/// Brotli window: 16 MB covers the largest file's repeats; the decoder needs as
/// much memory, which is fine for a setup.
const LGWIN: i32 = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Relative path with forward slashes.
    pub name: String,
    pub size: u64,
    pub packed: u64,
    pub sha256: [u8; 32],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    pub meta: Vec<(String, String)>,
    pub entries: Vec<Entry>,
}

impl Index {
    pub fn meta(&self, key: &str) -> Option<&str> {
        self.meta
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    /// Unpacked size of the entries whose name starts with `prefix`.
    pub fn size_of(&self, prefix: &str) -> u64 {
        self.entries
            .iter()
            .filter(|e| e.name.starts_with(prefix))
            .map(|e| e.size)
            .sum()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(self.meta.len() as u32).to_le_bytes());
        for (k, v) in &self.meta {
            put_str(&mut out, k);
            put_str(&mut out, v);
        }
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for e in &self.entries {
            put_str(&mut out, &e.name);
            out.extend_from_slice(&e.size.to_le_bytes());
            out.extend_from_slice(&e.packed.to_le_bytes());
            out.extend_from_slice(&e.sha256);
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Index, String> {
        let mut r = Cursor { bytes, pos: 0 };
        let mut index = Index::default();
        for _ in 0..r.u32()? {
            index.meta.push((r.str()?, r.str()?));
        }
        for _ in 0..r.u32()? {
            let name = r.str()?;
            if !is_safe_name(&name) {
                return Err(format!("unsicherer Dateiname im Paket: {name}"));
            }
            index.entries.push(Entry {
                name,
                size: r.u64()?,
                packed: r.u64()?,
                sha256: r.bytes(32)?.try_into().expect("32 bytes"),
            });
        }
        if r.pos != bytes.len() {
            return Err("Inhaltsverzeichnis hat überzählige Bytes".into());
        }
        Ok(index)
    }
}

/// Relative, forward-slash names only: an entry must never escape the folder it
/// is extracted to.
fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['\\', ':'])
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn bytes(&mut self, n: usize) -> Result<&[u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.bytes.len())
            .ok_or("Inhaltsverzeichnis ist abgeschnitten")?;
        let s = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into().expect("2")))
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().expect("4")))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().expect("8")))
    }

    fn str(&mut self) -> Result<String, String> {
        let n = self.u16()? as usize;
        String::from_utf8(self.bytes(n)?.to_vec()).map_err(|e| e.to_string())
    }
}

// ---------------------------------------------------------------------------
// PE image: where the stub ends
// ---------------------------------------------------------------------------

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

struct PeLayout {
    /// End of the last section's raw data: where appended data begins.
    image_end: u64,
    /// File offset of the security (Authenticode) data directory entry.
    security_dir: usize,
}

fn pe_layout(head: &[u8]) -> Option<PeLayout> {
    if head.get(..2)? != b"MZ" {
        return None;
    }
    let pe = le32(head, 0x3C)? as usize;
    if head.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let coff = pe + 4;
    let sections = le16(head, coff + 2)? as usize;
    let optional_size = le16(head, coff + 16)? as usize;
    let optional = coff + 20;
    let security_dir = match le16(head, optional)? {
        0x20B => optional + 112 + 4 * 8,
        0x10B => optional + 96 + 4 * 8,
        _ => return None,
    };
    let table = optional + optional_size;
    let mut image_end = 0u64;
    for i in 0..sections {
        let s = table + i * 40;
        let raw_size = le32(head, s + 16)? as u64;
        let raw_ptr = le32(head, s + 20)? as u64;
        image_end = image_end.max(raw_ptr + raw_size);
    }
    Some(PeLayout {
        image_end,
        security_dir,
    })
}

/// Offset in the file where data appended to a PE image begins.
pub fn overlay_offset(head: &[u8]) -> Option<u64> {
    pe_layout(head).map(|l| l.image_end)
}

/// The stub of a setup program: its image without the payload. A signature
/// would now point past the end of the file, so its directory entry is cleared.
pub fn stub_of(exe: &[u8]) -> Option<Vec<u8>> {
    let layout = pe_layout(exe)?;
    let end = usize::try_from(layout.image_end).ok()?.min(exe.len());
    let mut stub = exe[..end].to_vec();
    if let Some(entry) = stub.get_mut(layout.security_dir..layout.security_dir + 8) {
        entry.fill(0);
    }
    Some(stub)
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

pub struct Payload {
    file: PathBuf,
    /// File offset of the first packed file.
    data_start: u64,
    pub index: Index,
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

impl Payload {
    /// Opens the payload appended to `exe`; `None` if it carries none (the stub).
    pub fn open(exe: &Path) -> io::Result<Option<Payload>> {
        let mut file = files::open(exe, OpenMode::Read)?;
        let mut head = vec![0u8; 64 * 1024];
        let n = read_up_to(&mut file, &mut head)?;
        let Some(start) = overlay_offset(&head[..n]) else {
            return Err(invalid("keine gültige Programmdatei"));
        };
        let len = file.metadata()?.len();
        if start + 16 > len {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(start))?;
        let mut fixed = [0u8; 16];
        file.read_exact(&mut fixed)?;
        if &fixed[..8] != MAGIC {
            return Ok(None);
        }
        let format = u32::from_le_bytes(fixed[8..12].try_into().expect("4"));
        if format != FORMAT {
            return Err(invalid(format!("unbekanntes Paketformat {format}")));
        }
        let index_len = u32::from_le_bytes(fixed[12..16].try_into().expect("4")) as u64;
        if start + 16 + index_len > len {
            return Err(invalid("Paket ist abgeschnitten"));
        }
        let mut raw = vec![0u8; index_len as usize];
        file.read_exact(&mut raw)?;
        let index = Index::decode(&raw).map_err(invalid)?;
        let data_start = start + 16 + index_len;
        let packed: u64 = index.entries.iter().map(|e| e.packed).sum();
        if data_start + packed > len {
            return Err(invalid("Paket ist abgeschnitten"));
        }
        Ok(Some(Payload {
            file: exe.to_path_buf(),
            data_start,
            index,
        }))
    }

    fn locate(&self, name: &str) -> io::Result<(u64, &Entry)> {
        let mut offset = self.data_start;
        for e in &self.index.entries {
            if e.name == name {
                return Ok((offset, e));
            }
            offset += e.packed;
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{name} fehlt im Paket"),
        ))
    }

    /// Unpacks `name` into `out`, checking size and SHA-256. `progress` gets the
    /// bytes of this file written so far.
    pub fn unpack_to(
        &self,
        name: &str,
        out: &mut dyn Write,
        progress: &mut dyn FnMut(u64),
    ) -> io::Result<()> {
        let (offset, entry) = self.locate(name)?;
        let mut file = files::open(&self.file, OpenMode::Read)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut decoder =
            brotli_decompressor::Decompressor::new(file.take(entry.packed), 64 * 1024);
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut written = 0u64;
        loop {
            let n = match decoder.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(invalid(format!("{name}: {e}"))),
            };
            written += n as u64;
            if written > entry.size {
                return Err(invalid(format!("{name} ist größer als angegeben")));
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            progress(written);
        }
        if written != entry.size || hasher.finalize()[..] != entry.sha256 {
            return Err(invalid(format!("{name} ist beschädigt")));
        }
        Ok(())
    }

    pub fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        self.unpack_to(name, &mut out, &mut |_| {})?;
        Ok(out)
    }

    /// Unpacks `name` to `dest` through a temporary file next to it, so a failed
    /// or interrupted unpack never leaves a broken file under the real name.
    pub fn extract(
        &self,
        name: &str,
        dest: &Path,
        progress: &mut dyn FnMut(u64),
    ) -> io::Result<()> {
        if let Some(dir) = dest.parent() {
            files::create_dirs(dir)?;
        }
        let tmp = with_suffix(dest, ".new");
        let result = (|| {
            let mut file = files::open(&tmp, OpenMode::Write)?;
            self.unpack_to(name, &mut file, progress)?;
            file.sync_all()
        })();
        if let Err(e) = result {
            let _ = files::delete_file_if_present(&tmp);
            return Err(e);
        }
        replace_file(&tmp, dest)
    }
}

fn read_up_to(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Moves `new` over `dest`. A running exe (or a DLL Explorer has loaded) cannot be
/// overwritten or deleted, but it can be renamed; so the old file steps aside first
/// and is deleted if possible (a leftover `.old` goes with the next update or the
/// uninstall).
pub fn replace_file(new: &Path, dest: &Path) -> io::Result<()> {
    if files::exists(dest)? {
        let old = aside(dest)?;
        files::rename(dest, &old, false)?;
        let _ = files::delete_file(&old);
    }
    Ok(files::rename(new, dest, false)?)
}

/// A free name for the old file: `<name>.old`, else `<name>.1.old` and so on while
/// earlier ones are still in use (Explorer may keep a DLL loaded across updates).
fn aside(dest: &Path) -> io::Result<PathBuf> {
    for n in 0..32 {
        let suffix = if n == 0 { ".old".to_string() } else { format!(".{n}.old") };
        let old = with_suffix(dest, &suffix);
        if files::delete_file_if_present(&old).is_ok() {
            return Ok(old);
        }
    }
    Err(io::Error::other(format!("{}: zu viele alte Fassungen in Gebrauch", dest.display())))
}

// ---------------------------------------------------------------------------
// Writing (emberwick-pack)
// ---------------------------------------------------------------------------

pub struct Source {
    pub name: String,
    pub path: PathBuf,
}

/// Packs `sources` into a complete payload (header, index and data). Files are
/// compressed in parallel.
pub fn pack(sources: &[Source], meta: &[(String, String)], quality: i32) -> io::Result<Vec<u8>> {
    for s in sources {
        if !is_safe_name(&s.name) {
            return Err(invalid(format!("unsicherer Name: {}", s.name)));
        }
    }
    let packed: Vec<io::Result<(Entry, Vec<u8>)>> = std::thread::scope(|scope| {
        let jobs: Vec<_> = sources
            .iter()
            .map(|s| scope.spawn(move || pack_one(s, quality)))
            .collect();
        jobs.into_iter()
            .map(|j| {
                j.join()
                    .unwrap_or_else(|_| Err(invalid("Packen abgestürzt")))
            })
            .collect()
    });
    let mut index = Index {
        meta: meta.to_vec(),
        entries: Vec::new(),
    };
    let mut data = Vec::new();
    for result in packed {
        let (entry, bytes) = result?;
        index.entries.push(entry);
        data.push(bytes);
    }
    let raw = index.encode();
    let mut out = Vec::with_capacity(16 + raw.len() + data.iter().map(Vec::len).sum::<usize>());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT.to_le_bytes());
    out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    out.extend_from_slice(&raw);
    for d in data {
        out.extend_from_slice(&d);
    }
    Ok(out)
}

fn pack_one(source: &Source, quality: i32) -> io::Result<(Entry, Vec<u8>)> {
    let input = files::read(&source.path).map_err(|e| {
        let e = io::Error::from(e);
        io::Error::new(e.kind(), format!("{}: {e}", source.path.display()))
    })?;
    let params = brotli::enc::BrotliEncoderParams {
        quality,
        lgwin: LGWIN,
        size_hint: input.len(),
        ..Default::default()
    };
    let mut out = Vec::new();
    brotli::BrotliCompress(&mut input.as_slice(), &mut out, &params)?;
    let entry = Entry {
        name: source.name.clone(),
        size: input.len() as u64,
        packed: out.len() as u64,
        sha256: Sha256::digest(&input).into(),
    };
    Ok((entry, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PE32+ header with one section of `raw` bytes at 0x400, as the linker
    /// lays out small images.
    fn fake_pe(raw: usize) -> Vec<u8> {
        let mut b = vec![0u8; 0x400 + raw];
        b[..2].copy_from_slice(b"MZ");
        let pe = 0x80usize;
        b[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        b[pe..pe + 4].copy_from_slice(b"PE\0\0");
        let coff = pe + 4;
        b[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
        let optional_size = 240u16;
        b[coff + 16..coff + 18].copy_from_slice(&optional_size.to_le_bytes());
        let optional = coff + 20;
        b[optional..optional + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        // A signature entry, as signtool would leave it.
        let sec = optional + 112 + 32;
        b[sec..sec + 4].copy_from_slice(&0x9999u32.to_le_bytes());
        b[sec + 4..sec + 8].copy_from_slice(&0x10u32.to_le_bytes());
        let s = optional + optional_size as usize;
        b[s..s + 5].copy_from_slice(b".text");
        b[s + 16..s + 20].copy_from_slice(&(raw as u32).to_le_bytes());
        b[s + 20..s + 24].copy_from_slice(&0x400u32.to_le_bytes());
        b
    }

    fn gone(p: &Path) -> bool {
        !files::exists(p).unwrap()
    }

    #[test]
    fn index_round_trips() {
        let index = Index {
            meta: vec![
                ("arch".into(), "arm64".into()),
                ("version".into(), "0.1.0".into()),
            ],
            entries: vec![Entry {
                name: "app/Public/README.txt".into(),
                size: 12,
                packed: 9,
                sha256: [7; 32],
            }],
        };
        let back = Index::decode(&index.encode()).unwrap();
        assert_eq!(back, index);
        assert_eq!(back.meta("arch"), Some("arm64"));
        assert_eq!(back.size_of("app/"), 12);
        assert!(Index::decode(&index.encode()[..10]).is_err());
    }

    #[test]
    fn names_cannot_escape_the_target() {
        for bad in [
            "",
            "../x",
            "a/../../x",
            "C:/x",
            "a\\b",
            "/abs",
            "a//b",
            "./x",
        ] {
            assert!(!is_safe_name(bad), "{bad}");
        }
        assert!(is_safe_name("app/emberwick.exe"));
        let index = Index {
            meta: vec![],
            entries: vec![Entry {
                name: "../evil.exe".into(),
                size: 0,
                packed: 0,
                sha256: [0; 32],
            }],
        };
        assert!(Index::decode(&index.encode()).is_err());
    }

    #[test]
    fn overlay_starts_after_the_last_section() {
        let pe = fake_pe(0x200);
        assert_eq!(overlay_offset(&pe), Some(0x600));
        assert_eq!(overlay_offset(b"not a program"), None);
        let stub = stub_of(&[pe.clone(), b"payload".to_vec()].concat()).unwrap();
        assert_eq!(stub.len(), 0x600);
        let layout = pe_layout(&stub).unwrap();
        assert!(
            stub[layout.security_dir..layout.security_dir + 8]
                .iter()
                .all(|&b| b == 0)
        );
    }

    #[test]
    fn this_test_binary_is_a_pe_without_payload() {
        let exe = std::env::current_exe().unwrap();
        let _read = files::grant_read(&exe).unwrap();
        assert!(Payload::open(&exe).unwrap().is_none());
    }

    #[test]
    fn a_file_in_use_steps_aside_under_a_new_name_each_time() {
        use windows::Win32::Foundation::FreeLibrary;
        use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW};
        use windows::core::HSTRING;

        let tmp = files::TestDir::new("setup-in-use");
        let dest = tmp.join("emberwick_shell.dll");
        let me = std::env::current_exe().unwrap();
        let image = {
            let _read = files::grant_read(&me).unwrap();
            files::read(&me).unwrap()
        };
        let mut held = Vec::new();
        for round in 0..3 {
            files::write(&dest, &image).unwrap();
            files::check(files::Op::Read, &dest).unwrap();
            // Mapped as an image, like a DLL Explorer has loaded.
            // SAFETY: plain call; freed below.
            let m = unsafe {
                LoadLibraryExW(&HSTRING::from(dest.as_os_str()), None, LOAD_LIBRARY_AS_IMAGE_RESOURCE)
            }
            .unwrap();
            held.push(m);
            assert!(files::delete_file(&dest).is_err(), "round {round}: the file is in use");
            let new = with_suffix(&dest, ".new");
            files::write(&new, b"neu").unwrap();
            replace_file(&new, &dest).unwrap();
            assert_eq!(files::read(&dest).unwrap(), b"neu");
        }
        for name in ["emberwick_shell.dll.old", "emberwick_shell.dll.1.old", "emberwick_shell.dll.2.old"] {
            assert!(files::exists(tmp.join(name)).unwrap(), "{name}");
        }
        for m in held {
            // SAFETY: loaded above, freed once.
            unsafe { FreeLibrary(m) }.unwrap();
        }
        // Free again: the next update reuses the first name.
        let new = with_suffix(&dest, ".new");
        files::write(&new, b"neuer").unwrap();
        replace_file(&new, &dest).unwrap();
        assert!(gone(&with_suffix(&dest, ".old")));
    }

    #[test]
    fn packs_and_extracts_with_checks() {
        let tmp = files::TestDir::new("setup-pack");
        let dir = tmp.path();
        let a = dir.join("a.bin");
        let b = dir.join("b.txt");
        let big: Vec<u8> = (0..300_000u32)
            .flat_map(|i| (i % 251).to_le_bytes())
            .collect();
        files::write(&a, &big).unwrap();
        files::write(&b, "Hallo Welt äöü").unwrap();
        let sources = [
            Source {
                name: "app/a.bin".into(),
                path: a,
            },
            Source {
                name: "setup/b.txt".into(),
                path: b,
            },
        ];
        let meta = [("arch".to_string(), "arm64".to_string())];
        let payload = pack(&sources, &meta, 5).unwrap();
        assert!(payload.len() < big.len() / 2, "compressed");

        let exe = dir.join("setup.exe");
        files::write(&exe, [fake_pe(0x200), payload.clone()].concat()).unwrap();
        let p = Payload::open(&exe).unwrap().expect("payload");
        assert_eq!(p.index.meta("arch"), Some("arm64"));
        assert_eq!(p.read("setup/b.txt").unwrap(), "Hallo Welt äöü".as_bytes());

        let dest = dir.join("out").join("a.bin");
        let mut last = 0;
        p.extract("app/a.bin", &dest, &mut |n| last = n).unwrap();
        assert_eq!(files::read(&dest).unwrap(), big);
        assert_eq!(last, big.len() as u64);
        // Extracting again replaces the file in place.
        p.extract("app/a.bin", &dest, &mut |_| {}).unwrap();
        assert!(gone(&with_suffix(&dest, ".new")) && gone(&with_suffix(&dest, ".old")));
        assert!(p.read("app/missing").is_err());

        // A flipped byte in the data fails the check and leaves no file behind.
        let mut broken = [fake_pe(0x200), payload].concat();
        let last_byte = broken.len() - 3;
        broken[last_byte] ^= 0x55;
        files::write(&exe, &broken).unwrap();
        let p = Payload::open(&exe).unwrap().unwrap();
        let dest = dir.join("out").join("b.txt");
        assert!(p.extract("setup/b.txt", &dest, &mut |_| {}).is_err());
        assert!(gone(&dest) && gone(&with_suffix(&dest, ".new")));
    }
}
