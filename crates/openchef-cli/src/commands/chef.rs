//! `openchef chef` (R7.C1, D-046): Chef's state. Chef cannot be switched off (D-062).

use std::io::Write;

use openchef_api::{ChefWire, friendly};
use openchef_config::Paths;

use crate::cli::ChefArgs;
use crate::commands::daemon::{CLIENT_NAME, client_runtime, report};
use crate::exit;

pub(crate) fn run(out: &mut dyn Write, paths: &Paths, args: &ChefArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = openchef_api::Client::dial(&paths.socket, CLIENT_NAME).await?;
        let result = c.chef().await;
        c.close();
        let chef = result.map_err(|e| anyhow::anyhow!(friendly(&e)))?;
        report(out, args.json, &chef, &shown(&chef))?;
        Ok(exit::OK)
    })
}

/// Chef for people: state and agent on one line, then the last note.
pub(crate) fn shown(c: &ChefWire) -> String {
    let model = match (&c.model, &c.effort) {
        (Some(m), Some(e)) => format!(" ({m}, {e})"),
        (Some(m), None) => format!(" ({m})"),
        (None, _) => String::new(),
    };
    let agent = c
        .agent
        .as_ref()
        .map_or_else(String::new, |a| format!(" · {a}{model}"));
    let rotations = if c.rotations > 0 {
        format!(", {} rotations", c.rotations)
    } else {
        String::new()
    };
    let economy = c.economy.as_ref().map_or_else(String::new, |e| {
        format!(
            " · saving quota: {}",
            openchef_tui::footer::economy_words(e)
        )
    });
    let note = c
        .note
        .as_ref()
        .map_or_else(String::new, |n| format!("\nnote     {n}"));
    let doing = c
        .doing
        .as_ref()
        .map_or_else(String::new, |d| format!(" ({d})"));
    format!(
        "chef     {}{doing}{agent} · {} turns{rotations}{economy}{note}",
        c.state, c.turns
    )
}

#[cfg(test)]
mod tests {
    use openchef_api::ChefWire;

    #[test]
    fn shown_names_state_agent_and_note() {
        let c = ChefWire {
            state: "thinking".into(),
            doing: Some("editing a.rs".into()),
            agent: Some("opus".into()),
            model: Some("claude-opus".into()),
            effort: Some("medium".into()),
            pool: Some("claude-max".into()),
            turns: 3,
            rotations: 1,
            note: Some("task abc loops on cargo test".into()),
            why: Vec::new(),
            economy: None,
            chosen: None,
            runtimes: Vec::new(),
        };
        assert_eq!(
            super::shown(&c),
            "chef     thinking (editing a.rs) · opus (claude-opus, medium) · 3 turns, 1 rotations\nnote     task abc loops on cargo test"
        );
        let saving = ChefWire {
            economy: Some("slow heartbeat".into()),
            note: None,
            ..c
        };
        assert_eq!(
            super::shown(&saving),
            "chef     thinking (editing a.rs) · opus (claude-opus, medium) · 3 turns, 1 rotations · saving quota: Chef checks in less often"
        );
        let off = ChefWire {
            state: "off".into(),
            ..ChefWire::default()
        };
        assert_eq!(super::shown(&off), "chef     off · 0 turns");
    }
}
