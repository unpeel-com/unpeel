//! Runs session schedules (`unpeel_core::schedules`): when one is due and the
//! agent in its bound Session is idle, type the message to that agent. A
//! stopped Session is resumed first (an agent that quit to its shell gets
//! Resume Agent), then the message waits for the agent to go idle; if it
//! doesn't come back within `BOOT_WAIT` the run is skipped. A plain shell
//! (nothing to resume) is never typed into.
//! Busy Sessions are retried until `BUSY_GIVE_UP_MS`; stopped Sessions are
//! skipped (never auto-resumed); removed Sessions disable the schedule.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use unpeel_core::controller_api::{ControllerSessionAction, ControllerSessionActionRequest};
use unpeel_core::schedules::{self, Decision, TargetState};

use crate::sessions::{SessionRow, Status};

const CHECK_INTERVAL: Duration = Duration::from_secs(15);
/// How long a resumed Session has to bring its agent back to idle.
const BOOT_WAIT: Duration = Duration::from_secs(180);

#[derive(Default)]
pub struct ScheduleRunner {
    last_check: Option<Instant>,
    /// Schedule ids whose delivery or resume thread is still running.
    in_flight: Arc<Mutex<HashSet<String>>>,
    /// Schedule id → (the occurrence `next_run_at_ms` it was resumed for,
    /// when). A later occurrence never inherits an old attempt.
    booting: HashMap<String, (Option<u64>, Instant)>,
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
    pub fn step(&mut self, rows: &[SessionRow], hook_port: u16) {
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

        // Boot: resume once per occurrence, then wait for the agent; give up
        // after BOOT_WAIT.
        let occurrence = |id: &str| {
            file.schedules
                .iter()
                .find(|schedule| schedule.id == id)
                .and_then(|schedule| schedule.next_run_at_ms)
        };
        self.booting
            .retain(|id, (at, _)| *at == occurrence(id) || busy.contains(id));
        let mut to_boot = Vec::new();
        let due: Vec<(String, Decision)> = due
            .into_iter()
            .filter_map(|(id, decision)| {
                if decision != Decision::Boot {
                    self.booting.remove(&id);
                    return Some((id, decision));
                }
                match self.booting.get(&id).map(|(_, started)| started) {
                    Some(started) if started.elapsed() < BOOT_WAIT => None,
                    Some(_) => {
                        self.booting.remove(&id);
                        Some((
                            id,
                            Decision::Skip {
                                reason: "skipped: the agent didn't come back up",
                                disable: false,
                            },
                        ))
                    }
                    None => {
                        to_boot.push(id);
                        None
                    }
                }
            })
            .collect();
        for id in to_boot {
            let Some(schedule) = file.schedules.iter().find(|s| s.id == id) else {
                continue;
            };
            let action = match by_id.get(schedule.session_id.as_str()) {
                // Its shell is alive but the agent quit: Resume Agent in place.
                Some(row) if row.running => ControllerSessionAction::ResumeAgent,
                _ => ControllerSessionAction::Restart,
            };
            self.booting
                .insert(id.clone(), (schedule.next_run_at_ms, Instant::now()));
            self.boot(schedule.id.clone(), schedule.session_id.clone(), action, hook_port);
        }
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

impl ScheduleRunner {
    /// Resume the schedule's Session on a thread (the Controller verb's own
    /// checks apply). A failure — nothing resumable, a plain shell — records
    /// a skip and advances the schedule.
    fn boot(
        &mut self,
        schedule_id: String,
        session_id: String,
        action: ControllerSessionAction,
        hook_port: u16,
    ) {
        if let Ok(mut set) = self.in_flight.lock() {
            set.insert(schedule_id.clone());
        }
        let in_flight = Arc::clone(&self.in_flight);
        let spawned = std::thread::Builder::new()
            .name("unpeel-serve-schedule-boot".into())
            .spawn(move || {
                let outcome = unpeel_core::controller_api::execute_headless_session_action(
                    ControllerSessionActionRequest {
                        session_id: session_id.clone(),
                        action,
                    },
                    Some(hook_port),
                );
                match outcome {
                    Ok(()) => trace(&format!("{schedule_id} resumed {session_id} ({action:?})")),
                    Err(error) => {
                        trace(&format!("{schedule_id} could not resume {session_id}: {error:?}"));
                        let reason = if action == ControllerSessionAction::ResumeAgent {
                            "skipped: no agent running"
                        } else {
                            "skipped: couldn't resume the session"
                        };
                        let at = schedules::now_ms();
                        let _ = schedules::edit(|file| {
                            if let Some(stored) =
                                file.schedules.iter_mut().find(|s| s.id == schedule_id)
                            {
                                schedules::record_outcome(stored, at, reason, false, false);
                            }
                            Ok(())
                        });
                    }
                }
                if let Ok(mut set) = in_flight.lock() {
                    set.remove(&schedule_id);
                }
            });
        if spawned.is_err() {
            if let Ok(mut set) = self.in_flight.lock() {
                set.clear();
            }
        }
    }
}

fn trace(message: &str) {
    crate::tracelog::trace("schedules", message);
}
