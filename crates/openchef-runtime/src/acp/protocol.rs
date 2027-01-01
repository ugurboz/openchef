//! Wire types of `agy acp` (Agent Client Protocol), as recorded with agy 1.5.16
//! (m1-findings §11, `testdata/agy`). Unknown fields are ignored.

use openchef_core::Effort;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    ApprovalRequest, FailureKind, McpServer, RequestKind, SessionRef, ToolResult, Usage,
    nearest_effort,
};

#[derive(Debug, Default, Clone, Deserialize)]
pub(crate) struct OptionValue {
    #[serde(default)]
    pub(crate) value: String,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub(crate) struct ConfigOption {
    #[serde(default)]
    pub(crate) id: String,
    #[serde(default, rename = "currentValue")]
    pub(crate) current_value: String,
    #[serde(default)]
    pub(crate) options: Vec<OptionValue>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct SessionResult {
    #[serde(default, rename = "sessionId")]
    pub(crate) session_id: String,
    #[serde(default, rename = "configOptions")]
    pub(crate) config_options: Vec<ConfigOption>,
}

pub(crate) fn find_option<'a>(opts: &'a [ConfigOption], id: &str) -> Option<&'a ConfigOption> {
    opts.iter().find(|o| o.id == id)
}

/// The ACP mode in which an agent asks before edits and commands (#538, D-102): the
/// name every ACP agent measured so far gives it (agy, Qwen Code).
pub(crate) const ASKING_MODE: &str = "default";

/// Whether the session's `mode` option offers [`ASKING_MODE`].
pub(crate) fn offers_asking_mode(opts: &[ConfigOption]) -> bool {
    find_option(opts, "mode").is_some_and(|m| m.options.iter().any(|v| v.value == ASKING_MODE))
}

/// agy's thinking levels on the normalized scale; `xhigh` is agy's highest.
fn thought_effort(value: &str) -> Option<Effort> {
    match value {
        "low" => Some(Effort::Low),
        "medium" => Some(Effort::Medium),
        "high" => Some(Effort::High),
        "xhigh" | "max" => Some(Effort::Max),
        _ => None,
    }
}

/// The value of the effort option `key` for `effort` among the values the current
/// model offers; `None` leaves the CLI's default.
pub(crate) fn thought_level(
    key: &str,
    effort: Option<Effort>,
    opts: &[ConfigOption],
) -> Option<String> {
    let option = find_option(opts, key)?;
    effort?;
    let mut offered: Vec<(Effort, &str)> = Vec::new();
    for v in &option.options {
        if let Some(e) = thought_effort(&v.value) {
            match offered.iter_mut().find(|(x, _)| *x == e) {
                Some(slot) => slot.1 = &v.value, // the last spelling wins, as in Go
                None => offered.push((e, &v.value)),
            }
        }
    }
    let supported: Vec<Effort> = offered.iter().map(|(e, _)| *e).collect();
    let chosen = nearest_effort(effort, &supported)?;
    offered
        .iter()
        .find(|(e, _)| *e == chosen)
        .map(|(_, v)| (*v).to_owned())
}

#[derive(Debug, Default, Clone, Copy, Deserialize)]
#[allow(clippy::struct_field_names, reason = "the wire names")]
pub(crate) struct PromptUsage {
    #[serde(default, rename = "inputTokens")]
    input_tokens: u64,
    #[serde(default, rename = "outputTokens")]
    output_tokens: u64,
    #[serde(default, rename = "cachedReadTokens")]
    cached_read_tokens: u64,
    #[serde(default, rename = "cachedWriteTokens")]
    cached_write_tokens: u64,
    #[serde(default, rename = "thoughtTokens")]
    thought_tokens: u64,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub(crate) struct PromptResult {
    #[serde(default, rename = "stopReason")]
    pub(crate) stop_reason: String,
    #[serde(default)]
    usage: Option<PromptUsage>,
}

impl PromptResult {
    /// Per turn (m1-findings §11). Thought tokens are billed as output.
    pub(crate) fn usage(&self) -> Usage {
        self.usage.map_or_else(Usage::default, |u| Usage {
            input_tokens: u.input_tokens,
            output_tokens: u.output_tokens + u.thought_tokens,
            cache_read_tokens: u.cached_read_tokens,
            cache_write_tokens: u.cached_write_tokens,
            cost_usd: None,
        })
    }
}

pub(crate) fn add_usage(a: &Usage, b: &Usage) -> Usage {
    let cost = match (a.cost_usd, b.cost_usd) {
        (None, None) => None,
        (x, y) => Some(x.unwrap_or(0.0) + y.unwrap_or(0.0)),
    };
    Usage {
        input_tokens: a.input_tokens + b.input_tokens,
        output_tokens: a.output_tokens + b.output_tokens,
        cache_read_tokens: a.cache_read_tokens + b.cache_read_tokens,
        cache_write_tokens: a.cache_write_tokens + b.cache_write_tokens,
        cost_usd: cost,
    }
}

/// Maps a stop reason; `None` for `end_turn`. OpenChef's own reason for stopping wins
/// over a generic `cancelled`.
pub(crate) fn stop_failure(reason: &str, stop: Option<FailureKind>) -> Option<FailureKind> {
    match reason {
        "end_turn" => None,
        "cancelled" => Some(stop.unwrap_or(FailureKind::Interrupted)),
        _ => Some(FailureKind::Unknown), // max_tokens, max_turn_requests, refusal, unknown
    }
}

/// Classifies a failed `session/prompt` by message; agy's quota error shape is not
/// recorded yet (m1-findings §8).
pub(crate) fn classify_error(message: &str) -> FailureKind {
    let low = message.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| low.contains(w));
    // Before the rate limit's "unavailable": Qwen Code's "404 This model is
    // unavailable for free" is the plan's answer, which no retry changes (#593).
    if has(&[
        "unavailable for free",
        "membership required",
        "upgrade your plan",
        "not included in your plan",
        // OpenCode lists Gemini models that an account without a project cannot run.
        "requires a google cloud project",
    ]) {
        FailureKind::NotInPlan
    } else if has(&["resource_exhausted", "quota", "usage limit", "credits"]) {
        FailureKind::QuotaExhausted
    } else if has(&["rate limit", "429", "overloaded", "unavailable"]) {
        FailureKind::RateLimited
    } else if has(&[
        "unauthenticated",
        "login",
        "credential",
        "permission_denied",
        "auth",
    ]) {
        FailureKind::Auth
    } else if has(&["context window", "too long", "token limit"]) {
        FailureKind::ContextOverflow
    } else {
        FailureKind::Unknown
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
pub(crate) struct Location {
    #[serde(default)]
    pub(crate) path: String,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub(crate) struct Update {
    #[serde(default, rename = "sessionUpdate")]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) content: Value,
    #[serde(default, rename = "toolCallId")]
    pub(crate) tool_call_id: String,
    #[serde(default)]
    pub(crate) title: String,
    #[serde(default, rename = "kind")]
    pub(crate) tool_kind: String,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) status: String,
    #[serde(default, rename = "rawInput")]
    pub(crate) raw_input: Value,
    #[serde(default, rename = "rawOutput")]
    pub(crate) raw_output: Value,
    /// A `usage_update`'s session cost.
    #[serde(default, rename = "cost")]
    pub(crate) cost: Value,
    /// Cursor names its tool here (`x.ai/tool.name`), not in `name`.
    #[serde(default, rename = "_meta")]
    pub(crate) meta: Value,
    #[serde(default)]
    pub(crate) locations: Option<Vec<Location>>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct UpdateParams {
    #[serde(default, rename = "sessionId")]
    pub(crate) session_id: String,
    #[serde(default)]
    pub(crate) update: Update,
}

/// Whether a tool call's input says nothing.
pub(crate) fn is_empty_input(input: &Value) -> bool {
    input.is_null() || input.as_object().is_some_and(serde_json::Map::is_empty)
}

impl Update {
    /// Adds what `news` says of this tool call to what is known of it. Some CLIs announce
    /// a call first and send its input, title and status in later updates.
    pub(crate) fn learn(&mut self, news: Self) {
        let old = std::mem::replace(self, news);
        for (now, before) in [
            (&mut self.title, old.title),
            (&mut self.tool_kind, old.tool_kind),
            (&mut self.name, old.name),
            (&mut self.status, old.status),
        ] {
            if now.is_empty() {
                *now = before;
            }
        }
        if is_empty_input(&self.raw_input) {
            self.raw_input = old.raw_input;
        }
        if self.locations.is_none() {
            self.locations = old.locations;
        }
    }

    /// Whether the CLI has announced the call but not yet said what it does. `OpenCode`
    /// announces a command with only the folder it runs in.
    pub(crate) fn is_waiting(&self) -> bool {
        let says_nothing = is_empty_input(&self.raw_input)
            || self
                .raw_input
                .as_object()
                .is_some_and(|o| o.keys().all(|k| k == "cwd"));
        self.status == "pending" && says_nothing
    }

    /// A `usage_update`'s session cost in USD (`cost: {amount, currency}`).
    pub(crate) fn cost_usd(&self) -> Option<f64> {
        let cost = &self.cost;
        (cost["currency"] == "USD")
            .then(|| cost["amount"].as_f64())
            .flatten()
    }

    /// The CLI's own name of the tool: `name`, or Cursor's `_meta["x.ai/tool"].name`.
    pub(crate) fn tool(&self) -> &str {
        if self.name.is_empty() {
            self.meta["x.ai/tool"]["name"].as_str().unwrap_or("")
        } else {
            &self.name
        }
    }

    /// The text of an `agent_message_chunk`.
    pub(crate) fn chunk_text(&self) -> &str {
        if self.content["type"] == "text" {
            self.content["text"].as_str().unwrap_or("")
        } else {
            ""
        }
    }

    /// A finished tool call; a command that exited non-zero is an error.
    pub(crate) fn result(&self) -> ToolResult {
        // Cursor CLI names it `exitCode`, beside `stdout` and `stderr`.
        let exit_code = self.raw_output["exit_code"]
            .as_i64()
            .or_else(|| self.raw_output["exitCode"].as_i64());
        let field = |k: &str| self.raw_output[k].as_str().unwrap_or("");
        let mut text = match &self.raw_output {
            // Cursor CLI: a command's streams, or the content of a file it read.
            Value::Object(o) if !o.contains_key("output") => {
                [field("stdout"), field("stderr"), field("content")].concat()
            }
            Value::Object(o)
                if o.get("output")
                    .is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                    || exit_code.is_some() =>
            {
                self.raw_output["output"].as_str().unwrap_or("").to_owned()
            }
            Value::String(s) => s.clone(),
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::Array(_)
            | Value::Object(_) => String::new(),
        };
        if text.is_empty() {
            text = content_text(&self.content);
        }
        ToolResult {
            id: self.tool_call_id.clone(),
            is_error: self.status == "failed" || exit_code.is_some_and(|c| c != 0),
            output: crate::event::clip_output(&text),
        }
    }
}

fn content_text(raw: &Value) -> String {
    let Some(blocks) = raw.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for b in blocks {
        if let Some(t) = b["content"]["text"].as_str().filter(|t| !t.is_empty()) {
            parts.push(t.to_owned());
        } else if b["type"] == "diff"
            && let Some(p) = b["path"].as_str().filter(|p| !p.is_empty())
        {
            parts.push(format!("edited {p}"));
        }
    }
    parts.join("\n")
}

/// agy tool names in Claude Code vocabulary, so permission rules apply uniformly (§9.1).
fn known_tool(name: &str) -> Option<&'static str> {
    Some(match name {
        "run_command" => "Bash",
        "write_file" | "write_to_file" => "Write",
        "replace_file_content" | "multi_replace_file_content" | "edit_file" => "Edit",
        "view_file" | "read_file" => "Read",
        "list_dir" | "find_by_name" => "Glob",
        "grep_search" => "Grep",
        "read_url_content" => "WebFetch",
        "search_web" => "WebSearch",
        _ => return None,
    })
}

/// OpenCode's search tools, `grep` and `glob`. With an input we do not know, or a pattern
/// that climbs, they may look somewhere we do not see: `None`, and the request asks.
fn search_tool(name: &str, input: &Value) -> Option<&'static str> {
    let tool = match name {
        "grep" => "Grep",
        "glob" => "Glob",
        _ => return None,
    };
    let known = input
        .as_object()?
        .iter()
        .all(|(k, v)| v.is_string() && ["pattern", "path", "include"].contains(&k.as_str()));
    let pattern = input["pattern"].as_str()?;
    let climbs = tool == "Glob"
        && (pattern.contains("..")
            || pattern.starts_with(['/', '\\', '~'])
            || pattern.contains(':'));
    (known && !climbs).then_some(tool)
}

/// Maps an agy tool to OpenChef's vocabulary; `ask_user` names OpenChef's MCP server.
/// MCP tools appear as `mcp_<server>_<tool>`, or since agy 1.5 as `call_mcp_tool`
/// whose input names the server and tool.
pub(crate) fn tool_name(name: &str, kind: &str, input: &Value, ask_user: Option<&str>) -> String {
    if let Some(n) = known_tool(name).or_else(|| search_tool(name, input)) {
        return n.to_owned();
    }
    // Cursor CLI's, named by `cursor::cli::describe`.
    if name.starts_with("mcp__") {
        return name.to_owned();
    }
    // Cursor: `use_tool` (and its request, `variant: "MCPTool"`) with `server__tool`.
    if (name == "use_tool" || input["variant"] == "MCPTool")
        && let Some((server, tool)) = input["tool_name"].as_str().and_then(|t| t.split_once("__"))
        && !server.is_empty()
        && !tool.is_empty()
    {
        return format!("mcp__{server}__{tool}");
    }
    if name == "call_mcp_tool"
        && let (Some(server), Some(tool)) =
            (input["ServerName"].as_str(), input["ToolName"].as_str())
        && !server.is_empty()
        && !tool.is_empty()
    {
        return format!("mcp__{server}__{tool}");
    }
    // OpenCode: `<server>_<tool>` for OpenChef's own server (no other server can take
    // that name: OpenChef sessions read no project configuration, D-090).
    if let Some(server) = ask_user
        && let Some(tool) = name.strip_prefix(&format!("{server}_"))
        && !tool.is_empty()
    {
        return format!("mcp__{server}__{tool}");
    }
    if let Some(rest) = name.strip_prefix("mcp_") {
        if let Some(server) = ask_user
            && let Some(tool) = rest.strip_prefix(&format!("{server}_"))
        {
            return format!("mcp__{server}__{tool}");
        }
        return match rest.find('_') {
            Some(i) if i > 0 => format!("mcp__{}__{}", &rest[..i], &rest[i + 1..]),
            _ => format!("mcp__{rest}"),
        };
    }
    match kind {
        "execute" => "Bash".to_owned(),
        "edit" | "delete" | "move" => "Edit".to_owned(),
        "read" => "Read".to_owned(),
        "fetch" => "WebFetch".to_owned(),
        _ if !name.is_empty() => name.to_owned(),
        _ => kind.to_owned(),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct PermissionOption {
    #[serde(default, rename = "optionId")]
    option_id: String,
    #[serde(default)]
    kind: String,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct PermissionParams {
    #[serde(default, rename = "toolCall")]
    pub(crate) tool_call: Update,
    #[serde(default)]
    options: Vec<PermissionOption>,
}

impl PermissionParams {
    /// The id of the first option of `kind` (D-016: ids changed between agy versions,
    /// kinds did not).
    pub(crate) fn option_id(&self, kind: &str) -> Option<&str> {
        self.options
            .iter()
            .find(|o| o.kind == kind)
            .map(|o| o.option_id.as_str())
    }

    /// Whether the request has an option with this id.
    pub(crate) fn offers(&self, id: &str) -> bool {
        self.options.iter().any(|o| o.option_id == id)
    }

    /// The normalized request.
    pub(crate) fn approval_request(
        &self,
        session: SessionRef,
        raw: &Value,
        ask_user: Option<&str>,
    ) -> ApprovalRequest {
        let tc = &self.tool_call;
        let tool = tool_name(tc.tool(), &tc.tool_kind, &tc.raw_input, ask_user);
        let input = &tc.raw_input;
        let field = |k: &str| input[k].as_str().unwrap_or("").to_owned();
        let mut description = field("toolSummary");
        let (kind, command) = if tool == "Bash" {
            // agy names it `CommandLine`, OpenCode `command`.
            let mut command = field("CommandLine");
            if command.is_empty() {
                command = field("command");
            }
            if command.is_empty() {
                command.clone_from(&tc.title);
            }
            if input["BypassSandbox"] == true {
                // D-015: the command wants to leave the read-only, offline sandbox.
                format!("{description} (runs outside the agy sandbox)")
                    .trim()
                    .clone_into(&mut description);
            }
            (RequestKind::Command, Some(command))
        } else if tool == "Write" || tool == "Edit" {
            (RequestKind::FileChange, None)
        } else {
            (RequestKind::Tool, None)
        };
        let mut paths: Vec<String> = Vec::new();
        let locations = tc.locations.iter().flatten().map(|l| l.path.clone());
        for p in [
            field("Path"),
            field("TargetFile"),
            field("AbsolutePath"),
            field("path"),
            field("file_path"),
        ]
        .into_iter()
        .chain(locations)
        {
            if !p.is_empty() && !paths.contains(&p) {
                paths.push(p);
            }
        }
        if paths.is_empty() && search_tool(tc.tool(), input).is_some() {
            paths.push(".".to_owned()); // the folder the session runs in
        }
        ApprovalRequest {
            session,
            kind,
            tool,
            command,
            paths,
            description,
            input: input.clone(),
            raw: raw.clone(),
        }
    }
}

pub(crate) fn selected(id: &str) -> Value {
    json!({ "outcome": { "outcome": "selected", "optionId": id } })
}

pub(crate) fn cancelled() -> Value {
    json!({ "outcome": { "outcome": "cancelled" } })
}

/// A tool call's identity for loop detection, without prose that changes between
/// identical calls.
pub(crate) fn signature(name: &str, input: &Value) -> String {
    let mut v = input.clone();
    if let Value::Object(m) = &mut v {
        drop(m.remove("toolSummary"));
        drop(m.remove("WaitMsBeforeAsync"));
    }
    // serde_json's map keeps keys sorted, so re-encoding canonicalizes.
    format!("{name}:{v}")
}

/// The `session/new` and `session/load` parameter (ACP stdio servers; env as
/// name/value pairs).
pub(crate) fn mcp_servers(m: Option<&McpServer>) -> Value {
    let Some(m) = m else { return json!([]) };
    let mut env: Vec<&(String, String)> = m.env.iter().collect();
    env.sort_by(|a, b| a.0.cmp(&b.0));
    let env: Vec<Value> = env
        .into_iter()
        .map(|(k, v)| json!({ "name": k, "value": v }))
        .collect();
    json!([{ "name": m.name, "command": m.command.to_string_lossy(), "args": m.args, "env": env }])
}

#[cfg(test)]
mod tests {
    use openchef_core::Effort;
    use serde_json::{Value, json};

    use super::{
        ConfigOption, OptionValue, PermissionParams, PromptResult, Update, add_usage,
        classify_error, mcp_servers, signature, stop_failure, thought_level, tool_name,
    };
    use crate::{FailureKind, McpServer, RequestKind, SessionRef, Usage};

    fn opts(levels: &[&str]) -> Vec<ConfigOption> {
        let levels = levels
            .iter()
            .map(|l| OptionValue {
                value: (*l).to_owned(),
            })
            .collect();
        vec![
            ConfigOption {
                id: "model".into(),
                current_value: "gemini-3.8-flash".into(),
                options: Vec::new(),
            },
            ConfigOption {
                id: "thought_level".into(),
                current_value: "high".into(),
                options: levels,
            },
        ]
    }

    #[test]
    fn thought_levels() {
        let full = opts(&["low", "medium", "high", "xhigh"]);
        let flash = opts(&["low", "medium", "high"]);
        let cases = [
            (Some(Effort::Low), &full, Some("low")),
            (Some(Effort::Medium), &full, Some("medium")),
            (Some(Effort::High), &full, Some("high")),
            (Some(Effort::Max), &full, Some("xhigh")),
            (Some(Effort::Max), &flash, Some("high")),
            (None, &full, None),
        ];
        for (e, o, want) in cases {
            assert_eq!(
                thought_level("thought_level", e, o).as_deref(),
                want,
                "{e:?}"
            );
        }
        let model_only = vec![ConfigOption {
            id: "model".into(),
            ..ConfigOption::default()
        }];
        assert_eq!(
            thought_level("thought_level", Some(Effort::Low), &model_only),
            None,
            "no thinking option"
        );
        assert_eq!(
            thought_level(
                "thought_level",
                Some(Effort::Low),
                &opts(&["medium", "high"])
            )
            .as_deref(),
            Some("medium"),
            "lowest offered"
        );
    }

    /// D-170: OpenCode's search tools are reads of the folder they name, else of the one the
    /// session runs in. What may look somewhere we do not see keeps its own name and asks.
    #[test]
    fn opencode_searches_are_reads() {
        let session = SessionRef {
            runtime: "opencode".into(),
            id: "s1".into(),
        };
        let request = |name: &str, input: Value| {
            let raw = json!({ "toolCall": { "toolCallId": "c", "name": name, "kind": "search",
                "locations": [], "rawInput": input }, "options": [] });
            let p: PermissionParams = serde_json::from_value(raw.clone()).unwrap();
            let r = p.approval_request(session.clone(), &raw, None);
            (r.tool, r.paths)
        };
        let reads = |tool: &str, path: &str| (tool.to_owned(), vec![path.to_owned()]);
        assert_eq!(
            request("grep", json!({"pattern": "a|b"})),
            reads("Grep", ".")
        );
        assert_eq!(
            request("grep", json!({"pattern": "/etc", "path": "/etc"})),
            reads("Grep", "/etc")
        );
        assert_eq!(
            request("glob", json!({"pattern": "src/**/*.rs"})),
            reads("Glob", ".")
        );
        for (name, input) in [
            ("glob", json!({"pattern": "/etc/*"})),
            ("glob", json!({"pattern": "../*"})),
            ("glob", json!({"pattern": "C:/*"})),
            ("grep", json!({"pattern": "x", "dir": "/etc"})),
            ("grep", json!({"pattern": "x", "path": ["/etc"]})),
            ("grep", json!({})),
        ] {
            assert_eq!(request(name, input.clone()).0, name, "{input}");
        }
    }

    #[test]
    fn usage_and_stop() {
        let r: PromptResult = serde_json::from_value(json!({"stopReason": "end_turn", "usage": {"inputTokens": 2271,
            "outputTokens": 3, "cachedReadTokens": 17962, "cachedWriteTokens": 0, "thoughtTokens": 7, "totalTokens": 20243}}))
        .unwrap();
        let u = r.usage();
        assert_eq!(
            (u.input_tokens, u.output_tokens, u.cache_read_tokens),
            (2271, 10, 17962)
        );
        assert_eq!(PromptResult::default().usage(), Usage::default());
        let sum = add_usage(&u, &u);
        assert_eq!(
            (sum.input_tokens, sum.output_tokens, sum.cache_read_tokens),
            (4542, 20, 35924)
        );
        for (reason, want) in [
            ("cancelled", FailureKind::Interrupted),
            ("max_tokens", FailureKind::Unknown),
            ("refusal", FailureKind::Unknown),
            ("???", FailureKind::Unknown),
        ] {
            assert_eq!(stop_failure(reason, None), Some(want), "{reason}");
        }
        assert_eq!(stop_failure("end_turn", None), None);
        assert_eq!(
            stop_failure("cancelled", Some(FailureKind::Timeout)),
            Some(FailureKind::Timeout),
            "our reason wins"
        );
    }

    #[test]
    fn classify_errors() {
        let cases = [
            (
                "json-rpc error -32603: RESOURCE_EXHAUSTED: quota exceeded",
                FailureKind::QuotaExhausted,
            ),
            ("You have no remaining credits", FailureKind::QuotaExhausted),
            ("429 Too Many Requests", FailureKind::RateLimited),
            ("model is overloaded", FailureKind::RateLimited),
            ("UNAUTHENTICATED: please login", FailureKind::Auth),
            (
                "[API Error: 404 This model is unavailable for free. The paid version is available now]",
                FailureKind::NotInPlan,
            ),
            ("membership required", FailureKind::NotInPlan),
            (
                "Internal error: Google Gemini requires a Google Cloud project. Enable the \
                 Gemini for Google Cloud API on a project you control",
                FailureKind::NotInPlan,
            ),
            ("503 Service Unavailable", FailureKind::RateLimited),
            (
                "prompt is too long for the context window",
                FailureKind::ContextOverflow,
            ),
            ("something else", FailureKind::Unknown),
        ];
        for (msg, want) in cases {
            assert_eq!(classify_error(msg), want, "{msg}");
        }
    }

    #[test]
    fn tool_names() {
        let cases = [
            ("run_command", "execute", None, "Bash"),
            ("write_file", "edit", None, "Write"),
            ("replace_file_content", "edit", None, "Edit"),
            ("view_file", "read", None, "Read"),
            ("read_url_content", "fetch", None, "WebFetch"),
            (
                "mcp_openchef_ask_user",
                "other",
                Some("openchef"),
                "mcp__openchef__ask_user",
            ),
            (
                "mcp_open_chef_ask_user",
                "other",
                Some("open_chef"),
                "mcp__open_chef__ask_user",
            ),
            (
                "mcp_github_list_prs",
                "other",
                Some("openchef"),
                "mcp__github__list_prs",
            ),
            (
                "openchef_say",
                "other",
                Some("openchef"),
                "mcp__openchef__say",
            ),
            ("openchef_", "other", Some("openchef"), "openchef_"),
            ("brand_new_exec", "execute", None, "Bash"),
            ("brand_new", "other", None, "brand_new"),
            ("", "think", None, "think"),
        ];
        for (name, kind, ask, want) in cases {
            assert_eq!(
                tool_name(name, kind, &Value::Null, ask),
                want,
                "{name}/{kind}"
            );
        }
        let call = |server: &str, tool: &str| json!({"ServerName": server, "ToolName": tool, "Arguments": {}});
        for (input, want) in [
            (call("openchef", "ask_user"), "mcp__openchef__ask_user"),
            (call("github", "list_prs"), "mcp__github__list_prs"),
            (json!({"ServerName": "github"}), "Bash"),
        ] {
            assert_eq!(
                tool_name("call_mcp_tool", "execute", &input, Some("openchef")),
                want,
                "{input}"
            );
        }
    }

    #[test]
    fn approval_request_normalization() {
        let parse = |v: Value| serde_json::from_value::<PermissionParams>(v).unwrap();
        let session = || SessionRef {
            runtime: "agy".into(),
            id: "s".into(),
        };
        let bypass = parse(
            json!({"sessionId": "s", "toolCall": {"toolCallId": "c1", "name": "run_command", "kind": "execute",
            "title": "echo a > cmd.txt", "rawInput": {"BypassSandbox": true, "CommandLine": "echo a > cmd.txt", "toolSummary": "Write a to cmd.txt"}},
            "options": [{"kind": "allow_once", "optionId": "allow"}, {"kind": "reject_once", "optionId": "deny"}]}),
        );
        let r = bypass.approval_request(session(), &json!({}), Some("openchef"));
        assert!(
            r.kind == RequestKind::Command
                && r.tool == "Bash"
                && r.command.as_deref() == Some("echo a > cmd.txt"),
            "{r:?}"
        );
        assert!(r.description.contains("outside the agy sandbox"), "{r:?}");
        assert_eq!(
            (
                bypass.option_id("allow_once"),
                bypass.option_id("reject_once"),
                bypass.option_id("allow_always")
            ),
            (Some("allow"), Some("deny"), None)
        );
        let edit = parse(
            json!({"toolCall": {"toolCallId": "c2", "name": "write_file", "kind": "edit", "title": "File edit.txt",
            "rawInput": {"Content": "x", "Path": "/w/edit.txt"}, "locations": [{"path": "/w/edit.txt"}, {"path": "/w/other.txt"}]}}),
        );
        let r = edit.approval_request(session(), &Value::Null, None);
        assert!(
            r.kind == RequestKind::FileChange
                && r.tool == "Write"
                && r.paths == ["/w/edit.txt", "/w/other.txt"],
            "{r:?}"
        );
        let mcp = parse(
            json!({"toolCall": {"name": "mcp_openchef_ask_user", "kind": "other", "title": "Run", "rawInput": {"question": "?"}}}),
        );
        let r = mcp.approval_request(session(), &Value::Null, Some("openchef"));
        assert!(
            r.kind == RequestKind::Tool && r.tool == "mcp__openchef__ask_user",
            "{r:?}"
        );
        // agy 1.5.28: an MCP call is `call_mcp_tool` of kind execute, naming the server
        // and tool in its input; it is that MCP tool, not a command.
        let call = parse(
            json!({"toolCall": {"name": "call_mcp_tool", "kind": "execute", "title": "MCP Tool say", "status": "pending",
            "toolCallId": "call_1", "rawInput": {"Arguments": {"conversation": 1, "text": "Hi"}, "ServerName": "openchef", "ToolName": "say"}}}),
        );
        let r = call.approval_request(session(), &Value::Null, Some("openchef"));
        assert!(
            r.kind == RequestKind::Tool && r.tool == "mcp__openchef__say" && r.command.is_none(),
            "{r:?}"
        );
        // Cursor (grok 2.0.15): no `name`, the tool in `_meta`, the input under `variant`.
        let cursor_mcp = parse(
            json!({"toolCall": {"kind": "other", "title": "openchef__say",
            "rawInput": {"variant": "MCPTool", "tool_name": "openchef__say", "tool_input": {"text": "hi"}},
            "_meta": {"x.ai/tool": {"name": "use_tool", "kind": "use_tool"}}}}),
        );
        let r = cursor_mcp.approval_request(session(), &Value::Null, Some("openchef"));
        assert!(
            r.kind == RequestKind::Tool && r.tool == "mcp__openchef__say",
            "{r:?}"
        );
        let cursor_bash = parse(
            json!({"toolCall": {"kind": "execute", "title": "Execute `echo hi > out.txt`",
            "rawInput": {"variant": "Bash", "command": "echo hi > out.txt", "is_background": false},
            "_meta": {"x.ai/tool": {"name": "run_terminal_command", "kind": "execute"}}}}),
        );
        let r = cursor_bash.approval_request(session(), &Value::Null, Some("openchef"));
        assert!(
            r.kind == RequestKind::Command
                && r.tool == "Bash"
                && r.command.as_deref() == Some("echo hi > out.txt"),
            "{r:?}"
        );
        let cursor_edit = parse(
            json!({"toolCall": {"kind": "edit", "title": "Edit `/w/calc.py`",
            "rawInput": {"file_path": "/w/calc.py"},
            "_meta": {"x.ai/tool": {"name": "search_replace", "kind": "edit"}}}}),
        );
        let r = cursor_edit.approval_request(session(), &Value::Null, Some("openchef"));
        assert!(
            r.kind == RequestKind::FileChange && r.tool == "Edit" && r.paths == ["/w/calc.py"],
            "{r:?}"
        );
        let plain = parse(
            json!({"toolCall": {"name": "run_command", "kind": "execute", "title": "ls", "rawInput": {}}}),
        );
        let r = plain.approval_request(session(), &Value::Null, None);
        assert!(
            r.command.as_deref() == Some("ls") && !r.description.contains("sandbox"),
            "{r:?}"
        );
    }

    #[test]
    fn update_parsing() {
        let u = |v: Value| serde_json::from_value::<Update>(v).unwrap();
        assert_eq!(u(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "OK"}})).chunk_text(), "OK");
        assert_eq!(u(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "image", "data": "..."}})).chunk_text(), "");
        let cases = [
            (
                json!({"toolCallId": "c", "status": "completed", "rawOutput": {"exit_code": 0, "output": "fine"}}),
                false,
                "fine",
            ),
            (
                json!({"toolCallId": "c", "status": "completed", "rawOutput": {"exit_code": 1, "output": "zsh: operation not permitted"}}),
                true,
                "zsh: operation not permitted",
            ),
            (
                json!({"toolCallId": "c", "status": "failed", "rawOutput": "permission check failed"}),
                true,
                "permission check failed",
            ),
            (
                json!({"toolCallId": "c", "status": "completed", "rawOutput": {}, "content": [{"type": "diff", "path": "/w/a", "newText": "x"}]}),
                false,
                "edited /w/a",
            ),
            (
                json!({"toolCallId": "c", "status": "completed", "content": [{"type": "content", "content": {"type": "text", "text": "from content"}}]}),
                false,
                "from content",
            ),
        ];
        for (raw, is_error, out) in cases {
            let r = u(raw.clone()).result();
            assert!(
                r.is_error == is_error && r.output == out && r.id == "c",
                "{raw}: {r:?}"
            );
        }
    }

    #[test]
    fn signature_ignores_prose() {
        let a = signature(
            "Bash",
            &json!({"CommandLine": "ls", "toolSummary": "List files", "WaitMsBeforeAsync": 5000}),
        );
        let b = signature(
            "Bash",
            &json!({"toolSummary": "Show the files", "CommandLine": "ls"}),
        );
        assert!(a == b && a.contains(r#""CommandLine":"ls""#), "{a} vs {b}");
    }

    #[test]
    fn mcp_servers_param() {
        assert_eq!(mcp_servers(None), json!([]));
        let m = McpServer {
            name: "openchef".into(),
            command: "/bin/oc".into(),
            args: Vec::new(),
            env: vec![("B".into(), "2".into()), ("A".into(), "1".into())],
            tool_timeout: None,
        };
        assert_eq!(
            mcp_servers(Some(&m)),
            json!([{"args": [], "command": "/bin/oc", "env": [{"name": "A", "value": "1"}, {"name": "B", "value": "2"}], "name": "openchef"}])
        );
    }
}
