use anyhow::{Result, ensure};
use std::sync::atomic::{AtomicU32, Ordering};
use wasmtime::SharedMemory;

/// Access only ranges owned by the host protocol. Never form a reference to
/// the entire shared heap while wasm threads can mutate it.
/// Largest single copy between the heap and a host buffer.
pub const MAX_COPY: usize = 256 << 20;
#[derive(Clone)]
pub struct Memory(pub SharedMemory);
impl Memory {
    pub fn ptr(&self, addr: u64, len: usize) -> Result<*mut u8> {
        ensure!(
            addr.checked_add(len as u64)
                .is_some_and(|end| end <= self.0.data_size() as u64),
            "heap range {addr:#x}+{len} out of bounds"
        );
        Ok(unsafe {
            self.0
                .data()
                .as_ptr()
                .cast::<u8>()
                .cast_mut()
                .add(addr as usize)
        })
    }
    pub fn read(&self, addr: u64, len: usize) -> Result<Vec<u8>> {
        // A copy this large is a guest bug, and allocating it could abort the process.
        ensure!(
            len <= MAX_COPY,
            "host copy of {len} bytes at {addr:#x} refused"
        );
        let src = self.ptr(addr, len)?;
        let mut bytes = vec![0; len];
        unsafe {
            std::ptr::copy_nonoverlapping(src, bytes.as_mut_ptr(), len);
        }
        Ok(bytes)
    }
    pub fn write(&self, addr: u64, bytes: &[u8]) -> Result<()> {
        let dst = self.ptr(addr, bytes.len())?;
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        }
        Ok(())
    }
    pub fn u64(&self, a: u64) -> Result<u64> {
        Ok(u64::from_le_bytes(self.read(a, 8)?.try_into().unwrap()))
    }
    pub fn put64(&self, a: u64, v: u64) -> Result<()> {
        self.write(a, &v.to_le_bytes())
    }
    pub fn cstr(&self, a: u64) -> Result<String> {
        let mut bytes = Vec::new();
        for i in 0..1048576 {
            let b = self.read(a + i, 1)?[0];
            if b == 0 {
                return Ok(String::from_utf8_lossy(&bytes).into_owned());
            }
            bytes.push(b);
        }
        anyhow::bail!("unterminated C string at {a:#x}")
    }
    pub fn word(&self, a: u64) -> Result<&AtomicU32> {
        ensure!(a % 4 == 0, "unaligned atomic at {a:#x}");
        Ok(unsafe { &*self.ptr(a, 4)?.cast::<AtomicU32>() })
    }
    pub fn load(&self, a: u64) -> Result<u32> {
        Ok(self.word(a)?.load(Ordering::Acquire))
    }
    pub fn store(&self, a: u64, v: u32) -> Result<()> {
        self.word(a)?.store(v, Ordering::Release);
        Ok(())
    }
    pub fn notify(&self, a: u64) -> Result<()> {
        self.0.atomic_notify(a, u32::MAX)?;
        Ok(())
    }
}
