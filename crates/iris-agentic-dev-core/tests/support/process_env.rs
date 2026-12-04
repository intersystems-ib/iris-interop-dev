//! The process environment, for the tests that change it.
//!
//! Every file under `tests/` is a module of ONE test binary, so all of them share one process
//! environment. A test that changes a variable and leaves it changed has changed it for every
//! test that runs after it, in every file. That is what the first CI run of the single binary
//! showed. One file removed `IRIS_USERNAME` and `IRIS_PASSWORD` at the start of each of its tests
//! and never put them back. That was harmless while the file was a process of its own, and in one
//! process it turned 34 live-IRIS tests in later files into HTTP 401s. Another file "restored"
//! `IRIS_CONTAINER` by removing it, which deletes the value CI had set.
//!
//! So a test changes the environment only through [`set_env`] and [`remove_env`], and only while it
//! holds an [`EnvSnapshot`]. Both functions panic when no snapshot is held on this thread. The
//! snapshot records the whole environment and puts it back exactly when it is dropped, including
//! when the test panics. `every_env_change_is_restored` fails on any direct call to
//! `std::env::set_var` or `remove_var` under `tests/`.
//!
//! The snapshot also holds one process-wide lock, so two tests that change the environment never
//! overlap even when the suite runs with more than one thread. Snapshots nest on one thread (a
//! helper that takes one, called by a test that took one); only the outermost takes the lock.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::sync::{Mutex, MutexGuard};

static ENV_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    /// How many snapshots this thread holds.
    static HELD: Cell<usize> = const { Cell::new(0) };
}

/// The whole environment as it was when this was taken, put back when it is dropped.
pub struct EnvSnapshot {
    saved: HashMap<OsString, OsString>,
    // Declared after `saved` and released only after `drop` has restored the environment.
    _lock: Option<MutexGuard<'static, ()>>,
}

/// Take the lock (unless this thread already holds a snapshot) and record the environment.
pub fn env_snapshot() -> EnvSnapshot {
    let lock = if HELD.with(Cell::get) == 0 {
        // `into_inner`: a test that panicked while holding the lock has already had its
        // environment restored by its snapshot's drop, so the lock guards nothing stale.
        Some(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
    } else {
        None
    };
    HELD.with(|h| h.set(h.get() + 1));
    EnvSnapshot {
        saved: std::env::vars_os().collect(),
        _lock: lock,
    }
}

impl Drop for EnvSnapshot {
    fn drop(&mut self) {
        let now: Vec<OsString> = std::env::vars_os().map(|(k, _)| k).collect();
        for k in now {
            if !self.saved.contains_key(&k) {
                std::env::remove_var(&k);
            }
        }
        for (k, v) in &self.saved {
            if std::env::var_os(k).as_ref() != Some(v) {
                std::env::set_var(k, v);
            }
        }
        HELD.with(|h| h.set(h.get() - 1));
    }
}

fn require_snapshot(what: &str, key: &OsStr) {
    assert!(
        HELD.with(Cell::get) > 0,
        "{what}({key:?}) with no EnvSnapshot held on this thread: take \
         `let _env = crate::process_env::env_snapshot();` first, or the change outlives this \
         test and reaches every test that runs after it"
    );
}

/// `std::env::set_var`, refused unless an [`EnvSnapshot`] will undo it.
pub fn set_env<K: AsRef<OsStr>, V: AsRef<OsStr>>(key: K, value: V) {
    require_snapshot("set_env", key.as_ref());
    std::env::set_var(key, value);
}

/// `std::env::remove_var`, refused unless an [`EnvSnapshot`] will undo it.
pub fn remove_env<K: AsRef<OsStr>>(key: K) {
    require_snapshot("remove_env", key.as_ref());
    std::env::remove_var(key);
}
