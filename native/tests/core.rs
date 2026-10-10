use pg_runtime::host::emscripten::{asm_const, growth_candidates};
use pg_runtime::host::syscalls::errno;
#[test]
fn heap_growth_retries_and_caps() {
    let old = 3 * 1024 * 1024 * 1024;
    let requested = old + 65536;
    let candidates = growth_candidates(old, requested, 16 * 1024 * 1024 * 1024);
    assert_eq!(candidates.len(), 3);
    assert!(candidates.iter().all(|&n| n >= requested && n % 65536 == 0));
    assert!(candidates[0] <= requested + 100663296 + 65535);
    assert!(growth_candidates(old, old, old * 2).is_empty());
    assert!(growth_candidates(old, old * 3, old * 2).is_empty());
}
#[test]
fn errno_values_are_emscripten_not_host() {
    assert_eq!(errno(libc::ENOENT), 44);
    assert_eq!(errno(libc::ENOSYS), 52);
    assert_eq!(errno(libc::EBADF), 8);
    assert_eq!(errno(libc::EINVAL), 28);
}
#[test]
fn asm_consts_locale_url_reload_and_unknown() {
    let mut bytes = vec![0; 32];
    assert_eq!(asm_const(7980558, &[4, 4], &mut bytes).unwrap(), 0);
    assert_eq!(&bytes[4..8], b"en-\0");
    assert_eq!(asm_const(7980673, &[0], &mut bytes).unwrap(), 0);
    assert_eq!(asm_const(7980768, &[], &mut bytes).unwrap(), 0);
    assert!(asm_const(1, &[], &mut bytes).is_err());
}
