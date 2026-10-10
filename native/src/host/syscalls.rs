/// Emscripten uses WASI errno numbers even for its negative POSIX returns.
pub fn errno(e: i32) -> i32 {
    match e {
        libc::EPERM => 63,
        libc::ENOENT => 44,
        libc::EIO => 29,
        libc::EBADF => 8,
        libc::EACCES => 2,
        libc::EEXIST => 20,
        libc::ENOTDIR => 54,
        libc::EISDIR => 31,
        libc::EINVAL => 28,
        libc::ENOSYS => 52,
        libc::ENOMEM => 48,
        libc::ENOSPC => 51,
        libc::ENOTEMPTY => 55,
        libc::EMFILE => 33,
        libc::ENFILE => 41,
        libc::ENOTTY => 59,
        libc::EAGAIN => 6,
        libc::EINTR => 27,
        libc::ESPIPE => 70,
        libc::EROFS => 69,
        libc::EFBIG => 22,
        libc::ERANGE => 68,
        libc::ELOOP => 32,
        _ => 29,
    }
}

use crate::memory::Memory;
use anyhow::Result;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Component, PathBuf},
};
pub struct Descriptor {
    pub file: File,
    pub path: PathBuf,
    pub flags: i32,
    pub dirpos: usize,
}
pub struct Fs {
    pub root: PathBuf,
    pub fds: BTreeMap<i32, Descriptor>,
    pub cwd: String,
}
impl Fs {
    pub fn new(root: PathBuf) -> Result<Self> {
        for d in [
            "game",
            "userdata",
            "tmp",
            "home/web_user",
            "dev",
            "proc/self/fd",
        ] {
            fs::create_dir_all(root.join(d))?;
        }
        Ok(Self {
            root,
            fds: BTreeMap::new(),
            cwd: "/".into(),
        })
    }
    pub fn path(&self, dir: i32, p: &str) -> std::io::Result<PathBuf> {
        let base = if p.starts_with('/') {
            self.root.clone()
        } else if dir == -100 {
            self.root.join(self.cwd.trim_start_matches('/'))
        } else {
            self.fds
                .get(&dir)
                .ok_or(std::io::Error::from_raw_os_error(libc::EBADF))?
                .path
                .clone()
        };
        // A descriptor of a host device (/dev/urandom, /dev/null) is not a directory of the game's tree: nothing resolves
        // relative to it.
        if !base.starts_with(&self.root) {
            return Err(std::io::Error::from_raw_os_error(libc::ENOTDIR));
        }
        let mut result = base;
        for c in std::path::Path::new(p.trim_start_matches('/')).components() {
            match c {
                Component::Normal(n) => result.push(n),
                Component::ParentDir => {
                    if result != self.root {
                        result.pop();
                    }
                }
                Component::CurDir => (),
                _ => return Err(std::io::Error::from_raw_os_error(libc::EACCES)),
            }
        }
        // ".." cannot climb above the root (above), and nothing below the root may be a symbolic link: the host would
        // follow one out of the game's writable tree. The game cannot create links (no symlink import); one that is there
        // was put there from outside.
        let Ok(inside) = result.strip_prefix(&self.root) else {
            return Err(std::io::Error::from_raw_os_error(libc::EACCES));
        };
        let mut walked = self.root.clone();
        for c in inside.components() {
            walked.push(c);
            match fs::symlink_metadata(&walked) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(std::io::Error::from_raw_os_error(libc::ELOOP));
                }
                Ok(_) => (),
                Err(_) => break, // does not exist yet: nothing further to follow
            }
        }
        Ok(result)
    }
    fn insert(&mut self, file: File, path: PathBuf, flags: i32, min: i32) -> i32 {
        let mut fd = min.max(3);
        while self.fds.contains_key(&fd) {
            fd += 1
        }
        self.fds.insert(
            fd,
            Descriptor {
                file,
                path,
                flags,
                dirpos: 0,
            },
        );
        fd
    }
}
fn io_errno(e: std::io::Error) -> i64 {
    -(errno(e.raw_os_error().unwrap_or(libc::EIO)) as i64)
}
fn stat(m: &Memory, buf: u64, meta: &fs::Metadata) -> Result<()> {
    m.write(buf, &[0; 104])?;
    m.store(buf, meta.dev() as u32)?;
    m.store(buf + 4, meta.mode())?;
    m.put64(buf + 8, meta.nlink())?;
    m.store(buf + 16, meta.uid())?;
    m.store(buf + 20, meta.gid())?;
    m.store(buf + 24, meta.rdev() as u32)?;
    m.put64(buf + 32, meta.size())?;
    m.store(buf + 40, 4096)?;
    m.store(buf + 44, meta.blocks() as u32)?;
    for (off, s, n) in [
        (48, meta.atime(), meta.atime_nsec()),
        (64, meta.mtime(), meta.mtime_nsec()),
        (80, meta.ctime(), meta.ctime_nsec()),
    ] {
        m.put64(buf + off, s as u64)?;
        m.put64(buf + off + 8, n as u64)?;
    }
    m.put64(buf + 96, meta.ino())
}
/// WASI returns positive errno, Emscripten POSIX imports return negative errno.
pub fn dispatch(name: &str, a: &[i64], m: &Memory, fs: &mut Fs) -> Result<i64> {
    let arg = |i: usize| a[i] as u64;
    let result = (|| -> Result<i64> {
        Ok(match name {
            "__syscall_openat" => {
                let p = m.cstr(arg(1))?;
                let flags = a[2] as i32;
                // game.js creates these devices in its file system (FS.createDevice): the engine seeds its random
                // generator from /dev/urandom ("[ragenet] Error -199 returned by InitRng" without it).
                let device = match p.as_str() {
                    "/dev/urandom" | "/dev/random" => Some("/dev/urandom"),
                    "/dev/null" => Some("/dev/null"),
                    _ => None,
                };
                let path = match device {
                    Some(d) => PathBuf::from(d),
                    None => match fs.path(a[0] as i32, &p) {
                        Ok(p) => p,
                        Err(e) => return Ok(io_errno(e)),
                    },
                };
                let mut opts = OpenOptions::new();
                opts.read(flags & 3 != 1)
                    .write(flags & 3 != 0)
                    .create(flags & 64 != 0)
                    .truncate(flags & 512 != 0)
                    .append(flags & 1024 != 0)
                    .create_new(flags & 128 != 0);
                match opts.open(&path) {
                    Ok(f) => fs.insert(f, path, flags, 3) as i64,
                    Err(e) => io_errno(e),
                }
            }
            "__syscall_stat64" | "__syscall_lstat64" | "__syscall_newfstatat" => {
                let (dir, p, b, follow) = if name == "__syscall_newfstatat" {
                    (a[0] as i32, arg(1), arg(2), a[3] & 256 == 0)
                } else {
                    (-100, arg(0), arg(1), name != "__syscall_lstat64")
                };
                let path = match fs.path(dir, &m.cstr(p)?) {
                    Ok(p) => p,
                    Err(e) => return Ok(io_errno(e)),
                };
                match if follow {
                    fs::metadata(path)
                } else {
                    fs::symlink_metadata(path)
                } {
                    Ok(meta) => {
                        stat(m, b, &meta)?;
                        0
                    }
                    Err(e) => io_errno(e),
                }
            }
            "__syscall_fstat64" => {
                if a[0] <= 2 {
                    m.write(arg(1), &[0; 104])?;
                    m.store(arg(1) + 4, 0o20666)?;
                    0
                } else {
                    match fs.fds.get(&(a[0] as i32)).map(|d| d.file.metadata()) {
                        Some(Ok(meta)) => {
                            stat(m, arg(1), &meta)?;
                            0
                        }
                        Some(Err(e)) => io_errno(e),
                        None => -8,
                    }
                }
            }
            "__syscall_ftruncate64" => match fs.fds.get(&(a[0] as i32)) {
                Some(d) => match d.file.set_len(arg(1)) {
                    Ok(()) => 0,
                    Err(e) => io_errno(e),
                },
                None => -8,
            },
            "__syscall_getcwd" => {
                let bytes = format!("{}\0", fs.cwd);
                if a[1] == 0 {
                    -28
                } else if (a[1] as usize) < bytes.len() {
                    -68
                } else {
                    m.write(arg(0), bytes.as_bytes())?;
                    bytes.len() as i64
                }
            }
            "__syscall_mkdirat" => {
                let p = fs.path(a[0] as i32, &m.cstr(arg(1))?);
                match p.and_then(fs::create_dir) {
                    Ok(()) => 0,
                    Err(e) => io_errno(e),
                }
            }
            "__syscall_unlinkat" | "__syscall_rmdir" => {
                let (dir, p, isdir) = if name == "__syscall_rmdir" {
                    (-100, arg(0), true)
                } else {
                    (a[0] as i32, arg(1), a[2] == 512)
                };
                match fs.path(dir, &m.cstr(p)?).and_then(|p| {
                    if isdir {
                        fs::remove_dir(p)
                    } else {
                        fs::remove_file(p)
                    }
                }) {
                    Ok(()) => 0,
                    Err(e) => io_errno(e),
                }
            }
            "__syscall_renameat" => {
                let old = fs.path(a[0] as i32, &m.cstr(arg(1))?);
                let new = fs.path(a[2] as i32, &m.cstr(arg(3))?);
                match old.and_then(|old| new.and_then(|new| fs::rename(old, new))) {
                    Ok(()) => 0,
                    Err(e) => io_errno(e),
                }
            }
            "__syscall_fcntl64" => {
                let fd = a[0] as i32;
                let cmd = a[1];
                if fd > 2 && !fs.fds.contains_key(&fd) {
                    -8
                } else {
                    match cmd {
                        0 => {
                            let min = m.load(arg(2))? as i32;
                            if min < 0 {
                                -28
                            } else if let Some(d) = fs.fds.get(&fd) {
                                let f = d.file.try_clone()?;
                                let p = d.path.clone();
                                let fl = d.flags;
                                fs.insert(f, p, fl, min) as i64
                            } else {
                                -8
                            }
                        }
                        1 | 2 | 6 | 7 => 0,
                        3 => fs.fds.get(&fd).map_or(0, |d| d.flags) as i64,
                        4 => {
                            if let Some(d) = fs.fds.get_mut(&fd) {
                                d.flags = (d.flags & !289792) | (m.load(arg(2))? as i32 & 289792);
                            }
                            0
                        }
                        5 => {
                            let p = m.u64(arg(2))?;
                            m.write(p, &2u16.to_le_bytes())?;
                            0
                        }
                        _ => -28,
                    }
                }
            }
            "__syscall_ioctl" => {
                if a[0] > 2 {
                    -59
                } else {
                    let op = a[1];
                    match op {
                        21505 => {
                            let p = m.u64(arg(2))?;
                            m.write(p, &[0; 49])?;
                            0
                        }
                        21519 => {
                            m.store(m.u64(arg(2))?, 0)?;
                            0
                        }
                        21523 => {
                            let p = m.u64(arg(2))?;
                            m.write(p, &[24, 0, 80, 0])?;
                            0
                        }
                        21520 => -28,
                        21509 | 21510 | 21511 | 21512 | 21506 | 21507 | 21508 | 21524 | 21515 => 0,
                        _ => -28,
                    }
                }
            }
            "__syscall_getdents64" => {
                let Some(d) = fs.fds.get_mut(&(a[0] as i32)) else {
                    return Ok(-8);
                };
                let mut names = vec![".".to_owned(), "..".to_owned()];
                let entries = match fs::read_dir(&d.path) {
                    Ok(e) => e,
                    Err(e) => return Ok(io_errno(e)),
                };
                for e in entries {
                    names.push(e?.file_name().to_string_lossy().into_owned());
                }
                names[2..].sort();
                let mut bytes = 0;
                while d.dirpos < names.len() && bytes + 280 <= a[2] as usize {
                    let n = &names[d.dirpos];
                    let meta = fs::symlink_metadata(d.path.join(n))?;
                    let p = arg(1) + bytes as u64;
                    m.write(p, &[0; 280])?;
                    m.put64(p, meta.ino())?;
                    m.put64(p + 8, ((d.dirpos + 1) * 280) as u64)?;
                    m.write(p + 16, &280u16.to_le_bytes())?;
                    m.write(
                        p + 18,
                        &[if meta.is_dir() {
                            4
                        } else if meta.is_symlink() {
                            10
                        } else {
                            8
                        }],
                    )?;
                    let name = n.as_bytes();
                    m.write(p + 19, &name[..name.len().min(255)])?;
                    bytes += 280;
                    d.dirpos += 1;
                }
                bytes as i64
            }
            "__syscall_statfs64" => {
                m.write(arg(2), &[0; 88])?;
                m.store(arg(2) + 8, 4096)?;
                m.store(arg(2) + 72, 4096)?;
                m.store(arg(2) + 64, 255)?;
                for off in [16, 24, 32, 40, 48] {
                    m.put64(arg(2) + off, 1_000_000)?;
                }
                0
            }
            "__syscall_poll" => {
                let mut ready = 0;
                for i in 0..a[1] {
                    let p = arg(0) + i as u64 * 8;
                    let fd = m.load(p)? as i32;
                    let ev = u16::from_le_bytes(m.read(p + 4, 2)?.try_into().unwrap());
                    let r = if fd < 0 {
                        0
                    } else if fd <= 2 || fs.fds.contains_key(&fd) {
                        ev & 5
                    } else {
                        32
                    };
                    m.write(p + 6, &r.to_le_bytes())?;
                    if r != 0 {
                        ready += 1
                    }
                }
                ready
            }
            "fd_close" => {
                if a[0] <= 2 || fs.fds.remove(&(a[0] as i32)).is_some() {
                    0
                } else {
                    -8
                }
            }
            "fd_seek" => {
                let Some(d) = fs.fds.get_mut(&(a[0] as i32)) else {
                    return Ok(-8);
                };
                let whence = match a[2] {
                    0 => SeekFrom::Start(arg(1)),
                    1 => SeekFrom::Current(a[1]),
                    2 => SeekFrom::End(a[1]),
                    _ => return Ok(-28),
                };
                match d.file.seek(whence) {
                    Ok(n) => {
                        d.dirpos = (n / 280) as usize;
                        m.put64(arg(3), n)?;
                        0
                    }
                    Err(e) => io_errno(e),
                }
            }
            "fd_read" | "fd_write" | "fd_pread" | "fd_pwrite" => {
                let write = name == "fd_write" || name == "fd_pwrite";
                let positional = name == "fd_pread" || name == "fd_pwrite";
                let mut total = 0u64;
                for i in 0..a[2] {
                    let v = arg(1) + i as u64 * 16;
                    let p = m.u64(v)?;
                    // One iovec in bounded pieces (a short read or write is valid): the length comes from the guest and
                    // sizes a host buffer.
                    let len = (m.u64(v + 8)? as usize).min(crate::memory::MAX_COPY);
                    m.ptr(p, len)?;
                    let n = if write {
                        let bytes = m.read(p, len)?;
                        if a[0] == 1 || a[0] == 2 {
                            let text = String::from_utf8_lossy(&bytes).trim_end().to_string();
                            for line in text.lines() {
                                crate::threads::observe_log(line);
                            }
                            crate::emit(&text);
                            len
                        } else {
                            let Some(d) = fs.fds.get_mut(&(a[0] as i32)) else {
                                return Ok(-8);
                            };
                            let r = if positional {
                                d.file.write_at(&bytes, arg(3) + total)
                            } else {
                                d.file.write(&bytes)
                            };
                            match r {
                                Ok(n) => n,
                                Err(e) => return Ok(io_errno(e)),
                            }
                        }
                    } else {
                        if a[0] == 0 {
                            0
                        } else {
                            let Some(d) = fs.fds.get_mut(&(a[0] as i32)) else {
                                return Ok(-8);
                            };
                            let mut bytes = vec![0; len];
                            let r = if positional {
                                d.file.read_at(&mut bytes, arg(3) + total)
                            } else {
                                d.file.read(&mut bytes)
                            };
                            match r {
                                Ok(n) => {
                                    m.write(p, &bytes[..n])?;
                                    n
                                }
                                Err(e) => return Ok(io_errno(e)),
                            }
                        }
                    };
                    total += n as u64;
                    if n < len {
                        break;
                    }
                }
                m.put64(arg(if positional { 4 } else { 3 }), total)?;
                0
            }
            "environ_sizes_get" => {
                m.put64(arg(0), 7)?;
                m.put64(arg(1), env_bytes().len() as u64)?;
                0
            }
            "environ_get" => {
                let bytes = env_bytes();
                let mut off = 0;
                for (i, s) in bytes.split_inclusive(|b| *b == 0).enumerate() {
                    m.put64(arg(0) + i as u64 * 8, arg(1) + off)?;
                    m.write(arg(1) + off, s)?;
                    off += s.len() as u64;
                }
                0
            }
            _ => anyhow::bail!("unimplemented syscall {name}"),
        })
    })();
    // Convert ordinary host I/O failures, but keep heap errors as traps.
    let value = match result {
        Ok(v) => v,
        Err(e) if e.downcast_ref::<std::io::Error>().is_some() => {
            io_errno(e.downcast::<std::io::Error>().unwrap())
        }
        Err(e) => return Err(e),
    };
    Ok(if !name.starts_with("__syscall_") && value < 0 {
        -value
    } else {
        value
    })
}
fn env_bytes() -> Vec<u8> {
    b"USER=web_user\0LOGNAME=web_user\0PATH=/\0PWD=/\0HOME=/home/web_user\0LANG=en_US.UTF-8\0_=pg-run\0".to_vec()
}
