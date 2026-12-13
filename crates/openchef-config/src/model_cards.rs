//! Model cards (D-097): a short card of facts per current model, so Chef chooses a
//! task's model by what the model is, not by what it remembers. The facts come from
//! models.dev (MIT): `scripts/model_cards.py` builds `model_cards.json`, which ships in
//! the binary.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

/// The copy that ships with OpenChef.
const EMBEDDED: &str = include_str!("model_cards.json");

/// Claude Code's aliases (D-092): each names the newest model of its family.
const CLAUDE_ALIASES: &[&str] = &["opus", "sonnet", "haiku", "fable"];

/// One model's facts.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Card {
    /// The model's display name.
    pub name: String,
    /// Its family, without the version (`claude-opus`).
    #[serde(default)]
    pub family: String,
    /// One line on what it is for.
    #[serde(default)]
    pub about: String,
    /// Context window, in tokens.
    #[serde(default)]
    pub context: u64,
    /// Longest answer, in tokens.
    #[serde(default)]
    pub output: u64,
    /// It reasons before answering.
    #[serde(default)]
    pub reasoning: bool,
    /// What it takes in beyond text (`image`, `pdf`, `audio`, `video`).
    #[serde(default)]
    pub input: Vec<String>,
    /// Release date, `YYYY-MM-DD`.
    #[serde(default)]
    pub released: String,
    /// US dollars per million input and output tokens, when published.
    #[serde(default)]
    pub cost: Option<[f64; 2]>,
    /// Its weights are published.
    #[serde(default)]
    pub open_weights: bool,
}

#[derive(Deserialize)]
struct File {
    models: BTreeMap<String, Card>,
}

/// The embedded cards; empty if the copy does not parse (a test guards that).
fn cards() -> &'static BTreeMap<String, Card> {
    static CARDS: OnceLock<BTreeMap<String, Card>> = OnceLock::new();
    CARDS.get_or_init(|| {
        serde_json::from_str::<File>(EMBEDDED).map_or_else(|_| BTreeMap::new(), |f| f.models)
    })
}

/// The card of a model as a CLI lists it: an exact id, a provider-prefixed one
/// (`anthropic/claude-opus-5-5`), one with a variant suffix (`…:free`, Qwen Code's
/// `…(openai)`), or a Claude Code alias (its family's newest).
#[must_use]
pub fn card(listed: &str) -> Option<&'static Card> {
    let cards = cards();
    let bare = listed.split_once('(').map_or(listed, |(id, _)| id).trim();
    let bare = bare.split_once(':').map_or(bare, |(id, _)| id);
    if let Some(c) = cards.get(bare) {
        return Some(c);
    }
    if let Some((_, id)) = bare.rsplit_once('/')
        && let Some(c) = cards.get(id)
    {
        return Some(c);
    }
    CLAUDE_ALIASES
        .contains(&bare)
        .then(|| {
            let family = format!("claude-{bare}");
            cards
                .values()
                .filter(|c| c.family == family)
                .max_by(|a, b| a.released.cmp(&b.released))
        })
        .flatten()
}

/// One line of facts for Chef: name, release month, what it is for, context, reasoning,
/// inputs and price.
#[must_use]
pub fn line(listed: &str) -> Option<String> {
    let c = card(listed)?;
    let mut facts = vec![format!("{} context", tokens(c.context))];
    if c.reasoning {
        facts.push("reasoning".to_owned());
    }
    if !c.input.is_empty() {
        facts.push(format!("takes {}", c.input.join("/")));
    }
    // A `:free` variant (OpenRouter) costs nothing; the card holds the paid price.
    if listed.contains(":free") {
        facts.push("free".to_owned());
    } else if let Some([i, o]) = c.cost {
        facts.push(format!("${i}/${o} per M tokens"));
    }
    if c.open_weights {
        facts.push("open weights".to_owned());
    }
    let month = c.released.get(..7).unwrap_or(&c.released);
    let about = if c.about.is_empty() {
        String::new()
    } else {
        format!(": {}", c.about)
    };
    Some(format!("{} ({month}){about}; {}", c.name, facts.join(", ")))
}

/// `1M`, `200K`: a token count short enough for one line.
fn tokens(n: u64) -> String {
    if n >= 1_000_000 && n.is_multiple_of(1_000_000) {
        format!("{}M", n / 1_000_000)
    } else if n >= 1_000 {
        format!("{}K", n / 1_000)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{EMBEDDED, File, card, line};

    #[test]
    fn the_embedded_cards_parse() {
        let f: File = serde_json::from_str(EMBEDDED).unwrap();
        assert!(f.models.len() > 100, "{}", f.models.len());
    }

    /// A model is found as each CLI lists it.
    #[test]
    fn cards_are_found_as_clis_list_models() {
        let opus = card("opus").unwrap();
        assert_eq!(opus.family, "claude-opus");
        assert!(
            card("claude-opus-5-5").is_some()
                && card("anthropic/claude-opus-5-5").is_some()
                && card("openai/gpt-oss-120b:free(openai)").is_some(),
        );
        assert!(card("no-such-model").is_none());
        let text = line("openai/gpt-oss-120b:free(openai)").unwrap();
        assert!(
            text.starts_with("GPT OSS 120B (2025-08)")
                && text.contains("131K context")
                && text.contains("open weights")
                && text.contains("free")
                && !text.contains("per M tokens"),
            "{text}"
        );
    }
}
