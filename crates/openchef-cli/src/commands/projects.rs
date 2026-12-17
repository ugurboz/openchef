//! `openchef projects [TEXT]` (R7.P, D-053): the folders OpenChef remembers, or the
//! projects a text names.

use std::io::Write;

use openchef_api::{FindProjectParams, ProjectWire, friendly};
use openchef_config::Paths;

use crate::cli::ProjectsArgs;
use crate::commands::daemon::{CLIENT_NAME, client_runtime, report};
use crate::exit;
use crate::output::table;

pub(crate) fn run(out: &mut dyn Write, paths: &Paths, args: &ProjectsArgs) -> anyhow::Result<i32> {
    let cwd = std::env::current_dir()
        .map_or_else(|_| String::new(), |d| d.to_string_lossy().into_owned());
    client_runtime()?.block_on(async {
        let c = openchef_api::Client::dial(&paths.socket, CLIENT_NAME).await?;
        let found = c
            .find_projects(&FindProjectParams {
                text: args.text.join(" "),
                cwd,
            })
            .await;
        c.close();
        let found = found.map_err(|e| anyhow::anyhow!(friendly(&e)))?;
        let text = if found.projects.is_empty() {
            if args.text.is_empty() {
                "no projects yet: OpenChef remembers the folders you work in with Chef\n".to_owned()
            } else {
                "no project matches\n".to_owned()
            }
        } else {
            listed(&found.projects)
        };
        report(out, args.json, &found, text.trim_end())?;
        Ok(exit::OK)
    })
}

fn listed(projects: &[ProjectWire]) -> String {
    let mut rows = vec![vec![
        "PROJECT".to_owned(),
        "TASKS".to_owned(),
        "FOLDER".to_owned(),
    ]];
    rows.extend(projects.iter().map(|p| {
        vec![
            p.name.clone(),
            if p.tasks == 0 {
                "-".to_owned()
            } else {
                p.tasks.to_string()
            },
            p.path.clone(),
        ]
    }));
    table(&rows)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use openchef_api::ProjectWire;

    use super::listed;

    fn projects() -> Vec<ProjectWire> {
        ["/p/openchef", "/p/openchef-go"]
            .iter()
            .map(|p| ProjectWire {
                path: (*p).to_owned(),
                name: p.rsplit('/').next().unwrap().to_owned(),
                tasks: 2,
                last_used: None,
            })
            .collect()
    }

    #[test]
    fn projects_are_listed_with_their_tasks() {
        let mut p = projects();
        p[1].tasks = 0;
        assert_eq!(
            listed(&p),
            "PROJECT      TASKS  FOLDER\nopenchef     2      /p/openchef\nopenchef-go  -      /p/openchef-go\n"
        );
    }
}
