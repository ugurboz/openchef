//! The official ACP agent registry (D-095): every agent CLI that speaks the Agent
//! Client Protocol, with the command that starts its ACP server. `doctor` and `init`
//! find the ones installed on this machine; OpenChef never installs one.
//!
//! The registry is `https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json`;
//! a copy ships in the binary (`acp_registry.json`), so finding agents works offline.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Deserialize;

use crate::Error;

/// Where the registry is published.
pub const URL: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

/// The copy that ships with OpenChef.
const EMBEDDED: &str = include_str!("acp_registry.json");

/// Registry entries OpenChef does not take as a generic ACP agent: the CLIs it drives
/// through its own runtimes (their ACP adapters would run the same account twice), and
/// one that is not a coding agent.
const SKIPPED: &[&str] = &[
    "claude-acp",
    "codex-acp",
    "antigravity-acp",
    "opencode",
    "opencode-v2",
    "cursor",
    "grok-build",
    // A marketplace that pays other agents in USDC, not a coding agent.
    "agoragentic-acp",
];

/// The commands an npm-distributed agent installs (`npm view <package> bin`, measured
/// 2026-12-13), main one first. The registry names only the package; a package not
/// listed here is looked up by its own name.
const NPM_BINS: &[(&str, &[&str])] = &[
    ("auggie", &["auggie"]),
    ("bob", &["bob"]),
    ("cline", &["cline"]),
    ("codebuddy-code", &["codebuddy-code", "codebuddy", "cbc"]),
    ("deepagents", &["deepagents-acp"]),
    ("dimcode", &["dimcode", "dim"]),
    ("dirac", &["dirac"]),
    ("factory-droid", &["droid"]),
    ("gemini", &["gemini"]),
    ("github-copilot-cli", &["copilot"]),
    ("glm-acp-agent", &["glm-acp-agent"]),
    ("kilo", &["kilo", "kilocode"]),
    ("kimi-code", &["kimi"]),
    ("minimax-code", &["code-acp"]),
    ("nova", &["nova", "compass"]),
    ("pi-acp", &["pi-acp"]),
    ("qoder", &["qodercli", "qoder"]),
    ("qwen-code", &["qwen"]),
    ("sigit", &["sigit"]),
];

/// One agent of the registry, as OpenChef starts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    /// The registry id (`qwen-code`): the agent's runtime name in OpenChef.
    pub id: String,
    /// Its display name (`Qwen Code`).
    pub name: String,
    /// The version the registry lists.
    pub version: String,
    /// The commands it installs, the main one first.
    pub commands: Vec<String>,
    /// The arguments that start its ACP server (`--acp`).
    pub args: Vec<String>,
}

/// An agent of the registry installed on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The agent.
    pub agent: Agent,
    /// The executable that will be started.
    pub path: PathBuf,
}

#[derive(Deserialize)]
struct Raw {
    agents: Vec<RawAgent>,
}

#[derive(Deserialize)]
struct RawAgent {
    id: String,
    name: String,
    version: String,
    distribution: RawDistribution,
}

#[derive(Deserialize)]
struct RawDistribution {
    #[serde(default)]
    binary: Option<std::collections::BTreeMap<String, RawBinary>>,
    #[serde(default)]
    npx: Option<RawPackage>,
    #[serde(default)]
    uvx: Option<RawPackage>,
}

#[derive(Deserialize)]
struct RawBinary {
    cmd: String,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Deserialize)]
struct RawPackage {
    package: String,
    #[serde(default)]
    args: Vec<String>,
}

/// The registry that ships with OpenChef.
///
/// # Errors
///
/// Never for the shipped copy (a test parses it); kept for a copy read elsewhere.
pub fn embedded() -> Result<Vec<Agent>, Error> {
    parse(EMBEDDED)
}

/// The agents of a registry document OpenChef may take, in registry order.
///
/// # Errors
///
/// [`Error::Registry`] when `json` is not a registry document.
pub fn parse(json: &str) -> Result<Vec<Agent>, Error> {
    let raw: Raw = serde_json::from_str(json).map_err(|e| Error::Registry {
        message: e.to_string(),
    })?;
    Ok(raw
        .agents
        .into_iter()
        .filter(|a| !SKIPPED.contains(&a.id.as_str()))
        .filter_map(agent)
        .collect())
}

/// How OpenChef starts `a`: a downloaded binary first (its commands are known), then
/// an npm or a Python package. An agent with none of them is left out.
fn agent(a: RawAgent) -> Option<Agent> {
    let (commands, args) = if let Some(binary) = &a.distribution.binary {
        let args = binary.values().next()?.args.clone();
        let commands: BTreeSet<String> = binary.values().map(|b| command_of(&b.cmd)).collect();
        (commands.into_iter().collect(), args)
    } else {
        let p = a
            .distribution
            .npx
            .as_ref()
            .or(a.distribution.uvx.as_ref())?;
        let known = NPM_BINS.iter().find(|(id, _)| *id == a.id);
        let commands = known.map_or_else(
            || vec![package_name(&p.package)],
            |(_, bins)| bins.iter().map(|b| (*b).to_owned()).collect(),
        );
        (commands, p.args.clone())
    };
    Some(Agent {
        id: a.id,
        name: a.name,
        version: a.version,
        commands,
        args,
    })
}

/// The command a downloaded binary installs: its file name without `.exe` and without
/// a platform suffix (`duo-darwin-arm64` → `duo`).
fn command_of(cmd: &str) -> String {
    let file = cmd.rsplit(['/', '\\']).next().unwrap_or(cmd);
    let file = file.strip_suffix(".exe").unwrap_or(file);
    let platform = ["-darwin", "-linux", "-windows", "-win32"]
        .iter()
        .filter_map(|p| file.find(p))
        .min();
    platform.map_or(file, |at| &file[..at]).to_owned()
}

/// An npm or Python package's own name, without scope or version
/// (`@scope/name@1.2` → `name`, `name==1.2` → `name`).
fn package_name(package: &str) -> String {
    let unscoped = package.rsplit('/').next().unwrap_or(package);
    let name = unscoped.split(['@', '=']).next().unwrap_or(unscoped);
    name.to_owned()
}

/// Arguments that pick the login an agent has here, for agents whose ACP server does
/// not find it alone (D-095). Qwen Code in ACP mode offers only an API key unless told
/// which of its own logins to use (measured with 0.29.10 on 2026-12-13).
#[must_use]
pub fn login_args(id: &str, home: &std::path::Path) -> Vec<String> {
    let qwen = home.join(".qwen");
    let pick = |t: &str| vec!["--auth-type".to_owned(), t.to_owned()];
    // A login the user chose in Qwen itself (an API key, …) is the one it uses.
    let chosen = std::fs::read_to_string(qwen.join("settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .is_some_and(|s| s["security"]["auth"]["selectedType"].is_string());
    if chosen {
        return Vec::new();
    }
    match id {
        "qwen-code" if qwen.join("subscription_credentials.json").is_file() => {
            pick("qwen-subscription")
        }
        "qwen-code" if qwen.join("oauth_creds.json").is_file() => pick("qwen-oauth"),
        _ => Vec::new(),
    }
}

/// The agents of `agents` installed here: the first of each agent's commands that
/// `resolve` finds. An executable two agents share is the first one's.
pub fn discover(agents: &[Agent], resolve: impl Fn(&str) -> Option<PathBuf>) -> Vec<Found> {
    let mut taken = BTreeSet::new();
    agents
        .iter()
        .filter_map(|a| {
            let path = a.commands.iter().find_map(|c| resolve(c))?;
            taken.insert(path.clone()).then(|| Found {
                agent: a.clone(),
                path,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{command_of, discover, embedded, package_name, parse};

    #[test]
    fn the_shipped_registry_parses_without_the_native_clis() {
        let agents = embedded().unwrap();
        assert!(agents.len() > 30, "{}", agents.len());
        let ids: Vec<&str> = agents.iter().map(|a| a.id.as_str()).collect();
        for native in [
            "claude-acp",
            "codex-acp",
            "opencode",
            "cursor",
            "grok-build",
        ] {
            assert!(!ids.contains(&native), "{native}");
        }
        let qwen = agents.iter().find(|a| a.id == "qwen-code").unwrap();
        assert_eq!(qwen.commands, ["qwen"]);
        assert_eq!(qwen.args, ["--acp", "--experimental-skills"]);
        let goose = agents.iter().find(|a| a.id == "goose").unwrap();
        assert_eq!(
            (goose.commands.as_slice(), goose.args.as_slice()),
            (&["goose".to_owned()][..], &["acp".to_owned()][..])
        );
        let duo = agents.iter().find(|a| a.id == "gitlab-duo").unwrap();
        assert_eq!(duo.commands, ["duo"]);
    }

    #[test]
    fn commands_and_package_names() {
        assert_eq!(command_of("./duo-darwin-arm64"), "duo");
        assert_eq!(command_of("./kirocli/bin/kiro-cli"), "kiro-cli");
        assert_eq!(command_of(".\\vibe-acp.exe"), "vibe-acp");
        assert_eq!(package_name("@google/gemini-cli@0.73.0"), "gemini-cli");
        assert_eq!(package_name("minion-code==0.1.44"), "minion-code");
        assert_eq!(package_name("droid@1.33.0"), "droid");
    }

    #[test]
    fn discover_takes_the_first_installed_command_once() {
        let agents = parse(
            r#"{"version":"1","agents":[
              {"id":"kimi","name":"Kimi","version":"1","distribution":{"binary":{"darwin-aarch64":{"cmd":"./kimi","args":["acp"]}}}},
              {"id":"kimi-code","name":"Kimi Code","version":"2","distribution":{"npx":{"package":"@moonshot-ai/kimi-code@2","args":["acp"]}}},
              {"id":"qoder","name":"Qoder","version":"1","distribution":{"npx":{"package":"@qoder-ai/qodercli@1","args":["--acp"]}}},
              {"id":"nothing","name":"None","version":"1","distribution":{}},
              {"id":"cursor","name":"Cursor","version":"1","distribution":{"binary":{"x":{"cmd":"./cursor-agent"}}}}
            ]}"#,
        )
        .unwrap();
        assert_eq!(agents.len(), 3, "no distribution and native ones left out");
        let found = discover(&agents, |c| {
            matches!(c, "kimi" | "qoder").then(|| PathBuf::from(format!("/bin/{c}")))
        });
        let got: Vec<(&str, &str)> = found
            .iter()
            .map(|f| (f.agent.id.as_str(), f.path.to_str().unwrap()))
            .collect();
        assert_eq!(got, [("kimi", "/bin/kimi"), ("qoder", "/bin/qoder")]);
    }

    #[test]
    fn qwen_is_told_which_login_to_use() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            super::login_args("qwen-code", home.path()),
            Vec::<String>::new()
        );
        std::fs::create_dir_all(home.path().join(".qwen")).unwrap();
        std::fs::write(
            home.path().join(".qwen/subscription_credentials.json"),
            "{}",
        )
        .unwrap();
        assert_eq!(
            super::login_args("qwen-code", home.path()),
            ["--auth-type", "qwen-subscription"]
        );
        assert_eq!(
            super::login_args("goose", home.path()),
            Vec::<String>::new()
        );
        std::fs::write(
            home.path().join(".qwen/settings.json"),
            r#"{"security":{"auth":{"selectedType":"openai"}}}"#,
        )
        .unwrap();
        assert_eq!(
            super::login_args("qwen-code", home.path()),
            Vec::<String>::new(),
            "the login chosen in Qwen wins"
        );
    }

    #[test]
    fn a_document_that_is_not_a_registry_is_an_error() {
        assert!(parse("{}").is_err());
        assert!(parse("[").is_err());
    }
}
