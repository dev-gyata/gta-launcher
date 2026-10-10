use super::{Backend, Request};
use anyhow::{Result, ensure};
use std::{collections::VecDeque, io::Read, sync::Mutex, time::Duration};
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
}
impl Http {
    pub fn new(url: String, files: Vec<String>, sizes: Vec<u64>) -> Self {
        Self {
            url,
            files,
            sizes,
            agent: agent(),
            cache: Mutex::new((0, VecDeque::new())),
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
    fn cached(&self, id: u32, offset: u64, len: usize) -> Option<Vec<u8>> {
        let c = self.cache.lock().unwrap();
        let end = offset.checked_add(len as u64)?;
        c.1.iter()
            .rev()
            .find(|r| r.id == id && r.offset <= offset && end <= r.offset + r.bytes.len() as u64)
            .map(|r| r.bytes[(offset - r.offset) as usize..(end - r.offset) as usize].to_vec())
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

#[cfg(test)]
mod tests {
    use crate::io::Backend;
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
impl Backend for Http {
    fn uses_prefetch(&self) -> bool {
        true
    }
    fn read(&self, id: u32, offset: u64, len: usize) -> Result<Vec<u8>> {
        let len = self.bounded_len(id, offset, len)?;
        if len == 0 {
            return Ok(vec![]);
        }
        if let Some(b) = self.cached(id, offset, len) {
            return Ok(b);
        }
        let Some(mut r) = self.response(id, offset, len)? else {
            return Ok(vec![]);
        };
        let mut bytes = Vec::with_capacity(len);
        r.body_mut()
            .as_reader()
            .take(len as u64)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }
    fn read_into(&self, m: &crate::memory::Memory, request: &Request) -> Result<usize> {
        let dest = m.ptr(request.dest, request.len)?;
        let len = self.bounded_len(request.file, request.offset, request.len)?;
        if len == 0 {
            return Ok(0);
        }
        if let Some(bytes) = self.cached(request.file, request.offset, len) {
            m.write(request.dest, &bytes)?;
            return Ok(bytes.len());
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
        Ok(done)
    }
    fn prefetch(&self, id: u32, offset: u64, len: usize) -> Result<()> {
        const LIMIT: usize = 48 * 1024 * 1024;
        if len > LIMIT || self.cached(id, offset, len).is_some() {
            return Ok(());
        }
        let bytes = self.read(id, offset, len)?;
        let mut c = self.cache.lock().unwrap();
        while c.0 + bytes.len() > LIMIT {
            if let Some(r) = c.1.pop_front() {
                c.0 -= r.bytes.len()
            } else {
                break;
            }
        }
        c.0 += bytes.len();
        c.1.push_back(Cached { id, offset, bytes });
        Ok(())
    }
}
