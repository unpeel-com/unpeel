//! Runs the Host's pull request detection (`unpeel_core::pull_request`)
//! every few seconds on a background thread, so transcript reads and the
//! one `git config` per working directory never stall the worker's tick.
//! A changed `pull-request.json` marker reaches Controllers through the
//! ordinary summary rescan.

use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use unpeel_core::pull_request::PullRequestScanner;

use crate::sessions::SessionRow;

const SCAN_INTERVAL: Duration = Duration::from_secs(10);

pub struct PullRequestPoller {
    scanner: Option<PullRequestScanner>,
    running: Option<JoinHandle<PullRequestScanner>>,
    last_scan: Option<Instant>,
}

impl Default for PullRequestPoller {
    fn default() -> Self {
        Self {
            scanner: Some(PullRequestScanner::default()),
            running: None,
            last_scan: None,
        }
    }
}

impl PullRequestPoller {
    pub fn step(&mut self, rows: &[SessionRow]) {
        if let Some(handle) = self.running.take() {
            if !handle.is_finished() {
                self.running = Some(handle);
                return;
            }
            // A panicked pass loses its incremental state only.
            self.scanner = Some(handle.join().unwrap_or_default());
        }
        if self
            .last_scan
            .is_some_and(|at| at.elapsed() < SCAN_INTERVAL)
        {
            return;
        }
        let Some(mut scanner) = self.scanner.take() else {
            return;
        };
        self.last_scan = Some(Instant::now());
        let ids: Vec<String> = rows
            .iter()
            .filter(|row| row.running)
            .map(|row| row.id.clone())
            .collect();
        match std::thread::Builder::new()
            .name("unpeel-pull-requests".into())
            .spawn(move || {
                scanner.scan(&ids);
                scanner
            }) {
            Ok(handle) => self.running = Some(handle),
            Err(_) => self.scanner = Some(PullRequestScanner::default()),
        }
    }
}
