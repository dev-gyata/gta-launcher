use anyhow::Result;
use pg_runtime::io::{Backend, TableMemory, claim_requests, complete, disk::Disk, drain_hints};
use std::sync::Mutex;
struct Fake(Mutex<Vec<u8>>);
impl TableMemory for Fake {
    fn load(&self, a: u64) -> Result<u32> {
        Ok(u32::from_le_bytes(
            self.0.lock().unwrap()[a as usize..a as usize + 4].try_into()?,
        ))
    }
    fn store(&self, a: u64, v: u32) -> Result<()> {
        self.write(a, &v.to_le_bytes())
    }
    fn claim(&self, a: u64) -> Result<bool> {
        let mut m = self.0.lock().unwrap();
        let a = a as usize;
        if m[a..a + 4] == 1u32.to_le_bytes() {
            m[a..a + 4].copy_from_slice(&3u32.to_le_bytes());
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn write(&self, a: u64, b: &[u8]) -> Result<()> {
        self.0.lock().unwrap()[a as usize..a as usize + b.len()].copy_from_slice(b);
        Ok(())
    }
    fn notify(&self, _: u64) -> Result<()> {
        Ok(())
    }
}
fn request() -> Fake {
    let m = Fake(Mutex::new(vec![0; 2048]));
    m.store(4, 1).unwrap();
    m.store(64, 1).unwrap();
    m.store(68, 0).unwrap();
    m.store(72, 2).unwrap();
    m.store(80, 1024).unwrap();
    m.store(88, 8).unwrap();
    m
}
#[test]
fn request_to_done_and_error() {
    let m = request();
    let r = claim_requests(&m, 0).unwrap().pop().unwrap();
    assert_eq!(m.load(64).unwrap(), 3);
    assert!(claim_requests(&m, 0).unwrap().is_empty());
    complete(&m, &r, Ok(b"hello".to_vec())).unwrap();
    assert_eq!(m.load(64).unwrap(), 2);
    assert_eq!(m.load(92).unwrap(), 5);
    assert_eq!(&m.0.lock().unwrap()[1024..1029], b"hello");
    m.store(64, 1).unwrap();
    let r = claim_requests(&m, 0).unwrap().pop().unwrap();
    complete(&m, &r, Err(anyhow::anyhow!("missing"))).unwrap();
    assert_eq!(m.load(92).unwrap(), u32::MAX);
    assert_eq!(m.load(64).unwrap(), 2);
}
#[test]
fn hints_stop_at_unpublished_length() {
    let m = request();
    m.store(8, 128).unwrap();
    m.store(12, 4).unwrap();
    m.store(16, 2).unwrap();
    m.store(512, 3).unwrap();
    m.store(516, 9).unwrap();
    m.store(520, 1).unwrap();
    m.store(524, 64).unwrap();
    assert_eq!(drain_hints(&m, 0).unwrap(), vec![(3, (1u64 << 32) + 9, 64)]);
    assert_eq!(m.load(20).unwrap(), 1);
    assert_eq!(m.load(524).unwrap(), 0);
}
#[test]
fn disk_eof_short_read() {
    let dir = std::env::temp_dir().join(format!("pg-io-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("tiny"), b"12345").unwrap();
    let b = Disk::new(dir.clone(), vec!["tiny".into()]);
    assert_eq!(b.read(0, 2, 8).unwrap(), b"345");
    assert!(b.read(0, 8, 8).unwrap().is_empty());
    assert!(b.read(1, 0, 8).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn hint_ring_lap_and_priority_bit() {
    let m = request();
    m.store(8, 128).unwrap();
    m.store(12, 2).unwrap();
    m.store(16, 5).unwrap();
    // head-tail > capacity: only the newest two hints are retained.
    m.store(512 + 16, 9).unwrap();
    m.store(512 + 16 + 4, 4).unwrap();
    m.store(512 + 16 + 12, 0x40000020).unwrap();
    m.store(512, 10).unwrap();
    m.store(512 + 4, 8).unwrap();
    m.store(512 + 12, 16).unwrap();
    assert_eq!(drain_hints(&m, 0).unwrap(), vec![(9, 4, 32), (10, 8, 16)]);
    assert_eq!(m.load(20).unwrap(), 5);
}
