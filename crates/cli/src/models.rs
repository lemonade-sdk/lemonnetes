//! `l8s models`: the chart's catalog, the release's declared models, and Lemonade's loaded ones.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use control::crd::{Model, ModelDeployment};
use k8s_openapi::api::core::v1::Pod;
use kube::api::{AttachParams, ListParams};
use kube::{Api, Client};
use serde::Deserialize;
use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::config::{RELEASE_VERSION, Settings};
use crate::install::{helm, is_local};
use crate::people::table;
use crate::plan::{Kube, Plan, Step};
use crate::status::list_kind;

#[derive(Deserialize)]
struct Catalog {
    models: Vec<Named>,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

/// Runs helm and returns what it printed.
fn helm_output(settings: &Settings, args: &[&str]) -> Result<String, String> {
    let run = helm(settings, args.iter().copied(), &settings.namespace);
    let (program, rest) = run.argv.split_first().ok_or("no helm")?;
    let output = Command::new(program)
        .args(rest)
        .output()
        .map_err(|e| format!("{program}: {e}; install Helm, or set L8S_HELM"))?;
    if output.status.success() {
        String::from_utf8(output.stdout).map_err(|e| e.to_string())
    } else {
        Err(format!(
            "{run} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// The names in the chart's catalog.
fn catalog(settings: &Settings) -> Result<Vec<String>, String> {
    let chart = settings.chart(RELEASE_VERSION)?;
    let path = if is_local(&chart.reference) {
        Path::new(&chart.reference).join("catalog.yaml")
    } else {
        let dir = settings.dirs.cache.join("chart");
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let archive = Path::new(&chart.reference);
        if archive.is_file() {
            // helm pull reads only repositories, so a packaged chart comes apart with tar.
            fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let file =
                fs::File::open(archive).map_err(|e| format!("{}: {e}", archive.display()))?;
            let output = Command::new("tar")
                .args(["-xzf", "-", "-C"])
                .arg(&dir)
                .arg("lemonnetes/catalog.yaml")
                .stdin(file)
                .output()
                .map_err(|e| format!("tar: {e}"))?;
            if !output.status.success() {
                return Err(format!(
                    "reading catalog.yaml from {}: {}",
                    archive.display(),
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
        } else {
            let dir_text = dir.display().to_string();
            let mut args = vec!["pull", &chart.reference, "--untar", "--untardir", &dir_text];
            if let Some(version) = &chart.version {
                args.extend(["--version", version]);
            }
            helm_output(settings, &args)?;
        }
        dir.join("lemonnetes/catalog.yaml")
    };
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let catalog: Catalog =
        serde_saphyr::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(catalog.models.into_iter().map(|m| m.name).collect())
}

/// The release's own `models`, each a catalog name or a full entry.
fn declared(settings: &Settings) -> Result<Vec<Value>, String> {
    let json = helm_output(
        settings,
        &["get", "values", &settings.release, "--output", "json"],
    )?;
    let values: Value = serde_json::from_str(&json).map_err(|e| e.to_string())?;
    Ok(values
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

fn name_of(model: &Value) -> Option<&str> {
    model
        .as_str()
        .or_else(|| model.get("name").and_then(Value::as_str))
}

pub async fn list(settings: &Settings) -> Result<String, String> {
    let mut names = catalog(settings)?;
    let declared = declared(settings)?;
    let declared: Vec<&str> = declared.iter().filter_map(name_of).collect();
    for name in &declared {
        if !names.iter().any(|n| n == name) {
            names.push((*name).to_owned());
        }
    }
    let client = settings.client(false).await?;
    let served: BTreeMap<String, String> = list_kind(
        &Api::<Model>::namespaced(client.clone(), &settings.namespace),
        "Models",
    )
    .await?
    .into_iter()
    .filter_map(|m| Some((m.metadata.name?, m.spec.name)))
    .collect();
    let mut engines: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for engine in list_kind(
        &Api::<ModelDeployment>::namespaced(client, &settings.namespace),
        "ModelDeployments",
    )
    .await?
    {
        let Some(name) = served.get(&engine.spec.model) else {
            continue;
        };
        let count = engines.entry(name.clone()).or_default();
        count.1 += 1;
        if crate::status::condition(engine.status.as_ref(), "Ready").is_ok() {
            count.0 += 1;
        }
    }
    let mut rows = vec![["NAME", "DECLARED", "ENGINES"].map(str::to_owned)];
    for name in names {
        let engines = engines.get(&name).map_or(String::new(), |(ready, all)| {
            format!("{ready} of {all} ready")
        });
        let declared = if declared.contains(&name.as_str()) {
            "yes"
        } else {
            ""
        };
        rows.push([name, declared.to_owned(), engines]);
    }
    Ok(table(&rows))
}

/// Adds `names` to the release's models, keeping the ones it has, and upgrades it: a Job
/// downloads the new ones while Lemonade is stopped.
pub fn add(settings: &Settings, current: &[Value], names: &[String]) -> Result<Plan, String> {
    let chart = settings.chart(RELEASE_VERSION)?;
    let mut models = current.to_vec();
    for name in names {
        if !current.iter().any(|m| name_of(m) == Some(name)) {
            models.push(Value::String(name.clone()));
        }
    }
    let mut args = vec![
        "upgrade".to_owned(),
        settings.release.clone(),
        chart.reference,
    ];
    if let Some(version) = &chart.version {
        args.extend(["--version".to_owned(), version.clone()]);
    }
    args.extend([
        "--reset-then-reuse-values".to_owned(),
        "--timeout".to_owned(),
        "30m".to_owned(),
        "--set-json".to_owned(),
        format!("models={}", Value::Array(models)),
    ]);
    Ok(Plan(vec![
        Step::Helm(helm(settings, args, &settings.namespace)),
        Step::Kube(Kube::Lemonades {
            namespace: settings.namespace.clone(),
            selector: settings.selector("lemonade"),
        }),
    ]))
}

pub fn add_plan(settings: &Settings, names: &[String]) -> Result<Plan, String> {
    add(settings, &declared(settings)?, names)
}

/// The Lemonade pods to run `lemonade` in, with their nodes: the one on `host`, else those on
/// the nodes whose engines serve the model, else, with no engine for it, every running one.
pub fn targets(
    pods: &[Pod],
    host: Option<&str>,
    serving: &BTreeSet<String>,
) -> Result<Vec<(String, String)>, String> {
    let running: Vec<(String, String)> = pods
        .iter()
        .filter(|p| p.status.as_ref().and_then(|s| s.phase.as_deref()) == Some("Running"))
        .filter_map(|p| {
            Some((
                p.metadata.name.clone()?,
                p.spec.as_ref()?.node_name.clone().unwrap_or_default(),
            ))
        })
        .collect();
    let chosen: Vec<(String, String)> = match host {
        Some(host) => running.into_iter().filter(|(_, n)| n == host).collect(),
        None if !serving.is_empty() => running
            .into_iter()
            .filter(|(_, n)| serving.contains(n))
            .collect(),
        None => running,
    };
    if chosen.is_empty() {
        return Err(match host {
            Some(host) => format!("no Lemonade runs on {host}; l8s status lists each host's"),
            None if !serving.is_empty() => format!(
                "no Lemonade runs on {}, whose engines serve the model; l8s status says why",
                serving.iter().cloned().collect::<Vec<_>>().join(", ")
            ),
            None => "Lemonade isn't running; l8s status says why".to_owned(),
        });
    }
    Ok(chosen)
}

/// The nodes whose engines serve `model`, by the name Lemonade knows it by.
async fn serving(
    client: Client,
    settings: &Settings,
    model: &str,
) -> Result<BTreeSet<String>, String> {
    let model = model.strip_prefix("user.").unwrap_or(model);
    let named: BTreeSet<String> = list_kind(
        &Api::<Model>::namespaced(client.clone(), &settings.namespace),
        "Models",
    )
    .await?
    .into_iter()
    .filter(|m| m.spec.name == model)
    .filter_map(|m| m.metadata.name)
    .collect();
    Ok(list_kind(
        &Api::<ModelDeployment>::namespaced(client, &settings.namespace),
        "ModelDeployments",
    )
    .await?
    .into_iter()
    .filter(|d| named.contains(&d.spec.model))
    .map(|d| d.spec.node)
    .collect())
}

/// `lemonade load` options that take llama-server's arguments.
const LLAMA_SERVER_ARGS: [&str; 3] = ["--llamacpp-args", "--hrx-args", "--rocmfpx-args"];

/// Refuses `lemonade load` options whose llama-server arguments set what the chart refuses in a
/// model's `llamacpp_args` or `hrx_args`: llama-server's slots, or its host-memory prompt cache,
/// quoted or not.
pub fn check_load(model: &str, options: &[String]) -> Result<(), String> {
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let args = match option.split_once('=') {
            Some((name, args)) if LLAMA_SERVER_ARGS.contains(&name) => args,
            None if LLAMA_SERVER_ARGS.contains(&option.as_str()) => {
                let Some(args) = options.next() else { break };
                args
            }
            _ => continue,
        };
        for flag in args.split_whitespace() {
            let flag = flag.strip_prefix(['"', '\'']).unwrap_or(flag);
            let flag = flag.split_once('=').map_or(flag, |(flag, _)| flag);
            let flag = flag.strip_suffix(['"', '\'']).unwrap_or(flag);
            if ["--parallel", "-np"].contains(&flag) {
                return Err(format!(
                    "l8s models load {model} sets llama-server's slots; set engineParallel instead"
                ));
            }
            if ["--cache-ram", "-cram", "--cache-idle-slots"].contains(&flag) {
                return Err(format!(
                    "l8s models load {model} sets llama-server's host-memory prompt cache, which the chart turns off (llama.cpp issue 27148)"
                ));
            }
        }
    }
    Ok(())
}

/// `options` with `--cache-ram 0` after each set of llama-server arguments: a load's own
/// arguments replace the ones the chart registered, which turn llama-server's host-memory prompt
/// cache off, since it takes up to 8 GiB beyond the pod's own memory.
pub fn cache_off(options: Vec<String>) -> Vec<String> {
    let mut kept = Vec::with_capacity(options.len());
    let mut options = options.into_iter();
    while let Some(option) = options.next() {
        match option.split_once('=') {
            Some((name, args)) if LLAMA_SERVER_ARGS.contains(&name) => {
                kept.push(format!("{name}={}", format!("{args} --cache-ram 0").trim()));
            }
            None if LLAMA_SERVER_ARGS.contains(&option.as_str()) => {
                kept.push(option);
                if let Some(args) = options.next() {
                    kept.push(format!("{args} --cache-ram 0").trim().to_owned());
                }
            }
            _ => kept.push(option),
        }
    }
    kept
}

/// `lemonade load` options that replace an engine's saved llama-server arguments, the chart's
/// slots and cache flags among them, or save a load's own over them.
const ENGINE_ARGS: [&str; 4] = [
    "--llamacpp-args",
    "--hrx-args",
    "--rocmfpx-args",
    "--save-options",
];

/// Refuses a load of an engine's model, one of `engines`, with an option in `ENGINE_ARGS`.
pub fn check_engine_load(
    model: &str,
    options: &[String],
    engines: &BTreeSet<String>,
) -> Result<(), String> {
    if !engines.contains(model.strip_prefix("user.").unwrap_or(model)) {
        return Ok(());
    }
    match options
        .iter()
        .map(|o| o.split_once('=').map_or(o.as_str(), |(name, _)| name))
        .find(|name| ENGINE_ARGS.contains(name))
    {
        Some(option) => Err(format!(
            "l8s models load {model} can't take {option}: an engine's arguments come from the chart's values, its model's recipeOptions.llamacpp_args or hrx_args and engineParallel, so set them there and upgrade"
        )),
        None => Ok(()),
    }
}

/// `check_engine_load` against the release's engines, which it lists only for an option it checks.
pub async fn check_engine_load_live(
    settings: &Settings,
    model: &str,
    options: &[String],
) -> Result<(), String> {
    if !options
        .iter()
        .any(|o| ENGINE_ARGS.contains(&o.split_once('=').map_or(o.as_str(), |(name, _)| name)))
    {
        return Ok(());
    }
    let client = settings.client(false).await?;
    let engines = list_kind(
        &Api::<ModelDeployment>::namespaced(client, &settings.namespace),
        "ModelDeployments",
    )
    .await?
    .into_iter()
    .filter_map(|d| d.metadata.name)
    .collect();
    check_engine_load(model, options, &engines)
}

/// Runs `lemonade <args>` about `model` in Lemonade's pod, with its admin key, as `kubectl
/// exec` would: on `host`, else on each host whose engines serve the model.
pub async fn lemonade(
    settings: &Settings,
    model: &str,
    args: Vec<String>,
    host: Option<&str>,
    dry_run: bool,
) -> Result<(), String> {
    let command: Vec<String> = std::iter::once("lemonade".to_owned()).chain(args).collect();
    if dry_run {
        println!(
            "would run in Lemonade's pod on {} in {}: {}",
            host.unwrap_or("each host whose engines serve it"),
            settings.namespace,
            command.join(" ")
        );
        return Ok(());
    }
    let client = settings.client(false).await?;
    let pods: Api<Pod> = Api::namespaced(client.clone(), &settings.namespace);
    let listed = pods
        .list(&ListParams::default().labels(&settings.selector("lemonade")))
        .await
        .map_err(|e| format!("finding Lemonade's pods: {e}"))?;
    let serving = if host.is_some() {
        BTreeSet::new()
    } else {
        serving(client, settings, model).await?
    };
    let mut failed = Vec::new();
    for (pod, node) in targets(&listed.items, host, &serving)? {
        eprintln!("l8s: on {node}: {}", command.join(" "));
        if let Err(e) = exec(&pods, &pod, &command).await {
            eprintln!("l8s: on {node}: {e}");
            failed.push(node);
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} failed on {}",
            command.join(" "),
            failed.join(", ")
        ))
    }
}

/// Runs `command` in `pod`'s Lemonade container, passing on what it prints.
async fn exec(pods: &Api<Pod>, pod: &str, command: &[String]) -> Result<(), String> {
    let mut attached = pods
        .exec(
            pod,
            command.to_vec(),
            &AttachParams::default()
                .container("lemonade")
                .stdin(false)
                .stderr(true),
        )
        .await
        .map_err(|e| format!("running {} in {pod}: {e}", command.join(" ")))?;
    let mut out = attached.stdout().ok_or("no standard output")?;
    let mut err = attached.stderr().ok_or("no standard error")?;
    let status = attached.take_status().ok_or("no exit status")?;
    let (mut stdout, mut stderr) = (tokio::io::stdout(), tokio::io::stderr());
    let (copied_out, copied_err) = tokio::join!(
        tokio::io::copy(&mut out, &mut stdout),
        tokio::io::copy(&mut err, &mut stderr)
    );
    copied_out.map_err(|e| e.to_string())?;
    copied_err.map_err(|e| e.to_string())?;
    stdout.flush().await.map_err(|e| e.to_string())?;
    match status.await {
        Some(status) if status.status.as_deref() == Some("Success") => Ok(()),
        Some(status) => Err(status
            .message
            .unwrap_or_else(|| format!("{} failed", command.join(" ")))),
        None => Err(format!("{} ended without a status", command.join(" "))),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::{Dirs, File, Flags};
    use crate::plan::golden;

    #[test]
    fn add_keeps_the_release_s_models_and_appends_the_new_ones() {
        let settings = Settings::resolve(
            Flags {
                chart: Some("deploy/chart/lemonnetes".to_owned()),
                ..Flags::default()
            },
            File::default(),
            Dirs {
                config: PathBuf::from("/home/alice/.config/l8s"),
                cache: PathBuf::from("/home/alice/.cache/l8s"),
            },
        );
        let current = [
            Value::String("Qwen3-4B-Instruct-2507".to_owned()),
            serde_json::json!({"name": "Qwen3-0.6B", "recipe": "llamacpp"}),
        ];
        let names = ["Qwen3-0.6B", "Qwen3-30B-A3B-Instruct-2507"].map(str::to_owned);
        golden("models-add", &add(&settings, &current, &names).unwrap());
    }

    fn pod(name: &str, node: &str, phase: &str) -> Pod {
        serde_json::from_value(serde_json::json!({
            "metadata": {"name": name},
            "spec": {"nodeName": node, "containers": []},
            "status": {"phase": phase}
        }))
        .unwrap()
    }

    #[test]
    fn a_model_loads_on_the_host_asked_for_else_where_its_engines_run() {
        let pods = [
            pod("lemonade-a", "node-a", "Running"),
            pod("lemonade-b", "node-b", "Running"),
            pod("lemonade-c", "node-c", "Pending"),
        ];
        let serving: BTreeSet<String> = ["node-b".to_owned()].into();
        let none = BTreeSet::new();
        let pair = |p: &str, n: &str| (p.to_owned(), n.to_owned());
        assert_eq!(
            targets(&pods, Some("node-a"), &serving).unwrap(),
            [pair("lemonade-a", "node-a")]
        );
        assert_eq!(
            targets(&pods, None, &serving).unwrap(),
            [pair("lemonade-b", "node-b")]
        );
        assert_eq!(
            targets(&pods, None, &none).unwrap(),
            [pair("lemonade-a", "node-a"), pair("lemonade-b", "node-b")]
        );
        assert_eq!(
            targets(&pods, Some("node-c"), &none).unwrap_err(),
            "no Lemonade runs on node-c; l8s status lists each host's"
        );
        let elsewhere: BTreeSet<String> = ["node-c".to_owned()].into();
        assert_eq!(
            targets(&pods, None, &elsewhere).unwrap_err(),
            "no Lemonade runs on node-c, whose engines serve the model; l8s status says why"
        );
    }

    #[test]
    fn a_load_can_t_set_what_the_chart_refuses_in_llama_server_s_args() {
        let check = |options: &[&str]| {
            let options: Vec<String> = options.iter().map(|o| (*o).to_owned()).collect();
            check_load("Qwen3-0.6B", &options)
        };
        let slots =
            "l8s models load Qwen3-0.6B sets llama-server's slots; set engineParallel instead";
        let cache = "l8s models load Qwen3-0.6B sets llama-server's host-memory prompt cache, which the chart turns off (llama.cpp issue 27148)";
        assert_eq!(check(&["--ctx-size", "8192"]), Ok(()));
        assert_eq!(
            check(&["--llamacpp-args", "-fa on --no-cache-idle-slots"]),
            Ok(())
        );
        assert_eq!(check(&["--sdcpp-args", "--parallel 2"]), Ok(()));
        assert_eq!(
            check(&["--llamacpp-args", "--parallel 8"]),
            Err(slots.into())
        );
        assert_eq!(check(&["--hrx-args=-fa on -np=2"]), Err(slots.into()));
        assert_eq!(
            check(&["--llamacpp-args", "'--parallel' 8"]),
            Err(slots.into())
        );
        assert_eq!(
            check(&["--llamacpp-args", "\"--cache-ram\" 1024"]),
            Err(cache.into())
        );
        assert_eq!(
            check(&["--hrx-args", "-fa on -cram=1024"]),
            Err(cache.into())
        );
        assert_eq!(
            check(&["--ctx-size", "8192", "--llamacpp-args=--cache-idle-slots"]),
            Err(cache.into())
        );
        assert_eq!(
            check(&["--rocmfpx-args", "--cache-ram 2048"]),
            Err(cache.into())
        );
    }

    #[test]
    fn a_load_s_own_llama_server_args_keep_the_prompt_cache_off() {
        let off = |options: &[&str]| cache_off(options.iter().map(|o| (*o).to_owned()).collect());
        assert_eq!(off(&["--ctx-size", "8192"]), ["--ctx-size", "8192"]);
        assert_eq!(
            off(&["--llamacpp-args", "-fa on", "--ctx-size", "8192"]),
            [
                "--llamacpp-args",
                "-fa on --cache-ram 0",
                "--ctx-size",
                "8192"
            ]
        );
        assert_eq!(
            off(&["--hrx-args=-fa on"]),
            ["--hrx-args=-fa on --cache-ram 0"]
        );
        assert_eq!(
            off(&["--rocmfpx-args", ""]),
            ["--rocmfpx-args", "--cache-ram 0"]
        );
        assert_eq!(off(&["--sdcpp-args", "-fa on"]), ["--sdcpp-args", "-fa on"]);
    }

    #[test]
    fn a_load_of_an_engine_s_model_can_t_replace_or_save_its_arguments() {
        let engines = BTreeSet::from(["lemonade-finance-1d7a02f7".to_owned()]);
        let check = |model: &str, options: &[&str]| {
            let options: Vec<String> = options.iter().map(|o| (*o).to_owned()).collect();
            check_engine_load(model, &options, &engines)
        };
        assert_eq!(
            check("lemonade-finance-1d7a02f7", &["--ctx-size", "8192"]),
            Ok(())
        );
        assert_eq!(check("Qwen3-0.6B", &["--llamacpp-args", "-fa on"]), Ok(()));
        assert_eq!(check("Qwen3-0.6B", &["--save-options"]), Ok(()));
        for (options, option) in [
            (&["--llamacpp-args", "-fa on"][..], "--llamacpp-args"),
            (&["--hrx-args=-fa on"], "--hrx-args"),
            (&["--rocmfpx-args", "-fa on"], "--rocmfpx-args"),
            (&["--ctx-size", "8192", "--save-options"], "--save-options"),
        ] {
            assert_eq!(
                check("user.lemonade-finance-1d7a02f7", options),
                Err(format!(
                    "l8s models load user.lemonade-finance-1d7a02f7 can't take {option}: an engine's arguments come from the chart's values, its model's recipeOptions.llamacpp_args or hrx_args and engineParallel, so set them there and upgrade"
                ))
            );
        }
    }

    #[test]
    fn the_repository_s_catalog_parses() {
        let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes");
        let settings = Settings::resolve(
            Flags {
                chart: Some(chart.display().to_string()),
                ..Flags::default()
            },
            File::default(),
            Dirs {
                config: PathBuf::new(),
                cache: PathBuf::new(),
            },
        );
        let names = catalog(&settings).unwrap();
        assert!(
            names.iter().any(|n| n == "Qwen3-4B-Instruct-2507"),
            "{names:?}"
        );
    }

    #[test]
    fn a_packaged_chart_s_catalog_comes_out_of_its_archive() {
        let dir = std::env::temp_dir().join(format!("l8s-models-archive-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("lemonnetes-0.1.0-alpha.tgz");
        let packaged = Command::new("tar")
            .args(["-czf", "-", "-C"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart"))
            .arg("lemonnetes")
            .stdout(fs::File::create(&archive).unwrap())
            .status()
            .unwrap();
        assert!(packaged.success());
        let settings = Settings::resolve(
            Flags {
                chart: Some(archive.display().to_string()),
                ..Flags::default()
            },
            File::default(),
            Dirs {
                config: dir.join("config"),
                cache: dir.join("cache"),
            },
        );
        let names = catalog(&settings).unwrap();
        assert!(
            names.iter().any(|n| n == "Qwen3-4B-Instruct-2507"),
            "{names:?}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
