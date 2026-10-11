//! Read-table layout and transitions ported from site/io_worker.js.
pub mod disk;
pub mod http;
use crate::memory::Memory;
use anyhow::{Result, ensure};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub trait TableMemory {
    fn load(&self, a: u64) -> Result<u32>;
    fn store(&self, a: u64, v: u32) -> Result<()>;
    fn claim(&self, a: u64) -> Result<bool>;
    fn write(&self, a: u64, bytes: &[u8]) -> Result<()>;
    fn notify(&self, a: u64) -> Result<()>;
}
impl TableMemory for Memory {
    fn load(&self, a: u64) -> Result<u32> {
        self.load(a)
    }
    fn store(&self, a: u64, v: u32) -> Result<()> {
        self.store(a, v)
    }
    fn claim(&self, a: u64) -> Result<bool> {
        Ok(self
            .word(a)?
            .compare_exchange(1, 3, Ordering::AcqRel, Ordering::Acquire)
            .is_ok())
    }
    fn write(&self, a: u64, b: &[u8]) -> Result<()> {
        self.write(a, b)
    }
    fn notify(&self, a: u64) -> Result<()> {
        self.notify(a)
    }
}
#[derive(Debug, Clone)]
pub struct Request {
    pub slot: u64,
    pub file: u32,
    pub offset: u64,
    pub dest: u64,
    pub len: usize,
}
fn pair(m: &impl TableMemory, a: u64) -> Result<u64> {
    Ok(m.load(a)? as u64 | ((m.load(a + 4)? as u64) << 32))
}
pub fn claim_requests(m: &impl TableMemory, table: u64) -> Result<Vec<Request>> {
    let n = m.load(table + 4)?;
    ensure!(n <= 65536, "invalid read table slot count");
    let mut out = Vec::new();
    for i in 0..n {
        let s = table + 64 + 64 * i as u64;
        if m.claim(s)? {
            out.push(Request {
                slot: s,
                file: m.load(s + 4)?,
                offset: pair(m, s + 8)?,
                dest: pair(m, s + 16)?,
                len: m.load(s + 24)? as usize,
            });
        }
    }
    Ok(out)
}
pub fn complete(m: &impl TableMemory, r: &Request, bytes: Result<Vec<u8>>) -> Result<()> {
    let n = match bytes {
        Ok(b) => {
            ensure!(b.len() <= r.len, "oversized backend response");
            m.write(r.dest, &b)?;
            b.len() as u32
        }
        Err(_) => u32::MAX,
    };
    m.store(r.slot + 28, n)?;
    m.store(r.slot, 2)?;
    m.notify(r.slot)
}
pub fn complete_count(m: &impl TableMemory, r: &Request, count: Result<usize>) -> Result<()> {
    let n = match count {
        Ok(n) => {
            ensure!(n <= r.len, "oversized backend response");
            n as u32
        }
        Err(_) => u32::MAX,
    };
    m.store(r.slot + 28, n)?;
    m.store(r.slot, 2)?;
    m.notify(r.slot)
}
pub fn drain_hints(m: &impl TableMemory, table: u64) -> Result<Vec<(u32, u64, usize)>> {
    let off = m.load(table + 8)? as u64 * 4;
    let entries = m.load(table + 12)?;
    if off == 0 || entries == 0 {
        return Ok(vec![]);
    }
    let mut consumed = m.load(table + 20)?;
    let claimed = m.load(table + 16)?;
    let mut out = Vec::new();
    if claimed.wrapping_sub(consumed) > entries {
        consumed = claimed.wrapping_sub(entries);
    }
    while consumed != claimed {
        let h = table + off + 16 * (consumed % entries) as u64;
        let n = m.load(h + 12)?;
        if n == 0 {
            break;
        }
        out.push((m.load(h)?, pair(m, h + 4)?, (n & 0x3fffffff) as usize));
        m.store(h + 12, 0)?;
        consumed = consumed.wrapping_add(1);
        m.store(table + 20, consumed)?;
    }
    m.store(table + 20, consumed)?;
    Ok(out)
}
pub trait Backend: Send + Sync {
    fn cache_bytes(&self) -> u64 {
        0
    }
    fn trim_cache(&self) {}
    fn uses_prefetch(&self) -> bool {
        false
    }
    /// A claimed read-table slot gives this worker exclusive ownership of the destination.
    fn read_into(&self, memory: &Memory, request: &Request) -> Result<usize> {
        memory.ptr(request.dest, request.len)?;
        let bytes = self.read(request.file, request.offset, request.len)?;
        ensure!(
            bytes.len() <= request.len,
            "backend returned too many bytes"
        );
        memory.write(request.dest, &bytes)?;
        Ok(bytes.len())
    }
    fn read(&self, file: u32, offset: u64, len: usize) -> Result<Vec<u8>>;
    fn prefetch(&self, _file: u32, _offset: u64, _len: usize) -> Result<()> {
        Ok(())
    }
}
pub struct Data {
    pub bootset: Vec<(u32, u64, usize)>,
    pub manifest: Vec<u8>,
    pub backend: Arc<dyn Backend>,
}
impl Data {
    pub fn open(
        dir: Option<&std::path::Path>,
        url: Option<&str>,
        low: bool,
        http_cache_bytes: usize,
    ) -> Result<Self> {
        ensure!(
            dir.is_some() ^ url.is_some(),
            "data requires exactly one dir or url"
        );
        let manifest = if let Some(dir) = dir {
            std::fs::read(dir.join("manifest.json"))?
        } else {
            http::get(&format!(
                "{}/data/manifest.json",
                url.unwrap().trim_end_matches('/')
            ))?
        };
        let v: serde_json::Value = serde_json::from_slice(&manifest)?;
        let files: Vec<String> = v["files"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("manifest files missing"))?
            .iter()
            .map(|f| {
                f[0].as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| anyhow::anyhow!("invalid manifest path"))
            })
            .collect::<Result<Vec<_>>>()?;
        let sizes = v["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                f[1].as_u64()
                    .ok_or_else(|| anyhow::anyhow!("invalid manifest size"))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut bootset = Vec::new();
        if let Some(url) = url {
            let boot_url = format!(
                "{}/data/{}",
                url.trim_end_matches('/'),
                if low {
                    "bootset_low.json"
                } else {
                    "bootset.json"
                }
            );
            match http::get(&boot_url) {
                Ok(bytes) => {
                    let entries: Vec<(String, Vec<(u64, u64)>)> = serde_json::from_slice(&bytes)?;
                    let index: std::collections::HashMap<&str, u32> = files
                        .iter()
                        .enumerate()
                        .map(|(i, p)| (p.as_str(), i as u32))
                        .collect();
                    for (path, ranges) in entries {
                        if let Some(&id) = index.get(path.as_str()) {
                            for (lo, hi) in ranges {
                                if hi >= lo {
                                    bootset.push((id, lo, (hi - lo + 1) as usize));
                                }
                            }
                        }
                    }
                }
                Err(e) => crate::emit(&format!("[io] no optional bootset: {e}")),
            }
        }
        let backend: Arc<dyn Backend> = if let Some(dir) = dir {
            Arc::new(disk::Disk::new(dir.to_owned(), files))
        } else {
            Arc::new(http::Http::with_cache_limit(
                url.unwrap().to_owned(),
                files,
                sizes,
                http_cache_bytes,
            ))
        };
        Ok(Self {
            manifest,
            backend,
            bootset,
        })
    }
}
pub fn start(
    memory: Memory,
    table: u64,
    backend: Arc<dyn Backend>,
    stop: Arc<AtomicBool>,
    bootset: Vec<(u32, u64, usize)>,
) -> Result<Vec<std::thread::JoinHandle<()>>> {
    let (tx, rx) = std::sync::mpsc::channel::<Request>();
    let rx = Arc::new(Mutex::new(rx));
    let mut handles = Vec::new();
    let (hint_tx, hint_rx) = std::sync::mpsc::channel::<(u32, u64, usize)>();
    let hint_rx = Arc::new(Mutex::new(hint_rx));
    let prefetch = backend.uses_prefetch();
    if prefetch {
        for hint in bootset {
            hint_tx.send(hint)?;
        }
        for i in 0..4 {
            let (b, rx, s) = (backend.clone(), hint_rx.clone(), stop.clone());
            handles.push(
                std::thread::Builder::new()
                    .name(format!("pg-prefetch-{i}"))
                    .spawn(move || {
                        while !s.load(Ordering::Acquire) {
                            let hint = rx.lock().unwrap().recv_timeout(Duration::from_millis(100));
                            if let Ok((id, off, len)) = hint {
                                if let Err(e) = b.prefetch(id, off, len) {
                                    crate::emit(&format!("[io] prefetch file {id}: {e:#}"));
                                }
                            }
                        }
                    })?,
            );
        }
    }
    let workers = if prefetch { 4 } else { 8 };
    for i in 0..workers {
        let (m, b, r, s) = (memory.clone(), backend.clone(), rx.clone(), stop.clone());
        handles.push(
            std::thread::Builder::new()
                .name(format!("pg-io-{i}"))
                .spawn(move || {
                    while !s.load(Ordering::Acquire) {
                        let req = r.lock().unwrap().recv_timeout(Duration::from_millis(100));
                        if let Ok(req) = req {
                            let bytes = b.read_into(&m, &req);
                            if let Err(e) = &bytes {
                                crate::emit(&format!(
                                    "[io] file {} offset {}: {e:#}",
                                    req.file, req.offset
                                ));
                            }
                            if let Err(e) = complete_count(&m, &req, bytes) {
                                crate::emit(&format!("[io] completion error: {e:#}"));
                                break;
                            }
                        }
                    }
                })?,
        );
    }
    handles.push(
        std::thread::Builder::new()
            .name("pg-io-service".into())
            .spawn(move || {
                let result = (|| -> Result<()> {
                    while !stop.load(Ordering::Acquire) {
                        let bell = memory.load(table)?;
                        for r in claim_requests(&memory, table)? {
                            tx.send(r)?;
                        }
                        for (id, off, len) in drain_hints(&memory, table)? {
                            if prefetch {
                                hint_tx.send((id, off, len))?;
                            }
                        }
                        memory
                            .0
                            .atomic_wait32(table, bell, Some(Duration::from_millis(100)))?;
                    }
                    Ok(())
                })();
                if let Err(e) = result {
                    crate::emit(&format!("[io] service failed: {e:#}"));
                }
            })?,
    );
    crate::emit(&format!(
        "[io] read table {table:#x}, {workers} demand workers"
    ));
    Ok(handles)
}
