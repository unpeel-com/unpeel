//! Runs session schedules (`unpeel_core::schedules`): when one is due and the
//! agent in its bound Session is idle, type the message to that agent.
//! For the user's own schedules (`created_by: "user"`) a stopped Session is
//! resumed first (an agent that quit to its shell gets Resume Agent), then
//! the message waits for the agent to go idle; if it doesn't come back
//! within `BOOT_WAIT` the run is skipped. An agent's schedule never
//! restarts anything: a stopped Session (or a quit agent) is skipped. A
//! plain shell (nothing to resume) is never typed into.
//! Busy Sessions are retried until `BUSY_GIVE_UP_MS`; removed Sessions
//! disable the schedule. A schedule another agent set up for this Session
//! is re-checked against that agent's live write access at every delivery
//! (no prompt; revoked → skipped, not disabled).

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
    // `schedules::load` already hides invalid ids; never join one onto the
    // sessions dir regardless.
    if !schedules::session_id_is_valid(session_id) {
        return TargetState::Removed;
    }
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
        let busy: HashSet<String> = self
            .in_flight
            .lock()
            .map(|set| set.clone())
            .unwrap_or_default();
        let decide = |schedule: &schedules::Schedule| {
            let state = target_state(&by_id, &schedule.session_id);
            // The creator's live write access only matters once it's due.
            let due = schedule.enabled && schedule.next_run_at_ms.is_some_and(|next| next <= now);
            let creator_may_write = !due || schedules::creator_may_write(schedule);
            schedules::decide(schedule, now, state, creator_may_write)
        };
        let due: Vec<(String, Decision)> = file
            .schedules
            .iter()
            .filter(|schedule| !busy.contains(&schedule.id))
            .map(|schedule| (schedule.id.clone(), decide(schedule)))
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
        // Boot timeouts are synthesized here, not by `decide`: under the lock
        // they are re-confirmed as "still a Boot" rather than re-decided.
        let mut boot_timed_out = HashSet::new();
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
                        boot_timed_out.insert(id.clone());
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
        // Re-read before acting: a pause or edit since the first load wins.
        let fresh = if to_boot.is_empty() {
            None
        } else {
            schedules::load().ok()
        };
        for id in to_boot {
            let Some(schedule) = fresh
                .as_ref()
                .and_then(|fresh| fresh.schedules.iter().find(|s| s.id == id))
            else {
                continue;
            };
            if decide(schedule) != Decision::Boot
                || !schedules::session_id_is_valid(&schedule.session_id)
            {
                continue;
            }
            let action = match by_id.get(schedule.session_id.as_str()) {
                // Its shell is alive but the agent quit: Resume Agent in place.
                Some(row) if row.running => ControllerSessionAction::ResumeAgent,
                _ => ControllerSessionAction::Restart,
            };
            self.booting
                .insert(id.clone(), (schedule.next_run_at_ms, Instant::now()));
            self.boot(
                schedule.id.clone(),
                schedule.session_id.clone(),
                action,
                hook_port,
            );
        }
        if due.is_empty() {
            return;
        }

        // Record skips and claim deliveries under the lock; type outside it.
        let decisions: HashMap<String, Decision> = due.into_iter().collect();
        let claimed = schedules::edit(|file| {
            let mut to_deliver = Vec::new();
            for schedule in &mut file.schedules {
                let Some(planned) = decisions.get(&schedule.id) else {
                    continue;
                };
                // Re-decide on the freshly locked entry so a pause, edit, or
                // retime since the unlocked load is honored. A hand-edited
                // invalid entry is never acted on.
                if schedule.validate().is_err() {
                    continue;
                }
                let decision = if boot_timed_out.contains(&schedule.id) {
                    if decide(schedule) != Decision::Boot {
                        continue;
                    }
                    planned.clone()
                } else {
                    decide(schedule)
                };
                match decision {
                    Decision::Skip { reason, disable } => {
                        trace(&format!(
                            "{} {reason} ({})",
                            schedule.id,
                            row_diagnostics(&by_id, &schedule.session_id)
                        ));
                        schedules::record_outcome(schedule, now, reason, false, disable);
                    }
                    Decision::Deliver => to_deliver.push(schedule.clone()),
                    Decision::Wait | Decision::Boot => {}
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
                    trace(&format!(
                        "{} → {}: {result}",
                        schedule.id, schedule.session_id
                    ));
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
        if !schedules::session_id_is_valid(&session_id) {
            return;
        }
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
                        trace(&format!(
                            "{schedule_id} could not resume {session_id}: {error:?}"
                        ));
                        let reason = if action == ControllerSessionAction::ResumeAgent {
                            "skipped: couldn't resume the agent"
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

/// What the Host saw of a schedule's Session when it skipped, for the
/// trace: liveness, status, and the observed runtime (never any content).
fn row_diagnostics(rows: &HashMap<&str, &SessionRow>, session_id: &str) -> String {
    match rows.get(session_id) {
        Some(row) => format!(
            "running={} status={:?} runtime={}",
            row.running,
            row.status,
            row.active_runtime_id.as_deref().unwrap_or("none")
        ),
        None => "no session row".to_string(),
    }
}

fn trace(message: &str) {
    crate::tracelog::trace("schedules", message);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invalid_session_id_never_reaches_the_sessions_dir() {
        let rows = HashMap::new();
        assert_eq!(target_state(&rows, "../escape"), TargetState::Removed);
        assert_eq!(target_state(&rows, "a/b"), TargetState::Removed);
        assert_eq!(target_state(&rows, ""), TargetState::Removed);
    }

    fn running_row(id: &str, observed: Option<&str>, status: Status) -> SessionRow {
        SessionRow {
            id: id.into(),
            host_started_at: None,
            project_id: "project".into(),
            label: id.into(),
            command: "claude --resume x".into(),
            active_runtime_id: observed.map(str::to_owned),
            resume_available: false,
            resume_agent_available: false,
            resumable: false,
            running: true,
            status,
            status_source: crate::sessions::StatusSource::None,
            program_status: None,
            created_at: 1,
            pinned: false,
            unread: false,
            latest_alert_body: None,
            cwd: "/tmp".into(),
            activity_at: 1,
            group_id: "project".into(),
            detected_local_urls: Vec::new(),
        }
    }

    #[test]
    fn an_idle_observed_agent_is_ready() {
        // The Host records a running agent by its short name: an idle
        // Claude it observes is ready for its schedule, not "no agent".
        let id = "35b0fb5b-bf9c-489f-a9aa-1832a3fe44ca";
        let claude = running_row(id, Some("claude"), Status::Idle);
        let rows = HashMap::from([(id, &claude)]);
        assert_eq!(target_state(&rows, id), TargetState::Ready);

        let busy = running_row(id, Some("claude"), Status::Busy);
        let rows = HashMap::from([(id, &busy)]);
        assert_eq!(target_state(&rows, id), TargetState::Busy);

        let shell = running_row(id, None, Status::Idle);
        let rows = HashMap::from([(id, &shell)]);
        assert_eq!(target_state(&rows, id), TargetState::NoAgent);
    }
}
