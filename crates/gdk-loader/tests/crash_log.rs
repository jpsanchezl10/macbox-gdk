#![cfg(windows)]

use std::path::PathBuf;
use std::process::Command;

use windows_sys::Win32::Foundation::EXCEPTION_BREAKPOINT;
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
    EXCEPTION_POINTERS, RaiseException,
};

const TEST_LOG: &str = "MACBOX_TEST_CRASH_LOG";

#[test]
fn first_chance_breakpoint_logging() {
    if let Some(log) = std::env::var_os(TEST_LOG) {
        gdk_loader::log_crashes_to(PathBuf::from(log));
        gdk_loader::note_title_output("synthetic title output");
        gdk_loader::report_crashes();

        unsafe extern "system" fn handle_breakpoint(info: *mut EXCEPTION_POINTERS) -> i32 {
            // SAFETY: the system passes valid exception pointers.
            if unsafe { (*(*info).ExceptionRecord).ExceptionCode } == EXCEPTION_BREAKPOINT {
                EXCEPTION_CONTINUE_EXECUTION
            } else {
                EXCEPTION_CONTINUE_SEARCH
            }
        }

        // SAFETY: register after MacBox's vectored handler. This synthetic
        // breakpoint is continuable and the handler needs no extra data.
        unsafe {
            assert!(!AddVectoredExceptionHandler(0, Some(handle_breakpoint)).is_null());
            RaiseException(EXCEPTION_BREAKPOINT as u32, 0, 0, std::ptr::null());
        }
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    for opt_in in [false, true] {
        let log = dir.path().join(format!("breakpoint-{opt_in}.log"));
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "first_chance_breakpoint_logging", "--nocapture"])
            .env(TEST_LOG, &log)
            .env_remove("MACBOX_CRASH_BREAKPOINTS");
        if opt_in {
            child.env("MACBOX_CRASH_BREAKPOINTS", "1");
        }
        let output = child.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{}\n{stderr}", output.status);
        assert!(stderr.contains("first-chance exception 0x80000003"));

        if cfg!(feature = "diagnostics") && opt_in {
            let report = std::fs::read_to_string(&log).unwrap();
            assert!(report.contains("first-chance exception 0x80000003 at "));
            assert!(report.contains("  #0 "));
            assert!(report.contains("  title said: synthetic title output"));
            assert!(!report.contains("unhandled exception"));
        } else {
            assert!(!log.exists());
        }
    }
}

use windows_sys::Win32::System::Threading::{ConvertThreadToFiber, CreateFiber, SwitchToFiber};

const TEST_UNHANDLED: &str = "MACBOX_TEST_UNHANDLED";

/// An access violation nothing handles, on a fiber of a side thread, ends
/// the process with its code, as on Windows, instead of leaving the rest of
/// the process running.
#[test]
fn an_unhandled_fault_ends_the_process() {
    if let Some(log) = std::env::var_os(TEST_UNHANDLED) {
        gdk_loader::log_crashes_to(PathBuf::from(log));
        gdk_loader::report_crashes();
        // As a script host does: the fault is on a fiber of a side thread.
        std::thread::spawn(|| {
            unsafe extern "system" fn fault(_: *mut std::ffi::c_void) {
                // SAFETY: none: the fault is the point of this child process.
                unsafe { std::ptr::read_volatile(0x900 as *const u64) };
            }
            // SAFETY: the thread becomes a fiber and switches to a new one.
            unsafe {
                ConvertThreadToFiber(std::ptr::null_mut());
                SwitchToFiber(CreateFiber(0, Some(fault), std::ptr::null_mut()));
            }
        });
        // Main would go on for good if only the faulting thread ended.
        std::thread::sleep(std::time::Duration::from_secs(30));
        println!("STILL RUNNING");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("unhandled.log");
    let started = std::time::Instant::now();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "an_unhandled_fault_ends_the_process",
            "--nocapture",
        ])
        .env(TEST_UNHANDLED, &log)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains("STILL RUNNING"), "{stdout}\n{stderr}");
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert_eq!(
        output.status.code().map(|c| c as u32),
        Some(0xC000_0005),
        "{stderr}"
    );
    let report = std::fs::read_to_string(&log).unwrap();
    assert!(
        report.contains("unhandled exception 0xc0000005"),
        "{report}"
    );
}
