use pg_runtime::ffi::{pg_free_log_line, pg_pending_log_lines, pg_set_log_callback};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    sync::Mutex,
};
unsafe extern "C" fn receive(line: *const c_char, user: *mut c_void) {
    let lines = unsafe { &*user.cast::<Mutex<Vec<usize>>>() };
    lines.lock().unwrap().push(line as usize);
}
#[test]
fn queued_log_messages_survive_the_native_callback_return() {
    let lines = Mutex::new(Vec::<usize>::new());
    assert_eq!(
        pg_set_log_callback(
            Some(receive),
            (&lines as *const Mutex<Vec<usize>>).cast_mut().cast()
        ),
        0
    );
    pg_runtime::emit("deferred message");
    pg_set_log_callback(None, std::ptr::null_mut());
    // Churn allocations before consuming the line, as a Dart event queue can do.
    let _allocations = (0..1000)
        .map(|_| CString::new("other allocation").unwrap())
        .collect::<Vec<_>>();
    assert_eq!(pg_pending_log_lines(), 1);
    let ptr = lines.lock().unwrap()[0] as *const c_char;
    assert_eq!(
        unsafe { CStr::from_ptr(ptr) }.to_str().unwrap(),
        "deferred message"
    );
    unsafe { pg_free_log_line(ptr) };
    assert_eq!(pg_pending_log_lines(), 0);
}
