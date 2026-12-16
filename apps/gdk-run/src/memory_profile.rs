//! Opt-in Rust heap profile. The allocator path must not allocate, log, or
//! unwind. Sample by address so another thread can remove a sample cheaply.
//! The fixed table never grows with session length.
use std::alloc::{GlobalAlloc, Layout};
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows_sys::Win32::System::{
    Diagnostics::Debug::RtlCaptureStackBackTrace,
    LibraryLoader::GetModuleHandleW,
    ProcessStatus::{K32GetModuleInformation, MODULEINFO},
    Threading::GetCurrentProcess,
};

use super::ALLOC;

type Stack = [u32; 10];
const BUCKETS: usize = 4096;
const WAYS: usize = 8;

#[derive(Clone, Copy, Default)]
struct Sample {
    address: usize,
    size: usize,
    stack: Stack,
}

#[derive(Default)]
struct Totals {
    bytes: usize,
    samples: usize,
}

pub(super) struct Profile {
    live: [AtomicUsize; 4],
    image: OnceLock<(usize, usize)>,
    buckets: [Mutex<[Sample; WAYS]>; BUCKETS],
    dropped: AtomicUsize,
}

fn class(size: usize) -> usize {
    match size {
        0..=8192 => 0,
        8193..=65536 => 1,
        65537..=524288 => 2,
        _ => 3,
    }
}

// Aim for a sample per MiB, including every block >= 1 MiB. Use the high
// bits of a mixed address so that page-aligned blocks are sampled too.
fn weight(size: usize) -> usize {
    (1 << 20) / size.clamp(256, 1 << 20).next_power_of_two()
}

fn bucket(address: usize, size: usize) -> Option<usize> {
    let mut h = address as u64;
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d049bb133111eb);
    h ^= h >> 31;
    ((h >> 32) as usize & (weight(size) - 1) == 0).then_some(h as usize % BUCKETS)
}

#[inline(never)]
fn stack((base, len): (usize, usize)) -> Stack {
    let mut pcs = [std::ptr::null_mut(); 14];
    // SAFETY: the output array has room for every requested return address.
    unsafe {
        RtlCaptureStackBackTrace(1, pcs.len() as u32, pcs.as_mut_ptr(), std::ptr::null_mut())
    };
    let mut result = Stack::default();
    // Only symbolize our own code. Back up one byte into the call instruction.
    for (slot, offset) in result.iter_mut().zip(
        pcs.iter()
            .map(|p| (*p as usize).wrapping_sub(base).wrapping_sub(1))
            .filter(|&rva| rva < len),
    ) {
        *slot = offset as u32;
    }
    result
}

// The version of mimalloc linked by MiMalloc exports its own statistics.
// Under Wine, mi_process_info's commit field describes the entire process.
unsafe extern "C" {
    fn mi_stats_get_json(size: usize, buf: *mut u8) -> *mut u8;
}

fn committed() -> Option<i64> {
    let mut buffer = [0u8; 32768];
    // SAFETY: a caller-owned buffer with its exact size, no ownership transfer.
    if unsafe { mi_stats_get_json(buffer.len(), buffer.as_mut_ptr()) }.is_null() {
        return None;
    }
    let json = std::str::from_utf8(&buffer).ok()?;
    let row = json.split_once("\"committed\"")?.1.split_once('}')?.0;
    row.split_once("\"current\"")?
        .1
        .trim()
        .strip_prefix(':')?
        .trim()
        .parse()
        .ok()
}

impl Profile {
    pub(super) const fn new() -> Self {
        Self {
            live: [const { AtomicUsize::new(0) }; 4],
            image: OnceLock::new(),
            buckets: [const {
                Mutex::new(
                    [Sample {
                        address: 0,
                        size: 0,
                        stack: [0; 10],
                    }; WAYS],
                )
            }; BUCKETS],
            dropped: AtomicUsize::new(0),
        }
    }

    fn enable(&self) -> std::io::Result<()> {
        let mut info = MODULEINFO::default();
        // SAFETY: query the current executable into a full MODULEINFO.
        let ok = unsafe {
            K32GetModuleInformation(
                GetCurrentProcess(),
                GetModuleHandleW(std::ptr::null()),
                &mut info,
                size_of::<MODULEINFO>() as u32,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        self.image
            .get_or_init(|| (info.lpBaseOfDll as usize, info.SizeOfImage as usize));
        Ok(())
    }

    pub(super) fn start(&'static self) -> std::io::Result<()> {
        self.enable()?;
        std::thread::Builder::new()
            .name("heap-profile".into())
            .spawn(move || {
                loop {
                    self.report();
                    std::thread::sleep(Duration::from_secs(5));
                }
            })?;
        Ok(())
    }

    fn insert(&self, index: usize, sample: Sample) {
        let mut slots = self.buckets[index]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = slots.iter_mut().find(|s| s.address == 0) {
            *slot = sample;
        } else {
            self.dropped.fetch_add(1, Relaxed);
        }
    }

    fn add(&self, p: *mut u8, size: usize) {
        if p.is_null() {
            return;
        }
        self.live[class(size)].fetch_add(size, Relaxed);
        let address = p as usize;
        if let Some(image) = self.image.get()
            && let Some(index) = bucket(address, size)
        {
            self.insert(
                index,
                Sample {
                    address,
                    size,
                    stack: stack(*image),
                },
            );
        }
    }

    fn take(&self, p: *mut u8, size: usize) -> Option<(usize, Sample)> {
        let address = p as usize;
        let index = bucket(address, size)?;
        let mut slots = self.buckets[index]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let slot = slots.iter_mut().find(|s| s.address == address)?;
        Some((index, std::mem::take(slot)))
    }

    fn snapshot(&self) -> HashMap<Stack, Totals> {
        let mut sites = HashMap::<Stack, Totals>::new();
        for bucket in &self.buckets {
            // Release the bucket before any HashMap allocation.
            let samples = *bucket.lock().unwrap_or_else(|e| e.into_inner());
            for sample in samples.into_iter().filter(|s| s.address != 0) {
                let site = sites.entry(sample.stack).or_default();
                site.bytes += sample.size * weight(sample.size);
                site.samples += 1;
            }
        }
        sites
    }

    fn report(&self) {
        let [small, medium, large, huge] = self.live.each_ref().map(|v| v.load(Relaxed));
        let live = small + medium + large + huge;
        let committed = committed().unwrap_or(-1);
        let dropped = self.dropped.load(Relaxed);
        tracing::info!(
            live,
            small,
            medium,
            large,
            huge,
            committed,
            dropped,
            "rust heap"
        );
        let mut sites: Vec<_> = self.snapshot().into_iter().collect();
        sites.sort_unstable_by_key(|(_, t)| std::cmp::Reverse(t.bytes));
        for (stack, totals) in sites.into_iter().take(20) {
            let mut frames = String::new();
            for offset in stack.into_iter().filter(|&offset| offset != 0) {
                let _ = write!(frames, " gdk-run.exe+{offset:#x}");
            }
            tracing::info!(
                estimated = totals.bytes,
                samples = totals.samples,
                "rust site{frames}"
            );
        }
    }
}

// SAFETY: ALLOC handles every operation with the original arguments. Tracking
// uses only numeric identities and never accesses the contents of a block.
unsafe impl GlobalAlloc for Profile {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded from the caller.
        let p = unsafe { ALLOC.alloc(layout) };
        self.add(p, layout.size());
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded from the caller.
        let p = unsafe { ALLOC.alloc_zeroed(layout) };
        self.add(p, layout.size());
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        self.take(p, layout.size());
        self.live[class(layout.size())].fetch_sub(layout.size(), Relaxed);
        // SAFETY: forwarded from the caller.
        unsafe { ALLOC.dealloc(p, layout) }
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // Remove before forwarding: another thread can reuse the old address
        // as soon as mimalloc moves the allocation.
        let old = self.take(p, layout.size());
        // SAFETY: forwarded from the caller.
        let q = unsafe { ALLOC.realloc(p, layout, size) };
        if q.is_null() {
            if let Some((index, sample)) = old {
                self.insert(index, sample);
            }
        } else {
            self.live[class(layout.size())].fetch_sub(layout.size(), Relaxed);
            self.add(q, size);
        }
        q
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Run alone: mimalloc commitment is process-wide and options are read
    // at startup. Use the launcher defaults, or -1 for the unbounded baseline.
    #[test]
    #[ignore = "run alone with MIMALLOC_PURGE_DELAY=0 MIMALLOC_PAGE_MAX_RECLAIM=2"]
    fn mixed_thread_frees() {
        let before = committed().unwrap();
        // Nine of these blocks fit a medium page. Let the producer free
        // one and transfer the rest to a consumer while the producer waits.
        let mut batch: Vec<_> = (0..1024).map(|_| vec![7u8; 56 * 1024]).collect();
        for block in batch.iter_mut().step_by(9) {
            drop(std::mem::take(block));
        }
        std::thread::spawn(move || drop(batch)).join().unwrap();
        let retained = committed().unwrap() - before;
        eprintln!("committed byte delta after mixed frees: {retained}");
        assert!(retained < 8 << 20, "producer retained {retained} bytes");
    }

    #[test]
    fn a_full_bucket_preserves_existing_records() {
        static TEST: Profile = Profile::new();
        for address in 1..=WAYS + 1 {
            TEST.insert(
                0,
                Sample {
                    address,
                    size: 1 << 20,
                    ..Sample::default()
                },
            );
        }
        let sites = TEST.snapshot();
        assert_eq!(sites[&Stack::default()].samples, WAYS);
        assert_eq!(TEST.dropped.load(Relaxed), 1);
    }

    #[test]
    fn tracks_live_blocks_across_resize_and_remote_free() {
        static TEST: Profile = Profile::new();
        TEST.enable().unwrap();
        let layout = Layout::from_size_align(1 << 20, 16).unwrap();
        let larger = Layout::from_size_align(2 << 20, 16).unwrap();
        // SAFETY: both operations use the original layout and a valid new size.
        let address = unsafe {
            let p = TEST.alloc_zeroed(layout);
            assert!(!p.is_null());
            assert_eq!(*p, 0);
            assert_eq!(
                TEST.snapshot().values().next().unwrap().bytes,
                layout.size()
            );
            let q = TEST.realloc(p, layout, larger.size());
            assert!(!q.is_null());
            q as usize
        };
        assert!(committed().unwrap() >= larger.size() as i64);
        assert_eq!(TEST.live[3].load(Relaxed), larger.size());
        let sites = TEST.snapshot();
        assert_eq!(sites.len(), 1);
        let (&frames, totals) = sites.iter().next().unwrap();
        assert_ne!(frames, Stack::default());
        assert_eq!((totals.bytes, totals.samples), (larger.size(), 1));
        TEST.report();
        std::thread::spawn(move || {
            // SAFETY: sole ownership transferred to this thread with the new layout.
            unsafe { TEST.dealloc(address as *mut u8, larger) };
        })
        .join()
        .unwrap();
        assert_eq!(TEST.live[3].load(Relaxed), 0);
        assert!(TEST.snapshot().is_empty());
    }
}
