//! The statement timeout timer of the embedded engines.
//!
//! SQLite and DuckDB run a statement on the caller's thread, so a timeout needs a
//! second thread that interrupts the engine when the time is up.
//! A [`Watchdog`] is that thread for one statement: it waits for the timeout, records
//! that it fired and then calls the engine's interrupt.
//! Dropping the watchdog stops and joins the thread, so no timer outlives the
//! statement it guards and a later statement is never interrupted by an earlier
//! timeout.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::error::{Error, Result};

/// A timer thread that interrupts one statement when its timeout expires.
#[derive(Debug)]
pub(crate) struct Watchdog {
    /// Never sends; dropping it wakes the thread before the timeout.
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
    fired: Arc<AtomicBool>,
}

impl Watchdog {
    /// Starts a timer that calls `interrupt` once `timeout` has passed, unless the
    /// watchdog is dropped first.
    ///
    /// The fired flag is set before `interrupt` runs, so an engine error caused by
    /// the interrupt can always be told apart from a cancellation.
    /// Returns [`Error::Query`] when the timer thread cannot be started.
    pub(crate) fn arm(
        timeout: Duration,
        interrupt: impl FnOnce() + Send + 'static,
    ) -> Result<Self> {
        let (stop, stopped) = mpsc::channel::<()>();
        let fired = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fired);
        let thread = thread::Builder::new()
            .name("noetaxis-statement-timeout".into())
            .spawn(move || {
                if let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(timeout) {
                    flag.store(true, Ordering::SeqCst);
                    interrupt();
                }
            })
            .map_err(|error| Error::Query {
                message: format!("cannot start the statement timeout timer: {error}"),
                source: Some(Box::new(error)),
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
            fired,
        })
    }

    /// Whether the timeout expired and the interrupt was or is being called.
    pub(crate) fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            // The thread only waits and calls the interrupt; a panic in the
            // interrupt has nothing left to clean up here.
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Instant;

    #[test]
    fn fires_after_the_timeout_with_the_flag_already_set() {
        let (give_flag, flag) = channel::<Arc<AtomicBool>>();
        let (report, reported) = channel();
        let started = Instant::now();
        let watchdog = Watchdog::arm(Duration::from_millis(50), move || {
            let fired = flag.recv().unwrap();
            report
                .send((fired.load(Ordering::SeqCst), started.elapsed()))
                .unwrap();
        })
        .unwrap();
        give_flag.send(Arc::clone(&watchdog.fired)).unwrap();

        let (flag_set_before_interrupt, elapsed) =
            reported.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            flag_set_before_interrupt,
            "the interrupt ran before the flag was set"
        );
        assert!(
            elapsed >= Duration::from_millis(50),
            "fired after {elapsed:?}"
        );
        assert!(watchdog.fired());
    }

    #[test]
    fn dropping_before_the_timeout_never_interrupts() {
        let called = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&called);
        let watchdog = Watchdog::arm(Duration::from_millis(100), move || {
            flag.store(true, Ordering::SeqCst);
        })
        .unwrap();
        assert!(!watchdog.fired());
        let started = Instant::now();
        drop(watchdog);
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "dropping waits for the timeout instead of stopping the timer"
        );
        thread::sleep(Duration::from_millis(250));
        assert!(!called.load(Ordering::SeqCst), "a dropped watchdog fired");
    }
}
