use anyhow::{Result, bail, ensure};
/// Exact cutDown=1,2,4 growth policy from _emscripten_resize_heap.
pub fn growth_candidates(old: u64, requested: u64, max: u64) -> Vec<u64> {
    if requested <= old || requested > max {
        return vec![];
    }
    [1., 2., 4.]
        .iter()
        .map(|cut| {
            let over = (old as f64 * (1. + 0.2 / cut)).min((requested + 100663296) as f64);
            ((requested.max(over.ceil() as u64) + 65535) / 65536 * 65536).min(max)
        })
        .collect()
}
pub fn asm_const(code: u64, args: &[u64], memory: &mut [u8]) -> Result<i32> {
    match code {
        7980558 => {
            ensure!(args.len() >= 2, "locale arguments missing");
            let (p, n) = (args[0] as usize, args[1] as usize);
            if n > 0 {
                let len = 5.min(n - 1);
                ensure!(
                    p.checked_add(len + 1)
                        .is_some_and(|end| end <= memory.len()),
                    "locale destination out of bounds"
                );
                memory[p..p + len].copy_from_slice(&b"en-US"[..len]);
                memory[p + len] = 0;
            }
            Ok(0)
        }
        7980673 | 7980768 => Ok(0),
        _ => bail!("unknown ASM_CONSTS address {code}"),
    }
}
