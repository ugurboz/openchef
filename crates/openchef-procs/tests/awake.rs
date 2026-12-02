//! Keep-awake starts and stops on every supported OS (§21.1, R7.3). Rust-era: no Go
//! test to port.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// The Windows test reads the system execution state through FFI.
#![allow(unsafe_code)]

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::time::{Duration, Instant};

#[cfg(any(target_os = "macos", target_os = "linux"))]
use openchef_procs::{Identity, alive};

/// Waits until the helper is gone; it is killed on drop and reaped by its supervisor.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn wait_gone(id: &Identity) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(id).unwrap() {
        assert!(Instant::now() < deadline, "helper {id:?} still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn starts_and_stops_helper() {
    let guard = openchef_procs::keep_awake().unwrap();
    let id = guard.helper().expect("a helper process");
    assert!(alive(&id).unwrap(), "helper not running");
    assert_eq!(guard.ended(), None);
    guard.release().unwrap();
    wait_gone(&id);

    // Dropping releases too.
    let guard = openchef_procs::keep_awake().unwrap();
    let id = guard.helper().expect("a helper process");
    drop(guard);
    wait_gone(&id);
}

#[cfg(target_os = "macos")]
#[test]
fn keep_awake_starts_and_stops_caffeinate() {
    assert!(openchef_procs::awake_check().available);
    starts_and_stops_helper();
}

#[cfg(target_os = "linux")]
#[test]
fn keep_awake_starts_and_stops_systemd_inhibit() {
    let check = openchef_procs::awake_check();
    if !check.available {
        // Without systemd-inhibit the daemon logs a warning and runs the task anyway.
        assert!(matches!(
            openchef_procs::keep_awake(),
            Err(openchef_procs::Error::KeepAwake { .. })
        ));
        assert!(
            check.still_sleeps[0].contains("systemd-inhibit"),
            "{check:?}"
        );
        return;
    }
    starts_and_stops_helper();
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::System::Power::{
        CallNtPowerInformation, ES_SYSTEM_REQUIRED, EXECUTION_STATE, SystemExecutionState,
    };

    /// The system's combined execution state: every thread's requests.
    fn system_state() -> EXECUTION_STATE {
        let mut state: EXECUTION_STATE = 0;
        // SAFETY: the output buffer is a valid, writable `EXECUTION_STATE` of the size
        // passed; no input buffer.
        let status = unsafe {
            CallNtPowerInformation(
                SystemExecutionState,
                std::ptr::null(),
                0,
                std::ptr::from_mut(&mut state).cast(),
                u32::try_from(size_of::<EXECUTION_STATE>()).unwrap(),
            )
        };
        assert_eq!(status, 0, "CallNtPowerInformation");
        state
    }

    #[test]
    fn keep_awake_sets_and_clears_the_execution_state() {
        let check = openchef_procs::awake_check();
        assert!(check.available, "{check:?}");
        let guard = openchef_procs::keep_awake().unwrap();
        assert_eq!(guard.helper(), None);
        assert_eq!(guard.ended(), None);
        assert_ne!(system_state() & ES_SYSTEM_REQUIRED, 0, "state not set");
        // Release checks that the thread held ES_SYSTEM_REQUIRED until it cleared it.
        guard.release().unwrap();

        // Dropping clears it too; a second guard after a drop works.
        drop(openchef_procs::keep_awake().unwrap());
        openchef_procs::keep_awake().unwrap().release().unwrap();
    }
}
