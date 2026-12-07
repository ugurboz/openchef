//! Keeps the machine from idle-sleeping while unattended work runs (§21.1).
//!
//! - macOS: a supervised `caffeinate -i -w <daemon pid>`; it also exits on its own when
//!   the daemon dies.
//! - Linux: a supervised `systemd-inhibit --what=idle:sleep … cat`. `cat` reads the
//!   helper's stdin pipe, so it ends with the daemon even where the kernel's
//!   parent-death signal only reaches `systemd-inhibit` (D-050).
//! - Windows: `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` on a
//!   dedicated thread; Windows drops the request when that thread or the daemon ends.
//!
//! Helpers run in their own kill domain like any agent process, so none can outlive
//! the daemon.

use serde::Serialize;

use crate::{Error, Identity};

/// What keeps this machine awake during unattended tasks and what still sleeps it
/// (`openchef doctor`, §21.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AwakeCheck {
    /// Whether keep-awake works here.
    pub available: bool,
    /// How the machine is kept awake, or why it cannot be.
    pub mechanism: String,
    /// Conditions that still put the machine to sleep during an unattended task.
    pub still_sleeps: Vec<String>,
}

/// Holds the machine awake until it is dropped or released.
#[derive(Debug)]
pub struct AwakeGuard {
    inner: os::Hold,
}

impl AwakeGuard {
    /// The helper process keeping the machine awake; `None` where no helper runs
    /// (Windows).
    #[must_use]
    pub fn helper(&self) -> Option<Identity> {
        self.inner.helper()
    }

    /// Why the guard stopped keeping the machine awake on its own (the helper exited),
    /// or `None` while it still holds.
    #[must_use]
    pub fn ended(&self) -> Option<String> {
        self.inner.ended()
    }

    /// Lets the machine sleep again and reports whether the hold was still in place.
    /// Dropping the guard does the same without the report.
    pub fn release(self) -> Result<(), Error> {
        self.inner.release()
    }
}

/// Keeps the machine from idle-sleeping until the returned guard is dropped.
pub fn keep_awake() -> Result<AwakeGuard, Error> {
    Ok(AwakeGuard {
        inner: os::Hold::start()?,
    })
}

/// What keeps this machine awake and what still sleeps it.
#[must_use]
pub fn check() -> AwakeCheck {
    os::check()
}

/// A program's absolute path from `PATH`.
#[cfg(target_os = "linux")]
fn find_program(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod helper {
    //! A supervised helper process that holds the machine awake while it runs.

    use std::ffi::OsString;
    use std::path::PathBuf;

    use crate::{Error, Exit, Identity, Process, Spec, Stderr};

    #[derive(Debug)]
    pub(super) struct Helper {
        process: Process,
    }

    impl Helper {
        pub(super) fn start(
            program: PathBuf,
            args: Vec<OsString>,
            env: Vec<(OsString, OsString)>,
        ) -> Result<Self, Error> {
            let process = Process::start(Spec {
                program,
                args,
                dir: None,
                env,
                stderr: Stderr::Discard,
            })?;
            Ok(Self { process })
        }

        pub(super) fn helper(&self) -> Identity {
            self.process.identity()
        }

        pub(super) fn ended(&self) -> Option<String> {
            self.process.exit().map(|exit| match exit {
                Exit::Status(status) => format!("keep-awake helper exited: {status}"),
                Exit::WaitFailed(why) => format!("keep-awake helper lost: {why}"),
            })
        }

        pub(super) fn release(self) -> Result<(), Error> {
            match self.ended() {
                Some(reason) => Err(Error::KeepAwake { reason }),
                // Dropping the process closes its stdin and kills its kill domain.
                None => Ok(()),
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod os {
    use std::path::Path;

    use super::AwakeCheck;
    use super::helper::Helper;
    use crate::{Error, Identity};

    const CAFFEINATE: &str = "/usr/bin/caffeinate";

    #[derive(Debug)]
    pub(super) struct Hold(Helper);

    impl Hold {
        pub(super) fn start() -> Result<Self, Error> {
            if !Path::new(CAFFEINATE).is_file() {
                return Err(Error::KeepAwake {
                    reason: format!("{CAFFEINATE} not found"),
                });
            }
            // `-i` prevents idle sleep; `-w` ends caffeinate with the daemon as well.
            let args = vec![
                "-i".into(),
                "-w".into(),
                std::process::id().to_string().into(),
            ];
            Ok(Self(Helper::start(CAFFEINATE.into(), args, Vec::new())?))
        }

        // Windows has no helper, so the signature is optional everywhere.
        #[allow(clippy::unnecessary_wraps)]
        pub(super) fn helper(&self) -> Option<Identity> {
            Some(self.0.helper())
        }

        pub(super) fn ended(&self) -> Option<String> {
            self.0.ended()
        }

        pub(super) fn release(self) -> Result<(), Error> {
            self.0.release()
        }
    }

    pub(super) fn check() -> AwakeCheck {
        let available = Path::new(CAFFEINATE).is_file();
        let mut still_sleeps = vec![
            "closing the lid, unless the Mac is on power with an external display".to_owned(),
            "choosing Sleep or pressing the power button".to_owned(),
        ];
        if !available {
            still_sleeps.insert(0, format!("idle sleep: {CAFFEINATE} was not found"));
        }
        AwakeCheck {
            available,
            mechanism: "caffeinate -i".to_owned(),
            still_sleeps,
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::ffi::OsString;

    use super::helper::Helper;
    use super::{AwakeCheck, find_program};
    use crate::{Error, Identity};

    const INHIBIT: &str = "systemd-inhibit";

    #[derive(Debug)]
    pub(super) struct Hold(Helper);

    impl Hold {
        pub(super) fn start() -> Result<Self, Error> {
            let inhibit = find_program(INHIBIT).ok_or_else(|| Error::KeepAwake {
                reason: format!("{INHIBIT} not found on PATH"),
            })?;
            let cat = find_program("cat").ok_or_else(|| Error::KeepAwake {
                reason: "cat not found on PATH".to_owned(),
            })?;
            let args: Vec<OsString> = vec![
                "--what=idle:sleep".into(),
                "--who=OpenChef".into(),
                "--why=an unattended task is running".into(),
                "--mode=block".into(),
                // Reads the helper's stdin until the daemon closes it or dies (D-050).
                cat.into(),
            ];
            // logind is reached over the system bus; nothing else is needed.
            let env = ["PATH", "DBUS_SYSTEM_BUS_ADDRESS"]
                .into_iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (OsString::from(k), v)))
                .collect();
            Ok(Self(Helper::start(inhibit, args, env)?))
        }

        // Windows has no helper, so the signature is optional everywhere.
        #[allow(clippy::unnecessary_wraps)]
        pub(super) fn helper(&self) -> Option<Identity> {
            Some(self.0.helper())
        }

        pub(super) fn ended(&self) -> Option<String> {
            self.0.ended()
        }

        pub(super) fn release(self) -> Result<(), Error> {
            self.0.release()
        }
    }

    pub(super) fn check() -> AwakeCheck {
        let available = find_program(INHIBIT).is_some();
        let mut still_sleeps =
            vec!["closing the lid, unless logind sets LidSwitchIgnoreInhibited=no".to_owned()];
        if !available {
            still_sleeps.insert(0, format!("idle sleep: {INHIBIT} was not found on PATH"));
        }
        AwakeCheck {
            available,
            mechanism: "systemd-inhibit --what=idle:sleep".to_owned(),
            still_sleeps,
        }
    }
}

#[cfg(windows)]
mod os {
    //! The execution state belongs to the thread that set it, so one thread sets it,
    //! waits for the release and clears it.

    use std::sync::mpsc;
    use std::thread::{self, JoinHandle};

    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, EXECUTION_STATE, SetThreadExecutionState,
    };

    use super::AwakeCheck;
    use crate::{Error, Identity};

    #[derive(Debug)]
    pub(super) struct Hold {
        /// Dropping it wakes the thread, which clears the state and ends.
        stop: Option<mpsc::Sender<()>>,
        /// Returns the state the thread held until it cleared it.
        thread: Option<JoinHandle<EXECUTION_STATE>>,
    }

    impl Hold {
        pub(super) fn start() -> Result<Self, Error> {
            let (ready_tx, ready_rx) = mpsc::sync_channel(1);
            let (stop_tx, stop_rx) = mpsc::channel::<()>();
            let thread = thread::Builder::new()
                .name("openchef-keep-awake".to_owned())
                .spawn(move || {
                    // SAFETY: takes flags only and changes this thread's execution
                    // state; no memory is shared.
                    let set =
                        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
                    // The receiver waits in `start`; if it is gone nobody needs the reply.
                    let _replied = ready_tx.send(set != 0);
                    // Returns on release or when the guard is dropped.
                    let _released = stop_rx.recv();
                    // SAFETY: as above; returns the state this thread held until now.
                    unsafe { SetThreadExecutionState(ES_CONTINUOUS) }
                })
                .map_err(|e| Error::KeepAwake {
                    reason: format!("start the keep-awake thread: {e}"),
                })?;
            let mut hold = Self {
                stop: Some(stop_tx),
                thread: Some(thread),
            };
            match ready_rx.recv() {
                Ok(true) => Ok(hold),
                Ok(false) => {
                    hold.finish();
                    Err(Error::KeepAwake {
                        reason: "SetThreadExecutionState failed".to_owned(),
                    })
                }
                Err(_) => {
                    hold.finish();
                    Err(Error::KeepAwake {
                        reason: "the keep-awake thread ended before setting the state".to_owned(),
                    })
                }
            }
        }

        #[allow(clippy::unused_self)]
        pub(super) fn helper(&self) -> Option<Identity> {
            None
        }

        /// The thread holds until released, so the hold never ends on its own.
        #[allow(clippy::unused_self)]
        pub(super) fn ended(&self) -> Option<String> {
            None
        }

        pub(super) fn release(mut self) -> Result<(), Error> {
            match self.finish() {
                Some(held) if held & ES_SYSTEM_REQUIRED != 0 => Ok(()),
                Some(held) => Err(Error::KeepAwake {
                    reason: format!("the keep-awake thread held state {held:#x}"),
                }),
                None => Err(Error::KeepAwake {
                    reason: "the keep-awake thread ended unexpectedly".to_owned(),
                }),
            }
        }

        /// Stops the thread and returns the state it held; `None` if it panicked or was
        /// already stopped.
        fn finish(&mut self) -> Option<EXECUTION_STATE> {
            drop(self.stop.take());
            self.thread.take().and_then(|t| t.join().ok())
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            // Nothing to report from a drop; the state is cleared either way.
            let _held = self.finish();
        }
    }

    pub(super) fn check() -> AwakeCheck {
        AwakeCheck {
            available: true,
            mechanism: "SetThreadExecutionState(ES_SYSTEM_REQUIRED)".to_owned(),
            still_sleeps: vec![
                "closing the lid or pressing the power or sleep button, as Power Options set"
                    .to_owned(),
                "choosing Sleep from the Start menu".to_owned(),
            ],
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod os {
    use super::AwakeCheck;
    use crate::{Error, Identity};

    #[derive(Debug)]
    pub(super) enum Hold {}

    impl Hold {
        pub(super) fn start() -> Result<Self, Error> {
            Err(Error::KeepAwake {
                reason: "keep-awake is not supported on this platform".to_owned(),
            })
        }

        pub(super) fn helper(&self) -> Option<Identity> {
            match *self {}
        }

        pub(super) fn ended(&self) -> Option<String> {
            match *self {}
        }

        pub(super) fn release(self) -> Result<(), Error> {
            match self {}
        }
    }

    pub(super) fn check() -> AwakeCheck {
        AwakeCheck {
            available: false,
            mechanism: "none".to_owned(),
            still_sleeps: vec!["idle sleep: keep-awake is not supported here".to_owned()],
        }
    }
}
