//! `settings/get` and `settings/set` (R6.7d, D-045): the `/model` matrix of the router,
//! with a preview of every cell, changed for the daemon's life or written to
//! `config.toml` (only its `[models]` tables; everything else, comments included, kept).
//! `config/get`, `config/set` and `config/reload` (#148, D-071): the `/settings` values
//! in the file, and the file applied to the running daemon.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use openchef_api::{
    CODE_INVALID_PARAMS, ConfigWire, ListingWire, METHOD_CONFIG_GET, METHOD_CONFIG_RELOAD,
    METHOD_CONFIG_SET, METHOD_SETTINGS_GET, METHOD_SETTINGS_SET, PinWire, PoolLimitWire,
    ReloadWire, SetSettingsParams, SettingsWire, rpc_error,
};
use openchef_config::catalog::current;
use openchef_config::{Column, Config, EffortProfile, Models, Pin, Runtime, Strategy, Target};
use openchef_runtime::linerpc::RpcError;

use crate::Method;
use crate::catalog::Catalog;
use crate::chef::Chef;
use crate::router::QuotaRouter;
use crate::tasks::{decode_required, encode};

/// Each row's CLI's current models now (#563), never waiting for a CLI: a list not
/// read yet says so and is read in the background ([`Catalog::listed_now`]). Nothing for
/// a row whose agents all name their model: none of them would run a listed one.
fn listings(targets: &[Target], cfg: &Config, catalog: &Arc<Catalog>) -> Vec<ListingWire> {
    targets
        .iter()
        .map(|t| match t {
            Target::Chef => ListingWire::default(),
            Target::Runtime(Runtime::Acp) => ListingWire {
                models: Vec::new(),
                problem: Some("each ACP agent lists its own models: ask Chef for one".to_owned()),
            },
            Target::Runtime(r) if !takes_any(cfg, *r) => ListingWire::default(),
            Target::Runtime(r) => match catalog.listed_now(*r) {
                Ok(m) => ListingWire {
                    models: current(&m),
                    problem: None,
                },
                Err(why) => ListingWire {
                    models: Vec::new(),
                    problem: Some(why),
                },
            },
        })
        .collect()
}

/// Whether an agent of `runtime` names no model, so it runs any model its CLI pins (#563).
fn takes_any(cfg: &Config, runtime: Runtime) -> bool {
    cfg.agents
        .values()
        .any(|a| a.runtime == runtime && a.model.is_none())
}

/// The models `runtime`'s CLI lists now, from the cache only.
fn listed_now(catalog: &Arc<Catalog>) -> impl Fn(Runtime) -> Vec<String> + '_ {
    move |r| {
        catalog
            .listed_now(r)
            .map_or_else(|_| Vec::new(), |m| current(&m))
    }
}

/// The matrix as the API sends it, with the rows and pinnable models of `cfg`, and
/// what each row's CLI lists.
fn to_wire(
    models: &Models,
    cfg: &Config,
    router: &QuotaRouter,
    catalog: &Arc<Catalog>,
) -> SettingsWire {
    let mut targets = vec![Target::Chef];
    for a in cfg.agents.values() {
        let t = Target::Runtime(a.runtime);
        if !targets.contains(&t) {
            targets.push(t);
        }
    }
    let pinnable = |t: Target| -> Vec<String> {
        let mut m: Vec<String> = cfg
            .agents
            .values()
            .filter(|a| t == Target::Chef || t == Target::Runtime(a.runtime))
            .filter_map(|a| a.model.clone())
            .collect();
        m.sort();
        m.dedup();
        m
    };
    SettingsWire {
        profile: models.profile.map(|p| p.to_string()),
        strategy: models.strategy.map(|s| s.to_string()),
        pins: models
            .pins
            .iter()
            .filter(|(_, p)| !p.is_auto())
            .map(|((column, target), p)| PinWire {
                column: column.to_string(),
                target: target.to_string(),
                model: p.model.clone(),
                effort: p.effort.map(|e| e.to_string()),
            })
            .collect(),
        models: targets.iter().map(|t| pinnable(*t)).collect(),
        listed: listings(&targets, cfg, catalog),
        targets: targets.iter().map(ToString::to_string).collect(),
        active: router.active_columns(models, &targets),
        preview: router.preview(models, &targets),
    }
}

fn invalid(message: String) -> RpcError {
    rpc_error(CODE_INVALID_PARAMS, message)
}

fn parse<T: std::str::FromStr>(what: &str, value: &str) -> Result<T, RpcError> {
    value
        .parse()
        .map_err(|_| invalid(format!("{what}: unknown value {value:?}")))
}

/// The matrix the API sent, checked against `cfg` like the config file is, and a
/// model no agent names against what its CLI lists (`listed`, #563). A row keeps a model
/// it has in `now`: the list may be unread or gone, and the screen sends every pin back.
fn from_wire(
    w: &SettingsWire,
    cfg: &Config,
    now: &Models,
    listed: impl Fn(Runtime) -> Vec<String>,
) -> Result<Models, RpcError> {
    let mut models = Models {
        profile: match w.profile.as_deref() {
            None | Some("auto") => None,
            Some(p) => Some(parse::<EffortProfile>("profile", p)?),
        },
        strategy: w
            .strategy
            .as_deref()
            .map(|s| parse::<Strategy>("strategy", s))
            .transpose()?,
        pins: std::collections::BTreeMap::new(),
    };
    for p in &w.pins {
        let column: Column = parse("column", &p.column)?;
        let target: Target = parse("target", &p.target)?;
        let effort = match p.effort.as_deref() {
            None | Some("auto") => None,
            Some(e) => Some(parse::<openchef_core::Effort>("effort", e)?),
        };
        let model = p.model.clone().filter(|m| m != "auto");
        if let Some(m) = &model {
            let known = cfg.agents.values().any(|a| {
                a.model.as_deref() == Some(m.as_str())
                    && (target == Target::Chef || target == Target::Runtime(a.runtime))
            });
            // An agent with no model runs any model its CLI pins (#563).
            let from_cli = match target {
                Target::Chef | Target::Runtime(Runtime::Acp) => false,
                Target::Runtime(r) => {
                    let pinned = |((_, t), p): (&(Column, Target), &Pin)| {
                        *t == target && p.model.as_ref() == Some(m)
                    };
                    takes_any(cfg, r) && (now.pins.iter().any(pinned) || listed(r).contains(m))
                }
            };
            if !known && !from_cli {
                return Err(invalid(format!(
                    "no agent of {target} has model {m:?}, and its CLI does not list it for an agent without a model"
                )));
            }
        }
        models.pins.insert((column, target), Pin { model, effort });
    }
    Ok(models)
}

/// Held from reading the config file to replacing it: two clients' changes at once
/// would lose one of them.
static WRITING: Mutex<()> = Mutex::new(());

/// Replaces the config file with `text` in one step. The caller holds [`WRITING`].
fn replace(path: &std::path::Path, text: &str) -> Result<(), RpcError> {
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| RpcError::server(format!("write {}: {e}", path.display())))
}

/// Writes `models` into the config file, keeping everything else.
fn persist(path: &std::path::Path, models: &Models) -> Result<(), RpcError> {
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let text = std::fs::read_to_string(path)
        .map_err(|e| RpcError::server(format!("read {}: {e}", path.display())))?;
    let updated =
        openchef_config::with_models(&text, models).map_err(|e| RpcError::server(e.to_string()))?;
    // Checked before it replaces the file: a broken config would stop the next start.
    Config::parse(&updated).map_err(|e| RpcError::server(format!("refusing to write: {e}")))?;
    replace(path, &updated)
}

/// Writes one `key = value` in `[table]` of `config.toml` under [`WRITING`], keeping
/// every other line as the user wrote it. Refuses to write when the result is not a
/// valid [`Config`].
pub(crate) fn save_value(
    path: &std::path::Path,
    table: &str,
    key: &str,
    value: &toml::Value,
) -> Result<(), RpcError> {
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let text = std::fs::read_to_string(path)
        .map_err(|e| RpcError::server(format!("read {}: {e}", path.display())))?;
    let updated = openchef_config::with_value(&text, table, key, value)
        .map_err(|e| RpcError::server(format!("refusing to write: {e}")))?;
    // Checked before it replaces the file: a broken config would stop the next start.
    Config::parse(&updated).map_err(|e| RpcError::server(format!("refusing to write: {e}")))?;
    replace(path, &updated)
}

/// Puts `models` in force, and first into the file at `save` when one is given. The
/// configuration in force follows the file, so a later `config/reload` sees only what
/// changed since.
pub(crate) async fn set_models(
    router: &QuotaRouter,
    models: &Models,
    save: Option<PathBuf>,
) -> Result<(), RpcError> {
    if let Some(path) = save {
        let saved = models.clone();
        tokio::task::spawn_blocking(move || persist(&path, &saved))
            .await
            .map_err(|e| RpcError::server(format!("write task: {e}")))??;
        let mut cfg = Config::clone(&router.config());
        cfg.models = models.clone();
        router.set_config(cfg);
    }
    router.set_models(models.clone());
    Ok(())
}

/// A share (0 to 1, as the configuration checks) in whole percent.
/// [`percent`] as a `u8`, for the wire's 0–100 fields.
pub(crate) fn percent_u8(share: f64) -> u8 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0..=100 after the clamp"
    )]
    let p = (share * 100.0).round().clamp(0.0, 100.0) as u8;
    p
}

fn percent(share: f64) -> u32 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0..=100 after the clamp"
    )]
    let p = (share * 100.0).round().clamp(0.0, 100.0) as u32;
    p
}

/// The `/settings` values of `cfg`.
fn config_wire(cfg: &Config) -> ConfigWire {
    ConfigWire {
        pools: cfg
            .pools
            .iter()
            .map(|(pool, p)| PoolLimitWire {
                pool: pool.clone(),
                max_concurrent: p.max_concurrent,
            })
            .collect(),
        reserve_percent: percent(cfg.chef.reserve),
        spare_below_percent: percent(cfg.chef.spare_below),
        auto_start: cfg.chef.auto_start,
        merge: cfg.chef.merge.as_str().to_owned(),
        overrule_window: cfg.chef.overrule_window,
        sandbox: cfg.sandbox.default,
        clis: cfg
            .agents
            .values()
            .map(openchef_config::Agent::runtime_name)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|cli| openchef_api::CliSwitchWire {
                on: !cfg.clis_off.contains(&cli),
                cli,
            })
            .collect(),
    }
}

/// The keys of `w` that differ from `cfg`, as `with_values` takes them.
fn config_changes(
    w: &ConfigWire,
    cfg: &Config,
) -> Result<Vec<(String, &'static str, toml::Value)>, RpcError> {
    let mut changes = Vec::new();
    for limit in &w.pools {
        let Some(pool) = cfg.pools.get(&limit.pool) else {
            return Err(invalid(format!("no pool {:?}", limit.pool)));
        };
        if pool.max_concurrent != limit.max_concurrent {
            changes.push((
                format!("pools.{}", limit.pool),
                "max_concurrent",
                toml::Value::Integer(i64::from(limit.max_concurrent)),
            ));
        }
    }
    let chef = &cfg.chef;
    let share = |p: u32| toml::Value::Float(f64::from(p) / 100.0);
    if w.reserve_percent != percent(chef.reserve) {
        changes.push(("chef".into(), "reserve", share(w.reserve_percent)));
    }
    if w.spare_below_percent != percent(chef.spare_below) {
        changes.push(("chef".into(), "spare_below", share(w.spare_below_percent)));
    }
    if w.auto_start != chef.auto_start {
        changes.push((
            "chef".into(),
            "auto_start",
            toml::Value::Boolean(w.auto_start),
        ));
    }
    if w.merge != chef.merge.as_str() {
        changes.push(("chef".into(), "merge", toml::Value::String(w.merge.clone())));
    }
    if w.overrule_window != chef.overrule_window {
        changes.push((
            "chef".into(),
            "overrule_window",
            toml::Value::Integer(i64::from(w.overrule_window)),
        ));
    }
    if w.sandbox != cfg.sandbox.default {
        changes.push(("sandbox".into(), "default", toml::Value::Boolean(w.sandbox)));
    }
    let mut off = cfg.clis_off.clone();
    for c in &w.clis {
        if c.on {
            off.remove(&c.cli);
        } else {
            off.insert(c.cli.clone());
        }
    }
    if off != cfg.clis_off {
        let off = off.into_iter().map(toml::Value::String).collect();
        changes.push(("clis".into(), "off", toml::Value::Array(off)));
    }
    Ok(changes)
}

/// Writes the changed `/settings` values into the config file; answers the file's
/// values after it. A field `params` leaves out keeps the file's value, so an older or
/// partial client does not turn a setting off (#328). A value the configuration
/// refuses writes nothing.
fn save_config(path: &std::path::Path, params: &serde_json::Value) -> Result<ConfigWire, RpcError> {
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let text = std::fs::read_to_string(path)
        .map_err(|e| RpcError::server(format!("read {}: {e}", path.display())))?;
    let cfg = Config::parse(&text).map_err(|e| RpcError::server(e.to_string()))?;
    let mut merged = encode(&config_wire(&cfg))?;
    if let (Some(into), Some(given)) = (merged.as_object_mut(), params.as_object()) {
        into.extend(given.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    let w: ConfigWire = decode_required(merged)?;
    let changes = config_changes(&w, &cfg)?;
    if changes.is_empty() {
        return Ok(config_wire(&cfg));
    }
    let values: Vec<(&str, &str, toml::Value)> = changes
        .iter()
        .map(|(table, key, value)| (table.as_str(), *key, value.clone()))
        .collect();
    let updated = openchef_config::with_values(&text, &values)
        .map_err(|e| invalid(format!("not saved: {e}")))?;
    replace(path, &updated)?;
    let saved = Config::parse(&updated).map_err(|e| RpcError::server(e.to_string()))?;
    Ok(config_wire(&saved))
}

/// The config file's `/settings` values, read now (it may have changed since start).
fn load_config(path: &std::path::Path) -> Result<ConfigWire, RpcError> {
    Config::load(path)
        .map(|cfg| config_wire(&cfg))
        .map_err(|e| RpcError::server(e.to_string()))
}

/// The configuration in force with the file's values that can change live (D-071):
/// every pool's `max_concurrent`, `[chef]` but `decide_within`, `[models]`, `[clis]` and
/// `[sandbox]` (read at each task start anyway, D-067).
fn live_config(in_force: &Config, file: &Config) -> Config {
    let mut next = in_force.clone();
    for (name, pool) in &mut next.pools {
        if let Some(p) = file.pools.get(name) {
            pool.max_concurrent = p.max_concurrent;
        }
    }
    next.chef = openchef_config::Chef {
        decide_within: in_force.chef.decide_within,
        ..file.chef.clone()
    };
    next.models = file.models.clone();
    next.sandbox = file.sandbox;
    next.memory = file.memory;
    // A CLI only the file knows has no agent here until a restart.
    next.clis_off.clone_from(&file.clis_off);
    next
}

/// The dotted `config.toml` keys whose values differ between `a` and `b`.
fn changed_keys(a: &Config, b: &Config) -> Result<Vec<String>, RpcError> {
    let table = |c: &Config| -> Result<toml::Table, RpcError> {
        let text = c.to_toml().map_err(|e| RpcError::server(e.to_string()))?;
        text.parse().map_err(|e| RpcError::server(format!("{e}")))
    };
    let mut keys = Vec::new();
    diff("", &table(a)?, &table(b)?, &mut keys);
    Ok(keys)
}

/// The table at `v`; a missing one is empty, as the encoder leaves out all-default tables.
fn sub<'a>(v: Option<&'a toml::Value>, empty: &'a toml::Table) -> Option<&'a toml::Table> {
    v.map_or(Some(empty), toml::Value::as_table)
}

fn diff(prefix: &str, a: &toml::Table, b: &toml::Table, out: &mut Vec<String>) {
    let empty = toml::Table::new();
    let names: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    for name in names {
        let key = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        let (x, y) = (a.get(name), b.get(name));
        if let (Some(x), Some(y)) = (sub(x, &empty), sub(y, &empty)) {
            diff(&key, x, y, out);
        } else if x != y {
            out.push(key);
        }
    }
}

/// `config/reload`: re-reads the file at `path` (an invalid one changes nothing) and
/// hands the router and Chef the values that can change live; running tasks keep
/// going. Answers which keys took effect and which need a restart.
pub(crate) async fn reload(
    router: &QuotaRouter,
    chef: &Chef,
    path: PathBuf,
) -> Result<ReloadWire, RpcError> {
    let file = tokio::task::spawn_blocking(move || Config::load(&path))
        .await
        .map_err(|e| RpcError::server(format!("read task: {e}")))?
        .map_err(|e| RpcError::server(e.to_string()))?;
    let in_force = router.config();
    let next = live_config(&in_force, &file);
    let answer = ReloadWire {
        live: changed_keys(&in_force, &next)?,
        restart: changed_keys(&next, &file)?,
    };
    if next.models != in_force.models {
        // Only a changed `[models]` replaces the pins `/model` set for the daemon's life.
        router.set_models(next.models.clone());
    }
    chef.configure((&next.chef).into()).await;
    let switched = next.clis_off != in_force.clis_off;
    router.set_config(next);
    if switched {
        // Chef may have to leave its CLI, or may work again.
        chef.recheck().await;
    }
    Ok(answer)
}

/// The `settings/*` and `config/*` methods over `router` and `chef`; `config` is the
/// file `persist` writes and `config/reload` reads.
pub(crate) fn settings_methods(
    router: Arc<QuotaRouter>,
    chef: Chef,
    cfg: Config,
    catalog: Arc<Catalog>,
    config: PathBuf,
) -> HashMap<String, Method> {
    let mut methods: HashMap<String, Method> = HashMap::new();
    let path = config.clone();
    methods.insert(
        METHOD_CONFIG_GET.into(),
        Arc::new(move |_conn, _params, _cancel| {
            let path = path.clone();
            Box::pin(async move {
                let w = tokio::task::spawn_blocking(move || load_config(&path))
                    .await
                    .map_err(|e| RpcError::server(format!("read task: {e}")))??;
                encode(&w)
            })
        }),
    );
    let path = config.clone();
    methods.insert(
        METHOD_CONFIG_SET.into(),
        Arc::new(move |_conn, params, _cancel| {
            let path = path.clone();
            Box::pin(async move {
                let saved = tokio::task::spawn_blocking(move || save_config(&path, &params))
                    .await
                    .map_err(|e| RpcError::server(format!("write task: {e}")))??;
                encode(&saved)
            })
        }),
    );
    let mover = chef.clone();
    let (r, path) = (Arc::clone(&router), config.clone());
    methods.insert(
        METHOD_CONFIG_RELOAD.into(),
        Arc::new(move |_conn, _params, _cancel| {
            let (r, chef, path) = (Arc::clone(&r), chef.clone(), path.clone());
            Box::pin(async move { encode(&reload(&r, &chef, path).await?) })
        }),
    );
    let (r, c, cat) = (Arc::clone(&router), cfg.clone(), Arc::clone(&catalog));
    methods.insert(
        METHOD_SETTINGS_GET.into(),
        Arc::new(move |_conn, _params, _cancel| {
            let (r, c, cat) = (Arc::clone(&r), c.clone(), Arc::clone(&cat));
            Box::pin(async move { encode(&to_wire(&r.models(), &c, &r, &cat)) })
        }),
    );
    methods.insert(
        METHOD_SETTINGS_SET.into(),
        Arc::new(move |_conn, params, _cancel| {
            let (r, c, path) = (Arc::clone(&router), cfg.clone(), config.clone());
            let (cat, chef) = (Arc::clone(&catalog), mover.clone());
            Box::pin(async move {
                let p: SetSettingsParams = decode_required(params)?;
                let models = from_wire(&p.settings, &c, &r.models(), listed_now(&cat))?;
                let before = r.chef().ok();
                set_models(&r, &models, p.persist.then_some(path)).await?;
                if r.chef().ok() != before {
                    // With work in hand Chef asks right away whether to move (D-155).
                    chef.recheck().await;
                }
                encode(&to_wire(&models, &c, &r, &cat))
            })
        }),
    );
    methods
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use openchef_api::{PinWire, SettingsWire};
    use openchef_config::{Column, Config, Models, Runtime, Target};

    use super::{changed_keys, from_wire, live_config, load_config, persist, save_config};

    const CFG: &str = "# keep this comment\n[pools.p]\nprovider = \"anthropic\"\nbilling = \"subscription\"\n\
        [agents.opus]\nruntime = \"claude\"\nmodel = \"opus\"\npool = \"p\"\ntier = \"frontier\"\n";

    fn pin(column: &str, target: &str, model: Option<&str>, effort: Option<&str>) -> PinWire {
        PinWire {
            column: column.into(),
            target: target.into(),
            model: model.map(Into::into),
            effort: effort.map(Into::into),
        }
    }

    #[test]
    fn the_wire_matrix_is_checked_like_the_file() {
        let cfg = Config::parse(CFG).unwrap();
        let ok = SettingsWire {
            profile: Some("quality".into()),
            pins: vec![
                pin("quality", "claude", Some("opus"), Some("max")),
                pin("economy", "chef", Some("auto"), Some("auto")),
            ],
            ..SettingsWire::default()
        };
        let m = from_wire(&ok, &cfg, &Models::default(), |_| Vec::new()).unwrap();
        assert_eq!(
            m.pin(Column::Quality, Target::Runtime(Runtime::Claude))
                .unwrap()
                .model
                .as_deref(),
            Some("opus")
        );
        assert_eq!(
            m.pin(Column::Economy, Target::Chef),
            None,
            "auto/auto pins nothing"
        );
        for (bad, why) in [
            (
                pin("cheap", "claude", None, None),
                "column: unknown value \"cheap\"",
            ),
            (
                pin("economy", "gemini", None, None),
                "target: unknown value \"gemini\"",
            ),
            (
                pin("economy", "codex", Some("opus"), None),
                "no agent of codex has model \"opus\", and its CLI does not list it for an agent without a model",
            ),
            (
                pin("economy", "claude", None, Some("huge")),
                "effort: unknown value \"huge\"",
            ),
        ] {
            let w = SettingsWire {
                pins: vec![bad],
                ..SettingsWire::default()
            };
            assert_eq!(
                from_wire(&w, &cfg, &Models::default(), |_| Vec::new())
                    .unwrap_err()
                    .message,
                why
            );
        }
    }

    /// #563: a model the CLI lists is pinnable on its row when an agent of the CLI names
    /// no model, and the file keeps it; Chef's row and an unlisted model are refused.
    #[test]
    fn a_listed_model_pins_an_agent_without_a_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = format!(
            "{CFG}[pools.c]\nprovider = \"openai\"\nbilling = \"subscription\"\n\
             [agents.gpt]\nruntime = \"codex\"\npool = \"c\"\ntier = \"frontier\"\n"
        );
        std::fs::write(&path, &text).unwrap();
        let cfg = Config::parse(&text).unwrap();
        let listed = |r: Runtime| {
            if r == Runtime::Codex {
                vec!["gpt-6-luna".to_owned()]
            } else {
                vec!["sonnet".to_owned()]
            }
        };
        let with = |p: PinWire| SettingsWire {
            pins: vec![p],
            ..SettingsWire::default()
        };
        let m = from_wire(
            &with(pin("quality", "codex", Some("gpt-6-luna"), None)),
            &cfg,
            &Models::default(),
            listed,
        )
        .unwrap();
        persist(&path, &m).unwrap();
        let again = Config::load(&path).unwrap();
        assert_eq!(
            again
                .models
                .pin(Column::Quality, Target::Runtime(Runtime::Codex))
                .unwrap()
                .model
                .as_deref(),
            Some("gpt-6-luna")
        );
        // The screen sends every pin back: one that stands is kept while the list is
        // unread or the CLI cannot list.
        let kept = with(pin("quality", "codex", Some("gpt-6-luna"), None));
        assert!(from_wire(&kept, &cfg, &m, |_| Vec::new()).is_ok());
        assert!(from_wire(&kept, &cfg, &Models::default(), |_| Vec::new()).is_err());
        for refused in [
            pin("quality", "codex", Some("gpt-0"), None),
            pin("quality", "chef", Some("gpt-6-luna"), None),
            // Every claude agent names its model: a listed one has no agent to run it.
            pin("quality", "claude", Some("sonnet"), None),
        ] {
            assert!(
                from_wire(&with(refused.clone()), &cfg, &m, listed).is_err(),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn persisting_rewrites_only_the_models_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, CFG).unwrap();
        let cfg = Config::parse(CFG).unwrap();
        let w = SettingsWire {
            pins: vec![pin("balanced", "claude", None, Some("high"))],
            ..SettingsWire::default()
        };
        persist(
            &path,
            &from_wire(&w, &cfg, &Models::default(), |_| Vec::new()).unwrap(),
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# keep this comment\n"), "{text}");
        let again = Config::load(&path).unwrap();
        assert_eq!(
            again
                .models
                .pin(Column::Balanced, Target::Runtime(Runtime::Claude))
                .unwrap()
                .effort,
            Some(openchef_core::Effort::High)
        );
    }

    /// Two clients save at once: neither change is lost, and neither save fails on the
    /// other's half-written file.
    #[test]
    fn saves_at_once_keep_both_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, CFG).unwrap();
        let cfg = Config::parse(CFG).unwrap();
        for n in 1..=20 {
            let effort = if n % 2 == 0 { "high" } else { "low" };
            let pins = SettingsWire {
                pins: vec![pin("balanced", "claude", None, Some(effort))],
                ..SettingsWire::default()
            };
            let models = from_wire(&pins, &cfg, &Models::default(), |_| Vec::new()).unwrap();
            std::thread::scope(|s| {
                let one = s.spawn(|| persist(&path, &models));
                let two =
                    s.spawn(|| save_config(&path, &serde_json::json!({ "overrule_window": n })));
                one.join().unwrap().unwrap();
                two.join().unwrap().unwrap();
            });
            let saved = Config::load(&path).unwrap();
            assert_eq!(saved.models, models, "save {n}");
            assert_eq!(load_config(&path).unwrap().overrule_window, n);
        }
    }

    #[test]
    fn saving_config_writes_only_the_changed_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, CFG).unwrap();
        let mut w = load_config(&path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            CFG,
            "a read writes nothing"
        );
        assert_eq!(
            save_config(&path, &serde_json::to_value(&w).unwrap()).unwrap(),
            w,
            "nothing changed"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), CFG);

        w.pools[0].max_concurrent = 3;
        w.reserve_percent = 25;
        w.merge = "ask".into();
        w.sandbox = true;
        w.overrule_window = 5;
        let saved = save_config(&path, &serde_json::to_value(&w).unwrap()).unwrap();
        assert_eq!(saved, w);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# keep this comment\n"), "{text}");
        assert!(
            !text.contains("auto_start"),
            "unchanged keys stay out: {text}"
        );
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.pools["p"].max_concurrent, 3);
        assert_eq!(cfg.chef.merge.as_str(), "ask");
        assert!(cfg.sandbox.default, "[sandbox] default is written");
        assert_eq!(cfg.chef.overrule_window, 5, "D-068's window is written");
    }

    /// D-131: a switch is written as `[clis] off`, changes that CLI alone, and a CLI no
    /// agent runs on is refused.
    #[test]
    fn switching_a_cli_writes_only_that() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, CFG).unwrap();
        let clis = load_config(&path).unwrap().clis;
        assert!(!clis.is_empty() && clis.iter().all(|c| c.on), "{clis:?}");
        let cli = clis[0].cli.clone();
        let set = |cli: &str, on: bool| {
            save_config(
                &path,
                &serde_json::json!({"clis": [{"cli": cli, "on": on}]}),
            )
        };
        let saved = set(&cli, false).unwrap();
        assert!(!saved.clis[0].on && saved.clis[1..].iter().all(|c| c.on));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# keep this comment\n"), "{text}");
        assert!(text.contains(&format!("off = [\"{cli}\"]")), "{text}");
        let err = set("nope", false).unwrap_err();
        assert!(err.message.contains("no agent runs on"), "{}", err.message);
        assert!(set(&cli, true).unwrap().clis.iter().all(|c| c.on));
        assert!(Config::load(&path).unwrap().clis_off.is_empty());
    }

    /// #328 review: a client that leaves fields out keeps them as the file has them;
    /// a missing `overrule_window` (or `merge`, `pools`, …) is not 0, empty or none.
    #[test]
    fn a_config_set_keeps_the_fields_it_leaves_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = format!("{CFG}[chef]\noverrule_window = 30\nmerge = \"ask\"\n");
        std::fs::write(&path, &text).unwrap();
        let saved = save_config(&path, &serde_json::json!({ "reserve_percent": 25 })).unwrap();
        assert_eq!(saved.reserve_percent, 25);
        assert_eq!(saved.overrule_window, 30, "{saved:?}");
        assert_eq!(saved.merge, "ask");
        assert_eq!(saved.pools.len(), 1);
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.chef.overrule_window, 30);
        assert_eq!(cfg.chef.merge.as_str(), "ask");
        assert!(
            save_config(&path, &serde_json::json!({ "reserve_percent": "x" }))
                .unwrap_err()
                .message
                .contains("invalid params"),
            "a wrong type is still refused"
        );
    }

    #[test]
    fn a_refused_config_value_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, CFG).unwrap();
        let mut w = load_config(&path).unwrap();
        w.reserve_percent = 50;
        let err = save_config(&path, &serde_json::to_value(&w).unwrap()).unwrap_err();
        assert!(err.message.contains("chef.reserve"), "{}", err.message);
        w.reserve_percent = 20;
        w.pools[0].pool = "nope".into();
        assert_eq!(
            save_config(&path, &serde_json::to_value(&w).unwrap())
                .unwrap_err()
                .message,
            "no pool \"nope\""
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), CFG);
    }

    /// D-071: the `/settings` values, the rest of `[chef]` and `[models]` apply live;
    /// anything else that changed in the file is named as needing a restart.
    #[test]
    fn reload_names_what_applies_live_and_what_needs_a_restart() {
        let in_force = Config::parse(CFG).unwrap();
        let edited = CFG.replace(
            "model = \"opus\"
",
            "model = \"opus\"
effort = \"high\"
",
        ) + "[chef]
reserve = 0.1
spare_below = 0.5
auto_start = true
merge = \"ask\"
               heartbeat = 60
decide_within = 30
[sandbox]
default = true
";
        let mut file = Config::parse(&edited).unwrap();
        file.pools.get_mut("p").unwrap().max_concurrent = 7;
        let next = live_config(&in_force, &file);
        assert_eq!(
            changed_keys(&in_force, &next).unwrap(),
            [
                "chef.auto_start",
                "chef.heartbeat",
                "chef.merge",
                "chef.reserve",
                "chef.spare_below",
                "pools.p.max_concurrent",
                "sandbox.default",
            ]
        );
        assert_eq!(
            changed_keys(&next, &file).unwrap(),
            ["agents.opus.effort", "chef.decide_within"]
        );
        assert!(
            changed_keys(&in_force, &live_config(&in_force, &in_force))
                .unwrap()
                .is_empty(),
            "an unchanged file reports nothing"
        );
    }
}
