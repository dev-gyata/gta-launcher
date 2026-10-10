use super::Backend;
use anyhow::{Result, ensure};
use std::{
    collections::HashMap,
    fs::File,
    os::unix::fs::FileExt,
    path::{Component, PathBuf},
    sync::{Arc, Mutex},
};
pub struct Disk {
    root: PathBuf,
    files: Vec<String>,
    cache: Mutex<(u64, HashMap<u32, (Arc<File>, u64)>)>,
}
impl Disk {
    pub fn new(root: PathBuf, files: Vec<String>) -> Self {
        Self {
            root,
            files,
            cache: Mutex::new((0, HashMap::new())),
        }
    }
    fn file(&self, id: u32) -> Result<Arc<File>> {
        let mut c = self.cache.lock().unwrap();
        c.0 += 1;
        let tick = c.0;
        if let Some((f, t)) = c.1.get_mut(&id) {
            *t = tick;
            return Ok(f.clone());
        }
        let path = self
            .files
            .get(id as usize)
            .ok_or_else(|| anyhow::anyhow!("invalid file id {id}"))?;
        ensure!(
            PathBuf::from(path)
                .components()
                .all(|x| matches!(x, Component::Normal(_))),
            "unsafe manifest path"
        );
        let f = Arc::new(File::open(self.root.join(path))?);
        if c.1.len() >= 1024 {
            let id = *c.1.iter().min_by_key(|(_, (_, t))| t).unwrap().0;
            c.1.remove(&id);
        }
        c.1.insert(id, (f.clone(), tick));
        Ok(f)
    }
}
impl Backend for Disk {
    fn read_into(&self, memory: &crate::memory::Memory, request: &super::Request) -> Result<usize> {
        use std::os::fd::AsRawFd;
        let f = self.file(request.file)?;
        let dest = memory.ptr(request.dest, request.len)?;
        let mut done = 0;
        while done < request.len {
            let off = request
                .offset
                .checked_add(done as u64)
                .ok_or_else(|| anyhow::anyhow!("read offset overflow"))?;
            ensure!(off <= i64::MAX as u64, "read offset exceeds off_t");
            // The engine owns the slot until state=2 and cannot read this range yet.
            let n = unsafe {
                libc::pread(
                    f.as_raw_fd(),
                    dest.add(done).cast(),
                    request.len - done,
                    off as libc::off_t,
                )
            };
            if n == 0 {
                break;
            }
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e.into());
            }
            done += n as usize;
        }
        Ok(done)
    }
    fn read(&self, id: u32, offset: u64, len: usize) -> Result<Vec<u8>> {
        let f = self.file(id)?;
        let mut bytes = vec![0; len];
        let mut done = 0;
        while done < len {
            match f.read_at(&mut bytes[done..], offset + done as u64) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
        bytes.truncate(done);
        Ok(bytes)
    }
}
pub fn raise_file_limit() {
    unsafe {
        let mut r = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) == 0 {
            r.rlim_cur = r.rlim_max.min(10240);
            let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &r);
        }
    }
}
