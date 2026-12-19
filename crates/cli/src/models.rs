//! `l8s models`: the chart's catalog, the release's declared models, and Lemonade's loaded ones.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use aws_lc_rs::digest::{SHA256, digest};
use control::crd::{ENGINE_LABEL, EngineKind, Model, ModelDeployment, Sampling, Thinking};
use k8s_openapi::api::core::v1::Pod;
use kube::api::{AttachParams, ListParams};
use kube::{Api, Client, ResourceExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::config::{RELEASE_VERSION, Settings};
use crate::install::{self, CPU_ENGINE_PARALLEL, helm_output, is_local};
use crate::people::table;
use crate::plan::Plan;
use crate::status::list_kind;

/// The context the chart gives an engine that sets none, on the CPU and on a device, as
/// templates/_helpers.tpl's l8s.engines does.
const CPU_CONTEXT: u64 = 4096;
const DEVICE_CONTEXT: u64 = 16384;
/// The recipes whose engines take a context, as the chart's.
const CONTEXT_RECIPES: [&str; 4] = ["llamacpp", "llamacpp-hrx", "vllm", "flm"];
/// The most llama-server held on the CPU beyond its weights, KV cache, recurrent state, and output and
/// compute buffers, which templates/deployment.yaml adds per engine: docs/findings.md.
const LLAMA_SERVER_MIB: u64 = 27;

/// A model in the chart's catalog.yaml.
#[derive(Deserialize)]
pub struct Entry {
    pub name: String,
    pub recipe: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(rename = "weightsMiB", default)]
    pub weights: u64,
    #[serde(rename = "kvCacheKiBPerToken")]
    pub kv_cache: Option<u64>,
    /// Each slot's context on a device, where the chart's default differs.
    #[serde(rename = "ctxSize")]
    pub ctx_size: Option<u64>,
    #[serde(rename = "kvCacheMiBPerSlot")]
    pub kv_cache_slot: Option<u64>,
    #[serde(rename = "computeKiBPerToken")]
    pub compute_per_token: Option<u64>,
    #[serde(rename = "computeMiB")]
    pub compute: Option<u64>,
    #[serde(default)]
    pub moe: bool,
    pub thinking: Option<Thinking>,
    pub sampling: Option<Sampling>,
    #[serde(rename = "thinkingSampling")]
    pub thinking_sampling: Option<Sampling>,
    pub checkpoints: BTreeMap<String, Checkpoint>,
}

#[derive(Deserialize)]
pub struct Checkpoint {
    pub checkpoint: String,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

/// The chart's catalog, and the value that sizes each engine.
pub struct Catalog {
    pub models: Vec<Entry>,
    /// `engineParallel`: an engine's slots.
    pub parallel: u64,
    /// `engineOverheadMiB`: what an engine takes of the GPU's memory beyond its weights and KV cache.
    pub overhead: u64,
}

#[derive(Deserialize)]
struct CatalogFile {
    models: Vec<Entry>,
}

#[derive(Deserialize)]
struct Values {
    #[serde(rename = "engineParallel")]
    parallel: u64,
    #[serde(rename = "engineOverheadMiB")]
    overhead: u64,
}

impl Entry {
    /// How its engines think and sample, as l8s models show gives them: a line each.
    fn thinking_lines(&self) -> String {
        let mut text = String::new();
        match self.thinking {
            Some(Thinking::Optional) => {
                let _ = writeln!(
                    text,
                    "  Thinks only for a request that asks, by chat_template_kwargs or a reasoning effort: its engines start with llama-server's --reasoning off"
                );
            }
            Some(Thinking::Always) => {
                let _ = writeln!(
                    text,
                    "  Its engines think before answering, which max_tokens counts: its card says it always does, or gives no reliable way off"
                );
            }
            None => {}
        }
        if let Some(sampling) = &self.sampling {
            let _ = writeln!(
                text,
                "  Sampling its engines start with, from its card, which a request's own fields override: {sampling}"
            );
        }
        if let Some(sampling) = &self.thinking_sampling {
            let _ = writeln!(
                text,
                "  Its card's sampling for a request that turns thinking on: {sampling}"
            );
        }
        text
    }

    /// What one engine of it takes on a GPU host, as the chart counts it, for l8s models show; with
    /// `context`, at its default context.
    fn gpu_lines(&self, catalog: &Catalog, context: bool) -> String {
        let mut text = String::new();
        let (weights, parallel) = (self.weights, catalog.parallel);
        if self.recipe == "kokoro" {
            let _ = writeln!(
                text,
                "  On a GPU host, it runs on the CPU, so it adds to Lemonade's memory request as above, and takes none of the GPU's memory"
            );
            return text;
        }
        let overhead = catalog.overhead;
        let tokens = self.ctx_size.unwrap_or(DEVICE_CONTEXT);
        let (least, cache, size) = match self.gpu_mib(tokens, parallel, overhead) {
            Some([_, kv, _]) => (
                "",
                format!("{} MiB of KV cache and per-slot buffers, ", thousands(kv)),
                kv,
            ),
            None => ("at least ", "KV cache of an unknown size, ".to_owned(), 0),
        };
        let _ = writeln!(
            text,
            "  On a GPU, {} takes {least}{} MiB of the GPU's memory, as the chart counts it: {} MiB of weights, a copy per engine, {}and {} MiB beyond them, engineOverheadMiB",
            if context {
                format!(
                    "an engine of {parallel} slots of {} tokens, its default,",
                    thousands(tokens)
                )
            } else {
                "an engine".to_owned()
            },
            thousands(weights + size + overhead),
            thousands(weights),
            if context { cache } else { String::new() },
            thousands(overhead),
        );
        text
    }

    /// The KV cache of one engine of `parallel` slots of `context` tokens, in MiB, rounded up as
    /// templates/deployment.yaml's memory request rounds it; `None` where the catalog has no
    /// size for it.
    pub fn kv_cache_mib(&self, context: u64, parallel: u64) -> Option<u64> {
        if !CONTEXT_RECIPES.contains(&self.recipe.as_str()) {
            return Some(0);
        }
        self.kv_cache
            .map(|kib| (kib * context * parallel).div_ceil(1024))
    }

    /// What one engine of `parallel` slots of `context` tokens takes of the GPU's memory, as
    /// templates/deployment.yaml counts it against `gpuMemoryMiB`: its weights, its KV cache, and
    /// `overhead`, in MiB; `None` where the catalog has no size for its KV cache.
    pub fn gpu_mib(&self, context: u64, parallel: u64, overhead: u64) -> Option<[u64; 3]> {
        let kv = self.kv_cache_mib(context, parallel)? + self.kv_cache_slot.unwrap_or(0) * parallel;
        Some([self.weights, kv, overhead])
    }

    /// What one engine of `parallel` slots of `context` tokens adds on the CPU to Lemonade's memory
    /// request beyond its model's files, as templates/deployment.yaml counts it: its own weights, its
    /// KV cache, and its compute buffer and working memory, in MiB; `None` where the catalog hasn't
    /// measured the model, which the chart then refuses on the CPU.
    pub fn cpu_mib(&self, context: u64, parallel: u64) -> Option<[u64; 3]> {
        let kv = self.kv_cache_mib(context, parallel)?;
        if !["llamacpp", "llamacpp-hrx"].contains(&self.recipe.as_str()) {
            return Some([self.weights, kv, self.compute?]);
        }
        // l8s.ubatch's batch, for a catalog model, which sets no -ub: a causal model's is at most its
        // whole context.
        let ubatch = if self
            .labels
            .iter()
            .any(|l| ["embeddings", "embedding", "reranking"].contains(&l.as_str()))
        {
            context
        } else if self.moe {
            2048.min(context * parallel)
        } else {
            512.min(context * parallel)
        };
        let compute = (ubatch * (self.compute_per_token? * 1024 + 2 * context)).div_ceil(1 << 20);
        // A vision model's projector has its own compute buffer, which computeMiB holds.
        let projector = if self.checkpoints.contains_key("mmproj") {
            self.compute?
        } else {
            0
        };
        Some([
            self.weights,
            kv + self.kv_cache_slot? * parallel,
            compute + LLAMA_SERVER_MIB + projector,
        ])
    }
}

/// The chart's directory, or a copy of its catalog.yaml and values.yaml in l8s's cache.
fn chart_dir(settings: &Settings) -> Result<PathBuf, String> {
    let chart = settings.chart(RELEASE_VERSION)?;
    if is_local(&chart.reference) {
        return Ok(PathBuf::from(&chart.reference));
    }
    let dir = settings.dirs.cache.join("chart");
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let archive = Path::new(&chart.reference);
    if archive.is_file() {
        // helm pull reads only repositories, so a packaged chart comes apart with tar.
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let file = fs::File::open(archive).map_err(|e| format!("{}: {e}", archive.display()))?;
        let output = Command::new("tar")
            .args(["-xzf", "-", "-C"])
            .arg(&dir)
            .args(["lemonnetes/catalog.yaml", "lemonnetes/values.yaml"])
            .stdin(file)
            .output()
            .map_err(|e| format!("tar: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "reading catalog.yaml and values.yaml from {}: {}",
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
    Ok(dir.join("lemonnetes"))
}

/// The chart's catalog.
pub fn catalog(settings: &Settings) -> Result<Catalog, String> {
    let dir = chart_dir(settings)?;
    let read = |name: &str| {
        let path = dir.join(name);
        fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
    };
    let models: CatalogFile = serde_saphyr::from_str(&read("catalog.yaml")?)
        .map_err(|e| format!("{}: {e}", dir.join("catalog.yaml").display()))?;
    let values: Values = serde_saphyr::from_str(&read("values.yaml")?)
        .map_err(|e| format!("{}: {e}", dir.join("values.yaml").display()))?;
    Ok(Catalog {
        models: models.models,
        parallel: values.parallel,
        overhead: values.overhead,
    })
}

impl Catalog {
    /// This catalog's engine sizes with the models of `text`, another chart version's catalog.yaml.
    pub fn with_models_of(&self, text: &str) -> Result<Catalog, String> {
        let file: CatalogFile = serde_saphyr::from_str(text)
            .map_err(|e| format!("the deployed chart's catalog.yaml: {e}"))?;
        Ok(Catalog {
            models: file.models,
            parallel: self.parallel,
            overhead: self.overhead,
        })
    }
}

/// The release's own values.
pub fn release_values(settings: &Settings) -> Result<Value, String> {
    let json = helm_output(
        settings,
        &["get", "values", &settings.release, "--output", "json"],
    )?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// `values`' array `key`, such as `models`, each a catalog name or a full entry.
fn array(values: &Value, key: &str) -> Vec<Value> {
    values
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn name_of(model: &Value) -> Option<&str> {
    model
        .as_str()
        .or_else(|| model.get("name").and_then(Value::as_str))
}

/// `mib` in GiB, to a tenth, rounded up.
fn gib(mib: u64) -> String {
    let tenths = (mib * 10).div_ceil(1024);
    format!("{}.{} GiB", tenths / 10, tenths % 10)
}

/// `n` with a comma between each three digits.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The catalog's models with `recipe`, if given, and every one of Lemonade's `labels`, with their size and
/// the memory one engine of each takes.
pub fn catalog_table(catalog: &Catalog, recipe: Option<&str>, labels: &[String]) -> String {
    let mut rows = vec![
        [
            "NAME",
            "RECIPE",
            "FILES",
            "ON THE CPU",
            "ON A GPU",
            "LEMONADE LABELS",
        ]
        .map(str::to_owned),
    ];
    for model in &catalog.models {
        if recipe.is_some_and(|r| r != model.recipe)
            || !labels.iter().all(|l| model.labels.contains(l))
        {
            continue;
        }
        let cpu = model
            .cpu_mib(CPU_CONTEXT, CPU_ENGINE_PARALLEL.into())
            .map_or_else(
                || "not measured".to_owned(),
                |parts| gib(model.weights + parts.iter().sum::<u64>()),
            );
        let gpu = if model.recipe == "kokoro" {
            "on the CPU".to_owned()
        } else {
            model
                .gpu_mib(
                    model.ctx_size.unwrap_or(DEVICE_CONTEXT),
                    catalog.parallel,
                    catalog.overhead,
                )
                .map_or_else(
                    || format!("over {}", gib(model.weights + catalog.overhead)),
                    |parts| gib(parts.iter().sum()),
                )
        };
        rows.push([
            model.name.clone(),
            model.recipe.clone(),
            gib(model.weights),
            cpu,
            gpu,
            model.labels.join(", "),
        ]);
    }
    let mut text = table(&rows);
    let _ = writeln!(
        text,
        "\nOn the CPU: the host memory Lemonade's pod requests for an engine of {} slots, as l8s install gives each on the CPU, of {} tokens, and its model's files; not measured: the chart serves it only on a GPU. On a GPU: the GPU memory an engine of {} slots takes at its default context, the model's own or {} tokens, as the chart counts it against gpuMemoryMiB. l8s models show <name> gives each part.",
        CPU_ENGINE_PARALLEL,
        thousands(CPU_CONTEXT),
        catalog.parallel,
        thousands(DEVICE_CONTEXT)
    );
    text
}

/// A catalog model's files and pins, and the memory one engine of it takes, on the CPU and a GPU.
pub fn show(catalog: &Catalog, name: &str) -> Result<String, String> {
    let model = catalog
        .models
        .iter()
        .find(|m| m.name == name)
        .ok_or_else(|| {
            format!("{name} isn't in the chart's catalog; l8s models catalog lists its models")
        })?;
    let mut text = format!("{}\n  Recipe: {}\n", model.name, model.recipe);
    if !model.labels.is_empty() {
        let _ = writeln!(text, "  Lemonade labels: {}", model.labels.join(", "));
    }
    if model.moe {
        let _ = writeln!(
            text,
            "  A mixture of experts, whose engines take a batch of 2,048"
        );
    }
    text.push_str(&model.thinking_lines());
    let _ = writeln!(text, "  Files, each pinned by its SHA-256:");
    let roles = model.checkpoints.iter().filter(|(role, _)| *role == "main");
    for (role, checkpoint) in
        roles.chain(model.checkpoints.iter().filter(|(role, _)| *role != "main"))
    {
        let _ = writeln!(text, "    {role}: {}", checkpoint.checkpoint);
        for (path, sha256) in &checkpoint.files {
            let _ = writeln!(text, "      {path}  {sha256}");
        }
    }
    let _ = writeln!(text, "  Weights: {} MiB", thousands(model.weights));
    let weights = model.weights;
    let context = CONTEXT_RECIPES.contains(&model.recipe.as_str());
    if context {
        let _ = match model.kv_cache {
            Some(kib) => writeln!(text, "  KV cache: {kib} KiB a token"),
            None => writeln!(
                text,
                "  KV cache: unknown, for the reason in the catalog's comment on the model"
            ),
        };
    }
    let _ = match model.cpu_mib(CPU_CONTEXT, CPU_ENGINE_PARALLEL.into()) {
        Some([own, kv, working]) => writeln!(
            text,
            "  On the CPU, {} adds {} MiB to Lemonade's memory request: {} MiB of files, which engines of one model share, {} MiB of weights, its own, {}and {} MiB of compute buffer and working memory",
            if context {
                format!(
                    "an engine of {CPU_ENGINE_PARALLEL} slots, as l8s install gives each, of {} tokens",
                    thousands(CPU_CONTEXT)
                )
            } else {
                "an engine".to_owned()
            },
            thousands(weights + own + kv + working),
            thousands(weights),
            thousands(own),
            if context {
                format!("{} MiB of KV cache and per-slot buffers, ", thousands(kv))
            } else {
                String::new()
            },
            thousands(working),
        ),
        None => writeln!(
            text,
            "  On the CPU, not measured, so the chart serves it only on a GPU, or once you measure it, as docs/playbooks/models.md shows"
        ),
    };
    text.push_str(&model.gpu_lines(catalog, context));
    Ok(text)
}

/// The release's declared models, and the Models it serves, with their engines.
pub async fn list(settings: &Settings) -> Result<String, String> {
    let declared = array(&release_values(settings)?, "models");
    let declared: Vec<&str> = declared.iter().filter_map(name_of).collect();
    let client = settings.client(false).await?;
    let served: BTreeMap<String, String> = list_kind(
        &Api::<Model>::namespaced(client.clone(), &settings.namespace),
        "Models",
    )
    .await?
    .into_iter()
    .filter_map(|m| Some((m.metadata.name?, m.spec.name)))
    .collect();
    let mut names: Vec<String> = declared.iter().map(|n| (*n).to_owned()).collect();
    for name in served.values() {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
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

/// An engine's name for `model` and `tags`, within the chart's 40 characters.
fn engine_name(model: &str, tags: &[String]) -> String {
    let joined = std::iter::once(model)
        .chain(tags.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase();
    let mut name = String::new();
    for c in joined.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            name.push(c);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_matches('-');
    if name.len() <= 40 {
        return name.to_owned();
    }
    let hash = hex::encode(digest(&SHA256, joined.as_bytes()));
    format!(
        "{}-{}",
        name.get(..33).unwrap_or(name).trim_end_matches('-'),
        hash.get(..6).unwrap_or_default()
    )
}

/// Adds `names` to the release's `values`, keeping the models and engines it has, and upgrades
/// it as l8s install --values does: a Job downloads the new ones while Lemonade is stopped. With
/// engines in `values`, or `tags`, each new model gets an engine for `tags`, as one already served
/// gets one for new tags, which with several hosts runs on every host its tags trust; otherwise
/// the chart's default engines serve each chat model, for no tags.
pub fn add(
    settings: &Settings,
    version: Option<&str>,
    values: &Value,
    catalog: &Catalog,
    names: &[String],
    tags: &[String],
) -> Result<(Plan, Option<String>), String> {
    if array(values, "models")
        .iter()
        .any(|m| m.get("replica").is_some())
    {
        return Err(format!(
            "release {} serves replica models, and a release serves Lemonade's or replicas, not both, for now: declare a replica model in its values, as docs/playbooks/plasm.md shows",
            settings.release
        ));
    }
    let mut engines = array(values, "engines");
    let mut note = None;
    if engines.is_empty() && !tags.is_empty() {
        if values.pointer("/gateway/enabled") == Some(&Value::Bool(false)) {
            return Err(format!(
                "release {} runs without the gateway, so no engine serves keys of {}",
                settings.release,
                tags.join(", ")
            ));
        }
        engines = default_engines(&array(values, "models"), catalog);
        note = Some(format!(
            "release {} served the chart's default engines; its values now list them, with the new ones, so a model added later gets an engine only from l8s models add or its values",
            settings.release
        ));
    }
    let mut models = array(values, "models");
    for name in names {
        if !models.iter().any(|m| name_of(m) == Some(name)) {
            models.push(Value::String(name.clone()));
        }
    }
    let mut set = vec![
        "--set-json".to_owned(),
        format!("models={}", Value::Array(models)),
    ];
    if !engines.is_empty() || !tags.is_empty() {
        let mut tags = tags.to_vec();
        tags.sort();
        tags.dedup();
        for name in names {
            let serves = |e: &Value| {
                let mut has: Vec<&str> = e
                    .get("tags")
                    .and_then(Value::as_array)
                    .map_or_else(Vec::new, |t| t.iter().filter_map(Value::as_str).collect());
                has.sort_unstable();
                e.get("model").and_then(Value::as_str) == Some(name) && has == tags
            };
            if engines.iter().any(serves) {
                continue;
            }
            let engine = engine_name(name, &tags);
            if engines
                .iter()
                .any(|e| e.get("name").and_then(Value::as_str) == Some(&engine))
            {
                return Err(format!(
                    "release {} already has an engine named {engine}; declare this one in a values file with a name of its own",
                    settings.release
                ));
            }
            engines.push(json!({"name": engine, "model": name, "tags": tags}));
        }
        set.extend([
            "--set-json".to_owned(),
            format!("engines={}", Value::Array(engines)),
        ]);
    }
    Ok((install::upgrade_with(settings, version, set)?, note))
}

/// The engines the chart gives `models` when values list none: one per chat model, for keys with
/// no tags, named as templates/_helpers.tpl's l8s.engines names them.
fn default_engines(models: &[Value], catalog: &Catalog) -> Vec<Value> {
    let mut engines = Vec::new();
    for model in models {
        let (name, recipe, labels): (&str, &str, Vec<&str>) = match model.as_str() {
            Some(name) => match catalog.models.iter().find(|m| m.name == name) {
                Some(entry) => (
                    name,
                    &entry.recipe,
                    entry.labels.iter().map(String::as_str).collect(),
                ),
                None => continue,
            },
            None => (
                model
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                model
                    .get("recipe")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                model
                    .get("labels")
                    .and_then(Value::as_array)
                    .map_or_else(Vec::new, |l| l.iter().filter_map(Value::as_str).collect()),
            ),
        };
        if !CONTEXT_RECIPES.contains(&recipe)
            || labels
                .iter()
                .any(|l| ["embeddings", "embedding", "reranking"].contains(l))
        {
            continue;
        }
        let mut engine = String::new();
        for c in name.to_lowercase().chars() {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                engine.push(c);
            } else if !engine.ends_with('-') {
                engine.push('-');
            }
        }
        let mut engine = engine.trim_matches('-').to_owned();
        let hex_tail = engine.rsplit_once('-').is_some_and(|(_, tail)| {
            tail.len() == 6
                && tail
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        if engine != name || engine.len() > 40 || hex_tail {
            let hash = hex::encode(digest(&SHA256, name.as_bytes()));
            engine = format!(
                "{}-{}",
                engine.get(..33).unwrap_or(&engine).trim_end_matches('-'),
                hash.get(..6).unwrap_or_default()
            );
        }
        engines.push(json!({"name": engine, "model": name, "tags": []}));
    }
    engines
}

/// `add` for the release, refusing a name that's neither in the chart's catalog nor declared.
pub fn add_plan(
    settings: &Settings,
    names: &[String],
    tags: &[String],
) -> Result<(Plan, Option<String>), String> {
    let values = release_values(settings)?;
    let declared = array(&values, "models");
    let catalog = catalog(settings)?;
    for name in names {
        if !declared.iter().any(|m| name_of(m) == Some(name))
            && !catalog.models.iter().any(|m| &m.name == name)
        {
            return Err(format!(
                "{name} isn't in the chart's catalog; l8s models catalog lists its models, and the playbook's Declare models section declares others"
            ));
        }
    }
    add(settings, RELEASE_VERSION, &values, &catalog, names, tags)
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

/// llama-server's arguments in `text` split as Lemonade v2026.50.10's `custom_args.h` splits them, as
/// the chart's l8s.llamaArgs does: on spaces, with quotes grouping and dropping out.
pub fn llama_server_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    for c in text.chars() {
        match quote {
            None if c == '"' || c == '\'' => quote = Some(c),
            Some(q) if c == q => quote = None,
            None if c == ' ' => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// The slots llama-server's arguments `text` set: the last of either spelling, as llama-server takes
/// it, where Lemonade lists merged arguments --parallel first, then -np.
pub fn llama_server_slots(text: &str) -> Option<u64> {
    let tokens = llama_server_tokens(text);
    let mut slots = None;
    for (i, token) in tokens.iter().enumerate() {
        let value = match token.split_once('=') {
            Some((flag, value)) if ["--parallel", "-np"].contains(&flag) => Some(value),
            None if ["--parallel", "-np"].contains(&token.as_str()) => {
                tokens.get(i + 1).map(String::as_str)
            }
            _ => continue,
        };
        slots = value.and_then(|n| n.parse().ok());
    }
    slots
}

/// The flags in llama-server's arguments `text`, as `llama_server_tokens` splits them: each, without an
/// `=value`, to its last occurrence's values.
pub fn llama_server_flags(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut flags: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut last = None;
    for token in llama_server_tokens(text) {
        if token.starts_with('-') && !negative_number(&token) {
            let (flag, values) = match token.split_once('=') {
                Some((flag, value)) => (flag.to_owned(), vec![value.to_owned()]),
                None => (token, Vec::new()),
            };
            // llama.cpp reads a long option's underscores as dashes.
            let flag = if flag.starts_with("--") {
                flag.replace('_', "-")
            } else {
                flag
            };
            flags.insert(flag.clone(), values);
            last = Some(flag);
        } else if let Some(values) = last.as_ref().and_then(|flag| flags.get_mut(flag)) {
            values.push(token);
        }
    }
    flags
}

/// Whether `token` is a negative number, which `custom_args.h` takes as a value, not a flag.
fn negative_number(token: &str) -> bool {
    let Some(number) = token.strip_prefix('-') else {
        return false;
    };
    let (mantissa, exponent) = match number.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (number, None),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    whole.bytes().all(|b| b.is_ascii_digit())
        && fraction.bytes().all(|b| b.is_ascii_digit())
        && !(whole.is_empty() && fraction.is_empty())
        && exponent.is_none_or(|e| {
            let digits = e.strip_prefix(['+', '-']).unwrap_or(e);
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
        })
}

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
        let flags = llama_server_flags(args);
        if ["--parallel", "-np"].iter().any(|f| flags.contains_key(*f)) {
            return Err(format!(
                "l8s models load {model} sets llama-server's slots; set engineParallel instead"
            ));
        }
        if ["--cache-ram", "-cram", "--cache-idle-slots"]
            .iter()
            .any(|f| flags.contains_key(*f))
        {
            return Err(format!(
                "l8s models load {model} sets llama-server's host-memory prompt cache, which the chart turns off (llama.cpp issue 27148)"
            ));
        }
        if let Some(flag) = [
            "-kvu",
            "--kv-unified",
            "--kv-unified-per-slot",
            "--slot-save-path",
        ]
        .iter()
        .find(|f| flags.contains_key(**f))
        {
            return Err(format!(
                "l8s models load {model} sets llama-server's {flag}, which shares one KV cache across its slots or saves them to disk, against the chart's cache rules"
            ));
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
    let models = list_kind(
        &Api::<Model>::namespaced(client.clone(), &settings.namespace),
        "Models",
    )
    .await?;
    let deployments = list_kind(
        &Api::<ModelDeployment>::namespaced(client.clone(), &settings.namespace),
        "ModelDeployments",
    )
    .await?;
    if let Some(refused) = replica_refusal(settings, model, &models, &deployments) {
        return Err(refused);
    }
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

/// Why `lemonade` can't run about `model` in a release of replicas, if it is one: a replica's model
/// is loaded while its pod runs, and such a release runs no Lemonade.
pub fn replica_refusal(
    settings: &Settings,
    model: &str,
    models: &[Model],
    deployments: &[ModelDeployment],
) -> Option<String> {
    let model = model.strip_prefix("user.").unwrap_or(model);
    let replicas: Vec<&Model> = models
        .iter()
        .filter(|m| m.spec.engine == EngineKind::Replica)
        .collect();
    if replicas.is_empty() {
        return None;
    }
    let Some(served) = replicas.iter().find(|m| m.spec.name == model) else {
        return Some(format!(
            "release {} runs no Lemonade: its models are replicas, each loaded while its engines' pods run",
            settings.release
        ));
    };
    let restarts: Vec<String> = deployments
        .iter()
        .filter(|d| Some(&d.spec.model) == served.metadata.name.as_ref())
        .filter_map(|d| d.labels().get(ENGINE_LABEL))
        .map(|engine| {
            format!(
                "kubectl -n {} rollout restart deployment -l {},{ENGINE_LABEL}={engine}",
                settings.namespace,
                settings.selector("replica")
            )
        })
        .collect();
    Some(if restarts.is_empty() {
        format!(
            "{model} is a replica model, loaded while its engines' pods run, and it has no engine yet"
        )
    } else {
        format!(
            "{model} is a replica model, loaded while its engines' pods run, so Lemonade neither loads nor unloads it; to load it again, restart its engines: {}",
            restarts.join(" and ")
        )
    })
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
    use crate::test_support::FORK;

    fn released() -> Settings {
        Settings::resolve(
            Flags {
                chart: Some("oci://ghcr.io/lemonade-sdk/charts/lemonnetes".to_owned()),
                chart_version: Some("0.1.0-alpha".to_owned()),
                ..Flags::default()
            },
            File::default(),
            Dirs {
                config: PathBuf::from("/home/alice/.config/l8s"),
                cache: PathBuf::from("/home/alice/.cache/l8s"),
            },
        )
    }

    /// The chart's values.yaml and catalog.yaml, which the chart's authors and catalog.py write: a
    /// quoted number or boolean in a field l8s reads as one is refused, naming its line, as the
    /// chart's schema and catalog checks refuse it too.
    #[test]
    fn a_quoted_number_or_boolean_in_the_chart_s_files_is_refused_with_its_line() {
        let refused =
            serde_saphyr::from_str::<Values>("engineParallel: \"4\"\nengineOverheadMiB: 1536\n")
                .err()
                .unwrap()
                .to_string();
        assert!(
            refused.contains("line 1") && refused.contains("invalid u64"),
            "{refused}"
        );
        assert_eq!(
            serde_saphyr::from_str::<Values>("engineParallel: 4\nengineOverheadMiB: 1536\n")
                .unwrap()
                .parallel,
            4
        );
        let entry = |field: &str| {
            format!(
                "models:\n  - name: m\n    recipe: llamacpp\n    {field}\n    checkpoints: {{}}\n"
            )
        };
        for (field, refusal) in [
            ("weightsMiB: \"365\"", "invalid u64"),
            ("moe: \"true\"", "invalid boolean"),
        ] {
            let refused = serde_saphyr::from_str::<CatalogFile>(&entry(field))
                .err()
                .unwrap()
                .to_string();
            assert!(
                refused.contains("line 4") && refused.contains(refusal),
                "{refused}"
            );
        }
        assert!(
            serde_saphyr::from_str::<CatalogFile>(&entry("moe: true"))
                .unwrap()
                .models[0]
                .moe
        );
    }

    fn repository_s() -> Catalog {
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
        catalog(&settings).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn add_keeps_the_release_s_models_and_appends_the_new_ones() {
        let values = json!({"models": [
            "Qwen3-4B-Instruct-2507-GGUF",
            {"name": "Qwen3-0.6B-GGUF", "recipe": "llamacpp"}
        ]});
        let names = ["Qwen3-0.6B-GGUF", "Qwen3-30B-A3B-Instruct-2507-GGUF"].map(str::to_owned);
        golden(
            "models-add",
            &add(&released(), None, &values, &repository_s(), &names, &[])
                .unwrap()
                .0,
        );
    }

    #[cfg(unix)]
    #[test]
    fn add_gives_each_new_model_an_engine_for_the_tags_where_the_release_declares_engines() {
        let values = json!({
            "models": ["Qwen3-4B-Instruct-2507-GGUF"],
            "engines": [{"name": "qwen-finance", "model": "Qwen3-4B-Instruct-2507-GGUF", "tags": ["finance"], "ctxSize": 8192}]
        });
        let names = ["Qwen3-4B-Instruct-2507-GGUF", "Qwen3-0.6B-GGUF"].map(str::to_owned);
        let tags = ["legal", "finance", "legal"].map(str::to_owned);
        golden(
            "models-add-engines",
            &add(&released(), None, &values, &repository_s(), &names, &tags)
                .unwrap()
                .0,
        );
        let served = add(
            &released(),
            None,
            &values,
            &repository_s(),
            &names[..1],
            &tags[1..2],
        )
        .unwrap()
        .0
        .to_string();
        assert!(
            served.contains(r#"engines=[{"ctxSize":8192,"model":"Qwen3-4B-Instruct-2507-GGUF","name":"qwen-finance","tags":["finance"]}]"#),
            "{served}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn add_with_tags_lists_the_chart_s_default_engines_first() {
        let values = json!({"models": [
            "Qwen3-4B-Instruct-2507-GGUF",
            "Qwen3-Embedding-0.6B-GGUF",
            "kokoro-v1",
            {"name": "qwen.q4", "recipe": "llamacpp"}
        ]});
        let names = ["Qwen3-0.6B-GGUF".to_owned()];
        let (plan, note) = add(
            &released(),
            None,
            &values,
            &repository_s(),
            &names,
            &["finance".to_owned()],
        )
        .unwrap();
        golden("models-add-default-engines", &plan);
        assert_eq!(
            note.unwrap(),
            "release lemonade served the chart's default engines; its values now list them, with the new ones, so a model added later gets an engine only from l8s models add or its values"
        );
        let off = json!({"models": ["Qwen3-4B-Instruct-2507-GGUF"], "gateway": {"enabled": false}});
        assert_eq!(
            add(
                &released(),
                None,
                &off,
                &repository_s(),
                &names,
                &["finance".to_owned()]
            )
            .unwrap_err(),
            "release lemonade runs without the gateway, so no engine serves keys of finance"
        );
    }

    #[cfg(unix)]
    #[test]
    fn add_with_tags_and_no_chat_model_still_declares_the_engine() {
        let values = json!({"models": ["Qwen3-Embedding-0.6B-GGUF", "kokoro-v1"]});
        let plan = add(
            &released(),
            None,
            &values,
            &repository_s(),
            &["Qwen3-0.6B-GGUF".to_owned()],
            &["finance".to_owned()],
        )
        .unwrap()
        .0
        .to_string();
        assert!(
            plan.contains(r#"engines=[{"model":"Qwen3-0.6B-GGUF","name":"qwen3-0-6b-gguf-finance","tags":["finance"]}]"#),
            "{plan}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn add_leaves_a_new_engine_to_the_hosts_its_tags_trust_with_several_hosts() {
        let values = json!({
            "hostKinds": {"radeon-780m": {"backend": "vulkan"}},
            "models": ["Qwen3-4B-Instruct-2507-GGUF"],
            "engines": [{"name": "qwen", "model": "Qwen3-4B-Instruct-2507-GGUF", "tags": [], "ctxSize": 8192}]
        });
        let names = ["Qwen3-0.6B-GGUF".to_owned()];
        let plan = add(
            &released(),
            None,
            &values,
            &repository_s(),
            &names,
            &["finance".to_owned()],
        )
        .unwrap()
        .0
        .to_string();
        assert!(
            plan.contains(
                r#"{"model":"Qwen3-0.6B-GGUF","name":"qwen3-0-6b-gguf-finance","tags":["finance"]}]"#
            ),
            "{plan}"
        );
    }

    #[test]
    fn default_engines_are_named_as_the_chart_s_tests_name_them() {
        let models = json!([
            {"name": "qwen.q4", "recipe": "llamacpp"},
            {"name": "qwen-q4", "recipe": "llamacpp"},
            {"name": "qwen-q4-8651ef", "recipe": "llamacpp"},
            {"name": "a-very-long-model-name-that-goes-on-and-on-v1", "recipe": "llamacpp"},
            {"name": "a-very-long-model-name-that-goes-on-and-on-v2", "recipe": "llamacpp"},
            {"name": "speech", "recipe": "whispercpp"},
            {"name": "vectors", "recipe": "llamacpp", "labels": ["embeddings"]}
        ]);
        let names: Vec<Value> = default_engines(models.as_array().unwrap(), &repository_s())
            .into_iter()
            .map(|e| e["name"].clone())
            .collect();
        assert_eq!(
            names,
            [
                "qwen-q4-8651ef",
                "qwen-q4",
                "qwen-q4-8651ef-9da469",
                "a-very-long-model-name-that-goes-95f24b",
                "a-very-long-model-name-that-goes-a16757"
            ]
        );
    }

    #[test]
    fn an_engine_s_name_fits_the_chart_s_40_characters() {
        assert_eq!(engine_name("Qwen3-0.6B-GGUF", &[]), "qwen3-0-6b-gguf");
        assert_eq!(
            engine_name(
                "Qwen3-0.6B-GGUF",
                &["finance".to_owned(), "legal".to_owned()]
            ),
            "qwen3-0-6b-gguf-finance-legal"
        );
        let long = engine_name(
            "Qwen3-Coder-30B-A3B-Instruct",
            &["finance".to_owned(), "legal".to_owned()],
        );
        assert_eq!(long, "qwen3-coder-30b-a3b-instruct-fina-37d4e6");
    }

    #[test]
    fn the_cpu_s_memory_matches_the_chart_s_request() {
        // tests/deployment_test.yaml's CPU case: engines of Qwen3-0.6B-GGUF at 4,096 and 8,192 tokens,
        // Qwen3-4B-Instruct-2507-GGUF at 4,096, and kokoro-v1, which the chart requests 17,827 MiB for.
        let catalog = repository_s();
        let model = |name: &str| catalog.models.iter().find(|m| m.name == name).unwrap();
        let engines: u64 = [
            ("Qwen3-0.6B-GGUF", 4096),
            ("Qwen3-0.6B-GGUF", 8192),
            ("Qwen3-4B-Instruct-2507-GGUF", 4096),
            ("kokoro-v1", 0),
        ]
        .iter()
        .flat_map(|(name, context)| model(name).cpu_mib(*context, catalog.parallel).unwrap())
        .sum();
        let files: u64 = [
            "Qwen3-0.6B-GGUF",
            "Qwen3-4B-Instruct-2507-GGUF",
            "kokoro-v1",
        ]
        .iter()
        .map(|name| model(name).weights)
        .sum();
        assert_eq!(512 + files + engines, 17827);
        // Its deployment_test.yaml case: 512 + 16,575 for the files + these, 35,599 MiB.
        assert_eq!(
            model("Qwen3-30B-A3B-Instruct-2507-GGUF").cpu_mib(4096, catalog.parallel),
            Some([16575, 1540, 397])
        );
        // Its recurrent state and projector: 512 + 22,183 for the files + these, 46,052 MiB.
        assert_eq!(
            model("Qwen3.6-35B-A3B-GGUF").cpu_mib(4096, catalog.parallel),
            Some([22183, 576, 598])
        );
        assert_eq!(
            model("Qwen3-Coder-Next-GGUF").cpu_mib(4096, catalog.parallel),
            None
        );
    }

    #[test]
    fn show_gives_a_model_s_pins_and_memory_on_the_cpu_and_a_gpu() {
        let text = show(&repository_s(), "Qwen3-4B-Instruct-2507-GGUF").unwrap();
        for part in [
            "    main: unsloth/Qwen3-4B-Instruct-2507-GGUF:Qwen3-4B-Instruct-2507-Q4_K_M.gguf\n      Qwen3-4B-Instruct-2507-Q4_K_M.gguf  3605803b982cb64aead44f6c1b2ae36e3acdb41d8e46c8a94c6533bc4c67e597\n",
            "  KV cache: 144 KiB a token\n",
            "an engine of 2 slots, as l8s install gives each, of 4,096 tokens adds 6,032 MiB to Lemonade's memory request: 2,382 MiB of files, which engines of one model share, 2,382 MiB of weights, its own, 1,154 MiB of KV cache and per-slot buffers, and 114 MiB of compute buffer and working memory\n",
            "  On a GPU, an engine of 4 slots of 16,384 tokens, its default, takes 13,138 MiB of the GPU's memory, as the chart counts it: 2,382 MiB of weights, a copy per engine, 9,220 MiB of KV cache and per-slot buffers, and 1,536 MiB beyond them, engineOverheadMiB\n",
        ] {
            assert!(text.contains(part), "{text}");
        }
        // Each engine at 16,384 tokens a slot, with gpt-oss-20b's and Qwen3.6's per-slot buffers.
        let catalog = repository_s();
        let gpu = |name: &str| {
            let model = catalog.models.iter().find(|m| m.name == name).unwrap();
            model
                .gpu_mib(16384, catalog.parallel, catalog.overhead)
                .map(|parts| parts.iter().sum::<u64>())
        };
        assert_eq!(gpu("Qwen3.6-35B-A3B-GGUF"), Some(25255));
        assert_eq!(gpu("gpt-oss-20b-mxfp4-GGUF"), Some(14841));
        assert_eq!(gpu("Whisper-Large-v3-Turbo"), Some(3086));
        let thinking = show(&repository_s(), "Qwen3.6-35B-A3B-GGUF").unwrap();
        for part in [
            "  On a GPU, an engine of 4 slots of 65,536 tokens, its default, takes 29,095 MiB of the GPU's memory, as the chart counts it: 22,183 MiB of weights, a copy per engine, 5,376 MiB of KV cache and per-slot buffers, and 1,536 MiB beyond them, engineOverheadMiB\n",
            "  Thinks only for a request that asks, by chat_template_kwargs or a reasoning effort: its engines start with llama-server's --reasoning off\n",
            "  Sampling its engines start with, from its card, which a request's own fields override: temperature 0.7, top_p 0.8, top_k 20, min_p 0, presence_penalty 1.5\n",
            "  Its card's sampling for a request that turns thinking on: temperature 1, top_p 0.95, top_k 20, min_p 0, presence_penalty 1.5\n",
        ] {
            assert!(thinking.contains(part), "{thinking}");
        }
        let speech = show(&repository_s(), "kokoro-v1").unwrap();
        assert!(
            speech.ends_with("  On a GPU host, it runs on the CPU, so it adds to Lemonade's memory request as above, and takes none of the GPU's memory\n"),
            "{speech}"
        );
        assert!(
            !speech.contains("of the GPU's memory, as the chart counts it"),
            "{speech}"
        );
        assert!(
            show(&repository_s(), "gpt-oss-20b-mxfp4-GGUF")
                .unwrap()
                .contains("  Its engines think before answering, which max_tokens counts: its card says it always does, or gives no reliable way off\n")
        );
        assert!(!text.contains("Thinks"), "{text}");
        assert!(text.contains("from its card, which a request's own fields override: temperature 0.7, top_p 0.8, top_k 20, min_p 0\n"), "{text}");
        assert_eq!(
            show(&repository_s(), "Qwen3-5B").unwrap_err(),
            "Qwen3-5B isn't in the chart's catalog; l8s models catalog lists its models"
        );
    }

    #[test]
    fn the_catalog_filters_by_recipe_and_labels() {
        let catalog = repository_s();
        let text = catalog_table(&catalog, Some("whispercpp"), &["hot".to_owned()]);
        let rows: Vec<Vec<&str>> = text
            .lines()
            .take_while(|l| !l.is_empty())
            .map(|l| {
                l.split("  ")
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .collect()
            })
            .collect();
        assert_eq!(
            rows[1..],
            [[
                "Whisper-Large-v3-Turbo",
                "whispercpp",
                "1.6 GiB",
                "3.5 GiB",
                "3.1 GiB",
                "transcription, realtime-transcription, hot"
            ]],
            "{text}"
        );
        // A GPU engine at the model's own ctxSize, 65,536 for Qwen3.6, as engine_fit_test.yaml counts it: 29,095 MiB.
        let chat = catalog_table(&catalog, Some("llamacpp"), &[]);
        let qwen = chat
            .lines()
            .find(|l| l.starts_with("Qwen3.6-35B-A3B-GGUF "))
            .unwrap();
        assert!(qwen.contains("  28.5 GiB  "), "{qwen}");
        let all = catalog_table(&catalog, None, &[]);
        assert_eq!(
            all.lines().take_while(|l| !l.is_empty()).count(),
            catalog.models.len() + 1
        );
        // Kokoro runs on the CPU beside a GPU, so it takes none of the GPU's memory.
        let speech = all.lines().find(|l| l.starts_with("kokoro-v1 ")).unwrap();
        assert!(speech.contains("  on the CPU  "), "{speech}");
    }

    #[cfg(unix)]
    #[test]
    fn the_catalog_s_cpu_column_is_what_lemonade_asks_for_on_an_l8s_install_on_the_cpu() {
        let catalog = repository_s();
        let output = {
            let _fork = crate::test_support::FORK.lock().unwrap();
            Command::new("helm")
                .args([
                    "template",
                    "lemonade",
                    "../../deploy/chart/lemonnetes",
                    "--kube-version",
                    "1.36.0",
                ])
                .args([
                    "--set",
                    "gateway.apiServer.cidrs={192.0.2.1/32}",
                    "--set",
                    "gateway.apiServer.ports={6443}",
                ])
                .args([
                    "--set",
                    "gateway.image=l8s-gateway:test",
                    "--set",
                    "slimImage=l8s-lemonade:test",
                    "--set",
                    "node=host-1",
                    "--set",
                    "backend=cpu",
                ])
                .args([
                    "--set-json",
                    r#"devices={"amd.com/gpu":0}"#,
                    "--set-json",
                    r#"models=["Qwen3-4B-Instruct-2507-GGUF"]"#,
                ])
                .arg("--set")
                .arg(format!("engineParallel={CPU_ENGINE_PARALLEL}"))
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .output()
                .unwrap()
        };
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rendered = String::from_utf8(output.stdout).unwrap();
        let (_, memory) = rendered.split_once("memory-mib: \"").unwrap();
        let (memory, _) = memory.split_once('"').unwrap();
        // Lemonade's own 512 MiB, which the column leaves out.
        let engine = memory.parse::<u64>().unwrap() - 512;
        let table = catalog_table(&catalog, Some("llamacpp"), &[]);
        let row = table
            .lines()
            .find(|l| l.starts_with("Qwen3-4B-Instruct-2507-GGUF "))
            .unwrap();
        assert!(
            row.contains(&format!("  {}  ", gib(engine))),
            "{row}, {engine} MiB"
        );
        let shown = show(&catalog, "Qwen3-4B-Instruct-2507-GGUF").unwrap();
        assert!(
            shown.contains(&format!(
                "adds {} MiB to Lemonade's memory request",
                thousands(engine)
            )),
            "{shown}"
        );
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
    fn a_replica_model_is_never_loaded_through_lemonade_and_says_how_it_loads() {
        let model = |object: &str, served: &str, engine: &str| -> Model {
            serde_json::from_value(json!({
                "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
                "kind": "Model",
                "metadata": {"name": object},
                "spec": {"name": served, "recipe": "plasm", "engine": engine,
                         "checkpoints": {"main": {"checkpoint": "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M"}},
                         "approvedFor": []}
            }))
            .unwrap()
        };
        let deployment: ModelDeployment = serde_json::from_value(json!({
            "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
            "kind": "ModelDeployment",
            "metadata": {"name": "lemonade-plasm-0f20ec7b", "labels": {"l8s.lemonade-server.ai/engine": "plasm"}},
            "spec": {"node": "host-1", "model": "lemonade-qwen4-plasm-f75d0497", "trustedFor": []}
        }))
        .unwrap();
        let settings = released();
        let replica = model("lemonade-qwen4-plasm-f75d0497", "Qwen4-Plasm", "replica");
        assert_eq!(
            replica_refusal(
                &settings,
                "Qwen4-Plasm",
                std::slice::from_ref(&replica),
                &[deployment]
            )
            .unwrap(),
            "Qwen4-Plasm is a replica model, loaded while its engines' pods run, so Lemonade neither loads nor unloads it; to load it again, restart its engines: kubectl -n lemonade rollout restart deployment -l app.kubernetes.io/name=l8s,app.kubernetes.io/instance=lemonade,app.kubernetes.io/component=replica,l8s.lemonade-server.ai/engine=plasm"
        );
        assert_eq!(
            replica_refusal(&settings, "Qwen3-0.6B-GGUF", &[replica], &[]).unwrap(),
            "release lemonade runs no Lemonade: its models are replicas, each loaded while its engines' pods run"
        );
        let lemonade = model("lemonade-qwen3", "Qwen3-0.6B-GGUF", "lemonade");
        assert_eq!(
            replica_refusal(&settings, "user.Qwen3-0.6B-GGUF", &[lemonade], &[]),
            None
        );
    }

    #[test]
    fn add_refuses_lemonade_s_models_in_a_release_of_replicas() {
        let values = json!({"models": [{"name": "Qwen4-Plasm", "recipe": "plasm", "replica": {}}]});
        let names = ["Qwen3-0.6B-GGUF".to_owned()];
        let refused = add(&released(), None, &values, &repository_s(), &names, &[]).unwrap_err();
        assert!(refused.contains("serves replica models"), "{refused}");
        assert!(refused.contains("docs/playbooks/plasm.md"), "{refused}");
    }

    #[test]
    fn a_load_can_t_set_what_the_chart_refuses_in_llama_server_s_args() {
        let check = |options: &[&str]| {
            let options: Vec<String> = options.iter().map(|o| (*o).to_owned()).collect();
            check_load("Qwen3-0.6B-GGUF", &options)
        };
        let slots =
            "l8s models load Qwen3-0.6B-GGUF sets llama-server's slots; set engineParallel instead";
        let cache = "l8s models load Qwen3-0.6B-GGUF sets llama-server's host-memory prompt cache, which the chart turns off (llama.cpp issue 27148)";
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
        for (args, flag) in [
            ("--kv-unified", "--kv-unified"),
            ("'-kvu'", "-kvu"),
            ("--kv-unified-per-slot 8192", "--kv-unified-per-slot"),
            ("\"--slot-save-path=/tmp\"", "--slot-save-path"),
        ] {
            assert_eq!(
                check(&["--llamacpp-args", args]),
                Err(format!(
                    "l8s models load Qwen3-0.6B-GGUF sets llama-server's {flag}, which shares one KV cache across its slots or saves them to disk, against the chart's cache rules"
                )),
                "{args}"
            );
        }
        assert_eq!(check(&["--llamacpp-args", "--no-kv-unified"]), Ok(()));
        assert_eq!(
            check(&["--ctx-size", "8192", "--llamacpp-args=--cache-idle-slots"]),
            Err(cache.into())
        );
        assert_eq!(
            check(&["--rocmfpx-args", "--cache-ram 2048"]),
            Err(cache.into())
        );
        assert_eq!(
            check(&["--llamacpp-args", "-fa  on  \"-np\"  2"]),
            Err(slots.into())
        );
        assert_eq!(
            check(&["--llamacpp-args", "--override-kv 'x=str:--parallel 2'"]),
            Ok(())
        );
        assert_eq!(
            check(&["--llamacpp-args", "--cache_ram 1024"]),
            Err(cache.into())
        );
    }

    #[test]
    fn llama_server_s_args_split_as_lemonade_splits_them() {
        let flags = |text: &str| -> Vec<(String, Vec<String>)> {
            llama_server_flags(text).into_iter().collect()
        };
        let pair = |flag: &str, values: &[&str]| {
            (
                flag.to_owned(),
                values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>(),
            )
        };
        assert_eq!(flags("\"-ub\" 2048"), [pair("-ub", &["2048"])]);
        assert_eq!(flags("-fa  off"), [pair("-fa", &["off"])]);
        assert_eq!(flags("-fa \"off\""), [pair("-fa", &["off"])]);
        assert_eq!(
            flags("--ubatch-size=1024 -b  4096 -ub 512"),
            [
                pair("--ubatch-size", &["1024"]),
                pair("-b", &["4096"]),
                pair("-ub", &["512"])
            ]
        );
        assert_eq!(
            flags("--temp -0.5 --override-kv 'a=str:b c' -n -1e3"),
            [
                pair("--override-kv", &["a=str:b c"]),
                pair("--temp", &["-0.5"]),
                pair("-n", &["-1e3"])
            ]
        );
        assert_eq!(flags("-ub 256 -ub 1024"), [pair("-ub", &["1024"])]);
        assert_eq!(
            flags("--ubatch_size 1024 -cram 0"),
            [pair("--ubatch-size", &["1024"]), pair("-cram", &["0"])]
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
        assert_eq!(
            check("Qwen3-0.6B-GGUF", &["--llamacpp-args", "-fa on"]),
            Ok(())
        );
        assert_eq!(check("Qwen3-0.6B-GGUF", &["--save-options"]), Ok(()));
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
    fn a_packaged_chart_s_catalog_comes_out_of_its_archive() {
        let dir = std::env::temp_dir().join(format!("l8s-models-archive-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("lemonnetes-0.1.0-alpha.tgz");
        let packaged = {
            // ETXTBSY: see `test_support`. tar's own fork must not land while another test's
            // script is mid-write.
            let _fork = FORK.lock().unwrap();
            Command::new("tar")
                .args(["-czf", "-", "-C"])
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart"))
                .arg("lemonnetes")
                .stdout(fs::File::create(&archive).unwrap())
                .status()
                .unwrap()
        };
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
        let catalog = catalog(&settings).unwrap();
        assert!(
            catalog
                .models
                .iter()
                .any(|m| m.name == "Qwen3-4B-Instruct-2507-GGUF"),
            "{}",
            catalog.models.len()
        );
        assert_eq!(catalog.parallel, 4);
        fs::remove_dir_all(&dir).unwrap();
    }
}
