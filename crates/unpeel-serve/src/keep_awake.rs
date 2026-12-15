//! Keep the machine from idle-sleeping while the Host has work.
//!
//! A sleeping Mac pauses the Host: phones and other Controllers disconnect,
//! running agents stop, and a browser takeover freezes. While something
//! needs the Host (an agent working or blocked on the user, a Controller
//! watching a Session, a browser takeover open) the worker holds a
//! "prevent idle system sleep" assertion, the same one `caffeinate -i`
//! takes, and drops it a little after the need ends. The display may still
//! sleep, and closing the lid still sleeps the Mac. The `keep_awake`
//! setting in `app-state.json` (default on) turns it off.

use std::process::Child;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long the assertion outlives the last need, so the Mac does not drop
/// to sleep between an agent's turns or while a person reads a reply.
const LINGER: Duration = Duration::from_secs(3 * 60);

/// How often the worker re-evaluates the need.
pub(crate) const CHECK_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct KeepAwake {
    /// Our own `caffeinate`, never reaped while held, so killing it can
    /// never hit a recycled pid.
    holder: Option<Child>,
    needed_until: Option<Instant>,
    last_check: Option<Instant>,
}

impl KeepAwake {
    /// Whether a check is due (the caller then works out `needed`).
    pub(crate) fn due(&self) -> bool {
        self.last_check
            .is_none_or(|at| at.elapsed() >= CHECK_INTERVAL)
    }

    /// Apply one evaluation. Returns a line for the trace when the hold
    /// starts or ends.
    pub(crate) fn step(&mut self, enabled: bool, needed: bool) -> Option<&'static str> {
        let now = Instant::now();
        self.last_check = Some(now);
        if !enabled {
            self.needed_until = None;
        } else if needed {
            self.needed_until = Some(now + LINGER);
        }
        let want = self.needed_until.is_some_and(|until| now < until);
        // A holder that exited on its own (killed from outside) is gone.
        if let Some(child) = self.holder.as_mut() {
            if !matches!(child.try_wait(), Ok(None)) {
                self.holder = None;
            }
        }
        match (want, self.holder.is_some()) {
            (true, false) => {
                self.holder = spawn_holder();
                self.holder
                    .is_some()
                    .then_some("keep-awake: holding the Mac awake while the Host has work")
            }
            (false, true) => {
                self.release();
                Some("keep-awake: released")
            }
            _ => None,
        }
    }

    fn release(&mut self) {
        if let Some(mut child) = self.holder.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    #[cfg(all(test, target_os = "macos"))]
    fn holding(&self) -> bool {
        self.holder.is_some()
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(target_os = "macos")]
fn spawn_holder() -> Option<Child> {
    if cfg!(test) || std::env::var_os("UNPEEL_TEST").is_some() {
        // Tests never hold a real machine awake.
        return Command::new("/bin/sleep")
            .arg("3600")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
    }
    // `-w`: the assertion also ends if this worker dies without cleanup.
    Command::new("/usr/bin/caffeinate")
        .args(["-i", "-w", &std::process::id().to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

#[cfg(not(target_os = "macos"))]
fn spawn_holder() -> Option<Child> {
    // Servers do not idle-sleep by default; nothing to hold.
    None
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn holds_while_needed_lingers_then_releases_and_honors_the_setting() {
        let mut keep = KeepAwake::default();
        assert!(keep.due());
        assert_eq!(keep.step(true, false), None, "nothing needed, nothing held");
        assert!(!keep.holding());

        assert!(keep.step(true, true).is_some());
        assert!(keep.holding());
        assert!(!keep.due(), "checks are spaced");
        assert_eq!(keep.step(true, false), None, "lingers after the need ends");
        assert!(keep.holding());

        // The linger runs out.
        keep.needed_until = Some(Instant::now() - Duration::from_secs(1));
        assert_eq!(keep.step(true, false), Some("keep-awake: released"));
        assert!(!keep.holding());

        // Off means off, even while needed, and drops a hold at once.
        assert!(keep.step(true, true).is_some());
        assert_eq!(keep.step(false, true), Some("keep-awake: released"));
        assert!(!keep.holding());
    }
}
