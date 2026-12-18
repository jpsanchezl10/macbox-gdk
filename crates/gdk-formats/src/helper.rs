//! Threads kept for work that runs beside the caller, in place of starting
//! one each time: a title streams many textures a second, and each new
//! thread costs its start, its stack and an allocator heap of its own.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, MutexGuard};

type Job = Box<dyn FnOnce() + Send>;

/// Idle helper threads, by the channel each takes its next job from. There
/// are never more helpers than callers were once inside [`Helpers::beside`]
/// at the same time, so they stay for reuse.
pub(crate) struct Helpers {
    name: &'static str,
    idle: Mutex<Vec<Sender<Job>>>,
}

/// The result of a job on its way. Dropping it waits until the job is over,
/// so nothing the job borrows ends before it, also when the caller unwinds.
struct Pending<T>(Receiver<std::thread::Result<T>>);

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        // Ends once the job has dropped its sender, the last thing it does.
        while self.0.recv().is_ok() {}
    }
}

impl Helpers {
    pub(crate) const fn new(name: &'static str) -> Helpers {
        Helpers {
            name,
            idle: Mutex::new(Vec::new()),
        }
    }

    fn idle(&self) -> MutexGuard<'_, Vec<Sender<Job>>> {
        self.idle.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn start(&self) -> Option<Sender<Job>> {
        let (jobs, next) = channel::<Job>();
        std::thread::Builder::new()
            .name(self.name.into())
            .spawn(move || next.into_iter().for_each(|job| job()))
            .ok()
            .map(|_| jobs)
    }

    /// Runs `job` on a helper thread and `body` on this one, and returns
    /// both results once both are over; the job's is an error if it
    /// panicked. `None`, with neither run, if no thread can be had.
    ///
    /// If `body` panics, this waits for `job` before it unwinds, so a `job`
    /// that waits for `body` must notice that it is gone: by a channel whose
    /// other end `body` owns, say.
    pub(crate) fn beside<'a, T: Send + 'a, R>(
        &self,
        job: impl FnOnce() -> T + Send + 'a,
        body: impl FnOnce() -> R,
    ) -> Option<(std::thread::Result<T>, R)> {
        let reused = self.idle().pop();
        let helper = reused.or_else(|| self.start())?;
        let (done, result) = channel();
        let job: Box<dyn FnOnce() + Send + 'a> = Box::new(move || {
            // Takes the job, so what it borrows is let go before `done`.
            let _ = done.send(catch_unwind(AssertUnwindSafe(job)));
        });
        // SAFETY: only the lifetime changes. `pending` is made before the
        // job can start and is dropped before this function returns or
        // unwinds, which waits until the job is over or was dropped unrun.
        let job = unsafe { std::mem::transmute::<Box<dyn FnOnce() + Send + 'a>, Job>(job) };
        let pending = Pending(result);
        helper.send(job).ok()?;
        let ran = body();
        let result = pending.0.recv().ok()?;
        drop(pending);
        self.idle().push(helper);
        Some((result, ran))
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use super::Helpers;

    #[test]
    fn one_caller_reuses_one_thread() {
        let helpers = Helpers::new("helper test");
        let id = || std::thread::current().id();
        let (first, here) = helpers.beside(id, id).unwrap();
        let first = first.unwrap();
        assert_ne!(first, here);
        for _ in 0..100 {
            assert_eq!(helpers.beside(id, || ()).unwrap().0.unwrap(), first);
        }
        assert_eq!(helpers.idle().len(), 1);
    }

    /// A panicking job is an error for its caller; the thread stays usable.
    #[test]
    fn a_job_that_panics_is_reported() {
        let helpers = Helpers::new("helper test");
        let (result, ran) = helpers.beside(|| panic!("expected"), || 7).unwrap();
        let result: std::thread::Result<()> = result;
        assert!(result.is_err());
        assert_eq!(ran, 7);
        assert_eq!(helpers.beside(|| 3, || ()).unwrap().0.unwrap(), 3);
        assert_eq!(helpers.idle().len(), 1);
    }

    /// The job borrows from the caller's frame, so a caller that unwinds
    /// must not leave before it is over.
    #[test]
    fn an_unwinding_caller_waits_for_the_job() {
        let helpers = Helpers::new("helper test");
        let over = AtomicBool::new(false);
        let (held, gone) = channel::<()>();
        let caught = catch_unwind(AssertUnwindSafe(|| {
            helpers.beside(
                || {
                    assert!(gone.into_iter().next().is_none());
                    std::thread::sleep(Duration::from_millis(50));
                    over.store(true, Ordering::SeqCst);
                },
                move || {
                    let _held = held;
                    panic!("expected");
                },
            )
        }));
        assert!(caught.is_err());
        assert!(over.load(Ordering::SeqCst));
    }
}
