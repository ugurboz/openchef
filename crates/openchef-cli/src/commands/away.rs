//! `openchef away [on|off] [--no-sandbox]` (D-079): the user's "I am away" switch.

use std::io::Write;

use openchef_api::{AwayWire, friendly};
use openchef_config::Paths;

use crate::cli::{AwayArgs, OnOff};
use crate::commands::daemon::{CLIENT_NAME, client_runtime, report};
use crate::exit;

pub(crate) fn run(out: &mut dyn Write, paths: &Paths, args: &AwayArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = openchef_api::Client::dial(&paths.socket, CLIENT_NAME).await?;
        let result = match args.state {
            None => c.away().await,
            Some(state) => {
                c.set_away(AwayWire {
                    on: state == OnOff::On,
                    sandbox: !args.no_sandbox,
                })
                .await
            }
        };
        c.close();
        let away = result.map_err(|e| anyhow::anyhow!(friendly(&e)))?;
        report(out, args.json, &away, &shown(away))?;
        Ok(exit::OK)
    })
}

/// The switch for people.
pub(crate) fn shown(a: AwayWire) -> String {
    match (a.on, a.sandbox) {
        (false, _) => "away     off · agents ask you".to_owned(),
        (true, true) => "away     on · nothing asks you, Chef decides; what stays yours waits in `openchef deferred`; new tasks start in the sandbox".to_owned(),
        (true, false) => "away     on · nothing asks you, Chef decides; what stays yours waits in `openchef deferred`; new tasks start without the sandbox".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use openchef_api::AwayWire;

    #[test]
    fn shown_says_what_away_means() {
        let off = super::shown(AwayWire {
            on: false,
            sandbox: true,
        });
        assert!(off.contains("off"), "{off}");
        let on = super::shown(AwayWire {
            on: true,
            sandbox: false,
        });
        assert!(on.contains("without the sandbox"), "{on}");
    }
}
