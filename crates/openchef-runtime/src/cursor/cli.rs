//! What is Cursor CLI's own in the shared ACP session (D-107), as recorded with build
//! 2026.12.10: how it names models and tools, and which facts it leaves out of a
//! permission request or a result.

use serde_json::{Value, json};

use crate::acp::protocol::{ConfigOption, Update, find_option};

/// The option that skips a question. The CLI asks its own multiple-choice questions as
/// permission requests whose answers are all `allow_once`; allowing one would choose the
/// first answer for the user.
pub(crate) const SKIP_QUESTION: &str = "__ask_question_skip__";

/// A model id without its parameters: `grok-4.7[context=256k,fast=true]` → `grok-4.7`.
pub(crate) fn bare_model(id: &str) -> &str {
    id.split_once('[').map_or(id, |(bare, _)| bare)
}

/// The value the session takes for `model`: the offered one, with its parameters.
pub(crate) fn model_value(model: &str, opts: &[ConfigOption]) -> Result<String, String> {
    let offered = find_option(opts, "model").map_or(&[][..], |o| &o.options);
    offered
        .iter()
        .find(|v| v.value == model)
        .or_else(|| offered.iter().find(|v| bare_model(&v.value) == model))
        .map(|v| v.value.clone())
        .ok_or_else(|| format!("Cursor CLI does not offer the model {model}"))
}

/// The failure for an answer that only says the account's plan has no such model: the
/// turn ends normally and nothing was done.
pub(crate) fn account_problem(answer: &str) -> Option<String> {
    (answer.trim() == "Upgrade your plan to continue").then(|| {
        "Cursor: the account's plan does not include this model; choose another or upgrade"
            .to_owned()
    })
}

/// Adds what `news` says of a tool call to what is known of it. The CLI announces a call
/// first and sends its input, title and status in later updates.
pub(crate) fn merge(known: &mut Update, news: Update) {
    let old = std::mem::replace(known, news);
    for (now, before) in [
        (&mut known.title, old.title),
        (&mut known.tool_kind, old.tool_kind),
        (&mut known.name, old.name),
        (&mut known.status, old.status),
    ] {
        if now.is_empty() {
            *now = before;
        }
    }
    if is_empty(&known.raw_input) {
        known.raw_input = old.raw_input;
    }
    if known.locations.is_none() {
        known.locations = old.locations;
    }
}

/// Whether the CLI has announced the call but not yet said what it does.
pub(crate) fn is_waiting(call: &Update) -> bool {
    call.status == "pending" && is_empty(&call.raw_input)
}

/// Whether a finished edit changed nothing: the CLI reports a write it could not make as
/// `completed`, without the change it otherwise shows.
pub(crate) fn made_no_change(call: &Update) -> bool {
    matches!(call.tool_kind.as_str(), "edit" | "delete")
        && call.status == "completed"
        && call.raw_output.is_null()
        && call.content.as_array().is_none_or(Vec::is_empty)
}

/// Names the call's tool in `name`, and fills in the command, path or arguments the CLI
/// gives only as text.
pub(crate) fn describe(call: &mut Update) {
    if let (Some(server), Some(tool)) = (
        call.raw_input["providerIdentifier"].as_str(),
        call.raw_input["toolName"].as_str(),
    ) {
        call.name = format!("mcp__{server}__{tool}");
        return;
    }
    match call.tool_kind.as_str() {
        "other" => {
            if let Some((server, tool)) = mcp_title(&call.title) {
                call.name = format!("mcp__{server}__{tool}");
                if is_empty(&call.raw_input) {
                    call.raw_input = json_block(&call.content).unwrap_or(Value::Null);
                }
            }
        }
        "search" if call.title.starts_with("Web search") => "WebSearch".clone_into(&mut call.name),
        "search" => "Grep".clone_into(&mut call.name),
        "execute" if is_empty(&call.raw_input) => {
            if let Some(command) = quoted(&call.title) {
                call.raw_input = json!({ "command": command });
            }
        }
        "edit" | "delete" if is_empty(&call.raw_input) && call.locations.is_none() => {
            if let Some(path) = quoted(&call.title) {
                call.raw_input = json!({ "path": path });
            }
        }
        _ => {}
    }
}

fn is_empty(input: &Value) -> bool {
    input.is_null() || input.as_object().is_some_and(serde_json::Map::is_empty)
}

/// The server and tool in a request's title, `<server>-<tool>: <tool>`.
fn mcp_title(title: &str) -> Option<(&str, &str)> {
    let (id, tool) = title.rsplit_once(": ")?;
    let server = id.strip_suffix(tool)?.strip_suffix('-')?;
    (!server.is_empty() && !tool.is_empty()).then_some((server, tool))
}

/// The text a title shows as code, between its first and last backtick.
fn quoted(title: &str) -> Option<String> {
    let (_, rest) = title.split_once('`')?;
    let (text, _) = rest.rsplit_once('`')?;
    (!text.is_empty()).then(|| text.replace("\\`", "`"))
}

/// The arguments a request shows as a fenced JSON block.
fn json_block(content: &Value) -> Option<Value> {
    let text = content[0]["content"]["text"].as_str()?;
    let body = text.trim().strip_prefix("```json")?.strip_suffix("```")?;
    serde_json::from_str(body).ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::{Value, json};

    use super::{account_problem, describe, made_no_change, mcp_title, model_value, quoted};
    use crate::acp::protocol::{ConfigOption, Update};

    fn update(v: Value) -> Update {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_bare_model_becomes_the_offered_value() {
        let opts: Vec<ConfigOption> = serde_json::from_value(json!([{
            "id": "model",
            "currentValue": "default[]",
            "options": [
                { "value": "default[]" },
                { "value": "grok-4.7[context=256k,reasoning_effort=high,fast=true]" },
                { "value": "gemini-3.1-pro[]" },
            ],
        }]))
        .unwrap();
        for (asked, value) in [
            (
                "grok-4.7",
                "grok-4.7[context=256k,reasoning_effort=high,fast=true]",
            ),
            ("gemini-3.1-pro[]", "gemini-3.1-pro[]"),
            ("default", "default[]"),
        ] {
            assert_eq!(model_value(asked, &opts).as_deref(), Ok(value));
        }
        let refused = model_value("grok-4", &opts).unwrap_err();
        assert!(
            refused.contains("does not offer the model grok-4"),
            "{refused}"
        );
    }

    #[test]
    fn calls_are_named_from_what_the_cli_says() {
        for (call, name, input) in [
            (
                json!({ "kind": "other", "title": "openchef-ask_user: ask_user", "content":
                    [{ "type": "content", "content": { "type": "text",
                       "text": "```json\n{\n  \"question\": \"colour?\"\n}\n```" } }] }),
                "mcp__openchef__ask_user",
                json!({ "question": "colour?" }),
            ),
            (
                json!({ "kind": "execute", "title": "`echo \\`date\\``" }),
                "",
                json!({ "command": "echo `date`" }),
            ),
            (
                json!({ "kind": "edit", "title": "Delete `/w/a b.txt`" }),
                "",
                json!({ "path": "/w/a b.txt" }),
            ),
            (
                json!({ "kind": "search", "title": "Web search: rust" }),
                "WebSearch",
                Value::Null,
            ),
            (
                json!({ "kind": "search", "title": "grep \"x\"" }),
                "Grep",
                Value::Null,
            ),
            // A command whose text looks like an MCP title is still a command.
            (
                json!({ "kind": "execute", "title": "openchef-ask_user: ask_user" }),
                "",
                Value::Null,
            ),
        ] {
            let mut u = update(call.clone());
            describe(&mut u);
            assert_eq!((u.name.as_str(), &u.raw_input), (name, &input), "{call}");
        }
        assert_eq!(
            mcp_title("my-server-do-it: do-it"),
            Some(("my-server", "do-it"))
        );
        assert_eq!(mcp_title("MCP: tool"), None);
        assert_eq!(quoted("Edit File"), None);
    }

    #[test]
    fn an_edit_without_its_change_did_nothing() {
        let done = |content: Value| {
            update(json!({ "kind": "edit", "status": "completed", "content": content }))
        };
        assert!(made_no_change(&done(Value::Null)));
        assert!(!made_no_change(&done(
            json!([{ "type": "diff", "path": "a" }])
        )));
    }

    #[test]
    fn a_plan_without_the_model_is_a_failure() {
        assert!(account_problem("\n\nUpgrade your plan to continue").is_some());
        assert!(account_problem("Upgrade your plan to continue by editing a.txt").is_none());
    }
}
