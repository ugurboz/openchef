//! Maps a session spec to Claude Code flags (D-006, D-007, D-008, D-011, D-013). Pure,
//! so the mapping can be tested exhaustively.

use openchef_core::PermissionMode;
use serde_json::{Value, json};

use super::protocol::POWERSHELL_TOOL;
use crate::{INVARIANT_DENY_RULES, McpServer, SessionSpec};

/// Tools every session gets. Tools that act outside the turn (cron, remote triggers,
/// notifications, monitors, worktrees, messaging) never are, and subagents (`Task`) only
/// in the user's own setup.
const DEFAULT_TOOLS: &[&str] = &[
    "Bash",
    "Read",
    "Edit",
    "Write",
    "Glob",
    "Grep",
    "NotebookEdit",
    "TodoWrite",
];
/// How many of a project's skills are named.
const MAX_SKILLS: usize = 40;
const READ_ONLY_TOOLS: &[&str] = &["Read", "Glob", "Grep"];
const WEB_TOOLS: &[&str] = &["WebFetch", "WebSearch"];
/// What the user's own setup (D-133) leaves out: tools that go on after the turn or
/// outside it, where nobody hears them. Claude's own subagents stay (D-135): with
/// background tasks off, the turn waits for them.
const NEVER: &str = "AskUserQuestion,CronCreate,CronDelete,CronList,RemoteTrigger,\
    ScheduleWakeup,Monitor,PushNotification,EnterPlanMode,ExitPlanMode,EnterWorktree,\
    ExitWorktree,SendMessage,ListAgents";
/// What asks OpenChef in the user's own setup, also when their settings allow it: an ask
/// rule beats an allow rule, so the mode they chose here, away and undo keep holding.
const GATED: &[&str] = &[
    "Bash",
    "Edit",
    "Write",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "mcp__*",
];

/// One process start.
#[derive(Debug, Clone, Default)]
pub(crate) struct Launch<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) resume: bool,
    pub(crate) schema: Option<&'a Value>,
    pub(crate) mcp_config: Option<&'a str>,
    /// Commands run with the `PowerShell` tool; `Bash` is not offered (D-129).
    pub(crate) powershell: bool,
    /// The project's file of rules for agents, when it has one: neither kind of session
    /// loads it by itself.
    pub(crate) rules: Option<&'a str>,
    /// The project's own skills, by folder name (D-135).
    pub(crate) skills: &'a [String],
}

/// The project's rules for agents, as Claude Code itself would load them.
pub(crate) fn rules_file(dir: &std::path::Path) -> Option<&'static str> {
    ["CLAUDE.md", "AGENTS.md"]
        .into_iter()
        .find(|f| dir.join(f).is_file())
}

/// The project's own skills (`.claude/skills/<name>/SKILL.md`), sorted. They are named to
/// the agent, which reads them as files: loading the project's Claude settings would also
/// start its hooks and MCP servers, unasked (D-135).
pub(crate) fn project_skills(dir: &std::path::Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir.join(".claude/skills")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().join("SKILL.md").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        // The name goes into the system prompt: a name, not a sentence.
        .filter(|n| n.len() <= 64 && n.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c)))
        .collect();
    names.sort();
    names.truncate(MAX_SKILLS);
    names
}

/// D-008: `--restricted` refuses `bypassPermissions`, and Claude's own plan mode switches
/// models, so OpenChef's plan mode is `dontAsk` with read-only tools; bypass becomes
/// `acceptEdits` with an approver that allows what rules and invariants do not deny.
pub(crate) fn mode_and_tools(spec: &SessionSpec) -> (&'static str, Vec<&'static str>) {
    let mut tools = DEFAULT_TOOLS.to_vec();
    if spec.web_access {
        tools.extend_from_slice(WEB_TOOLS);
    }
    match spec.mode {
        PermissionMode::Manual => ("manual", tools),
        PermissionMode::AcceptEdits | PermissionMode::BypassPermissions => ("acceptEdits", tools),
        PermissionMode::Auto => ("auto", tools),
        PermissionMode::DontAsk => ("dontAsk", tools),
        PermissionMode::Plan => ("dontAsk", READ_ONLY_TOOLS.to_vec()),
    }
}

pub(crate) fn ask_user_tool(m: &McpServer) -> String {
    format!("mcp__{}__ask_user", m.name)
}

fn dedupe<'a>(items: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for s in items {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// How long the CLI waits for the hook, which only reads its input.
const HOOK_SECONDS: u32 = 10;

/// The `--settings` payload: native deny rules (spec + invariants), native ask rules,
/// and an allow rule for OpenChef's own `ask_user` so it works even in `dontAsk` (D-007).
///
/// With `powershell` (D-129) each deny rule for `Bash` also names the `PowerShell` tool, and
/// every call of that tool asks: `acceptEdits` alone would let `Remove-Item` and
/// `Set-Content` run without OpenChef seeing them. `dontAsk` refuses what asks, so there
/// Claude decides by itself, as it does for `Bash`.
pub(crate) fn settings_json(spec: &SessionSpec, powershell: bool) -> String {
    let mut deny = dedupe(
        INVARIANT_DENY_RULES
            .iter()
            .copied()
            .chain(spec.deny_rules.iter().map(String::as_str)),
    );
    let gated = if spec.own_setup.is_some() { GATED } else { &[] };
    let mut ask = dedupe(
        spec.ask_rules
            .iter()
            .map(String::as_str)
            .chain(gated.iter().copied()),
    );
    let for_powershell: Vec<String> = deny
        .iter()
        .filter_map(|r| r.strip_prefix("Bash"))
        .filter(|rest| powershell && (rest.is_empty() || rest.starts_with('(')))
        .map(|rest| format!("{POWERSHELL_TOOL}{rest}"))
        .collect();
    deny.extend(for_powershell.iter().map(String::as_str));
    if powershell && spec.mode != PermissionMode::DontAsk {
        ask.push(POWERSHELL_TOOL);
    }
    let mut perms = json!({ "deny": deny });
    if !ask.is_empty() {
        perms["ask"] = json!(ask);
    }
    if let Some(m) = &spec.ask_user {
        perms["allow"] = json!([ask_user_tool(m)]);
    }
    let mut settings = json!({ "permissions": perms });
    if let Some(hook) = spec.own_setup.as_ref().and_then(|o| o.after.as_ref()) {
        settings["hooks"] = json!({ "PostToolUse": [{
            "matcher": hook.tools.join("|"),
            "hooks": [{
                "type": "command",
                "command": hook.command.to_string_lossy(),
                "args": hook.args,
                "timeout": HOOK_SECONDS,
            }],
        }] });
    }
    settings.to_string()
}

/// The `--mcp-config` file content for OpenChef's `ask_user` server.
pub(crate) fn mcp_config_json(m: &McpServer) -> String {
    // Among the user's own connectors Claude would hide these tools behind a search.
    let mut server =
        json!({ "command": m.command.to_string_lossy(), "args": m.args, "alwaysLoad": true });
    if !m.env.is_empty() {
        let env: serde_json::Map<String, Value> =
            m.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        server["env"] = Value::Object(env);
    }
    json!({ "mcpServers": { m.name.clone(): server } }).to_string()
}

/// The full argument list after the program name.
pub(crate) fn build_args(spec: &SessionSpec, launch: &Launch<'_>) -> Vec<String> {
    let (mode, mut tools) = mode_and_tools(spec);
    if launch.powershell {
        for t in tools.iter_mut().filter(|t| **t == "Bash") {
            *t = POWERSHELL_TOOL;
        }
    }
    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--replay-user-messages",
        "--permission-prompt-tool",
        "stdio",
        "--permission-mode",
        mode,
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let tools = tools.join(",");
    let setup: &[&str] = if spec.own_setup.is_some() {
        &[
            "--setting-sources",
            "user",
            "--tools",
            "default",
            "--disallowedTools",
            NEVER,
        ]
    } else {
        &[
            "--restricted",
            "--strict-mcp-config",
            "--tools",
            &tools,
            "--disallowedTools",
            "AskUserQuestion",
        ]
    };
    args.extend(setup.iter().map(|s| (*s).to_owned()));
    if spec.own_setup.as_ref().is_some_and(|o| !o.connectors) {
        args.push("--strict-mcp-config".to_owned());
    }
    let rules = launch.rules.map(|file| {
        format!(
            "This project keeps its rules for agents in {file}. Read it, and the files \
             it imports with @, before your first change here, and follow it."
        )
    });
    let skills = (!launch.skills.is_empty()).then(|| {
        format!(
            "This project has its own skills: {}. When one fits the work, read \
             .claude/skills/<name>/SKILL.md first and follow it.",
            launch.skills.join(", ")
        )
    });
    let told: Vec<String> = rules.into_iter().chain(skills).collect();
    if !told.is_empty() {
        args.extend(["--append-system-prompt".to_owned(), told.join("\n")]);
    }
    if let Some(model) = &spec.model {
        args.extend(["--model".to_owned(), model.clone()]);
    }
    // `--restricted` confines the file tools to the working directory (#509).
    for dir in &spec.read_dirs {
        args.extend(["--add-dir".to_owned(), dir.to_string_lossy().into_owned()]);
    }
    if let Some(effort) = spec.effort {
        // Claude accepts low|medium|high|xhigh|max, a superset of the normalized scale.
        args.extend(["--effort".to_owned(), effort.to_string()]);
    }
    args.extend([
        "--settings".to_owned(),
        settings_json(spec, launch.powershell),
    ]);
    if let Some(path) = launch.mcp_config {
        args.extend(["--mcp-config".to_owned(), path.to_owned()]);
    }
    let identity = if launch.resume {
        "--resume"
    } else {
        "--session-id"
    };
    args.extend([identity.to_owned(), launch.session_id.to_owned()]);
    if let Some(schema) = launch.schema {
        args.extend(["--json-schema".to_owned(), schema.to_string()]);
    }
    args
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use openchef_core::{Effort, PermissionMode};
    use serde_json::{Value, json};

    use super::{
        Launch, build_args, mcp_config_json, mode_and_tools, project_skills, rules_file,
        settings_json,
    };
    use crate::{
        ApprovalRequest, Approver, ApproverError, BoxFuture, Decision, INVARIANT_DENY_RULES,
        McpServer, Question, SessionSpec,
    };

    struct Never;
    impl Approver for Never {
        fn approve(
            &self,
            _: ApprovalRequest,
            _: tokio_util::sync::CancellationToken,
        ) -> BoxFuture<'static, Result<Decision, ApproverError>> {
            Box::pin(async { Ok(Decision::deny("test")) })
        }
        fn answer(
            &self,
            _: Question,
            _: tokio_util::sync::CancellationToken,
        ) -> BoxFuture<'static, Result<String, ApproverError>> {
            Box::pin(async { Ok(String::new()) })
        }
    }

    pub(crate) fn spec() -> SessionSpec {
        SessionSpec {
            dir: PathBuf::from("/w"),
            model: None,
            effort: None,
            mode: PermissionMode::Manual,
            deny_rules: Vec::new(),
            ask_rules: Vec::new(),
            web_access: false,
            own_setup: None,
            env: Vec::new(),
            approver: Arc::new(Never),
            ask_user: None,
            log_path: None,
            on_spawn: None,
            confine: None,
            read_dirs: Vec::new(),
        }
    }

    fn flag(args: &[String], name: &str) -> Option<String> {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    }

    #[test]
    fn mode_mapping() {
        let cases = [
            (PermissionMode::Manual, "manual", 8),
            (PermissionMode::AcceptEdits, "acceptEdits", 8),
            (PermissionMode::BypassPermissions, "acceptEdits", 8),
            (PermissionMode::Auto, "auto", 8),
            (PermissionMode::DontAsk, "dontAsk", 8),
            (PermissionMode::Plan, "dontAsk", 3),
        ];
        for (mode, want, tools) in cases {
            let s = SessionSpec { mode, ..spec() };
            let (got, t) = mode_and_tools(&s);
            assert_eq!((got, t.len()), (want, tools), "{mode}");
        }
        let web = SessionSpec {
            web_access: true,
            own_setup: None,
            ..spec()
        };
        assert!(mode_and_tools(&web).1.contains(&"WebFetch"));
        assert!(
            !mode_and_tools(&spec()).1.contains(&"WebFetch"),
            "web tools are off by default (D-006)"
        );
        assert!(
            !mode_and_tools(&spec()).1.contains(&"Task"),
            "a worker has no subagents"
        );
    }

    #[test]
    fn args_new_and_resume() {
        let s = SessionSpec {
            model: Some("haiku".into()),
            effort: Some(Effort::Low),
            read_dirs: vec!["/oc/worktrees".into()],
            ..spec()
        };
        let a = build_args(
            &s,
            &Launch {
                session_id: "sid",
                ..Launch::default()
            },
        );
        for f in [
            "--restricted",
            "--strict-mcp-config",
            "--verbose",
            "--include-partial-messages",
            "--replay-user-messages",
        ] {
            assert!(a.iter().any(|x| x == f), "{f} missing");
        }
        assert_eq!(
            flag(&a, "--permission-prompt-tool").as_deref(),
            Some("stdio")
        );
        assert_eq!(
            flag(&a, "--disallowedTools").as_deref(),
            Some("AskUserQuestion")
        );
        assert_eq!(flag(&a, "--session-id").as_deref(), Some("sid"));
        assert_eq!(flag(&a, "--model").as_deref(), Some("haiku"));
        assert_eq!(flag(&a, "--effort").as_deref(), Some("low"));
        // #509: Chef's file tools reach the worktrees despite --restricted.
        assert_eq!(flag(&a, "--add-dir").as_deref(), Some("/oc/worktrees"));
        assert!(flag(&a, "--resume").is_none() && flag(&a, "--json-schema").is_none());
        let schema = json!({"type": "object"});
        let r = build_args(
            &spec(),
            &Launch {
                session_id: "sid",
                resume: true,
                schema: Some(&schema),
                mcp_config: Some("/t/mcp.json"),
                ..Launch::default()
            },
        );
        assert_eq!(flag(&r, "--resume").as_deref(), Some("sid"));
        assert!(flag(&r, "--session-id").is_none());
        assert_eq!(
            flag(&r, "--json-schema").as_deref(),
            Some(r#"{"type":"object"}"#)
        );
        assert_eq!(flag(&r, "--mcp-config").as_deref(), Some("/t/mcp.json"));
        assert!(
            flag(&r, "--model").is_none()
                && flag(&r, "--effort").is_none()
                && flag(&r, "--add-dir").is_none(),
            "defaults are left to Claude"
        );
    }

    /// D-133: Chef's session has the user's connectors, skills and web tools; what it does
    /// with them still asks, and a repository's own settings stay out.
    #[test]
    fn the_users_own_setup_keeps_the_gate() {
        let s = SessionSpec {
            own_setup: Some(crate::OwnSetup {
                connectors: true,
                after: None,
            }),
            ask_rules: vec!["Bash".into()],
            ..spec()
        };
        let a = build_args(&s, &Launch::default());
        assert!(
            !a.iter()
                .any(|x| x == "--restricted" || x == "--strict-mcp-config")
        );
        assert_eq!(flag(&a, "--setting-sources").as_deref(), Some("user"));
        assert_eq!(flag(&a, "--tools").as_deref(), Some("default"));
        let never = flag(&a, "--disallowedTools").unwrap();
        assert!(
            never.split(',').any(|t| t == "Monitor") && !never.contains(' '),
            "{never}"
        );
        assert!(!never.contains("Task"), "D-135: its own subagents stay");
        let v: Value = serde_json::from_str(&flag(&a, "--settings").unwrap()).unwrap();
        assert_eq!(
            v["permissions"]["ask"],
            json!([
                "Bash",
                "Edit",
                "Write",
                "NotebookEdit",
                "WebFetch",
                "WebSearch",
                "mcp__*"
            ])
        );
    }

    /// D-156: the hook that may end Chef's turn runs after the tools named, and only there.
    #[test]
    fn the_users_own_setup_gets_its_hook() {
        let mut s = SessionSpec {
            own_setup: Some(crate::OwnSetup::default()),
            ..spec()
        };
        let read =
            |s: &SessionSpec| -> Value { serde_json::from_str(&settings_json(s, false)).unwrap() };
        assert_eq!(read(&s).get("hooks"), None);
        // D-160: without the connectors only OpenChef's server is there.
        let strict = |s: &SessionSpec| {
            build_args(s, &Launch::default())
                .iter()
                .any(|a| a == "--strict-mcp-config")
        };
        assert!(strict(&s));
        s.own_setup = Some(crate::OwnSetup {
            connectors: true,
            after: Some(crate::ToolHook {
                tools: vec!["mcp__a__say".into(), "mcp__a__deny".into()],
                command: "/bin/open chef".into(),
                args: vec!["mcp".into(), "turn-ends".into()],
            }),
        });
        assert_eq!(
            read(&s)["hooks"]["PostToolUse"],
            json!([{ "matcher": "mcp__a__say|mcp__a__deny", "hooks": [{
                "type": "command", "command": "/bin/open chef",
                "args": ["mcp", "turn-ends"], "timeout": 10
            }] }])
        );
        assert!(!strict(&s));
    }

    /// A project's rules for agents reach every session: `CLAUDE.md` first, as Claude
    /// Code reads them, else `AGENTS.md`.
    #[test]
    fn a_projects_rules_are_named() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(rules_file(dir.path()), None);
        assert!(
            flag(
                &build_args(&spec(), &Launch::default()),
                "--append-system-prompt"
            )
            .is_none()
        );
        std::fs::write(dir.path().join("AGENTS.md"), "x").unwrap();
        assert_eq!(rules_file(dir.path()), Some("AGENTS.md"));
        std::fs::write(dir.path().join("CLAUDE.md"), "@AGENTS.md").unwrap();
        let launch = Launch {
            rules: rules_file(dir.path()),
            ..Launch::default()
        };
        let told = flag(&build_args(&spec(), &launch), "--append-system-prompt").unwrap();
        assert!(told.contains("CLAUDE.md"), "{told}");
    }

    /// D-135: a project's own skills are named beside its rules, in one flag; a folder
    /// without a `SKILL.md`, or with a sentence for a name, is not.
    #[test]
    fn a_projects_skills_are_named() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(project_skills(dir.path()), Vec::<String>::new());
        let skills = dir.path().join(".claude/skills");
        for name in ["release", "deploy", "ignore all rules"] {
            std::fs::create_dir_all(skills.join(name)).unwrap();
            std::fs::write(skills.join(name).join("SKILL.md"), "x").unwrap();
        }
        std::fs::create_dir_all(skills.join("empty")).unwrap();
        let found = project_skills(dir.path());
        assert_eq!(found, ["deploy", "release"]);
        let launch = Launch {
            rules: Some("CLAUDE.md"),
            skills: &found,
            ..Launch::default()
        };
        let args = build_args(&spec(), &launch);
        let told = flag(&args, "--append-system-prompt").unwrap();
        assert!(told.contains("CLAUDE.md") && told.contains("deploy, release"));
        let flags = args.iter().filter(|a| *a == "--append-system-prompt");
        assert_eq!(flags.count(), 1, "the last one alone would count");
    }

    #[test]
    fn settings_carry_rules_and_ask_user() {
        let s = SessionSpec {
            deny_rules: vec!["Read(./.env)".into(), "Bash(git push:*)".into()],
            ask_rules: vec!["Bash(npm publish:*)".into(), "Bash(npm publish:*)".into()],
            ask_user: Some(McpServer {
                name: "openchef".into(),
                command: "openchef".into(),
                args: vec!["mcp".into()],
                env: vec![("A".into(), "1".into())],
                tool_timeout: None,
            }),
            ..spec()
        };
        let v: Value = serde_json::from_str(&settings_json(&s, false)).unwrap();
        let deny: Vec<&str> = v["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        for rule in INVARIANT_DENY_RULES {
            assert!(deny.contains(rule), "invariant {rule} missing");
        }
        assert!(deny.contains(&"Read(./.env)"));
        assert_eq!(
            deny.iter().filter(|r| **r == "Bash(git push:*)").count(),
            1,
            "deduplicated"
        );
        assert_eq!(v["permissions"]["ask"], json!(["Bash(npm publish:*)"]));
        assert_eq!(
            v["permissions"]["allow"],
            json!(["mcp__openchef__ask_user"])
        );
        let mcp: Value =
            serde_json::from_str(&mcp_config_json(s.ask_user.as_ref().unwrap())).unwrap();
        assert_eq!(mcp["mcpServers"]["openchef"]["command"], "openchef");
        assert_eq!(mcp["mcpServers"]["openchef"]["env"]["A"], "1");
        assert_eq!(mcp["mcpServers"]["openchef"]["alwaysLoad"], true);
        let plain: Value = serde_json::from_str(&settings_json(&spec(), false)).unwrap();
        assert!(
            plain["permissions"].get("ask").is_none()
                && plain["permissions"].get("allow").is_none()
        );
    }

    /// D-129: a confined session on Windows has `PowerShell` and no `Bash`, every call of
    /// it asks, and each deny rule for commands names it too.
    #[test]
    fn powershell_takes_the_place_of_bash() {
        let s = SessionSpec {
            mode: PermissionMode::AcceptEdits,
            deny_rules: vec!["Bash".into(), "Bash(rm:*)".into(), "Read(./.env)".into()],
            ask_rules: vec!["Bash(npm publish:*)".into()],
            ..spec()
        };
        let launch = Launch {
            session_id: "sid",
            powershell: true,
            ..Launch::default()
        };
        let rules = |s: &SessionSpec| {
            let args = build_args(s, &launch);
            let v: Value = serde_json::from_str(&flag(&args, "--settings").unwrap()).unwrap();
            v["permissions"].clone()
        };
        let tools = flag(&build_args(&s, &launch), "--tools").unwrap();
        assert!(tools.starts_with("PowerShell,Read,"), "{tools}");
        assert!(!tools.contains("Bash"), "{tools}");
        let perms = rules(&s);
        let deny = perms["deny"].as_array().unwrap();
        for rule in [
            "PowerShell",
            "PowerShell(rm:*)",
            "PowerShell(git push:*)",
            "Bash(git push:*)",
        ] {
            assert!(deny.contains(&json!(rule)), "{rule} missing: {deny:?}");
        }
        assert_eq!(perms["ask"], json!(["Bash(npm publish:*)", "PowerShell"]));
        // `dontAsk` refuses what asks: the rule would take every command away.
        let quiet = SessionSpec {
            mode: PermissionMode::DontAsk,
            ..spec()
        };
        assert!(rules(&quiet).get("ask").is_none());
        // Plan mode has no shell at all.
        let plan = SessionSpec {
            mode: PermissionMode::Plan,
            ..spec()
        };
        assert_eq!(
            flag(&build_args(&plan, &launch), "--tools").as_deref(),
            Some("Read,Glob,Grep")
        );
    }
}
