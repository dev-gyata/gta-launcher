use super::{Backend, Request};
use anyhow::{Result, ensure};
use std::{
    collections::VecDeque,
    io::Read,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
// Browser fetch percent-encodes spaces and other path bytes before sending them.
fn data_url(base: &str, path: &str) -> String {
    let mut url = format!("{}/data/", base.trim_end_matches('/'));
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            url.push(byte as char);
        } else {
            use std::fmt::Write;
            write!(url, "%{byte:02X}").unwrap();
        }
    }
    url
}
fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into()
}
pub fn get(url: &str) -> Result<Vec<u8>> {
    let mut response = agent().get(url).call()?;
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(512 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 512 * 1024 * 1024,
        "HTTP metadata/module exceeds 512 MB"
    );
    Ok(bytes)
}
/// Stream module downloads to disk rather than retaining an extra full module buffer.
pub fn get_to_file(url: &str, path: &std::path::Path) -> Result<()> {
    let mut response = agent().get(url).call()?;
    let mut file = std::fs::File::create(path)?;
    let written = std::io::copy(
        &mut response.body_mut().as_reader().take(512 * 1048576 + 1),
        &mut file,
    )?;
    ensure!(written <= 512 * 1048576, "HTTP module exceeds 512 MB");
    Ok(())
}
struct Cached {
    id: u32,
    offset: u64,
    bytes: Vec<u8>,
}
pub struct Http {
    url: String,
    files: Vec<String>,
    sizes: Vec<u64>,
    agent: ureq::Agent,
    cache: Mutex<(usize, VecDeque<Cached>)>,
    cache_limit: usize,
    cache_generation: AtomicU64,
}
impl Http {
    pub fn new(url: String, files: Vec<String>, sizes: Vec<u64>) -> Self {
        Self::with_cache_limit(url, files, sizes, 48 * 1048576)
    }
    pub fn with_cache_limit(
        url: String,
        files: Vec<String>,
        sizes: Vec<u64>,
        cache_limit: usize,
    ) -> Self {
        Self {
            url,
            files,
            sizes,
            agent: agent(),
            cache: Mutex::new((0, VecDeque::new())),
            cache_limit,
            cache_generation: AtomicU64::new(0),
        }
    }
    fn bounded_len(&self, id: u32, offset: u64, len: usize) -> Result<usize> {
        let size = self
            .sizes
            .get(id as usize)
            .ok_or_else(|| anyhow::anyhow!("invalid file id {id}"))?;
        // serve/pumpHints in io_worker.js skip offsets beyond the manifest EOF.
        Ok((len as u64).min(size.saturating_sub(offset)) as usize)
    }
    fn with_cached<T>(
        &self,
        id: u32,
        offset: u64,
        len: usize,
        f: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        let c = self.cache.lock().unwrap();
        let end = offset.checked_add(len as u64)?;
        c.1.iter()
            .rev()
            .find(|r| {
                r.id == id
                    && r.offset <= offset
                    && end <= r.offset.saturating_add(r.bytes.len() as u64)
            })
            .map(|r| f(&r.bytes[(offset - r.offset) as usize..(end - r.offset) as usize]))
    }
    fn insert_cached(&self, generation: u64, id: u32, offset: u64, bytes: Vec<u8>) {
        let mut c = self.cache.lock().unwrap();
        if generation != self.cache_generation.load(Ordering::Acquire)
            || bytes.is_empty()
            || bytes.len() > self.cache_limit
        {
            return;
        }
        while c.0 + bytes.len() > self.cache_limit {
            if let Some(r) = c.1.pop_front() {
                c.0 -= r.bytes.len();
            } else {
                break;
            }
        }
        c.0 += bytes.len();
        c.1.push_back(Cached { id, offset, bytes });
    }
    fn response(
        &self,
        id: u32,
        offset: u64,
        len: usize,
    ) -> Result<Option<ureq::http::Response<ureq::Body>>> {
        let p = self
            .files
            .get(id as usize)
            .ok_or_else(|| anyhow::anyhow!("invalid file id {id}"))?;
        let end = offset
            .checked_add(len as u64 - 1)
            .ok_or_else(|| anyhow::anyhow!("HTTP range overflow"))?;
        let url = data_url(&self.url, p);
        for attempt in 0..8 {
            match self
                .agent
                .get(&url)
                .header("Range", &format!("bytes={offset}-{end}"))
                .call()
            {
                Ok(r) => {
                    ensure!(r.status().as_u16() == 206, "range server must return 206");
                    return Ok(Some(r));
                }
                Err(ureq::Error::StatusCode(416)) => return Ok(None),
                Err(e) => {
                    // io_worker.js retries 5xx, 429 and failures with no response.
                    let retry = match &e {
                        ureq::Error::StatusCode(code) => *code >= 500 || *code == 429,
                        _ => true,
                    };
                    if !retry || attempt == 7 {
                        return Err(e.into());
                    }
                    let jitter = 0.5
                        + (std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)?
                            .subsec_nanos()
                            % 1000) as f64
                            / 1000.;
                    std::thread::sleep(Duration::from_millis(
                        ((300u64 << attempt).min(5000) as f64 * jitter) as u64,
                    ));
                }
            }
        }
        unreachable!()
    }
}

impl Backend for Http {
    fn cache_bytes(&self) -> u64 {
        self.cache.lock().unwrap().0 as u64
    }
    fn trim_cache(&self) {
        let mut cache = self.cache.lock().unwrap();
        self.cache_generation.fetch_add(1, Ordering::AcqRel);
        cache.1.clear();
        cache.0 = 0;
    }
    fn uses_prefetch(&self) -> bool {
        true
    }
    fn read(&self, id: u32, offset: u64, len: usize) -> Result<Vec<u8>> {
        let len = self.bounded_len(id, offset, len)?;
        if len == 0 {
            return Ok(vec![]);
        }
        if let Some(b) = self.with_cached(id, offset, len, |bytes| bytes.to_vec()) {
            return Ok(b);
        }
        let Some(mut r) = self.response(id, offset, len)? else {
            return Ok(vec![]);
        };
        let mut bytes = Vec::with_capacity(len);
        r.body_mut()
            .as_reader()
            // Read through EOF so ureq returns this connection to its pool.
            // Stopping at exactly len leaves the body unfinished and closes it.
            .take(len as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= len,
            "HTTP range body exceeds requested length"
        );
        Ok(bytes)
    }
    fn read_into(&self, m: &crate::memory::Memory, request: &Request) -> Result<usize> {
        let dest = m.ptr(request.dest, request.len)?;
        let len = self.bounded_len(request.file, request.offset, request.len)?;
        if len == 0 {
            return Ok(0);
        }
        if self
            .with_cached(request.file, request.offset, len, |bytes| {
                // Destination was validated above; the claimed slot owns it exclusively.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest, bytes.len());
                }
            })
            .is_some()
        {
            return Ok(len);
        }
        let Some(mut response) = self.response(request.file, request.offset, len)? else {
            return Ok(0);
        };
        // A claimed slot grants exclusive access to this destination until completion.
        let bytes = unsafe { std::slice::from_raw_parts_mut(dest, len) };
        let mut done = 0;
        let mut body = response.body_mut().as_reader();
        while done < bytes.len() {
            match body.read(&mut bytes[done..]) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
        // A final read observes EOF even when the destination was filled exactly.
        // Otherwise each asset range discards its socket and exhausts local ports.
        let mut extra = [0u8; 1];
        ensure!(
            body.read(&mut extra)? == 0,
            "HTTP range body exceeds requested length"
        );
        Ok(done)
    }
    fn prefetch(&self, id: u32, offset: u64, len: usize) -> Result<()> {
        if len > self.cache_limit
            || self.cache_limit == 0
            || self.with_cached(id, offset, len, |_| ()).is_some()
        {
            return Ok(());
        }
        let generation = self.cache_generation.load(Ordering::Acquire);
        let bytes = self.read(id, offset, len)?;
        self.insert_cached(generation, id, offset, bytes);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cache_budget_evicts_old_ranges_and_trim_rejects_stale_prefetch() {
        let h = super::Http::with_cache_limit(
            "http://invalid".into(),
            vec!["tiny".into()],
            vec![16],
            8,
        );
        h.insert_cached(0, 0, 0, vec![1; 6]);
        h.insert_cached(0, 0, 6, vec![2; 6]);
        assert_eq!(h.cache_bytes(), 6);
        assert!(h.with_cached(0, 0, 1, |_| ()).is_none());
        h.trim_cache();
        h.insert_cached(0, 0, 0, vec![1; 6]);
        assert_eq!(h.cache_bytes(), 0);
        h.insert_cached(1, 0, 0, vec![1; 9]);
        assert_eq!(h.cache_bytes(), 0);
    }
    #[test]
    fn oversized_optional_hints_do_not_access_network() {
        let h = super::Http::with_cache_limit(
            "http://invalid".into(),
            vec!["tiny".into()],
            vec![16],
            8,
        );
        h.prefetch(0, 0, 9).unwrap();
        assert_eq!(h.cache_bytes(), 0);
    }

    use crate::io::Backend;
    #[test]
    fn range_reads_reuse_the_connection_after_consuming_the_body() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            for _ in 0..3 {
                let mut line = String::new();
                assert!(
                    reader.read_line(&mut line).unwrap() > 0,
                    "range request must reuse the existing connection"
                );
                while line != "\r\n" {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                }
                reader.get_mut().write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 0-3/4\r\n\r\ndata").unwrap();
            }
        });
        let http = super::Http::new(format!("http://{address}"), vec!["tiny".into()], vec![4]);
        assert_eq!(http.read(0, 0, 4).unwrap(), b"data");
        let mut config = wasmtime::Config::new();
        config.wasm_threads(true).shared_memory(true);
        let engine = wasmtime::Engine::new(&config).unwrap();
        let memory = crate::memory::Memory(
            wasmtime::SharedMemory::new(&engine, wasmtime::MemoryType::shared(1, 1)).unwrap(),
        );
        let request = super::Request {
            slot: 0,
            file: 0,
            offset: 0,
            dest: 64,
            len: 4,
        };
        assert_eq!(http.read_into(&memory, &request).unwrap(), 4);
        assert_eq!(memory.read(64, 4).unwrap(), b"data");
        assert_eq!(http.read(0, 0, 4).unwrap(), b"data");
        server.join().unwrap();
    }
    #[test]
    fn cached_subrange_is_copied_directly_into_validated_guest_memory() {
        let http = super::Http::with_cache_limit(
            "http://invalid".into(),
            vec!["tiny".into()],
            vec![16],
            16,
        );
        http.insert_cached(0, 0, 4, b"abcdefgh".to_vec());
        let mut config = wasmtime::Config::new();
        config.wasm_threads(true).shared_memory(true);
        let engine = wasmtime::Engine::new(&config).unwrap();
        let memory = crate::memory::Memory(
            wasmtime::SharedMemory::new(&engine, wasmtime::MemoryType::shared(1, 1)).unwrap(),
        );
        let mut request = super::Request {
            slot: 0,
            file: 0,
            offset: 6,
            dest: 64,
            len: 3,
        };
        assert_eq!(http.read_into(&memory, &request).unwrap(), 3);
        assert_eq!(memory.read(64, 3).unwrap(), b"cde");
        request.dest = 65535;
        assert!(http.read_into(&memory, &request).is_err());
        assert_eq!(http.cache_bytes(), 8);
    }
    #[test]
    fn offsets_beyond_manifest_eof_do_not_issue_http_requests() {
        let http = super::Http::new("http://invalid".into(), vec!["tiny".into()], vec![5]);
        assert!(http.read(0, u64::MAX, 10).unwrap().is_empty());
        assert!(http.read(0, 5, 10).unwrap().is_empty());
        assert_eq!(http.bounded_len(0, 2, usize::MAX).unwrap(), 3);
        assert!(http.read(1, 0, 1).is_err());
    }
    #[test]
    fn manifest_paths_are_url_encoded_without_changing_directory_separators() {
        assert_eq!(
            super::data_url("http://localhost/", "a b/é#%.rpf"),
            "http://localhost/data/a%20b/%C3%A9%23%25.rpf"
        );
    }
}
