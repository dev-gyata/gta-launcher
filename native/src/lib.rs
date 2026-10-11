//! Native host for the launcher's unmodified Emscripten game.
pub mod host;
pub mod io;
pub mod memory;
pub use ffi::emit;
pub mod audio;
pub mod engine;
pub mod ffi;
pub mod gpu;
pub mod input;
pub mod pad;
pub mod threads;
pub mod userdata;
pub fn footprint_mb() -> u64 {
    #[cfg(target_vendor = "apple")]
    {
        // proc_pid_rusage RUSAGE_INFO_V4; ri_phys_footprint follows six u64 counters after UUID.
        unsafe extern "C" {
            fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut *mut std::ffi::c_void) -> i32;
        }
        let mut words = [0u64; 128];
        let result = unsafe { proc_pid_rusage(libc::getpid(), 4, words.as_mut_ptr().cast()) };
        if result == 0 {
            return words[9] / 1048576;
        }
        return 0;
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("VmRSS:"))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .and_then(|n| n.parse::<u64>().ok())
            })
            .unwrap_or(0)
            / 1024
    }
}
