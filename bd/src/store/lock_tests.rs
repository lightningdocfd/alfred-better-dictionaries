//! Contention on the locks, and the hook that lets a test act at the moment its own thread meets a
//! held one, instead of sleeping and hoping the thread got that far. Built for tests only.
use super::*;
use std::cell::RefCell;

type Hook = Box<dyn FnMut()>;

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

/// Removes this thread's hook when dropped.
pub struct Watch;

impl Drop for Watch {
    fn drop(&mut self) {
        HOOK.take();
    }
}

/// Run `hook` each time this thread finds a lock held, until the returned guard drops.
pub fn watch(hook: impl FnMut() + 'static) -> Watch {
    HOOK.set(Some(Box::new(hook)));
    Watch
}

/// This thread found a lock held.
pub fn met() {
    HOOK.with_borrow_mut(|hook| {
        if let Some(hook) = hook {
            hook();
        }
    });
}

/// Before a wait for the lock at `path`: report it if the wait will block. Probes through its
/// own file, so the caller's lock call stays as it is in release builds.
pub fn probe(path: &Path, try_lock: fn(&File) -> Result<(), TryLockError>) {
    if HOOK.with_borrow(Option::is_none) {
        return;
    }
    let file = File::options().write(true).open(path);
    if file.is_ok_and(|f| matches!(try_lock(&f), Err(TryLockError::WouldBlock))) {
        met();
    }
}

#[test]
fn a_starting_job_outlasts_a_lookups_probe() {
    let data =
        DataDir::create(std::env::temp_dir().join(format!("bd-probe-{}", uuid::Uuid::new_v4())))
            .unwrap();
    // what `is_running` holds for an instant, here until the job has met it five times
    let probe = try_lock_exclusive(&Job::Setup.lock_path(&data)).unwrap();
    let mut probe = Some(probe.unwrap());
    let meetings = std::rc::Rc::new(std::cell::Cell::new(0));
    let met = std::rc::Rc::clone(&meetings);
    let _watch = watch(move || {
        met.set(met.get() + 1);
        if met.get() == 5 {
            probe.take();
        }
    });
    assert!(Job::Setup.acquire(&data).unwrap().is_some());
    assert_eq!(meetings.get(), 5);
    std::fs::remove_dir_all(data.path()).unwrap();
}
