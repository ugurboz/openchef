//! `settings/get` and `settings/set` (R6.7d, D-045): the `/model` matrix of the router,
//! with a preview of every cell, changed for the daemon's life or written to
//! `config.toml` (only its `[models]` tables; everything else, comments included, kept).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use openchef_api::{
    CODE_INVALID_PARAMS, METHOD_SETTINGS_GET, METHOD_SETTINGS_SET, PinWire, SetSettingsParams,
    SettingsWire, rpc_error,
};
use openchef_config::{Column, Config, EffortProfile, Models, Pin, Strategy, Target};
use openchef_runtime::linerpc::RpcError;

use crate::Method;
use crate::router::QuotaRouter;
use crate::tasks::{decode_required, encode};

/// The matrix as the API sends it, with the rows and pinnable models of `cfg`.
fn to_wire(models: &Models, cfg: &Config, router: &QuotaRouter) -> SettingsWire {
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
        targets: targets.iter().map(ToString::to_string).collect(),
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

/// The matrix the API sent, checked against `cfg` like the config file is.
fn from_wire(w: &SettingsWire, cfg: &Config) -> Result<Models, RpcError> {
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
            if !known {
                return Err(invalid(format!("no agent of {target} has model {m:?}")));
            }
        }
        models.pins.insert((column, target), Pin { model, effort });
    }
    Ok(models)
}

/// Writes `models` into the config file, keeping everything else.
fn persist(path: &std::path::Path, models: &Models) -> Result<(), RpcError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| RpcError::server(format!("read {}: {e}", path.display())))?;
    let updated =
        openchef_config::with_models(&text, models).map_err(|e| RpcError::server(e.to_string()))?;
    // Checked before it replaces the file: a broken config would stop the next start.
    Config::parse(&updated).map_err(|e| RpcError::server(format!("refusing to write: {e}")))?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, updated)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| RpcError::server(format!("write {}: {e}", path.display())))
}

/// The `settings/*` methods over `router`; `config` is the file `persist` writes.
pub(crate) fn settings_methods(
    router: Arc<QuotaRouter>,
    cfg: Config,
    config: PathBuf,
) -> HashMap<String, Method> {
    let mut methods: HashMap<String, Method> = HashMap::new();
    let (r, c) = (Arc::clone(&router), cfg.clone());
    methods.insert(
        METHOD_SETTINGS_GET.into(),
        Arc::new(move |_conn, _params, _cancel| {
            let (r, c) = (Arc::clone(&r), c.clone());
            Box::pin(async move { encode(&to_wire(&r.models(), &c, &r)) })
        }),
    );
    methods.insert(
        METHOD_SETTINGS_SET.into(),
        Arc::new(move |_conn, params, _cancel| {
            let (r, c, path) = (Arc::clone(&router), cfg.clone(), config.clone());
            Box::pin(async move {
                let p: SetSettingsParams = decode_required(params)?;
                let models = from_wire(&p.settings, &c)?;
                if p.persist {
                    tokio::task::spawn_blocking({
                        let models = models.clone();
                        move || persist(&path, &models)
                    })
                    .await
                    .map_err(|e| RpcError::server(format!("write task: {e}")))??;
                }
                r.set_models(models.clone());
                encode(&to_wire(&models, &c, &r))
            })
        }),
    );
    methods
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use openchef_api::{PinWire, SettingsWire};
    use openchef_config::{Column, Config, Runtime, Target};

    use super::{from_wire, persist};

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
        let m = from_wire(&ok, &cfg).unwrap();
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
                "no agent of codex has model \"opus\"",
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
            assert_eq!(from_wire(&w, &cfg).unwrap_err().message, why);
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
        persist(&path, &from_wire(&w, &cfg).unwrap()).unwrap();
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
}
