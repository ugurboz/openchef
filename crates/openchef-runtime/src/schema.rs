//! Validates agent answers against the JSON Schema a turn asked for (§7.5, D-017),
//! ported from Go `internal/schema`. Claude and Codex enforce schemas natively;
//! runtimes without that (agy) prompt for JSON, extract it from the reply and
//! validate it here.

use jsonschema::{Retrieve, Uri, Validator};
use serde_json::Value;

use crate::Error;

/// Refuses every external reference: a turn schema must be self-contained, and
/// compiling it must never read files or the network.
struct NoRetrieve;

impl Retrieve for NoRetrieve {
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!("external reference {uri} is not allowed").into())
    }
}

/// A compiled JSON Schema.
pub struct Schema {
    validator: Validator,
}

impl std::fmt::Debug for Schema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Schema").finish_non_exhaustive()
    }
}

impl Schema {
    /// Compiles `raw`, refusing invalid schemas and external references.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidSchema`] when `raw` is not a valid, self-contained schema.
    pub fn compile(raw: &Value) -> Result<Self, Error> {
        jsonschema::options()
            .with_retriever(NoRetrieve)
            .build(raw)
            .map(|validator| Self { validator })
            .map_err(|e| Error::InvalidSchema {
                reason: e.to_string(),
            })
    }

    /// Checks one document; the error says what is wrong, for a repair prompt.
    ///
    /// # Errors
    ///
    /// The first violation, as text.
    pub fn validate(&self, doc: &Value) -> Result<(), String> {
        self.validator.validate(doc).map_err(|e| e.to_string())
    }
}

/// The JSON value an agent answered with: the whole text, else the last ```` ```json ````
/// (or bare ```` ``` ````) fence, else the outermost `{…}` or `[…]` span. It does not
/// validate against a schema.
///
/// # Errors
///
/// What is wrong with the answer, for a repair prompt.
pub fn extract(text: &str) -> Result<Value, String> {
    let t = text.trim();
    let whole = t.starts_with(['{', '[']).then_some(t);
    let [object, array] = [('{', '}'), ('[', ']')].map(|(open, close)| {
        let (i, j) = (t.find(open)?, t.rfind(close)?);
        (j > i).then(|| &t[i..=j])
    });
    let mut problem = None;
    for s in [whole, last_fence(t), object, array].into_iter().flatten() {
        match parse(s) {
            Ok(v) => return Ok(v),
            Err(e) => problem = problem.or_else(|| Some(broken(s, &e))),
        }
    }
    Err(problem.unwrap_or_else(|| "answer contains no JSON value".to_owned()))
}

/// What is wrong with `s`, with the words before it: a model cannot count columns.
fn broken(s: &str, e: &serde_json::Error) -> String {
    let line = s.lines().nth(e.line().saturating_sub(1)).unwrap_or("");
    let read: Vec<char> = line
        .char_indices()
        .take_while(|(i, _)| *i < e.column())
        .map(|(_, c)| c)
        .collect();
    let last: String = read[read.len().saturating_sub(60)..].iter().collect();
    format!("answer is not valid JSON: {e}, right after `{last}`")
}

/// `s` as JSON. A backslash before a character JSON has no escape for (`\d`, `` \` ``)
/// is taken as a plain one: agents write code into their answers, and one such escape
/// would cost the whole answer.
fn parse(s: &str) -> serde_json::Result<Value> {
    serde_json::from_str(s).or_else(|e| {
        let mut plain = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            plain.push(c);
            if c == '\\'
                && let Some(next) = chars.next()
            {
                if !r#""\/bfnrtu"#.contains(next) {
                    plain.push('\\');
                }
                plain.push(next);
            }
        }
        serde_json::from_str(&plain).map_err(|_| e)
    })
}

fn last_fence(t: &str) -> Option<&str> {
    let end = t.rfind("```")?;
    let start = t[..end].rfind("```")?;
    let mut body = &t[start + 3..end];
    if let Some(nl) = body.find('\n')
        && !body[..nl].contains(['{', '['])
    {
        body = &body[nl + 1..]; // drop the language tag line
    }
    Some(body.trim())
}

/// Appended to a prompt to ask for an answer that satisfies `raw`.
#[must_use]
pub fn instruction(raw: &Value) -> String {
    format!(
        "\n\nAnswer with a single JSON value that satisfies this JSON Schema, and nothing else: \
         no prose, no code fence.\nJSON Schema:\n{raw}"
    )
}

/// The follow-up prompt when an answer failed validation.
#[must_use]
pub fn repair(problem: &str) -> String {
    format!(
        "Your previous answer was not valid for the required JSON Schema ({problem}). Reply again \
         with only the corrected JSON value: no prose, no code fence."
    )
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Schema, extract, instruction, repair};

    fn plan() -> Value {
        json!({"type": "object", "properties": {"steps": {"type": "array", "items": {"type": "string"}, "minItems": 1}},
            "required": ["steps"], "additionalProperties": false})
    }

    #[test]
    fn compile_and_validate() {
        let s = Schema::compile(&plan()).unwrap();
        assert!(s.validate(&json!({"steps": ["a", "b"]})).is_ok());
        for bad in [
            json!({"steps": []}),
            json!({"steps": ["a"], "x": 1}),
            json!({}),
            json!([1]),
            json!("nope"),
        ] {
            assert!(s.validate(&bad).is_err(), "{bad} accepted");
        }
    }

    #[test]
    fn compile_rejects_bad_and_external_schemas() {
        for raw in [
            json!({"type": "nonsense"}),
            json!({"$ref": "https://example.com/s.json"}),
            json!({"$ref": "file:///etc/passwd"}),
        ] {
            assert!(Schema::compile(&raw).is_err(), "{raw} compiled");
        }
        assert!(
            Schema::compile(&json!({"$defs": {"s": {"type": "string"}}, "$ref": "#/$defs/s"}))
                .is_ok(),
            "local $ref"
        );
    }

    #[test]
    fn extract_cases() {
        let cases = [
            (r#"{"steps":["a"]}"#, json!({"steps": ["a"]})),
            ("  [1,2]\n", json!([1, 2])),
            (
                "Here it is:\n```json\n{\"steps\":[\"a\"]}\n```\nDone.",
                json!({"steps": ["a"]}),
            ),
            ("```\n{\"a\":1}\n```", json!({"a": 1})),
            (
                "first ```json\n{\"a\":1}\n``` then ```json\n{\"a\":2}\n```",
                json!({"a": 2}),
            ),
            (
                "The plan is {\"steps\":[\"x\"]} as requested.",
                json!({"steps": ["x"]}),
            ),
            // Live: a whole plan was refused for one escape that JSON does not know.
            (
                r#"{"prompt":"send \`a; name=\"b\"\`, match \d+, C:\\x\n"}"#,
                json!({"prompt": "send \\`a; name=\"b\"\\`, match \\d+, C:\\x\n"}),
            ),
        ];
        for (input, want) in cases {
            assert_eq!(extract(input), Ok(want), "{input:?}");
        }
        for input in ["", "no json here", r#""just a string""#] {
            let none = Err("answer contains no JSON value".to_owned());
            assert_eq!(extract(input), none, "{input:?}");
        }
        // The agent is asked again: it hears what is wrong with the JSON it did send, and
        // where in its own words, as it cannot count columns.
        let broken = extract(r#"{"prompt":"İndir: filename="a.json" ile"}"#).unwrap_err();
        assert!(
            broken.starts_with("answer is not valid JSON: ")
                && broken.ends_with(r#", right after `{"prompt":"İndir: filename="a`"#),
            "{broken}"
        );
    }

    #[test]
    fn prompts() {
        let s = instruction(&plan());
        assert!(s.contains(&plan().to_string()) && s.contains("JSON Schema"));
        assert!(repair("missing steps").contains("missing steps"));
    }
}
