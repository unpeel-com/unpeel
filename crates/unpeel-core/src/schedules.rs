//! Session schedules: a schedule is bound to one existing Session and, when
//! due, the Host types its text into that Session — exactly what a user or
//! `sessions.send_text` would do — so a run is an ordinary, visible turn of
//! the agent already living there (transcript, busy/idle, notifications,
//! Stop), never a hidden headless invocation or an OS scheduler job.
//!
//! Storage: `<UNPEEL_HOME>/schedules.json` (workspace-scoped). Every
//! read-modify-write takes the shared `<file>.lock` flock, writes atomically,
//! and announces `state_bus::Change::Schedules`. Unknown keys pass through.
//! The workspace worker runs them (`unpeel-serve` `schedule_runner`); the
//! MCP `sessions` tool, the `unpeel schedules` CLI, and the Mac app edit them.
//! Design: private design record `plans/session-schedules.md`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "schedules.json";
pub const MAX_SCHEDULES: usize = 50;
pub const MAX_TEXT_BYTES: usize = 8 * 1024;
pub const MIN_INTERVAL_MINUTES: u32 = 5;
/// A due schedule waits while its Session's agent is busy, then gives up.
pub const BUSY_GIVE_UP_MS: u64 = 60 * 60 * 1000;
/// How long a due agent-made schedule waits for its Session's agent to be
/// seen again before skipping. The Host's view of which program runs in a
/// terminal is a periodic observation that can briefly drop out (a process
/// scan that comes back incomplete, an agent running a tool in the
/// foreground); one such moment must not cost a daily run.
pub const NO_AGENT_GRACE_MS: u64 = 10 * 60 * 1000;
/// Runs missed while the Host was off are delivered once if this recent.
pub const CATCH_UP_WINDOW_MS: u64 = 12 * 60 * 60 * 1000;
/// `created_by` of a schedule a Controller (the user) made.
pub const CREATED_BY_USER: &str = "user";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Timing {
    /// Every day (or only the ISO `weekdays`, 1 = Mon … 7 = Sun) at a Host
    /// local time.
    Daily {
        hour: u8,
        minute: u8,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        weekdays: Vec<u8>,
    },
    /// Every N minutes (≥ `MIN_INTERVAL_MINUTES`).
    Interval { minutes: u32 },
    /// Once, at a Unix time in ms; the schedule disables itself afterwards.
    Once { at_ms: u64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub session_id: String,
    pub text: String,
    pub timing: Timing,
    #[serde(default = "enabled_default")]
    pub enabled: bool,
    #[serde(default)]
    pub created_at_ms: u64,
    /// `"user"` or `"session:<id>"`.
    #[serde(default)]
    pub created_by: String,
    #[serde(default)]
    pub next_run_at_ms: Option<u64>,
    #[serde(default)]
    pub last_run_at_ms: Option<u64>,
    #[serde(default)]
    pub last_result: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn enabled_default() -> bool {
    true
}

impl Schedule {
    /// Whether the user (a Controller or the CLI outside a Session) made it.
    /// Only user schedules may resume a stopped Session.
    pub fn is_user_created(&self) -> bool {
        self.created_by == CREATED_BY_USER
    }

    /// The agent Session that made it (`created_by: "session:<id>"`).
    pub fn creator_session_id(&self) -> Option<&str> {
        self.created_by
            .strip_prefix("session:")
            .filter(|id| !id.is_empty())
    }

    /// Made by an agent for a Session other than its own (or of unknown
    /// provenance): delivery is gated by that creator's live write access
    /// and always carries a header naming it.
    pub fn is_cross_session(&self) -> bool {
        !self.is_user_created() && self.creator_session_id() != Some(self.session_id.as_str())
    }

    /// Whether a slash command may be typed bare (so it runs as a command):
    /// only for the user's schedules or an agent's schedule on its own
    /// Session. Another agent's slash command is headered, never executed.
    pub fn may_type_bare(&self) -> bool {
        !self.is_cross_session()
    }

    /// Structural validity of a stored entry. A hand-edited invalid one is
    /// left in the file untouched but never listed or run.
    pub fn validate(&self) -> Result<(), String> {
        if self.id.is_empty() {
            return Err("schedule has no id".into());
        }
        if !session_id_is_valid(&self.session_id) {
            return Err(format!("schedule {} has an invalid session id", self.id));
        }
        self.timing.validate()
    }
}

/// The canonical Session id validator (no path separators, no `..`): every
/// schedule path that turns a `session_id` into a Session directory checks
/// it first.
pub fn session_id_is_valid(session_id: &str) -> bool {
    crate::controller_api::valid_session_id(session_id)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScheduleFile {
    #[serde(default = "version_default")]
    pub version: u32,
    #[serde(default)]
    pub schedules: Vec<Schedule>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn version_default() -> u32 {
    1
}

// MARK: - Timing

impl Timing {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Timing::Daily {
                hour,
                minute,
                weekdays,
            } => {
                if *hour > 23 || *minute > 59 {
                    return Err("daily time must be HH:MM between 00:00 and 23:59".into());
                }
                if weekdays.iter().any(|day| !(1..=7).contains(day)) {
                    return Err("weekdays are 1 (Monday) through 7 (Sunday)".into());
                }
                Ok(())
            }
            Timing::Interval { minutes } => {
                if *minutes < MIN_INTERVAL_MINUTES {
                    return Err(format!(
                        "interval must be at least {MIN_INTERVAL_MINUTES} minutes"
                    ));
                }
                Ok(())
            }
            Timing::Once { .. } => Ok(()),
        }
    }

    /// The next run strictly after `now_ms`, or None (a past `once`).
    pub fn next_after(&self, now_ms: u64) -> Option<u64> {
        match self {
            Timing::Interval { minutes } => Some(now_ms + u64::from(*minutes) * 60_000),
            Timing::Once { at_ms } => (*at_ms > now_ms).then_some(*at_ms),
            Timing::Daily {
                hour,
                minute,
                weekdays,
            } => {
                for offset in 0..=8 {
                    let candidate = local_time_on_day(now_ms, offset, *hour, *minute)?;
                    if candidate.at_ms <= now_ms {
                        continue;
                    }
                    if weekdays.is_empty() || weekdays.contains(&candidate.iso_weekday) {
                        return Some(candidate.at_ms);
                    }
                }
                None
            }
        }
    }

    /// Short human form: "daily 09:05", "Mon–Fri 09:05", "every 30 min",
    /// "once 2026-12-15 09:05".
    pub fn describe(&self) -> String {
        match self {
            Timing::Daily {
                hour,
                minute,
                weekdays,
            } => {
                let time = format!("{hour:02}:{minute:02}");
                let mut days = weekdays.clone();
                days.sort_unstable();
                days.dedup();
                match days.as_slice() {
                    [] | [1, 2, 3, 4, 5, 6, 7] => format!("daily {time}"),
                    [1, 2, 3, 4, 5] => format!("Mon–Fri {time}"),
                    [6, 7] => format!("weekends {time}"),
                    _ => {
                        const NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
                        // Never index-panic on a hand-edited day outside 1...7.
                        let names: Vec<&str> = days
                            .iter()
                            .map(|day| {
                                usize::from(*day)
                                    .checked_sub(1)
                                    .and_then(|index| NAMES.get(index))
                                    .copied()
                                    .unwrap_or("?")
                            })
                            .collect();
                        format!("{} {time}", names.join(","))
                    }
                }
            }
            Timing::Interval { minutes } if minutes % 60 == 0 => {
                format!("every {} h", minutes / 60)
            }
            Timing::Interval { minutes } => format!("every {minutes} min"),
            Timing::Once { at_ms } => format!("once {}", format_local(*at_ms)),
        }
    }
}

struct LocalCandidate {
    at_ms: u64,
    iso_weekday: u8,
}

/// `hour:minute` local time, `day_offset` days after `now_ms`'s local date.
/// `mktime` normalizes the day overflow and resolves DST (`tm_isdst = -1`).
fn local_time_on_day(now_ms: u64, day_offset: i32, hour: u8, minute: u8) -> Option<LocalCandidate> {
    let mut tm = local_tm(now_ms)?;
    tm.tm_mday += day_offset;
    tm.tm_hour = i32::from(hour);
    tm.tm_min = i32::from(minute);
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    let seconds = unsafe { libc::mktime(&mut tm) };
    if seconds < 0 {
        return None;
    }
    let iso_weekday = if tm.tm_wday == 0 { 7 } else { tm.tm_wday as u8 };
    Some(LocalCandidate {
        at_ms: seconds as u64 * 1000,
        iso_weekday,
    })
}

fn local_tm(at_ms: u64) -> Option<libc::tm> {
    let seconds = (at_ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::localtime_r(&seconds, &mut tm) };
    (!result.is_null()).then_some(tm)
}

/// "2026-12-15 09:05" in the Host's local time zone.
pub fn format_local(at_ms: u64) -> String {
    match local_tm(at_ms) {
        Some(tm) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min
        ),
        None => at_ms.to_string(),
    }
}

/// Parse "HH:MM".
pub fn parse_clock(text: &str) -> Result<(u8, u8), String> {
    let (hour, minute) = text
        .trim()
        .split_once(':')
        .ok_or_else(|| format!("expected HH:MM, got {text:?}"))?;
    let hour: u8 = hour.parse().map_err(|_| format!("bad hour in {text:?}"))?;
    let minute: u8 = minute
        .parse()
        .map_err(|_| format!("bad minute in {text:?}"))?;
    if hour > 23 || minute > 59 {
        return Err(format!("{text:?} is not a time of day"));
    }
    Ok((hour, minute))
}

/// Parse a local "YYYY-MM-DD HH:MM" into Unix ms.
pub fn parse_local_datetime(text: &str) -> Result<u64, String> {
    let (date, clock) = text
        .trim()
        .split_once([' ', 'T'])
        .ok_or_else(|| format!("expected \"YYYY-MM-DD HH:MM\", got {text:?}"))?;
    let parts: Vec<&str> = date.split('-').collect();
    let [year, month, day] = parts.as_slice() else {
        return Err(format!("expected a YYYY-MM-DD date, got {date:?}"));
    };
    let (hour, minute) = parse_clock(clock)?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year.parse::<i32>().map_err(|_| "bad year")? - 1900;
    tm.tm_mon = month.parse::<i32>().map_err(|_| "bad month")? - 1;
    tm.tm_mday = day.parse::<i32>().map_err(|_| "bad day")?;
    tm.tm_hour = i32::from(hour);
    tm.tm_min = i32::from(minute);
    tm.tm_isdst = -1;
    let seconds = unsafe { libc::mktime(&mut tm) };
    if seconds < 0 {
        return Err(format!("{text:?} is not a valid local time"));
    }
    Ok(seconds as u64 * 1000)
}

/// The timing arguments MCP and the CLI accept; exactly one of `time`,
/// `every_minutes`, `at`, `in_minutes`.
#[derive(Debug, Default, Clone)]
pub struct TimingSpec {
    /// "HH:MM" every day (or on `weekdays`).
    pub time: Option<String>,
    /// "mon".."sun", "1".."7", "weekdays", "weekends".
    pub weekdays: Vec<String>,
    pub every_minutes: Option<u32>,
    /// Once, at local "YYYY-MM-DD HH:MM".
    pub at: Option<String>,
    /// Once, this many minutes from now.
    pub in_minutes: Option<u32>,
}

impl TimingSpec {
    pub fn is_empty(&self) -> bool {
        self.time.is_none()
            && self.every_minutes.is_none()
            && self.at.is_none()
            && self.in_minutes.is_none()
            && self.weekdays.is_empty()
    }

    pub fn resolve(&self, now_ms: u64) -> Result<Timing, String> {
        let given = [
            self.time.is_some(),
            self.every_minutes.is_some(),
            self.at.is_some(),
            self.in_minutes.is_some(),
        ]
        .iter()
        .filter(|set| **set)
        .count();
        if given != 1 {
            return Err(
                "give exactly one of: time (\"HH:MM\" daily), every_minutes, at \
(\"YYYY-MM-DD HH:MM\" once), in_minutes (once)"
                    .into(),
            );
        }
        if !self.weekdays.is_empty() && self.time.is_none() {
            return Err("weekdays only applies with a daily time".into());
        }
        let timing = if let Some(time) = &self.time {
            let (hour, minute) = parse_clock(time)?;
            let mut weekdays = Vec::new();
            for day in &self.weekdays {
                weekdays.extend(parse_weekdays(day)?);
            }
            weekdays.sort_unstable();
            weekdays.dedup();
            Timing::Daily {
                hour,
                minute,
                weekdays,
            }
        } else if let Some(minutes) = self.every_minutes {
            Timing::Interval { minutes }
        } else if let Some(at) = &self.at {
            Timing::Once {
                at_ms: parse_local_datetime(at)?,
            }
        } else {
            let minutes = self.in_minutes.unwrap_or(0);
            if minutes == 0 {
                return Err("in_minutes must be at least 1".into());
            }
            Timing::Once {
                at_ms: now_ms + u64::from(minutes) * 60_000,
            }
        };
        timing.validate()?;
        Ok(timing)
    }
}

fn parse_weekdays(text: &str) -> Result<Vec<u8>, String> {
    let lower = text.trim().to_ascii_lowercase();
    let day = match lower.as_str() {
        "weekdays" | "workdays" => return Ok(vec![1, 2, 3, 4, 5]),
        "weekends" | "weekend" => return Ok(vec![6, 7]),
        "1" | "mon" | "monday" => 1,
        "2" | "tue" | "tues" | "tuesday" => 2,
        "3" | "wed" | "wednesday" => 3,
        "4" | "thu" | "thur" | "thurs" | "thursday" => 4,
        "5" | "fri" | "friday" => 5,
        "6" | "sat" | "saturday" => 6,
        "7" | "sun" | "sunday" => 7,
        _ => return Err(format!("unknown weekday {text:?}")),
    };
    Ok(vec![day])
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

// MARK: - Storage

pub fn path() -> PathBuf {
    crate::app_paths::unpeel_home().join(FILE_NAME)
}

/// The schedules every reader (runner, bootstrap, listings) sees: invalid
/// hand-edited entries are dropped from this view, never from the file
/// (writes go through `edit`, which keeps them verbatim).
pub fn load() -> Result<ScheduleFile, String> {
    let mut file = load_at(&path())?;
    file.schedules
        .retain(|schedule| schedule.validate().is_ok());
    Ok(file)
}

/// A missing file is an empty list; a corrupt one errors (never clobbered).
pub fn load_at(path: &Path) -> Result<ScheduleFile, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("{} is not valid: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(ScheduleFile {
            version: 1,
            ..ScheduleFile::default()
        }),
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

fn save_at(path: &Path, file: &ScheduleFile) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(file).map_err(|error| error.to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let tmp = path.with_extension("json.unpeel-tmp");
    std::fs::write(&tmp, body).map_err(|error| error.to_string())?;
    std::fs::rename(&tmp, path).map_err(|error| error.to_string())
}

/// Lock → load → mutate → save → announce. The one write path.
pub fn edit<T>(mutate: impl FnOnce(&mut ScheduleFile) -> Result<T, String>) -> Result<T, String> {
    let outcome = edit_at(&path(), mutate)?;
    crate::state_bus::announce(
        crate::state_bus::Change::Schedules,
        crate::session_ops::own_listener_port_public(),
    );
    Ok(outcome)
}

/// `edit` against an explicit path, without announcing (tests).
pub fn edit_at<T>(
    path: &Path,
    mutate: impl FnOnce(&mut ScheduleFile) -> Result<T, String>,
) -> Result<T, String> {
    let _lock = crate::app_state::lock_exclusive(path)?;
    let mut file = load_at(path)?;
    let outcome = mutate(&mut file)?;
    save_at(path, &file)?;
    Ok(outcome)
}

/// Re-point schedules from a replaced Session id to its replacement
/// (Resume mints a new id): the bound `session_id` and an agent creator
/// `session:<old>`. Locked + atomic like every write; the file is touched
/// (and the change announced) only when something referenced `old_id`.
pub fn rewrite_session_references(old_id: &str, new_id: &str) -> Result<(), String> {
    if rewrite_session_references_at(&path(), old_id, new_id)? {
        crate::state_bus::announce(
            crate::state_bus::Change::Schedules,
            crate::session_ops::own_listener_port_public(),
        );
    }
    Ok(())
}

/// `rewrite_session_references` against an explicit path, without
/// announcing (tests). Returns whether the file changed.
pub fn rewrite_session_references_at(
    path: &Path,
    old_id: &str,
    new_id: &str,
) -> Result<bool, String> {
    if old_id.is_empty() || old_id == new_id || !path.exists() {
        return Ok(false);
    }
    let _lock = crate::app_state::lock_exclusive(path)?;
    let mut file = load_at(path)?;
    let old_creator = format!("session:{old_id}");
    let mut changed = false;
    for schedule in &mut file.schedules {
        if schedule.session_id == old_id {
            schedule.session_id = new_id.to_string();
            changed = true;
        }
        if schedule.created_by == old_creator {
            schedule.created_by = format!("session:{new_id}");
            changed = true;
        }
    }
    if changed {
        save_at(path, &file)?;
    }
    Ok(changed)
}

// MARK: - Creation

pub struct NewSchedule {
    pub session_id: String,
    pub text: String,
    pub timing: Timing,
    pub created_by: String,
}

pub fn validate_text(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("schedule text is empty".into());
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(format!(
            "schedule text is longer than {MAX_TEXT_BYTES} bytes"
        ));
    }
    Ok(text.to_string())
}

/// Validate and append; returns the stored schedule.
pub fn insert(file: &mut ScheduleFile, new: NewSchedule, now_ms: u64) -> Result<Schedule, String> {
    if file.schedules.len() >= MAX_SCHEDULES {
        return Err(format!(
            "this workspace already has {MAX_SCHEDULES} schedules"
        ));
    }
    new.timing.validate()?;
    let text = validate_text(&new.text)?;
    let next = new
        .timing
        .next_after(now_ms)
        .ok_or("that time is already in the past")?;
    let schedule = Schedule {
        id: format!("sch-{}", uuid::Uuid::new_v4().simple()),
        session_id: new.session_id,
        text,
        timing: new.timing,
        enabled: true,
        created_at_ms: now_ms,
        created_by: new.created_by,
        next_run_at_ms: Some(next),
        last_run_at_ms: None,
        last_result: None,
        extra: Map::new(),
    };
    file.schedules.push(schedule.clone());
    Ok(schedule)
}

// MARK: - Runner decision

/// What the runner knows about the bound Session at check time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetState {
    /// The Session directory is gone.
    Removed,
    /// Present but its terminal is not running.
    NotRunning,
    /// Running, but no agent is in it (a plain shell, or the agent quit):
    /// a schedule is a message TO an agent and is never typed into a shell.
    NoAgent,
    /// Running, and its agent is working, blocked on the user, or starting.
    Busy,
    /// Running and idle: safe to type into.
    Ready,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Not due, or due but the Session is busy and the wait isn't over.
    Wait,
    Deliver,
    /// Due, but the Session is stopped or its agent has quit: resume it
    /// (Resume / Resume Agent), then deliver once the agent is idle. Only
    /// for the user's own schedules — the user set it up, so bringing its
    /// agent back is the point. An agent's schedule never restarts a
    /// Session the user stopped.
    Boot,
    /// Record `reason`, advance; `disable` turns the schedule off.
    Skip {
        reason: &'static str,
        disable: bool,
    },
}

/// `creator_may_write`: for a cross-session agent schedule
/// (`Schedule::is_cross_session`), whether its creator may still write into
/// the target under the live policy (`creator_may_write`); `true` otherwise.
pub fn decide(
    schedule: &Schedule,
    now_ms: u64,
    target: TargetState,
    creator_may_write: bool,
) -> Decision {
    if !schedule.enabled {
        return Decision::Wait;
    }
    // A removed Session can never receive it: turn it off right away.
    if target == TargetState::Removed {
        return Decision::Skip {
            reason: "skipped: session removed",
            disable: true,
        };
    }
    let Some(next) = schedule.next_run_at_ms else {
        return Decision::Wait;
    };
    if next > now_ms {
        return Decision::Wait;
    }
    let overdue = now_ms - next;
    match target {
        TargetState::Removed => unreachable!("handled above"),
        _ if overdue > CATCH_UP_WINDOW_MS => Decision::Skip {
            reason: "skipped: missed while the Host was off",
            disable: false,
        },
        // Not disabled: re-granting access resumes it.
        _ if !creator_may_write => Decision::Skip {
            reason: "skipped: write access revoked",
            disable: false,
        },
        TargetState::NotRunning if !schedule.is_user_created() => Decision::Skip {
            reason: "skipped: session stopped",
            disable: false,
        },
        TargetState::NoAgent if !schedule.is_user_created() && overdue <= NO_AGENT_GRACE_MS => {
            Decision::Wait
        }
        TargetState::NoAgent if !schedule.is_user_created() => Decision::Skip {
            reason: "skipped: no agent running",
            disable: false,
        },
        TargetState::NotRunning | TargetState::NoAgent => Decision::Boot,
        TargetState::Busy if overdue > BUSY_GIVE_UP_MS => Decision::Skip {
            reason: "skipped: session stayed busy",
            disable: false,
        },
        TargetState::Busy => Decision::Wait,
        TargetState::Ready => Decision::Deliver,
    }
}

/// Record a run outcome and advance to the next occurrence. A `once`
/// schedule (no next) turns itself off.
pub fn record_outcome(
    schedule: &mut Schedule,
    now_ms: u64,
    result: &str,
    delivered: bool,
    disable: bool,
) {
    if delivered {
        schedule.last_run_at_ms = Some(now_ms);
    }
    schedule.last_result = Some(result.to_string());
    schedule.next_run_at_ms = schedule.timing.next_after(now_ms);
    if disable || schedule.next_run_at_ms.is_none() {
        schedule.enabled = false;
    }
}

/// Whether a cross-session agent schedule's creator may still write into
/// its target under the live write policy, answered without prompting (an
/// Ask without a remembered approval is "no"). `true` for the user's
/// schedules and an agent's schedules on its own Session.
pub fn creator_may_write(schedule: &Schedule) -> bool {
    if !schedule.is_cross_session() {
        return true;
    }
    schedule.creator_session_id().is_some_and(|creator| {
        crate::mcp_host::session_write_allowed_without_prompt(creator, &schedule.session_id)
    })
}

/// The provenance header, so the agent never mistakes it for the user —
/// and, for another agent's schedule, names that agent.
pub fn envelope(schedule: &Schedule) -> String {
    if schedule.is_cross_session() {
        let creator = match schedule.creator_session_id() {
            Some(id) => format!("id:{id}"),
            None if schedule.created_by.is_empty() => "unknown".to_string(),
            None => schedule.created_by.clone(),
        };
        return format!(
            "[scheduled message from {creator}, id:{}, {}]",
            schedule.id,
            schedule.timing.describe()
        );
    }
    format!(
        "[scheduled message, id:{}, {}]",
        schedule.id,
        schedule.timing.describe()
    )
}

/// The exact bytes `deliver` types (before the Enter): the header line and
/// the text, or a bare slash command when `Schedule::may_type_bare`.
pub fn delivery_body(schedule: &Schedule) -> String {
    let text = crate::session_input::sanitize_paste_text(&schedule.text);
    if is_slash_command(&text) && schedule.may_type_bare() {
        text
    } else {
        format!("{}\n{}", envelope(schedule), text)
    }
}

/// Type the schedule's message to the agent in its Session and press Enter
/// — the same terminal recipe as `sessions.send_text`. Callers own the
/// due/ready decision (`TargetState::Ready` means an agent is there); this
/// is the effect.
pub fn deliver(schedule: &Schedule) -> Result<(), String> {
    if !session_id_is_valid(&schedule.session_id) {
        return Err("invalid session id".into());
    }
    let body = delivery_body(schedule);
    crate::session_input::deliver_sanitized_text(&schedule.session_id, &body, true)
}

/// Whether an observed runtime names an agent (not a shell or App).
/// Observations carry the runtime's short name (`claude`, the catalog's
/// legacy slug), not its descriptor id (`com.anthropic.claude-code`);
/// either is accepted.
pub fn runtime_is_agent(runtime_id: &str) -> bool {
    let catalog = crate::runtime_catalog::builtin_runtime_catalog();
    catalog
        .by_legacy_slug(runtime_id)
        .or_else(|| catalog.by_id(runtime_id))
        .is_some_and(|runtime| runtime.display.kind == crate::runtime_catalog::RuntimeKind::Agent)
}

/// Schedules message an agent, so the target must be an agent Session:
/// launched as one, or with one running in it now. A plain terminal is
/// refused — a schedule is never a way to run shell commands.
pub fn require_agent_session(session_id: &str) -> Result<(), String> {
    let manifest = crate::session_host::load_manifest(session_id)
        .ok_or_else(|| "unknown session".to_string())?;
    let running_agent =
        crate::session_host::active_runtime_id(&manifest).is_some_and(runtime_is_agent);
    let launched_agent = manifest
        .session
        .command
        .split_whitespace()
        .next()
        .and_then(|program| program.rsplit('/').next())
        .and_then(|alias| {
            crate::runtime_catalog::builtin_runtime_catalog()
                .by_command_alias_for_current_platform(alias)
        })
        .is_some_and(|runtime| runtime.display.kind == crate::runtime_catalog::RuntimeKind::Agent);
    if running_agent || launched_agent {
        Ok(())
    } else {
        Err("schedules send a message to an agent, and no agent runs in that session".into())
    }
}

/// A message that IS a command for the agent (`/loop 5m …`, `/compact`):
/// the header line in front would turn it into ordinary prompt text, so it
/// is typed bare.
pub fn is_slash_command(text: &str) -> bool {
    text.trim_start().starts_with('/')
}

/// JSON for MCP / CLI listings: stored fields plus readable times.
pub fn summary_json(schedule: &Schedule) -> Value {
    serde_json::json!({
        "id": schedule.id,
        "session_id": schedule.session_id,
        "text": schedule.text,
        "when": schedule.timing.describe(),
        "timing": schedule.timing,
        "enabled": schedule.enabled,
        "created_by": schedule.created_by,
        "next_run": schedule.next_run_at_ms.filter(|_| schedule.enabled).map(format_local),
        "last_run": schedule.last_run_at_ms.map(format_local),
        "last_result": schedule.last_result,
    })
}

// MARK: - Host protocol (capabilities `schedules.read` / `schedules.set`)
//
// Shared by both Host kinds (`unpeel serve` /mobile and the SSH/disk
// gateway) so Controllers get identical semantics. Controllers are the user
// (owner-equivalent pairings), so their schedules are `created_by: "user"`.

/// One schedule in Controller wire form (camelCase, Unix ms).
pub fn wire_json(schedule: &Schedule) -> Value {
    serde_json::json!({
        "id": schedule.id,
        "sessionID": schedule.session_id,
        "text": schedule.text,
        "when": schedule.timing.describe(),
        "timing": schedule.timing,
        "enabled": schedule.enabled,
        "createdBy": schedule.created_by,
        "nextRunAtUnixMs": schedule.next_run_at_ms,
        "lastRunAtUnixMs": schedule.last_run_at_ms,
        "lastResult": schedule.last_result,
    })
}

/// The bootstrap `schedules` array. A missing or unreadable file is an
/// empty list here: bootstrap must never fail over it.
pub fn bootstrap_json() -> Value {
    Value::Array(
        load()
            .map(|file| file.schedules.iter().map(wire_json).collect())
            .unwrap_or_default(),
    )
}

/// `GET /mobile/schedules`.
pub fn list_response() -> (u16, Value) {
    match load() {
        Ok(file) => (
            200,
            serde_json::json!({
                "schedules": file.schedules.iter().map(wire_json).collect::<Vec<_>>()
            }),
        ),
        Err(error) => (500, serde_json::json!({ "error": error })),
    }
}

fn wire_spec(body: &Value) -> TimingSpec {
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let minutes = |key: &str| {
        body.get(key)
            .and_then(Value::as_u64)
            .map(|value| value.min(u64::from(u32::MAX)) as u32)
    };
    TimingSpec {
        time: text("time"),
        weekdays: body
            .get("weekdays")
            .and_then(Value::as_array)
            .map(|days| {
                days.iter()
                    .filter_map(|day| match day {
                        Value::String(text) => Some(text.clone()),
                        Value::Number(number) => Some(number.to_string()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        every_minutes: minutes("everyMinutes"),
        at: text("at"),
        in_minutes: minutes("inMinutes"),
    }
}

/// `POST /mobile/schedules`: `{action: create|pause|resume|runNow|remove, …}`.
/// Everything is validated before the file is touched; the response carries
/// the full list so a Controller can render without a second read.
pub fn controller_response(body: &Value) -> (u16, Value) {
    let bad = |message: &str| (400, serde_json::json!({ "error": message }));
    let Some(action) = body.get("action").and_then(Value::as_str) else {
        return bad("missing action");
    };
    let now = now_ms();
    let outcome: Result<Schedule, (u16, String)> = match action {
        "create" => {
            let Some(session_id) = body
                .get("sessionID")
                .and_then(Value::as_str)
                .filter(|id| crate::controller_api::valid_session_id(id))
            else {
                return bad("missing or invalid sessionID");
            };
            let text = match validate_text(body.get("text").and_then(Value::as_str).unwrap_or("")) {
                Ok(text) => text,
                Err(error) => return bad(&error),
            };
            let timing = match wire_spec(body).resolve(now) {
                Ok(timing) => timing,
                Err(error) => return bad(&error),
            };
            if !crate::session_host::session_dir(session_id).is_dir() {
                return (404, serde_json::json!({ "error": "unknown session" }));
            }
            if let Err(error) = require_agent_session(session_id) {
                return (409, serde_json::json!({ "error": error }));
            }
            edit(|file| {
                insert(
                    file,
                    NewSchedule {
                        session_id: session_id.to_string(),
                        text,
                        timing,
                        created_by: "user".into(),
                    },
                    now,
                )
            })
            .map_err(|error| (409, error))
        }
        "pause" | "resume" | "runNow" | "remove" => {
            let Some(id) = body.get("scheduleID").and_then(Value::as_str) else {
                return bad("missing scheduleID");
            };
            edit(|file| {
                let index = file
                    .schedules
                    .iter()
                    .position(|schedule| schedule.id == id)
                    .ok_or_else(|| "unknown schedule".to_string())?;
                if action == "remove" {
                    return Ok(file.schedules.remove(index));
                }
                let schedule = &mut file.schedules[index];
                match action {
                    "pause" => schedule.enabled = false,
                    "resume" => {
                        schedule.next_run_at_ms = schedule.timing.next_after(now);
                        if schedule.next_run_at_ms.is_none() {
                            return Err("that schedule's time has passed".into());
                        }
                        schedule.enabled = true;
                    }
                    _ => {
                        // Due now: the worker delivers it within one check,
                        // once the Session is idle.
                        schedule.enabled = true;
                        schedule.next_run_at_ms = Some(now);
                    }
                }
                Ok(schedule.clone())
            })
            .map_err(|error| {
                if error == "unknown schedule" {
                    (404, error)
                } else {
                    (409, error)
                }
            })
        }
        _ => return bad("unknown action"),
    };
    match outcome {
        Ok(schedule) => {
            let (_, list) = list_response();
            (
                200,
                serde_json::json!({
                    "ok": true,
                    "schedule": wire_json(&schedule),
                    "schedules": list.get("schedules").cloned().unwrap_or_default(),
                }),
            )
        }
        Err((status, error)) => (status, serde_json::json!({ "error": error })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule(timing: Timing, next: u64) -> Schedule {
        Schedule {
            id: "sch-test".into(),
            session_id: "s".into(),
            text: "hello".into(),
            timing,
            enabled: true,
            created_at_ms: 0,
            created_by: "user".into(),
            next_run_at_ms: Some(next),
            last_run_at_ms: None,
            last_result: None,
            extra: Map::new(),
        }
    }

    #[test]
    fn daily_next_run_is_the_next_local_occurrence_on_an_allowed_day() {
        let now = parse_local_datetime("2026-12-14 10:00").unwrap(); // a Monday
        let daily = Timing::Daily {
            hour: 9,
            minute: 5,
            weekdays: vec![],
        };
        assert_eq!(
            format_local(daily.next_after(now).unwrap()),
            "2026-12-15 09:05"
        );
        let later_today = Timing::Daily {
            hour: 18,
            minute: 30,
            weekdays: vec![],
        };
        assert_eq!(
            format_local(later_today.next_after(now).unwrap()),
            "2026-12-14 18:30"
        );
        let weekend = Timing::Daily {
            hour: 9,
            minute: 0,
            weekdays: vec![6, 7],
        };
        assert_eq!(
            format_local(weekend.next_after(now).unwrap()),
            "2026-12-19 09:00"
        );
    }

    #[test]
    fn describe_reads_naturally() {
        assert_eq!(
            Timing::Daily {
                hour: 9,
                minute: 5,
                weekdays: vec![]
            }
            .describe(),
            "daily 09:05"
        );
        assert_eq!(
            Timing::Daily {
                hour: 9,
                minute: 5,
                weekdays: vec![5, 1, 2, 3, 4]
            }
            .describe(),
            "Mon–Fri 09:05"
        );
        assert_eq!(Timing::Interval { minutes: 120 }.describe(), "every 2 h");
        assert_eq!(Timing::Interval { minutes: 30 }.describe(), "every 30 min");
    }

    #[test]
    fn validation_rejects_tiny_intervals_bad_days_and_past_once() {
        assert!(Timing::Interval { minutes: 1 }.validate().is_err());
        assert!(Timing::Daily {
            hour: 9,
            minute: 0,
            weekdays: vec![0]
        }
        .validate()
        .is_err());
        let mut file = ScheduleFile::default();
        let past = NewSchedule {
            session_id: "s".into(),
            text: "x".into(),
            timing: Timing::Once { at_ms: 1_000 },
            created_by: "user".into(),
        };
        assert!(insert(&mut file, past, 2_000).is_err());
        let empty = NewSchedule {
            session_id: "s".into(),
            text: "   ".into(),
            timing: Timing::Interval { minutes: 10 },
            created_by: "user".into(),
        };
        assert!(insert(&mut file, empty, 0).is_err());
    }

    #[test]
    fn runner_decisions_follow_the_design_table() {
        let hour = 60 * 60 * 1000;
        let s = schedule(Timing::Interval { minutes: 60 }, 10 * hour);
        let at = |offset: u64| 10 * hour + offset;
        assert_eq!(
            decide(&s, 10 * hour - 1, TargetState::Ready, true),
            Decision::Wait
        );
        assert_eq!(
            decide(&s, at(0), TargetState::Ready, true),
            Decision::Deliver
        );
        assert_eq!(
            decide(&s, at(5_000), TargetState::Busy, true),
            Decision::Wait
        );
        assert!(matches!(
            decide(&s, at(2 * hour), TargetState::Busy, true),
            Decision::Skip {
                reason: "skipped: session stayed busy",
                ..
            }
        ));
        // Stopped, or the agent quit: bring it back first (the runner
        // resumes, then delivers once idle; a plain shell is never typed into).
        assert_eq!(
            decide(&s, at(0), TargetState::NotRunning, true),
            Decision::Boot
        );
        assert_eq!(
            decide(&s, at(0), TargetState::NoAgent, true),
            Decision::Boot
        );
        assert!(matches!(
            decide(&s, at(0), TargetState::Removed, true),
            Decision::Skip { disable: true, .. }
        ));
        // ...even long before it is due.
        assert!(matches!(
            decide(&s, 0, TargetState::Removed, true),
            Decision::Skip { disable: true, .. }
        ));
        // Host was off for a day: skip rather than deliver something stale.
        assert!(matches!(
            decide(&s, at(24 * hour), TargetState::Ready, true),
            Decision::Skip {
                reason: "skipped: missed while the Host was off",
                ..
            }
        ));
        // ...but a short outage catches up once.
        assert_eq!(
            decide(&s, at(2 * hour), TargetState::Ready, true),
            Decision::Deliver
        );
        let mut off = s.clone();
        off.enabled = false;
        assert_eq!(
            decide(&off, at(0), TargetState::Ready, true),
            Decision::Wait
        );
    }

    #[test]
    fn once_disables_itself_after_running() {
        let mut s = schedule(Timing::Once { at_ms: 5_000 }, 5_000);
        record_outcome(&mut s, 5_000, "delivered", true, false);
        assert!(!s.enabled);
        assert_eq!(s.next_run_at_ms, None);
        assert_eq!(s.last_run_at_ms, Some(5_000));
    }

    #[test]
    fn storage_round_trips_and_keeps_unknown_keys() {
        let dir = std::env::temp_dir().join(format!("unpeel-sch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        std::fs::write(
            &path,
            br#"{"version":1,"future":true,"schedules":[{"id":"a","session_id":"s","text":"t","timing":{"kind":"interval","minutes":10},"colour":"red"}]}"#,
        )
        .unwrap();
        edit_at(&path, |file| {
            file.schedules[0].enabled = false;
            Ok(())
        })
        .unwrap();
        let raw: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["future"], true);
        assert_eq!(raw["schedules"][0]["colour"], "red");
        assert_eq!(raw["schedules"][0]["enabled"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slash_commands_skip_the_header() {
        assert!(is_slash_command("/loop 5m check the deploy"));
        assert!(is_slash_command("  /compact"));
        assert!(!is_slash_command("check /var/log"));
        assert!(!is_slash_command("[note] /x"));
    }

    #[test]
    fn observed_agents_count_as_agents() {
        // What the Host records for a running agent is its short name.
        for observed in ["claude", "codex", "gemini"] {
            assert!(runtime_is_agent(observed), "{observed}");
        }
        assert!(runtime_is_agent("com.anthropic.claude-code"));
        assert!(!runtime_is_agent("zsh"));
        assert!(!runtime_is_agent(""));
    }

    #[test]
    fn only_user_schedules_resume_a_stopped_session() {
        let s = schedule(Timing::Interval { minutes: 60 }, 1_000);
        assert_eq!(
            decide(&s, 1_000, TargetState::NotRunning, true),
            Decision::Boot
        );
        let mut own = s.clone();
        own.created_by = "session:s".into();
        assert_eq!(
            decide(&own, 1_000, TargetState::NotRunning, true),
            Decision::Skip {
                reason: "skipped: session stopped",
                disable: false
            }
        );
        // A moment with no agent seen waits for it to be seen again; only a
        // lasting absence skips.
        assert_eq!(
            decide(&own, 1_000, TargetState::NoAgent, true),
            Decision::Wait
        );
        assert_eq!(
            decide(&own, 1_000 + NO_AGENT_GRACE_MS, TargetState::NoAgent, true),
            Decision::Wait
        );
        assert_eq!(
            decide(&own, 1_001 + NO_AGENT_GRACE_MS, TargetState::NoAgent, true),
            Decision::Skip {
                reason: "skipped: no agent running",
                disable: false
            }
        );
        // Seen again within the grace: delivered.
        assert_eq!(
            decide(
                &own,
                1_000 + NO_AGENT_GRACE_MS / 2,
                TargetState::Ready,
                true
            ),
            Decision::Deliver
        );
        // Unknown provenance fails closed too.
        let mut legacy = s.clone();
        legacy.created_by = String::new();
        assert!(matches!(
            decide(&legacy, 1_000, TargetState::NotRunning, true),
            Decision::Skip { disable: false, .. }
        ));
        // A running, idle agent still gets its own reminder.
        assert_eq!(
            decide(&own, 1_000, TargetState::Ready, true),
            Decision::Deliver
        );
    }

    #[test]
    fn revoked_write_access_skips_without_disabling() {
        let mut s = schedule(Timing::Interval { minutes: 60 }, 1_000);
        s.created_by = "session:other".into();
        assert!(s.is_cross_session());
        assert_eq!(
            decide(&s, 1_000, TargetState::Ready, false),
            Decision::Skip {
                reason: "skipped: write access revoked",
                disable: false
            }
        );
        assert_eq!(
            decide(&s, 1_000, TargetState::Ready, true),
            Decision::Deliver
        );
        // Not due: nothing to record.
        assert_eq!(decide(&s, 999, TargetState::Ready, false), Decision::Wait);
    }

    #[test]
    fn creator_access_is_only_consulted_for_cross_session_schedules() {
        let mut s = schedule(Timing::Interval { minutes: 60 }, 1_000);
        assert!(creator_may_write(&s));
        s.created_by = "session:s".into();
        assert!(!s.is_cross_session());
        assert!(creator_may_write(&s));
        s.created_by = "session:".into();
        assert!(s.is_cross_session());
        assert_eq!(s.creator_session_id(), None);
        assert!(!creator_may_write(&s));
    }

    #[test]
    fn envelope_names_another_agent_and_headers_its_slash_commands() {
        let mut s = schedule(Timing::Interval { minutes: 30 }, 1_000);
        s.text = "/compact".into();
        assert_eq!(delivery_body(&s), "/compact");
        s.created_by = "session:s".into();
        assert_eq!(delivery_body(&s), "/compact");
        s.created_by = "session:peer".into();
        assert_eq!(
            delivery_body(&s),
            "[scheduled message from id:peer, id:sch-test, every 30 min]\n/compact"
        );
        s.text = "check the deploy".into();
        s.created_by = "user".into();
        assert_eq!(
            delivery_body(&s),
            "[scheduled message, id:sch-test, every 30 min]\ncheck the deploy"
        );
    }

    #[test]
    fn describe_never_panics_on_hand_edited_weekdays() {
        let odd = Timing::Daily {
            hour: 9,
            minute: 0,
            weekdays: vec![0, 8, 2],
        };
        assert_eq!(odd.describe(), "?,Tue,? 09:00");
    }

    #[test]
    fn invalid_entries_are_hidden_from_readers_but_kept_in_the_file() {
        let dir = std::env::temp_dir().join(format!("unpeel-sch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        let raw = br#"{"version":1,"schedules":[
            {"id":"bad-day","session_id":"s","text":"t","timing":{"kind":"daily","hour":9,"minute":0,"weekdays":[0]}},
            {"id":"bad-id","session_id":"../x","text":"t","timing":{"kind":"interval","minutes":10}},
            {"id":"bad-interval","session_id":"s","text":"t","timing":{"kind":"interval","minutes":0}},
            {"id":"ok","session_id":"s","text":"t","timing":{"kind":"interval","minutes":10}}]}"#;
        std::fs::write(&path, raw).unwrap();
        let mut view = load_at(&path).unwrap();
        view.schedules
            .retain(|schedule| schedule.validate().is_ok());
        let ids: Vec<&str> = view.schedules.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["ok"]);
        // Loading never rewrote the file.
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        // And an ordinary edit keeps the invalid entries verbatim.
        edit_at(&path, |file| {
            file.schedules.retain(|s| s.id != "ok");
            Ok(())
        })
        .unwrap();
        assert_eq!(load_at(&path).unwrap().schedules.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_rewrites_bound_session_and_agent_creator() {
        let dir = std::env::temp_dir().join(format!("unpeel-sch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        // Missing file: nothing to do, nothing created.
        assert!(!rewrite_session_references_at(&path, "old", "new").unwrap());
        assert!(!path.exists());
        std::fs::write(
            &path,
            br#"{"version":1,"schedules":[
            {"id":"a","session_id":"old","text":"t","timing":{"kind":"interval","minutes":10},"created_by":"session:old"},
            {"id":"b","session_id":"peer","text":"t","timing":{"kind":"interval","minutes":10},"created_by":"session:old"},
            {"id":"c","session_id":"peer","text":"t","timing":{"kind":"interval","minutes":10},"created_by":"user"}]}"#,
        )
        .unwrap();
        assert!(rewrite_session_references_at(&path, "old", "new").unwrap());
        let file = load_at(&path).unwrap();
        assert_eq!(file.schedules[0].session_id, "new");
        assert_eq!(file.schedules[0].created_by, "session:new");
        assert_eq!(file.schedules[1].session_id, "peer");
        assert_eq!(file.schedules[1].created_by, "session:new");
        assert_eq!(file.schedules[2].created_by, "user");
        assert!(!rewrite_session_references_at(&path, "old", "new").unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
