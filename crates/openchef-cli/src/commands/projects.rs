//! `openchef projects [TEXT]` and the project question of `run`/`pipeline` (R7.P,
//! D-053): the folders OpenChef remembers, or the projects a text names.

use std::io::{BufRead, Write};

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
                "no projects yet: OpenChef remembers the folders tasks run in\n".to_owned()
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

/// Asks which of `projects` a request should run in: enter takes the first, a number
/// another, `n` the current folder (`None`). Anything else asks again; end of input
/// keeps the current folder.
pub(crate) fn choose(
    out: &mut dyn Write,
    input: &mut dyn BufRead,
    projects: &[ProjectWire],
) -> std::io::Result<Option<String>> {
    writeln!(out, "the request names a project:")?;
    for (i, p) in projects.iter().enumerate() {
        writeln!(out, "  {}. {}", i + 1, p.path)?;
    }
    loop {
        write!(out, "run it in 1? [enter = 1, number, n = here] ")?;
        out.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let answer = line.trim();
        if answer.is_empty() {
            return Ok(projects.first().map(|p| p.path.clone()));
        }
        if answer.eq_ignore_ascii_case("n") {
            return Ok(None);
        }
        if let Some(p) = answer
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| projects.get(i))
        {
            return Ok(Some(p.path.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use openchef_api::ProjectWire;

    use super::{choose, listed};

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

    fn answer(input: &str) -> Option<String> {
        let mut out = Vec::new();
        choose(&mut out, &mut input.as_bytes(), &projects()).unwrap()
    }

    #[test]
    fn the_user_picks_where_to_run() {
        assert_eq!(answer("\n").as_deref(), Some("/p/openchef"));
        assert_eq!(answer("2\n").as_deref(), Some("/p/openchef-go"));
        assert_eq!(answer("n\n"), None);
        assert_eq!(
            answer("9\nx\n2\n").as_deref(),
            Some("/p/openchef-go"),
            "asks again"
        );
        assert_eq!(answer(""), None, "end of input stays here");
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
