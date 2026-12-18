//! The current fiber, as code built for Windows reads it.
//!
//! `GetCurrentFiber()` is an inline read of `gs:[0x20]`, the `FiberData`
//! field of the thread's TIB, which Windows keeps at `gs:0`. Wine on macOS
//! cannot point `gs` at the TEB: there `gs:0x30`, the TIB's self pointer, is
//! kept right, and `gs:[0x20]` is a word of the host's that reads the same
//! (`0x8ff`) on every thread. Code that switches back to the fiber it read
//! then jumps nowhere. Each such read in a DLL the OS loaded is turned into a
//! call to a thunk that reads the field through the self pointer.

use anyhow::{Result, bail};
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::tls::{THUNK_SIZE, near_image, patch_gs_loads};

/// `NT_TIB::FiberData`.
const FIBER_DATA: u8 = 0x20;
/// `NT_TIB::Self`.
const TIB_SELF: u8 = 0x30;
const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;

/// Redirects every `mov r64, gs:[0x20]` in the executable sections of the
/// module the OS loaded at `base`. Returns how many reads were patched.
///
/// # Safety
/// `base` is a loaded module, and no thread runs its code while this does.
pub unsafe fn redirect_fiber_reads(base: usize) -> Result<usize> {
    // SAFETY: a loaded module's headers stay mapped.
    let sections = unsafe { executable_sections(base) }?;
    let size = sections
        .iter()
        .map(|&(rva, len)| rva + len)
        .max()
        .unwrap_or(0);
    let mut thunks = None;
    let mut patched = 0;
    for (rva, len) in sections {
        let start = base + rva;
        // SAFETY: the section is mapped; only read here.
        let code = unsafe { std::slice::from_raw_parts(start as *const u8, len) };
        if !has_fiber_read(code) {
            continue;
        }
        let thunks = match thunks {
            Some(at) => at,
            None => *thunks.insert(make_thunks(near_image(base, size, 4096)?)?),
        };
        let mut old = 0;
        // SAFETY: the section is part of the module.
        if unsafe { VirtualProtect(start as _, len, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
            bail!(
                "VirtualProtect(code) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        // SAFETY: writable now, and none of it runs meanwhile (see above).
        let code = unsafe { std::slice::from_raw_parts_mut(start as *mut u8, len) };
        patched += patch_gs_loads(code, start, FIBER_DATA, thunks);
        // SAFETY: restoring the protection we changed; flushing that code.
        unsafe {
            VirtualProtect(start as _, len, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), start as _, len);
        }
    }
    Ok(patched)
}

/// Whether `code` holds a `mov r64, gs:[0x20]`, by the bytes
/// [`patch_gs_loads`] matches.
fn has_fiber_read(code: &[u8]) -> bool {
    code.windows(9).any(|c| {
        c[0] == 0x65
            && (c[1] == 0x48 || c[1] == 0x4C)
            && c[2] == 0x8B
            && c[3] & 0xC7 == 0x04
            && c[4..] == [0x25, FIBER_DATA, 0, 0, 0]
    })
}

/// (RVA, size) of each executable section of the module at `base`.
///
/// # Safety
/// `base` is a loaded PE image.
unsafe fn executable_sections(base: usize) -> Result<Vec<(usize, usize)>> {
    // SAFETY: the DOS and NT headers and the section table are mapped.
    unsafe {
        let read16 = |at: usize| ((base + at) as *const u16).read_unaligned();
        let read32 = |at: usize| ((base + at) as *const u32).read_unaligned();
        if read16(0) != 0x5A4D {
            bail!("no MZ header at {base:#x}");
        }
        let nt = read32(0x3C) as usize;
        if read32(nt) != 0x4550 {
            bail!("no PE header at {base:#x}");
        }
        let count = usize::from(read16(nt + 6));
        let table = nt + 24 + usize::from(read16(nt + 20));
        Ok((0..count)
            .map(|i| table + i * 40)
            .filter(|&s| read32(s + 36) & IMAGE_SCN_MEM_EXECUTE != 0)
            .map(|s| (read32(s + 12) as usize, read32(s + 8) as usize))
            .collect())
    }
}

/// Fills `block` with one thunk per register: `mov r, gs:[0x30];
/// mov r, [r + 0x20]; ret`, which leaves the flags alone like the load it
/// replaces.
fn make_thunks(block: *mut u8) -> Result<usize> {
    for reg in 0..16u8 {
        let (r, low) = (reg >> 3, reg & 7);
        let mut code = vec![
            0x65,
            0x48 | r << 2,
            0x8B,
            low << 3 | 4,
            0x25,
            TIB_SELF,
            0,
            0,
            0,
        ];
        code.extend([0x48 | r << 2 | r, 0x8B, 0x40 | low << 3 | low]);
        if low == 4 {
            code.push(0x24); // SIB: [r12 + disp8]
        }
        code.extend([FIBER_DATA, 0xC3]);
        // SAFETY: `block` holds 16 thunks and is still writable.
        unsafe {
            std::ptr::copy_nonoverlapping(
                code.as_ptr(),
                block.add(usize::from(reg) * THUNK_SIZE),
                code.len(),
            )
        };
    }
    let mut old = 0;
    // SAFETY: `block` is our allocation of one page.
    if unsafe { VirtualProtect(block as _, 4096, PAGE_EXECUTE_READ, &mut old) } == 0 {
        bail!(
            "VirtualProtect(fiber thunks) failed: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(block as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::PAGE_READWRITE;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ConvertThreadToFiber(parameter: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        fn ConvertFiberToThread() -> i32;
    }

    /// Patched reads yield the fiber `ConvertThreadToFiber` returned, in
    /// every register shape, where the raw read does not on Wine for macOS.
    #[test]
    fn patched_reads_yield_the_current_fiber() {
        std::thread::spawn(|| {
            let page = near_image(make_thunks as *const () as usize, 0, 4096).unwrap();
            let thunks = make_thunks(near_image(page as usize, 4096, 4096).unwrap()).unwrap();
            // SAFETY: this thread is not a fiber yet; it is made one, and
            // back, around the checks.
            let fiber = unsafe { ConvertThreadToFiber(std::ptr::null_mut()) } as usize;
            assert_ne!(fiber, 0);
            // (before the load, REX, ModRM, after the load): each returns
            // the loaded register in rax; r12 is saved, being callee-saved.
            let cases: [(&[u8], u8, u8, &[u8]); 4] = [
                (&[], 0x48, 0x04, &[0xC3]),                   // rax
                (&[], 0x48, 0x0C, &[0x48, 0x89, 0xC8, 0xC3]), // rcx
                (&[], 0x4C, 0x04, &[0x4C, 0x89, 0xC0, 0xC3]), // r8
                (
                    &[0x41, 0x54],
                    0x4C,
                    0x24,
                    &[0x4C, 0x89, 0xE0, 0x41, 0x5C, 0xC3],
                ), // r12
            ];
            for (before, rex, modrm, after) in cases {
                let mut code = before.to_vec();
                code.extend([0x65, rex, 0x8B, modrm, 0x25, FIBER_DATA, 0, 0, 0]);
                code.extend(after);
                // SAFETY: the page is ours and writable.
                let bytes = unsafe { std::slice::from_raw_parts_mut(page, code.len()) };
                bytes.copy_from_slice(&code);
                assert!(has_fiber_read(bytes));
                assert_eq!(patch_gs_loads(bytes, page as usize, FIBER_DATA, thunks), 1);
                let mut old = 0;
                // SAFETY: our page, made executable to run the patched code.
                unsafe { VirtualProtect(page as _, 4096, PAGE_EXECUTE_READ, &mut old) };
                // SAFETY: the page holds the patched load and a return.
                let f: extern "system" fn() -> usize = unsafe { std::mem::transmute(page) };
                assert_eq!(f(), fiber, "REX {rex:#x} ModRM {modrm:#x}");
                // SAFETY: our page again.
                unsafe { VirtualProtect(page as _, 4096, PAGE_READWRITE, &mut old) };
            }
            // SAFETY: undoes the conversion above.
            unsafe { ConvertFiberToThread() };
        })
        .join()
        .unwrap();
    }

    /// Other `gs:` loads, such as the TLS array's, are left alone.
    #[test]
    fn other_gs_loads_are_not_fiber_reads() {
        let tls = [0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 0];
        let teb = [0x65, 0x48, 0x8B, 0x04, 0x25, 0x30, 0, 0, 0];
        assert!(!has_fiber_read(&tls));
        assert!(!has_fiber_read(&teb));
    }
}
