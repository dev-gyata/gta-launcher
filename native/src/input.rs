use crate::memory::Memory;
use anyhow::Result;
/// homepage.html installInput: FOCUS word, ext winW/winH and start mode.
pub fn publish(m: &Memory, block: u64, width: u32, height: u32) -> Result<()> {
    m.store(block + 256 + 6 * 4, 1)?;
    m.store(block + 424 + 2 * 4, width)?;
    m.store(block + 424 + 3 * 4, height)?;
    m.store(block + 440, 0)?;
    Ok(())
}
