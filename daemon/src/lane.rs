//! The git lane (PLAN-34 34.3.2 item 6): background git work (branch snapshots, linked
//! repos' checks, dependency refreshes) runs on a small fixed pool of threads, so a burst of
//! triggers waits its turn instead of starting hundreds of threads, each with its own copy
//! of the board and, on Linux, its own malloc arena that keeps the memory (finding 6).

use std::sync::mpsc;
use std::sync::{Arc, Mutex};

type Job = Box<dyn FnOnce() + Send + 'static>;

#[derive(Clone)]
pub(crate) struct GitLane {
    tx: mpsc::Sender<Job>,
}

impl GitLane {
    /// 2 threads, 4 on a machine with 8 cores or more.
    pub(crate) fn new() -> GitLane {
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
        GitLane::with_threads(if cores >= 8 { 4 } else { 2 })
    }

    pub(crate) fn with_threads(n: usize) -> GitLane {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..n.max(1) {
            let rx = rx.clone();
            let _ = std::thread::Builder::new().name(format!("git-lane-{i}")).spawn(move || loop {
                let job = match rx.lock().unwrap_or_else(|e| e.into_inner()).recv() {
                    Ok(job) => job,
                    Err(_) => break,
                };
                // A job that panics doesn't take the thread with it.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            });
        }
        GitLane { tx }
    }

    /// Runs `job` on the lane, after the jobs before it.
    pub(crate) fn run(&self, job: impl FnOnce() + Send + 'static) {
        let _ = self.tx.send(Box::new(job));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_run_on_a_few_threads_and_survive_a_panic() {
        let lane = GitLane::with_threads(2);
        let (tx, rx) = mpsc::channel();
        lane.run(|| panic!("a job that fails"));
        for i in 0..20 {
            let tx = tx.clone();
            lane.run(move || {
                let _ = tx.send((i, std::thread::current().name().unwrap_or_default().to_string()));
            });
        }
        let got: Vec<(i32, String)> = (0..20).map(|_| rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap()).collect();
        let threads: std::collections::HashSet<&String> = got.iter().map(|(_, t)| t).collect();
        assert!(threads.len() <= 2 && threads.iter().all(|t| t.starts_with("git-lane-")), "{threads:?}");
    }
}
