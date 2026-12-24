//! Requests off the key loop. A view starts one on a thread and keeps drawing and reading keys while it
//! runs, so a slow network never freezes the screen.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use crate::ui::{BLUE, DIM, c};

/// How often a view looks for a finished job (and redraws its spinner) while one runs.
pub const TICK: Duration = Duration::from_millis(40);
/// How long to wait for a job before drawing a spinner at all: answers from the cache come sooner,
/// and then nothing flickers.
pub const QUICK: Duration = Duration::from_millis(30);

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const FRAME: Duration = Duration::from_millis(80);

/// Work running on its own thread, and its result once it's there.
pub struct Job<T> {
    rx: Receiver<std::thread::Result<T>>,
    started: Instant,
}

impl<T: Send + 'static> Job<T> {
    pub fn start(f: impl FnOnce() -> T + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            // nobody may be listening any more (cancelled): then the result is dropped
            let _ = tx.send(catch_unwind(AssertUnwindSafe(f)));
        });
        Job { rx, started: Instant::now() }
    }
}

impl<T> Job<T> {
    /// The result, waiting at most `wait` for it. Given once; a panic on the job's thread continues here.
    pub fn done_within(&mut self, wait: Duration) -> Option<T> {
        match self.rx.recv_timeout(wait) {
            Ok(Ok(v)) => Some(v),
            Ok(Err(panic)) => resume_unwind(panic),
            Err(_) => None,
        }
    }

    /// The result if it's there.
    pub fn done(&mut self) -> Option<T> {
        self.done_within(Duration::ZERO)
    }

    /// "⠹ Searching…": a spinner that turns while the job runs, and what it does.
    pub fn status(&self, label: &str) -> String {
        format!("{} {}", c(frame(self.started.elapsed()), BLUE), c(label, DIM))
    }
}

/// The spinner's frame after `elapsed`.
fn frame(elapsed: Duration) -> &'static str {
    FRAMES[(elapsed.as_millis() / FRAME.as_millis()) as usize % FRAMES.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_the_result_once() {
        let mut j = Job::start(|| 42);
        assert_eq!(j.done_within(Duration::from_secs(5)), Some(42));
        assert_eq!(j.done(), None, "taken already");
    }

    #[test]
    fn not_done_while_running() {
        let (tx, rx) = mpsc::channel::<()>();
        let mut j = Job::start(move || rx.recv().ok());
        assert_eq!(j.done(), None);
        tx.send(()).unwrap();
        assert_eq!(j.done_within(Duration::from_secs(5)), Some(Some(())));
    }

    #[test]
    #[should_panic(expected = "boom")]
    fn a_panic_reaches_the_caller() {
        let mut j: Job<()> = Job::start(|| panic!("boom"));
        j.done_within(Duration::from_secs(5));
    }

    #[test]
    fn the_spinner_turns() {
        assert_eq!(frame(Duration::ZERO), FRAMES[0]);
        assert_eq!(frame(FRAME), FRAMES[1]);
        assert_eq!(frame(FRAME * FRAMES.len() as u32), FRAMES[0], "round and round");
    }
}
