//! What ends a command early: a signal, or the deadline of `--timeout`.

use std::time::Duration;
use tokio::time::Instant;

/// How long each wait that follows a stop may take: the rest of the start,
/// the reply of the cancelled turn, and the shutdown. It is what makes
/// `--timeout` a bound on the whole run.
pub const STOP_GRACE: Duration = Duration::from_secs(10);

/// Why a command is ending early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// A signal asked the CLI to end.
    Interrupt,
    /// The time `--timeout` allows has passed.
    Timeout,
}

/// The signals and the deadline of one command, listened for once for the
/// whole run, so no signal falls between two listeners.
pub struct Stops {
    interrupts: Interrupts,
    /// When `--timeout` ends the run; `None` without one, and once it fired.
    deadline: Option<Instant>,
    /// The first stop reported.
    taken: Option<Stop>,
}

impl Stops {
    /// Starts listening. `timeout` counts from now.
    pub fn new(timeout: Option<Duration>) -> std::io::Result<Self> {
        Ok(Self {
            interrupts: Interrupts::new()?,
            deadline: timeout.map(|timeout| Instant::now() + timeout),
            taken: None,
        })
    }

    /// Waits for the next stop. The deadline fires once; after it, only
    /// signals are reported. Dropping the wait loses nothing.
    pub async fn next(&mut self) -> Stop {
        let deadline = self.deadline;
        let passed = async {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        let stop = tokio::select! {
            () = self.interrupts.next() => Stop::Interrupt,
            () = passed => {
                self.deadline = None;
                Stop::Timeout
            }
        };
        self.taken.get_or_insert(stop);
        stop
    }

    /// The first stop [`next`](Self::next) reported, if any.
    pub fn taken(&self) -> Option<Stop> {
        self.taken
    }
}

/// Ctrl-C and, on Unix, SIGTERM (on Windows, Ctrl-Break, a closed console
/// window, and system shutdown). A service manager's stop or a closed
/// console window ends the CLI as Ctrl-C does, so the listener's token file
/// is removed then too. Logoff is not listened for: Windows sends it only
/// to services, for any user's logoff. Windows ends the process a
/// few seconds after a close event, so a slow shutdown can still be cut
/// short there. SIGHUP keeps its own handling, so `nohup` still keeps the
/// CLI running.
struct Interrupts {
    #[cfg(windows)]
    ctrl_c: tokio::signal::windows::CtrlC,
    #[cfg(windows)]
    ctrl_break: tokio::signal::windows::CtrlBreak,
    #[cfg(windows)]
    ctrl_close: tokio::signal::windows::CtrlClose,
    #[cfg(windows)]
    ctrl_shutdown: tokio::signal::windows::CtrlShutdown,
    #[cfg(not(windows))]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(not(windows))]
    terminate: tokio::signal::unix::Signal,
}

impl Interrupts {
    #[cfg(windows)]
    fn new() -> std::io::Result<Self> {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_shutdown};
        Ok(Self {
            ctrl_c: ctrl_c()?,
            ctrl_break: ctrl_break()?,
            ctrl_close: ctrl_close()?,
            ctrl_shutdown: ctrl_shutdown()?,
        })
    }

    #[cfg(not(windows))]
    fn new() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    /// Waits for the next signal.
    async fn next(&mut self) {
        #[cfg(windows)]
        tokio::select! {
            _ = self.ctrl_c.recv() => {},
            _ = self.ctrl_break.recv() => {},
            _ = self.ctrl_close.recv() => {},
            _ = self.ctrl_shutdown.recv() => {},
        }
        #[cfg(not(windows))]
        tokio::select! {
            _ = self.interrupt.recv() => {},
            _ = self.terminate.recv() => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_deadline_fires_once_and_is_remembered() {
        let timeout = Duration::from_millis(50);
        let started = Instant::now();
        let mut stops = Stops::new(Some(timeout)).unwrap();
        assert_eq!(stops.taken(), None);
        assert_eq!(stops.next().await, Stop::Timeout);
        assert!(started.elapsed() >= timeout);
        assert_eq!(stops.taken(), Some(Stop::Timeout));
        // After the deadline only a signal is a stop, and none comes here.
        let again = tokio::time::timeout(Duration::from_millis(100), stops.next()).await;
        assert!(again.is_err());
    }

    #[tokio::test]
    async fn no_timeout_means_no_deadline() {
        let mut stops = Stops::new(None).unwrap();
        let waited = tokio::time::timeout(Duration::from_millis(100), stops.next()).await;
        assert!(waited.is_err());
        assert_eq!(stops.taken(), None);
    }
}
