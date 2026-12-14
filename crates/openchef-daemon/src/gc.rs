//! `gc/run` and the daily prune (#252): what finished tasks left behind, and Chef's
//! old logs, go after `[retention] days`.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use openchef_api::{GcKept, GcParams, GcResult, METHOD_GC_RUN};
use openchef_engine::service::{Error as ServiceError, GcOptions, Service};
use tokio_util::sync::CancellationToken;

/// How often the daemon prunes, and how long after it starts it first does.
const EVERY: Duration = Duration::from_hours(24);
const FIRST_AFTER: Duration = Duration::from_mins(10);

/// Prunes for the daemon.
struct Gc {
    service: Service,
    /// `[retention] days`; 0 keeps everything.
    days: u32,
    /// Chef's folder: its `raw*.jsonl` logs older than the window go too.
    chef_dir: PathBuf,
}

impl Gc {
    /// Prunes, or only reports with `dry_run`.
    async fn run(&self, dry_run: bool) -> Result<GcResult, ServiceError> {
        let r = self
            .service
            .gc(GcOptions {
                days: self.days,
                keep_costs: u32::try_from(crate::quota::COST_HISTORY).unwrap_or(u32::MAX),
                dry_run,
            })
            .await?;
        let mut removed: Vec<String> = r.removed.iter().map(|p| p.display().to_string()).collect();
        let mut kept: Vec<GcKept> = r
            .kept
            .into_iter()
            .map(|(task, why)| GcKept {
                task: task.to_string(),
                why,
            })
            .collect();
        if self.days > 0 {
            self.chef_logs(dry_run, &mut removed, &mut kept);
        }
        let rows = BTreeMap::from([
            ("turns".to_owned(), r.rows.turns),
            ("chef_actions".to_owned(), r.rows.chef_actions),
            ("messages".to_owned(), r.rows.messages),
            ("usage".to_owned(), r.rows.usage),
            ("spend".to_owned(), r.rows.spend),
            ("chef_moves".to_owned(), r.rows.chef_moves),
        ]);
        Ok(GcResult {
            days: self.days,
            dry_run,
            tasks: r.tasks.iter().map(ToString::to_string).collect(),
            removed,
            kept,
            rows,
        })
    }

    /// Chef's `raw*.jsonl` logs last written before the window.
    fn chef_logs(&self, dry_run: bool, removed: &mut Vec<String>, kept: &mut Vec<GcKept>) {
        let window = Duration::from_hours(24 * u64::from(self.days));
        let Ok(entries) = std::fs::read_dir(&self.chef_dir) else {
            return;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .is_some_and(|age| age > window);
            let log = std::path::Path::new(&name)
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("jsonl"));
            if !(name.starts_with("raw") && log && old) {
                continue;
            }
            let path = e.path();
            match if dry_run {
                Ok(())
            } else {
                std::fs::remove_file(&path)
            } {
                Ok(()) => removed.push(path.display().to_string()),
                Err(err) => kept.push(GcKept {
                    task: "chef".to_owned(),
                    why: format!("remove {}: {err}", path.display()),
                }),
            }
        }
    }

    /// Prunes once a day until `stop`; the daemon log notes what went.
    fn daily(self: Arc<Self>, stop: CancellationToken) {
        drop(tokio::spawn(async move {
            let mut wait = FIRST_AFTER;
            loop {
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = tokio::time::sleep(wait) => {}
                }
                wait = EVERY;
                log(&self.run(false).await);
            }
        }));
    }
}

/// Notes a prune in the daemon log when it removed something or failed.
fn log(got: &Result<GcResult, ServiceError>) {
    use std::io::Write as _;
    let line = match got {
        Ok(r) if r.removed.is_empty() && r.rows.values().all(|n| *n == 0) => return,
        Ok(r) => format!(
            "gc: {} finished tasks pruned, {} folders removed, {} rows removed, {} kept",
            r.tasks.len(),
            r.removed.len(),
            r.rows.values().sum::<u64>(),
            r.kept.len()
        ),
        Err(e) => format!("gc failed: {e}"),
    };
    // The daemon log is best effort.
    let _logged = writeln!(std::io::stderr(), "{line}");
}

/// Prunes for `service` once a day until it stops, and serves `gc/run`.
pub(crate) fn start(
    service: &Service,
    days: u32,
    paths: &openchef_config::Paths,
) -> HashMap<String, crate::Method> {
    let gc = Arc::new(Gc {
        service: service.clone(),
        days,
        chef_dir: paths.home.join(crate::policy::CHEF_DIR),
    });
    Arc::clone(&gc).daily(service.stopping());
    gc_methods(gc)
}

/// `gc/run`.
fn gc_methods(gc: Arc<Gc>) -> HashMap<String, crate::Method> {
    let mut methods: HashMap<String, crate::Method> = HashMap::new();
    methods.insert(
        METHOD_GC_RUN.into(),
        Arc::new(move |_conn, params, _cancel| {
            let gc = Arc::clone(&gc);
            Box::pin(async move {
                let p: GcParams = crate::tasks::decode(params)?;
                let r = gc
                    .run(p.dry_run)
                    .await
                    .map_err(|e| crate::tasks::rpc_err(&e))?;
                crate::tasks::encode(&r)
            })
        }),
    );
    methods
}
