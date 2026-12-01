//! Who may do what on the daemon socket (D-048, #45). Every daemon start draws a new
//! secret. The user's token goes to [`openchef_api::TOKEN_FILE`], readable only by the
//! user and private to agents (sandbox and rules); a task's ask-only token is handed to
//! its `mcp ask-user` server and allows nothing but questions for that task. An agent
//! that reaches the socket therefore cannot settle its own requests.

use std::path::Path;

use sha2::{Digest as _, Sha256};

use crate::Error;

/// What a connection may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Grant {
    /// Everything: the user's CLI and TUI.
    User,
    /// Only `approval/ask` for this task: an agent's `ask_user` server.
    Ask(String),
    /// Only `chef/act`: Chef's tool server (D-046).
    Chef,
}

/// This daemon's secret and the tokens derived from it.
#[derive(Clone)]
pub struct Tokens {
    secret: [u8; 32],
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tokens(…)") // never print the secret
    }
}

const USER_PREFIX: &str = "user:";
const ASK_PREFIX: &str = "ask:";
const CHEF_PREFIX: &str = "chef:";

impl Tokens {
    /// A new secret from the operating system's randomness.
    ///
    /// # Errors
    ///
    /// When the operating system has no randomness to give.
    pub fn generate() -> Result<Self, Error> {
        let mut secret = [0_u8; 32];
        getrandom::fill(&mut secret).map_err(|e| Error::Init(format!("token: {e}")))?;
        Ok(Self { secret })
    }

    /// Tokens from a fixed secret, for tests.
    #[must_use]
    pub const fn from_secret(secret: [u8; 32]) -> Self {
        Self { secret }
    }

    fn mac(&self, what: &str) -> String {
        let mut h = Sha256::new();
        h.update(self.secret);
        h.update(what.as_bytes());
        h.finalize()
            .iter()
            .fold(String::with_capacity(64), |mut hex, b| {
                use std::fmt::Write as _;
                // Writing to a String cannot fail.
                let _infallible = write!(hex, "{b:02x}");
                hex
            })
    }

    /// The user's token.
    #[must_use]
    pub fn user(&self) -> String {
        format!("{USER_PREFIX}{}", self.mac(USER_PREFIX))
    }

    /// Chef's token: its tools and nothing else.
    #[must_use]
    pub fn chef(&self) -> String {
        format!("{CHEF_PREFIX}{}", self.mac(CHEF_PREFIX))
    }

    /// The ask-only token of `task`.
    #[must_use]
    pub fn ask(&self, task: &str) -> String {
        format!(
            "{ASK_PREFIX}{task}:{}",
            self.mac(&format!("{ASK_PREFIX}{task}"))
        )
    }

    /// What `token` allows, if it is one of this daemon's.
    #[must_use]
    pub fn grant(&self, token: &str) -> Option<Grant> {
        if token.starts_with(USER_PREFIX) {
            return same(token, &self.user()).then_some(Grant::User);
        }
        if token.starts_with(CHEF_PREFIX) {
            return same(token, &self.chef()).then_some(Grant::Chef);
        }
        let rest = token.strip_prefix(ASK_PREFIX)?;
        let (task, _) = rest.rsplit_once(':')?;
        same(token, &self.ask(task)).then(|| Grant::Ask(task.to_owned()))
    }

    /// Writes the user's token to `path`, replacing an earlier daemon's, readable only
    /// by the user (mode 0600; an owner-only ACL on Windows).
    ///
    /// # Errors
    ///
    /// When the file cannot be written.
    pub fn write_user(&self, path: &Path) -> Result<(), Error> {
        use std::io::Write as _;
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(format!("remove {}", path.display()), e)),
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut f = options
            .open(path)
            .map_err(|e| Error::io(format!("create {}", path.display()), e))?;
        f.write_all(self.user().as_bytes())
            .map_err(|e| Error::io(format!("write {}", path.display()), e))?;
        // Windows: a protected DACL for the user alone, as the socket gets.
        openchef_sandbox::restrict_to_owner(path)
            .map_err(|e| Error::io("restrict token", std::io::Error::other(e)))
    }
}

/// Compares two tokens in time that does not depend on where they differ.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0_u8, |diff, (x, y)| diff | (x ^ y))
            == 0
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::{Grant, Tokens};

    #[test]
    fn tokens_grant_only_what_they_were_made_for() {
        let t = Tokens::from_secret([7; 32]);
        assert_eq!(t.grant(&t.user()), Some(Grant::User));
        assert_eq!(t.grant(&t.ask("abc123")), Some(Grant::Ask("abc123".into())));
        assert_eq!(t.grant(&t.chef()), Some(Grant::Chef));
        assert_eq!(t.grant("chef:forged"), None, "a forged Chef token");
        let other = Tokens::from_secret([8; 32]);
        assert_eq!(t.grant(&other.user()), None, "another daemon's token");
        assert_eq!(t.grant(&other.ask("abc123")), None);
        let forged = t.ask("abc123").replace("abc123", "zzz999");
        assert_eq!(t.grant(&forged), None, "an ask token is bound to its task");
        assert_eq!(t.grant(""), None);
        assert_eq!(t.grant("user:"), None);
        assert_ne!(
            t.user(),
            Tokens::generate().unwrap().user(),
            "new secret per start"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_user_token_file_is_private_and_replaced() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openchef_api::TOKEN_FILE);
        std::fs::write(&path, "old").unwrap();
        let t = Tokens::from_secret([1; 32]);
        t.write_user(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), t.user());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
