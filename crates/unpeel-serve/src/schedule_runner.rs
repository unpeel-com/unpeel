//! Runs session schedules (`unpeel_core::schedules`): when one is due and the
//! agent in its bound Session is idle, type the message to that agent. A
//! Session with no agent running (a plain shell) is skipped, never typed into.
//! Busy Sessions are retried until `BUSY_GIVE_UP_MS`; stopped Sessions are
//! skipped (never auto-resumed); removed Sessions disable the schedule.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use unpeel_core::schedules::{self, Decision, TargetState};

use crate::sessions::{SessionRow, Status};

const CHECK_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct ScheduleRunner {
    last_check: Option<Instant>,
    /// Schedule ids whose delivery thread is still running.
    in_flight: Arc<Mutex<HashSet<String>>>,
}

fn target_state(rows: &HashMap<&str, &SessionRow>, session_id: &str) -> TargetState {
    match rows.get(session_id) {
        Some(row)
            if row.running
                && !row
                    .active_runtime_id
                    .as_deref()
                    .is_some_and(schedules::runtime_is_agent) =>
        {
            TargetState::NoAgent
        }
        Some(row) if row.running => match row.status {
            Status::Idle => TargetState::Ready,
            Status::Exited => TargetState::NotRunning,
            Status::Busy | Status::Attention | Status::Starting => TargetState::Busy,
        },
        Some(_) => TargetState::NotRunning,
        None => {
            if unpeel_core::session_host::session_dir(session_id).is_dir() {
                TargetState::NotRunning
            } else {
                TargetState::Removed
            }
        }
    }
}

impl ScheduleRunner {
    /// Called every worker tick; does real work at most every 15 s, and only
    /// touches the file when something is due.
    pub fn step(&mut self, rows: &[SessionRow]) {
        if self
            .last_check
            .is_some_and(|last| last.elapsed() < CHECK_INTERVAL)
        {
            return;
        }
        self.last_check = Some(Instant::now());
        let now = schedules::now_ms();
        let Ok(file) = schedules::load() else {
            return;
        };
        let by_id: HashMap<&str, &SessionRow> =
            rows.iter().map(|row| (row.id.as_str(), row)).collect();
        let busy: HashSet<String> = self.in_flight.lock().map(|set| set.clone()).unwrap_or_default();
        let due: Vec<(String, Decision)> = file
            .schedules
            .iter()
            .filter(|schedule| !busy.contains(&schedule.id))
            .map(|schedule| {
                let state = target_state(&by_id, &schedule.session_id);
                (schedule.id.clone(), schedules::decide(schedule, now, state))
            })
            .filter(|(_, decision)| *decision != Decision::Wait)
            .collect();
        if due.is_empty() {
            return;
        }

        // Record skips and claim deliveries under the lock; type outside it.
        let decisions: HashMap<String, Decision> = due.into_iter().collect();
        let claimed = schedules::edit(|file| {
            let mut to_deliver = Vec::new();
            for schedule in &mut file.schedules {
                match decisions.get(&schedule.id) {
                    Some(Decision::Skip { reason, disable }) => {
                        trace(&format!("{} {reason}", schedule.id));
                        schedules::record_outcome(schedule, now, reason, false, *disable);
                    }
                    Some(Decision::Deliver) => to_deliver.push(schedule.clone()),
                    _ => {}
                }
            }
            Ok(to_deliver)
        });
        let Ok(to_deliver) = claimed else {
            return;
        };
        for schedule in to_deliver {
            if let Ok(mut set) = self.in_flight.lock() {
                set.insert(schedule.id.clone());
            }
            let in_flight = Arc::clone(&self.in_flight);
            let spawned = std::thread::Builder::new()
                .name("unpeel-serve-schedule".into())
                .spawn(move || {
                    let outcome = schedules::deliver(&schedule);
                    let at = schedules::now_ms();
                    let (result, delivered) = match &outcome {
                        Ok(()) => ("delivered".to_string(), true),
                        Err(error) => (format!("failed: {error}"), false),
                    };
                    trace(&format!("{} → {}: {result}", schedule.id, schedule.session_id));
                    let _ = schedules::edit(|file| {
                        if let Some(stored) =
                            file.schedules.iter_mut().find(|s| s.id == schedule.id)
                        {
                            schedules::record_outcome(stored, at, &result, delivered, false);
                        }
                        Ok(())
                    });
                    if let Ok(mut set) = in_flight.lock() {
                        set.remove(&schedule.id);
                    }
                });
            if spawned.is_err() {
                if let Ok(mut set) = self.in_flight.lock() {
                    set.clear();
                }
            }
        }
    }
}

fn trace(message: &str) {
    crate::tracelog::trace("schedules", message);
}
