use crate::engine::Runtime;
use anyhow::Result;
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
pub fn start(r: &Arc<Runtime>, ring: u64) -> Result<()> {
    let mut handles = r.handles.lock().unwrap();
    anyhow::ensure!(!r.stop.load(Ordering::Acquire), "runtime stopping");
    if r.gpu_started.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let rt = r.clone();
    let h = std::thread::Builder::new()
        .name("pg-gpu-stub".into())
        .spawn(move || {
            let run = (|| -> Result<()> {
                let m = &rt.memory;
                let initial = m.load(ring)?;
                m.store(ring + 8, 2)?;
                m.notify(ring + 8)?;
                crate::emit(&format!(
                    "[gpu] failed-device stub ready: ring={ring:#x} head={initial}"
                ));
                let mut first = true;
                while !rt.stop.load(Ordering::Acquire) {
                    let head = m.load(ring)?;
                    let tail = m.load(ring + 4)?;
                    if head != tail {
                        if first {
                            let ms = rt.started.elapsed().as_millis() as u64;
                            rt.status.lock().unwrap().first_gpu_ms = Some(ms);
                            crate::emit(&format!(
                                "[gpu] FIRST COMMAND: head {tail} -> {head}, {ms} ms from start"
                            ));
                            first = false;
                        }
                        m.store(ring + 4, head)?;
                        m.notify(ring + 4)?;
                    }
                    m.0.atomic_wait32(ring, head, Some(Duration::from_millis(10)))?;
                }
                Ok(())
            })();
            if let Err(e) = run {
                rt.crash(&e);
            }
        })?;
    handles.push(h);
    Ok(())
}
