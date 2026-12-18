//! mimalloc's process-start and thread-exit notices on Windows GNU targets.
//!
//! mimalloc registers its TLS callbacks with `#pragma const_seg`, which
//! clang and GCC ignore for these targets ("unknown pragma ignored"), so
//! nothing calls it when the process starts or a thread ends. Then:
//!
//! - a thread that ends keeps its heap, and the pages that heap holds are
//!   never given back or taken over: memory grows with every thread started;
//! - mimalloc believes it is still preloading, so it makes no arenas and
//!   ignores its purge options.
//!
//! The callbacks here are the ones it meant to register. MSVC targets
//! understand the pragma and need none of this.
//!
//! There is no notice at process exit: it would only tidy the heap of a
//! process that is ending, whose other threads were ended wherever they
//! stood, perhaps holding one of mimalloc's locks.

use std::ffi::c_void;

const DLL_PROCESS_ATTACH: u32 = 1;
const DLL_THREAD_DETACH: u32 = 3;

type TlsCallback = unsafe extern "system" fn(*mut c_void, u32, *mut c_void);

unsafe extern "C" {
    // Internal to mimalloc, but what its own callback calls.
    fn _mi_auto_process_init();
    fn mi_thread_done();
}

/// Windows calls the pointers between `.CRT$XLA` and `.CRT$XLZ` in name
/// order. The start notice comes before any callback that may allocate.
#[used]
#[unsafe(link_section = ".CRT$XLAA")]
static ON_START: TlsCallback = on_start;

/// After the callbacks that run title code and thread-local destructors,
/// which still use the heap.
#[used]
#[unsafe(link_section = ".CRT$XLY")]
static ON_THREAD_END: TlsCallback = on_thread_end;

unsafe extern "system" fn on_start(_: *mut c_void, reason: u32, _: *mut c_void) {
    if reason == DLL_PROCESS_ATTACH {
        // SAFETY: called once, on the main thread, before any allocation.
        unsafe { _mi_auto_process_init() };
    }
}

unsafe extern "system" fn on_thread_end(_: *mut c_void, reason: u32, _: *mut c_void) {
    if reason == DLL_THREAD_DETACH {
        // SAFETY: the calling thread is ending. Does nothing if it never
        // allocated; blocks it leaves behind stay valid for other threads.
        unsafe { mi_thread_done() };
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{CStr, c_char};

    unsafe extern "C" {
        fn mi_stats_get_json(size: usize, buf: *mut c_char) -> *mut c_char;
    }

    /// Threads mimalloc holds a heap for, from its own statistics.
    fn heap_threads() -> i64 {
        let mut buf = vec![0u8; 256 << 10];
        // SAFETY: the buffer is writable for the given size.
        let json = unsafe { mi_stats_get_json(buf.len(), buf.as_mut_ptr().cast()) };
        assert!(!json.is_null());
        // SAFETY: a NUL-terminated string in `buf`.
        let json = unsafe { CStr::from_ptr(json) }.to_str().unwrap();
        let threads = &json[json.find("\"threads\"").unwrap()..];
        let current = &threads[threads.find("\"current\"").unwrap() + 9..];
        let number: String = current
            .trim_start_matches([':', ' '])
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        number.parse().unwrap()
    }

    /// Threads that end give their heaps back. Other tests run meanwhile, so
    /// the count may move a little, but not by the threads started here.
    #[test]
    fn ended_threads_leave_no_heap() {
        let before = heap_threads();
        for _ in 0..200 {
            std::thread::spawn(|| std::hint::black_box(vec![1u8; 4096]))
                .join()
                .unwrap();
        }
        let after = heap_threads();
        assert!(after - before < 50, "{before} heaps before, {after} after");
    }
}
