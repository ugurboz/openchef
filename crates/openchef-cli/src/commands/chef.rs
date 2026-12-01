//! `openchef chef [on|off]` (R7.C1, D-046): Chef's state, or turning it on or off.

use std::io::Write;

use openchef_api::{ChefWire, friendly};
use openchef_config::Paths;

use crate::cli::{ChefArgs, OnOff};
use crate::commands::daemon::{CLIENT_NAME, client_runtime, report};
use crate::exit;

pub(crate) fn run(out: &mut dyn Write, paths: &Paths, args: &ChefArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = openchef_api::Client::dial(&paths.socket, CLIENT_NAME).await?;
        let result = match args.state {
            Some(s) => c.set_chef(s == OnOff::On).await,
            None => c.chef().await,
        };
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
    let economy = c
        .economy
        .as_ref()
        .map_or_else(String::new, |e| format!(" · saving quota: {e}"));
    let note = c
        .note
        .as_ref()
        .map_or_else(String::new, |n| format!("\nnote     {n}"));
    format!(
        "chef     {}{agent} · {} turns{rotations}{economy}{note}",
        c.state, c.turns
    )
}

#[cfg(test)]
mod tests {
    use openchef_api::ChefWire;

    #[test]
    fn shown_names_state_agent_and_note() {
        let c = ChefWire {
            enabled: true,
            state: "idle".into(),
            agent: Some("opus".into()),
            model: Some("claude-opus".into()),
            effort: Some("medium".into()),
            pool: Some("claude-max".into()),
            turns: 3,
            rotations: 1,
            note: Some("task abc loops on cargo test".into()),
            why: Vec::new(),
            economy: None,
        };
        assert_eq!(
            super::shown(&c),
            "chef     idle · opus (claude-opus, medium) · 3 turns, 1 rotations\nnote     task abc loops on cargo test"
        );
        let saving = ChefWire {
            economy: Some("slow heartbeat".into()),
            note: None,
            ..c
        };
        assert_eq!(
            super::shown(&saving),
            "chef     idle · opus (claude-opus, medium) · 3 turns, 1 rotations · saving quota: slow heartbeat"
        );
        let off = ChefWire {
            state: "off".into(),
            ..ChefWire::default()
        };
        assert_eq!(super::shown(&off), "chef     off · 0 turns");
    }
}
