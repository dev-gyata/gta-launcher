//! Ring offsets are bytes; only the payload contains little-endian u32 words.
use crate::memory::Memory;
use anyhow::{Result, ensure};
/// The payload is borrowed from the ring (no copy: ~10,000 commands a frame). The producer does not write a command
/// again before the consumer has moved its tail past it, so the words are stable while the command is executed.
pub fn read_command(m: &Memory, ring: u64, size: u32, tail: u32) -> Result<(u32, &[u32], u32)> {
    ensure!(
        tail >= 64 && tail % 4 == 0 && tail.checked_add(8).is_some_and(|v| v <= size),
        "invalid GPU ring tail {tail}/{size}"
    );
    let op = m.load(ring + tail as u64)?;
    let words = m.load(ring + tail as u64 + 4)?;
    if op == 1 {
        return Ok((op, &[], 64));
    }
    let next = tail
        .checked_add(8)
        .and_then(|v| words.checked_mul(4).and_then(|n| v.checked_add(n)))
        .ok_or_else(|| anyhow::anyhow!("GPU command overflow"))?;
    ensure!(
        next <= size,
        "GPU opcode {op} payload exceeds ring: {words} words"
    );
    let at = ring + tail as u64 + 8;
    ensure!(at % 4 == 0, "unaligned GPU ring");
    let data = m.ptr(at, words as usize * 4)?.cast::<u32>();
    // wasm memory is little-endian, like every target this runs on
    Ok((
        op,
        unsafe { std::slice::from_raw_parts(data, words as usize) },
        next,
    ))
}
/// The words of a payload as bytes, in place (little-endian hosts only, see read_command).
pub fn as_bytes(words: &[u32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 4) }
}
pub fn payload_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn payload_preserves_little_endian() {
        assert_eq!(
            payload_bytes(&[0x44332211, 0xff]),
            [0x11, 0x22, 0x33, 0x44, 0xff, 0, 0, 0]
        );
    }
}
