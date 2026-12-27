//! The hidden helper's command line (Linux and Windows): `openchef __sandbox --policy
//! <json> -- CMD…`. `wrap` builds it; the helper parses it back.

use std::ffi::OsString;
use std::path::Path;

use openchef_procs::Spec;

use crate::{Error, HELPER_COMMAND, Policy};

/// The helper's flag for the run that only opens the policy's paths (Windows, #717).
#[cfg(windows)]
pub(crate) const PREPARE: &str = "--prepare";

/// `spec` rewritten to run through `helper` with `policy`.
pub(crate) fn spec(policy: &Policy, spec: Spec, helper: &Path) -> Result<Spec, Error> {
    let json = serde_json::to_string(policy).map_err(|e| Error::Policy(e.to_string()))?;
    let mut args: Vec<OsString> = vec![
        HELPER_COMMAND.into(),
        "--policy".into(),
        json.into(),
        "--".into(),
        spec.program.into_os_string(),
    ];
    args.extend(spec.args);
    Ok(Spec {
        program: helper.to_path_buf(),
        args,
        ..spec
    })
}

/// Parses `--policy <json> -- CMD…`, with the policy canonical.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse(args: &[OsString]) -> Result<(Policy, &[OsString]), Error> {
    let (policy, cmd) = parse_raw(args)?;
    Ok((policy.canonical()?, cmd))
}

/// Parses `--policy <json> -- CMD…`, with the policy as sent.
pub(crate) fn parse_raw(args: &[OsString]) -> Result<(Policy, &[OsString]), Error> {
    let usage = || Error::Helper("usage: __sandbox --policy <json> -- CMD [ARGS]...".into());
    let [flag, json, dashes, cmd @ ..] = args else {
        return Err(usage());
    };
    if flag != "--policy" || dashes != "--" || cmd.is_empty() {
        return Err(usage());
    }
    let json = json.to_str().ok_or_else(usage)?;
    let policy: Policy =
        serde_json::from_str(json).map_err(|e| Error::Helper(format!("policy: {e}")))?;
    Ok((policy, cmd))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use openchef_procs::{Spec, Stderr};

    use super::{parse, spec};
    use crate::Policy;

    /// An absolute path on this platform.
    fn abs(p: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!("C:{p}"))
        } else {
            PathBuf::from(p)
        }
    }

    #[test]
    fn helper_arguments() {
        let given = Policy {
            home: abs("/h"),
            ..Policy::default()
        };
        let json = serde_json::to_string(&given).unwrap_or_else(|e| panic!("{e}"));
        let args: Vec<OsString> = ["--policy", &json, "--", "/bin/true", "x"]
            .iter()
            .map(OsString::from)
            .collect();
        let (policy, cmd) = parse(&args).unwrap_or_else(|e| panic!("{e}"));
        // Parsing canonicalizes (a verbatim `\\?\C:\h` on Windows).
        assert_eq!(policy, given.canonical().unwrap_or_else(|e| panic!("{e}")));
        assert_eq!(cmd, [OsString::from("/bin/true"), OsString::from("x")]);
        assert!(parse(&args[..3]).is_err(), "no command");
        assert!(parse(&[OsString::from("--x")]).is_err());
    }

    #[test]
    fn spec_round_trips() {
        let policy = Policy {
            home: abs("/h"),
            writable: vec![abs("/h/ws")],
            ..Policy::default()
        };
        let s = Spec {
            program: abs("/bin/agent"),
            args: vec!["--x".into()],
            dir: Some(abs("/h/ws")),
            env: Vec::new(),
            stderr: Stderr::Discard,
        };
        let w = spec(&policy, s, Path::new("helper")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(w.program, PathBuf::from("helper"));
        assert_eq!(w.args[0], OsString::from(crate::HELPER_COMMAND));
        let (back, cmd) = parse(&w.args[1..]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(back, policy.canonical().unwrap_or_else(|e| panic!("{e}")));
        assert_eq!(
            cmd,
            [abs("/bin/agent").into_os_string(), OsString::from("--x")]
        );
        assert_eq!(w.dir, Some(abs("/h/ws")));
    }
}
