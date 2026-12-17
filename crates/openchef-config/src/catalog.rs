//! The models each agent CLI offers (D-092), read from the CLI itself, and which of
//! them are current: within a family (`gpt-…-luna`, `google/gemini-…-flash`) only the
//! newest version is, so Chef never picks an old model by default. Claude Code's
//! aliases always name its newest models.

use std::path::Path;
use std::time::Duration;

use crate::doctor::Runner;
use crate::model::Runtime;

/// Claude Code's model aliases: each resolves to the newest model of its kind.
const CLAUDE_ALIASES: &[&str] = &["opus", "sonnet", "haiku"];

/// The command that lists `runtime`'s models; `None` when they are fixed.
#[must_use]
pub const fn list_args(runtime: Runtime) -> Option<&'static [&'static str]> {
    match runtime {
        // An ACP agent's models come from its session (D-095), not a command.
        Runtime::Claude | Runtime::Acp => None,
        Runtime::Codex => Some(&["debug", "models"]),
        Runtime::Agy | Runtime::OpenCode | Runtime::Cursor => Some(&["models"]),
    }
}

/// Every model `runtime`'s CLI at `path` lists, older versions too: a user may ask
/// for any of them; [`current`] leaves out the older ones.
///
/// # Errors
///
/// The CLI could not be run, failed, or listed nothing.
pub fn listed_models(
    runtime: Runtime,
    path: &Path,
    runner: &dyn Runner,
    timeout: Duration,
) -> Result<Vec<String>, String> {
    let Some(args) = list_args(runtime) else {
        return Ok(CLAUDE_ALIASES.iter().map(|m| (*m).to_owned()).collect());
    };
    let out = runner.run(path, args, timeout)?;
    if out.code != 0 {
        return Err(format!(
            "{} {} exited with code {}",
            runtime.binary(),
            args.join(" "),
            out.code
        ));
    }
    let listed = parse(runtime, &String::from_utf8_lossy(&out.stdout));
    if listed.is_empty() {
        return Err(format!(
            "{} {} listed no models",
            runtime.binary(),
            args.join(" ")
        ));
    }
    Ok(listed)
}

/// The model ids in a CLI's listing.
#[must_use]
pub fn parse(runtime: Runtime, text: &str) -> Vec<String> {
    match runtime {
        Runtime::Claude => CLAUDE_ALIASES.iter().map(|m| (*m).to_owned()).collect(),
        Runtime::Codex => codex(text),
        Runtime::Acp => Vec::new(),
        // One `provider/model` per line.
        Runtime::OpenCode => text
            .lines()
            .map(str::trim)
            .filter(|l| l.contains('/') && !l.contains(' '))
            .map(str::to_owned)
            .collect(),
        // "  * grok-4.7 (default)" under "Available models:"; agy prints one per line.
        Runtime::Cursor | Runtime::Agy => text
            .lines()
            .skip_while(|l| runtime == Runtime::Cursor && !l.starts_with("Available models"))
            .filter_map(|l| {
                let l = l.trim().trim_start_matches(['*', '-']).trim();
                let id = l.split_whitespace().next()?;
                let model_like = id.chars().any(|c| c.is_ascii_digit()) && !id.ends_with(':');
                model_like.then(|| id.to_owned())
            })
            .collect(),
    }
}

/// `codex debug models`: a JSON list, plain or under `models`; only the models Codex
/// lists to users.
fn codex(text: &str) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Entry {
        slug: String,
        #[serde(default)]
        visibility: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Listing {
        Wrapped { models: Vec<Entry> },
        Plain(Vec<Entry>),
    }
    let entries = match serde_json::from_str(text) {
        Ok(Listing::Wrapped { models } | Listing::Plain(models)) => models,
        // The caller says that nothing was listed.
        Err(_) => Vec::new(),
    };
    entries
        .into_iter()
        .filter(|e| e.visibility == "list")
        .map(|e| e.slug)
        .collect()
}

/// `models` without the older versions of a family, in their order.
#[must_use]
pub fn current(models: &[String]) -> Vec<String> {
    models
        .iter()
        .filter(|m| {
            let (family, version) = family_version(m);
            // Without a version (`…-latest`, an alias) there is nothing to compare.
            version.is_empty()
                || !models.iter().any(|other| {
                    let (f, v) = family_version(other);
                    f == family && v > version
                })
        })
        .cloned()
        .collect()
}

/// A model's family (its id without version numbers) and its version, e.g.
/// `google/gemini-3.8-flash` → (`google/gemini-flash`, [3, 8]); `claude-opus-5-5` →
/// (`claude-opus`, [5, 5]).
fn family_version(model: &str) -> (String, Vec<u32>) {
    let (provider, name) = model.rsplit_once('/').unwrap_or(("", model));
    let mut family = Vec::new();
    let mut version = Vec::new();
    for part in name.split('-') {
        let digits = part.strip_prefix('v').unwrap_or(part);
        let parsed: Option<Vec<u32>> = digits.split('.').map(|n| n.parse::<u32>().ok()).collect();
        match parsed {
            Some(v) if !digits.is_empty() => version.extend(v),
            Some(_) | None => family.push(part),
        }
    }
    let family = family.join("-");
    let family = if provider.is_empty() {
        family
    } else {
        format!("{provider}/{family}")
    };
    (family, version)
}

#[cfg(test)]
mod tests {
    use super::{current, family_version, parse};
    use crate::model::Runtime;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn families_and_versions() {
        assert_eq!(
            family_version("google/gemini-3.8-flash"),
            ("google/gemini-flash".to_owned(), vec![3, 8])
        );
        assert_eq!(
            family_version("claude-opus-5-5"),
            ("claude-opus".to_owned(), vec![5, 5])
        );
        assert_eq!(
            family_version("opencode/deepseek-v4.1-flash-free"),
            ("opencode/deepseek-flash-free".to_owned(), vec![4, 1])
        );
        assert_eq!(
            family_version("google/gemini-flash-latest"),
            ("google/gemini-flash-latest".to_owned(), vec![])
        );
    }

    #[test]
    fn older_versions_are_not_current() {
        let all = ids(&[
            "gpt-6-luna",
            "gpt-5.6-luna",
            "github-copilot/claude-opus-4.8",
            "github-copilot/claude-opus-5.5",
            "github-copilot/claude-sonnet-4.6",
            "github-copilot/claude-sonnet-5",
            "google/gemini-3.8-flash",
            "google/gemini-3.6-flash",
            "google/gemini-flash-latest",
            "google/gemini-3.1-pro-preview",
        ]);
        assert_eq!(
            current(&all),
            ids(&[
                "gpt-6-luna",
                "github-copilot/claude-opus-5.5",
                "github-copilot/claude-sonnet-5",
                "google/gemini-3.8-flash",
                "google/gemini-flash-latest",
                "google/gemini-3.1-pro-preview",
            ])
        );
    }

    /// The listings as the CLIs printed them (codex-cli 0.172, opencode 2.5.1, grok
    /// 2.0.15).
    #[test]
    fn listings() {
        let codex = r#"[{"slug":"gpt-reserve","visibility":"hide"},{"slug":"gpt-6-luna","visibility":"list"},{"slug":"gpt-5.6-luna","visibility":"list"}]"#;
        assert_eq!(
            parse(Runtime::Codex, codex),
            ids(&["gpt-6-luna", "gpt-5.6-luna"])
        );
        let wrapped = format!(r#"{{"models":{codex}}}"#);
        assert_eq!(
            parse(Runtime::Codex, &wrapped),
            ids(&["gpt-6-luna", "gpt-5.6-luna"])
        );
        let opencode = "github-copilot/auto\ngoogle/gemini-3.8-flash\nopencode/big-pickle\n";
        assert_eq!(
            parse(Runtime::OpenCode, opencode),
            ids(&[
                "github-copilot/auto",
                "google/gemini-3.8-flash",
                "opencode/big-pickle"
            ])
        );
        let cursor = "You are logged in with cursor.com.\n\nDefault model: grok-4.7\n\nAvailable models:\n  * grok-4.7 (default)\n";
        assert_eq!(parse(Runtime::Cursor, cursor), ids(&["grok-4.7"]));
        assert_eq!(
            parse(Runtime::Claude, ""),
            ids(&["opus", "sonnet", "haiku"])
        );
    }
}
