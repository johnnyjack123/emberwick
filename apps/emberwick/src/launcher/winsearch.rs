//! Files by name from the Windows Search index (`SystemIndex`, through its OLE DB
//! provider). Without the service there are simply no file results.

use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Search::{
    DBACCESSOR_ROWDATA, DBBINDING, DBMEMOWNER_CLIENTOWNED, DBPARAMIO_NOTPARAM, DBPART_LENGTH, DBPART_STATUS,
    DBPART_VALUE, DBTYPE_FILETIME, DBTYPE_I4, DBTYPE_WSTR, HACCESSOR, IAccessor, ICommandText, IDBCreateCommand,
    IDBCreateSession, IDBInitialize, IRowset,
};
use windows::core::{GUID, HSTRING, IUnknown, Interface, Result};

use super::results::FileHit;

/// The Windows Search OLE DB provider ("Search.CollatorDSO").
const CLSID_COLLATOR_DATA_SOURCE: GUID = GUID::from_u128(0x9e175b8b_f52a_11d8_b9a5_505054503030);
/// `DBGUID_DEFAULT`: the provider's own SQL dialect.
const DBGUID_DEFAULT: GUID = GUID::from_u128(0xc8b521fb_5cf3_11ce_ade5_00aa0044773d);

const DBSTATUS_S_OK: u32 = 0;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const MAX_PATH_CHARS: usize = 1024;
const MAX_NAME_CHARS: usize = 260;

#[repr(C)]
struct RowBuf {
    path_status: u32,
    path_len: usize,
    path: [u16; MAX_PATH_CHARS],
    name_status: u32,
    name_len: usize,
    name: [u16; MAX_NAME_CHARS],
    attr_status: u32,
    attr: u32,
    modified_status: u32,
    modified: u64,
}

/// An open session with the index; one per thread.
pub struct Index {
    create: IDBCreateCommand,
}

impl Index {
    /// Connects to the provider; fails when Windows Search is off or missing.
    pub fn open() -> Result<Index> {
        // SAFETY: COM calls on this thread with valid arguments.
        unsafe {
            // The thread stays in the multithreaded apartment until it ends.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let init: IDBInitialize = CoCreateInstance(&CLSID_COLLATOR_DATA_SOURCE, None, CLSCTX_INPROC_SERVER)?;
            init.Initialize()?;
            let sessions: IDBCreateSession = init.cast()?;
            let session: IUnknown = sessions.CreateSession(None, &IDBCreateCommand::IID)?;
            Ok(Index {
                create: session.cast()?,
            })
        }
    }

    /// Up to `limit` files and folders whose names contain words starting with
    /// the query's words, newest first; inside `scope` if given.
    pub fn search(&self, query: &str, scope: Option<&Path>, limit: usize) -> Result<Vec<FileHit>> {
        let Some(sql) = sql(query, scope, limit) else {
            return Ok(Vec::new());
        };
        self.run(&sql, limit)
    }

    fn run(&self, sql: &str, limit: usize) -> Result<Vec<FileHit>> {
        // SAFETY: the bindings describe `RowBuf` exactly; row handles are released
        // after use and every buffer outlives the calls that write into it.
        unsafe {
            let cmd: ICommandText = self.create.CreateCommand(None, &ICommandText::IID)?.cast()?;
            cmd.SetCommandText(&DBGUID_DEFAULT, &HSTRING::from(sql))?;
            let mut out: Option<IUnknown> = None;
            cmd.Execute(None, &IRowset::IID, None, None, Some(&mut out))?;
            let Some(rows) = out else {
                return Ok(Vec::new());
            };
            let rowset: IRowset = rows.cast()?;
            let accessor: IAccessor = rowset.cast()?;
            let bindings = bindings();
            let mut h = HACCESSOR::default();
            accessor.CreateAccessor(
                DBACCESSOR_ROWDATA.0 as u32,
                bindings.len(),
                bindings.as_ptr(),
                size_of::<RowBuf>(),
                &mut h,
                None,
            )?;
            let mut hits = Vec::new();
            let mut buf: Box<RowBuf> = Box::new(std::mem::zeroed());
            let fetched = loop {
                const BATCH: usize = 16;
                let mut handles = [0usize; BATCH];
                // The binding's slice is `HROW**`: its length is the row count, and
                // its first element points at the caller's handle array.
                let mut slots = [handles.as_mut_ptr(); BATCH];
                let mut got = 0usize;
                let r = rowset.GetNextRows(0, 0, &mut got, &mut slots);
                for &row in handles.iter().take(got) {
                    *buf = std::mem::zeroed();
                    if rowset.GetData(row, h, &mut *buf as *mut RowBuf as *mut _).is_ok()
                        && let Some(hit) = hit(&buf)
                    {
                        hits.push(hit);
                    }
                }
                if got > 0 {
                    let _ = rowset.ReleaseRows(
                        got,
                        handles.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );
                }
                if r.is_err() || got < BATCH || hits.len() >= limit {
                    break r;
                }
            };
            let _ = accessor.ReleaseAccessor(h, None);
            // Only a failure before any row counts; the end of the rows is not one.
            if hits.is_empty() {
                fetched?;
            }
            Ok(hits)
        }
    }
}

fn bindings() -> [DBBINDING; 4] {
    let wstr = |ordinal: usize, value: usize, len: usize, status: usize, chars: usize| DBBINDING {
        iOrdinal: ordinal,
        obValue: value,
        obLength: len,
        obStatus: status,
        dwPart: (DBPART_VALUE.0 | DBPART_LENGTH.0 | DBPART_STATUS.0) as u32,
        dwMemOwner: DBMEMOWNER_CLIENTOWNED.0 as u32,
        eParamIO: DBPARAMIO_NOTPARAM.0 as u32,
        cbMaxLen: chars * 2,
        wType: DBTYPE_WSTR.0 as u16,
        ..Default::default()
    };
    let fixed = |ordinal: usize, value: usize, status: usize, ty: u16, size: usize| DBBINDING {
        iOrdinal: ordinal,
        obValue: value,
        obStatus: status,
        dwPart: (DBPART_VALUE.0 | DBPART_STATUS.0) as u32,
        dwMemOwner: DBMEMOWNER_CLIENTOWNED.0 as u32,
        eParamIO: DBPARAMIO_NOTPARAM.0 as u32,
        cbMaxLen: size,
        wType: ty,
        ..Default::default()
    };
    [
        wstr(
            1,
            std::mem::offset_of!(RowBuf, path),
            std::mem::offset_of!(RowBuf, path_len),
            std::mem::offset_of!(RowBuf, path_status),
            MAX_PATH_CHARS,
        ),
        wstr(
            2,
            std::mem::offset_of!(RowBuf, name),
            std::mem::offset_of!(RowBuf, name_len),
            std::mem::offset_of!(RowBuf, name_status),
            MAX_NAME_CHARS,
        ),
        fixed(
            3,
            std::mem::offset_of!(RowBuf, attr),
            std::mem::offset_of!(RowBuf, attr_status),
            DBTYPE_I4.0 as u16,
            4,
        ),
        fixed(
            4,
            std::mem::offset_of!(RowBuf, modified),
            std::mem::offset_of!(RowBuf, modified_status),
            DBTYPE_FILETIME.0 as u16,
            8,
        ),
    ]
}

fn hit(b: &RowBuf) -> Option<FileHit> {
    // A cut-off path would open the wrong file.
    if b.path_status != DBSTATUS_S_OK {
        return None;
    }
    let path = wide(&b.path, b.path_len)?;
    let name = if b.name_status == DBSTATUS_S_OK {
        wide(&b.name, b.name_len).unwrap_or_default()
    } else {
        String::new()
    };
    let path = PathBuf::from(path);
    let name = if name.is_empty() {
        path.file_name()?.to_string_lossy().into_owned()
    } else {
        name
    };
    let dir = b.attr_status == DBSTATUS_S_OK && b.attr & FILE_ATTRIBUTE_DIRECTORY != 0;
    let modified_ms = if b.modified_status == DBSTATUS_S_OK {
        filetime_to_unix_ms(b.modified)
    } else {
        0
    };
    Some(FileHit {
        path,
        name,
        dir,
        modified_ms,
    })
}

fn wide(buf: &[u16], len_bytes: usize) -> Option<String> {
    let n = (len_bytes / 2).min(buf.len());
    let s = String::from_utf16(&buf[..n]).ok()?;
    let s = s.trim_end_matches('\0').to_string();
    (!s.is_empty()).then_some(s)
}

fn filetime_to_unix_ms(ft: u64) -> i64 {
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    (ft.saturating_sub(EPOCH_DIFF_100NS) / 10_000) as i64
}

/// The provider's SQL for a name search; `None` when the query has no word.
pub fn sql(query: &str, scope: Option<&Path>, limit: usize) -> Option<String> {
    // Quotes and wildcards are the query language's own; the rest is a word.
    let words: Vec<String> = query
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '*' | '(' | ')' | ','))
        .filter(|w| !w.is_empty())
        .take(8)
        .map(|w| format!("\"{w}*\""))
        .collect();
    if words.is_empty() {
        return None;
    }
    let scope = match scope {
        Some(dir) => format!("SCOPE='file:{}'", dir.display().to_string().replace('\'', "''")),
        None => "SCOPE='file:'".to_string(),
    };
    Some(format!(
        "SELECT TOP {limit} System.ItemPathDisplay, System.ItemNameDisplay, System.FileAttributes, \
         System.DateModified FROM SystemIndex WHERE {scope} AND CONTAINS(System.FileName, '{}') \
         ORDER BY System.DateModified DESC",
        words.join(" AND ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_query_becomes_prefix_words() {
        let s = sql("Brot rezept", None, 20).unwrap();
        assert!(s.contains("CONTAINS(System.FileName, '\"Brot*\" AND \"rezept*\"')"), "{s}");
        assert!(s.contains("SELECT TOP 20 ") && s.contains("SCOPE='file:'"));
        // The query cannot break out of its string.
        let s = sql("a' OR 1=1 --\"", None, 5).unwrap();
        assert!(!s.contains("a' OR"), "{s}");
        assert!(sql("  ** '' ", None, 5).is_none());
        let s = sql("x", Some(Path::new(r"C:\Users\O'Neil\Notizen")), 5).unwrap();
        assert!(s.contains(r"SCOPE='file:C:\Users\O''Neil\Notizen'"), "{s}");
    }

    #[test]
    fn filetimes_become_unix_milliseconds() {
        // 2026-01-01T00:00:00Z
        assert_eq!(filetime_to_unix_ms(134_116_992_000_000_000), 1_767_225_600_000);
        assert_eq!(filetime_to_unix_ms(0), 0);
    }

    /// Which query shape answers fastest (run by hand: `--ignored --nocapture`).
    #[test]
    #[ignore]
    fn query_timings() {
        let Ok(index) = Index::open() else { return };
        let _ = index.search("warm", None, 5);
        for q in ["re", "rech", "rechnung", "brief vermieter", "a"] {
            let words: Vec<String> = q.split(' ').map(|w| format!("\"{w}*\"")).collect();
            let base = format!(
                "SELECT TOP 24 System.ItemPathDisplay, System.ItemNameDisplay, System.FileAttributes, \
                 System.DateModified FROM SystemIndex WHERE SCOPE='file:' AND CONTAINS(System.FileName, '{}')",
                words.join(" AND ")
            );
            for (name, sql) in [
                ("Datum", format!("{base} ORDER BY System.DateModified DESC")),
                ("Rang", format!("{base} ORDER BY System.Search.Rank DESC")),
                ("ohne", base.clone()),
            ] {
                let t = std::time::Instant::now();
                let n = index.run(&sql, 24).map(|h| h.len()).unwrap_or(0);
                eprintln!("{q:>16} {name:>6}: {n:>2} Treffer in {:>4} ms", t.elapsed().as_millis());
            }
        }
    }

    #[test]
    fn the_index_answers_or_says_why_not() {
        // Windows Search may be off on a build machine; then opening fails cleanly.
        let t = std::time::Instant::now();
        match Index::open().and_then(|i| i.search("windows", None, 10).map(|h| (i, h))) {
            Ok((index, hits)) => {
                eprintln!("{} Treffer in {} ms", hits.len(), t.elapsed().as_millis());
                assert!(hits.iter().all(|h| h.path.is_absolute() && !h.name.is_empty()));
                let t = std::time::Instant::now();
                let _ = index.search("a", None, 10).unwrap();
                eprintln!("zweite Suche in {} ms", t.elapsed().as_millis());
            }
            Err(e) => eprintln!("Windows-Suche nicht verfügbar: {e}"),
        }
    }
}
