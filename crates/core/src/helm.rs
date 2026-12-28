//! Helm. Releases come from the cluster and charts from the index files of the repositories. The `helm` program does the changes.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;

use futures::StreamExt as _;
use serde::de::{DeserializeOwned, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::actions::Target;
use crate::cli::Cli;
use crate::json::{Json, seconds};
use crate::model::{ObjectRef, natural};
use crate::shell_env::Env;
use crate::watch::Item;
use crate::{Error, Result, details, files, http};

/// Finds the objects where Helm keeps its releases. Each revision has one, and an upgrade marks the old ones.
pub const RELEASES: &str = "owner=helm,status!=superseded";

/// A release as the list shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Release {
    /// Of the object that has it.
    pub uid: Arc<str>,
    /// `Secret` or `ConfigMap`.
    pub kind: Arc<str>,
    /// The name of that object.
    pub object: Arc<str>,
    pub namespace: Option<Arc<str>>,
    pub name: Arc<str>,
    pub revision: i64,
    pub chart: Arc<str>,
    pub version: Arc<str>,
    pub app_version: Arc<str>,
    pub status: Arc<str>,
    /// Seconds since the epoch.
    pub updated: i64,
}

impl Item for Release {
    fn uid(&self) -> &Arc<str> {
        &self.uid
    }

    fn namespace(&self) -> Option<&Arc<str>> {
        self.namespace.as_ref()
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Stored {
    name: String,
    version: i64,
    info: Info,
    chart: StoredChart,
    config: Value,
    manifest: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Info {
    last_deployed: String,
    status: String,
    description: String,
    notes: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StoredChart {
    metadata: Version,
    values: Value,
}

/// What only an open release needs.
pub struct Details {
    pub chart: Version,
    /// The values that the user gave.
    pub own: Value,
    /// The ones of the chart.
    pub defaults: Value,
    /// Both together.
    pub all: Value,
    pub notes: String,
    pub description: String,
    /// The objects of the release, or why they cannot be read. One without a namespace has `None`.
    pub resources: Result<Vec<ObjectRef>>,
}

/// More than this is not a release that Helm could have stored.
const UNPACKED: u64 = 64 << 20;

/// `kind` is separate, because objects of a list come without it.
fn stored(kind: &str, object: &Value) -> Option<Stored> {
    let data = object.at("/data/release").as_str()?;
    // A secret has one more base64 around it.
    let text = if kind == "ConfigMap" { data.to_owned() } else { details::decode(data)? };
    let bytes = details::decode_bytes(&text)?;
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return serde_json::from_slice(&bytes).ok();
    }
    let mut json = Vec::new();
    flate2::read::GzDecoder::new(&bytes[..]).take(UNPACKED).read_to_end(&mut json).ok()?;
    serde_json::from_slice(&json).ok()
}

impl Release {
    /// An object that is not a release gives one without a name.
    pub fn read(kind: &str, object: &Value) -> Self {
        let Some(stored) = stored(kind, object) else { return Self { uid: object.str("/metadata/uid").into(), ..Self::default() } };
        let meta = stored.chart.metadata;
        Self {
            uid: object.str("/metadata/uid").into(),
            kind: kind.into(),
            object: object.str("/metadata/name").into(),
            namespace: Some(object.str("/metadata/namespace").into()),
            name: stored.name.into(),
            revision: stored.version,
            chart: meta.name.into(),
            version: meta.version.into(),
            app_version: meta.app_version.unwrap_or_default().into(),
            status: stored.info.status.into(),
            updated: seconds(&stored.info.last_deployed).unwrap_or_default(),
        }
    }
}

/// The last revision of each release.
pub fn latest<'a>(all: impl Iterator<Item = &'a Arc<Release>>) -> Vec<Arc<Release>> {
    let mut last = BTreeMap::<_, &Arc<Release>>::new();
    for release in all.filter(|r| !r.name.is_empty()) {
        let known = last.entry((release.name.clone(), release.namespace.clone())).or_insert(release);
        if release.revision > known.revision {
            *known = release;
        }
    }
    last.into_values().cloned().collect()
}

/// `target` is the object that has the release.
pub async fn details(target: Target) -> Result<Details> {
    let object = target.get().await?;
    let stored = stored(&target.api.kind, &object).ok_or_else(|| Error::Invalid(format!("{} {} has no release that can be read", target.api.kind, target.name)))?;
    let defaults = stored.chart.values;
    let mut all = defaults.clone();
    merge(&mut all, &stored.config);
    Ok(Details { chart: stored.chart.metadata, own: stored.config, defaults, all, notes: stored.info.notes, description: stored.info.description, resources: resources(&stored.manifest) })
}

/// Puts the values of the user over the ones of the chart. A `null` removes a value, as in Helm.
fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (_, Value::Null) => {}
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                match base.get_mut(key) {
                    _ if value.is_null() => _ = base.shift_remove(key),
                    Some(old) if old.is_object() && value.is_object() => merge(old, value),
                    _ => _ = base.insert(key.clone(), value.clone()),
                }
            }
        }
        (base, over) => *base = over.clone(),
    }
}

/// Reads a text of values as Helm does: `yes` is a boolean, and the last one of equal keys counts.
pub fn read_values(text: &str) -> Result<Value> {
    let options = serde_saphyr::options! {
        legacy_octal_numbers: true,
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::LastWins,
        budget: serde_saphyr::budget! { max_nodes: MAX_NODES, max_events: 2 * MAX_NODES }
    };
    let documents: Vec<Value> = serde_saphyr::from_multiple_with_options(text, options).map_err(|e| Error::Invalid(format!("The values are not correct YAML: {}", first_line(&e.to_string()))))?;
    let mut documents: Vec<_> = documents.into_iter().filter(|d| !d.is_null()).collect();
    match (documents.pop(), documents.is_empty()) {
        (None, _) => Ok(Value::Null),
        (Some(values), true) if values.is_object() => Ok(values),
        _ => Err(Error::Invalid("The values must be one YAML document with a map.".into())),
    }
}

/// The values that Helm must get for the edited `text`. Before the changes of the user it had the `defaults` of the chart with `own` over them.
///
/// Helm keeps all that it gets as values of the user, and they win over the defaults of each later version of the chart.
/// So this is only what differs from the defaults, and what the user set before. A default that is not in the text becomes `null`,
/// which removes it. An empty text means the defaults.
pub fn overrides(defaults: &Value, own: &Value, text: &str) -> Result<String> {
    let new = read_values(text)?;
    match difference(defaults, own, &new).filter(|_| new.as_object().is_some_and(|n| !n.is_empty())) {
        Some(values) => crate::edit::text(&values, true),
        None => Ok(String::new()),
    }
}

fn difference(defaults: &Value, own: &Value, new: &Value) -> Option<Value> {
    let (Value::Object(old), Value::Object(all)) = (defaults, new) else {
        return (defaults != new || !own.is_null()).then(|| new.clone());
    };
    let changed = all.iter().filter_map(|(key, value)| match old.get(key) {
        Some(default) => Some((key.clone(), difference(default, own.get(key).unwrap_or(&Value::Null), value)?)),
        None => Some((key.clone(), value.clone())),
    });
    let removed = old.iter().filter(|(key, default)| !default.is_null() && !all.contains_key(*key)).map(|(key, _)| (key.clone(), Value::Null));
    let out: serde_json::Map<_, _> = changed.chain(removed).collect();
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Only what names an object. The rest of a manifest can be large.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Named {
    api_version: String,
    kind: String,
    metadata: Meta,
    items: Option<Vec<Named>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Meta {
    name: String,
    namespace: Option<String>,
}

fn resources(manifest: &str) -> Result<Vec<ObjectRef>> {
    // A chart can have a CRD with many thousands of lines.
    let options = serde_saphyr::options! { budget: serde_saphyr::budget! { max_nodes: MAX_NODES, max_events: 2 * MAX_NODES } };
    let documents: Vec<Option<Named>> = serde_saphyr::from_multiple_with_options(manifest, options).map_err(|e| Error::Invalid(first_line(&e.to_string())))?;
    let mut out = Vec::new();
    for object in documents.into_iter().flatten().flat_map(|mut o| o.items.take().unwrap_or_else(|| vec![o])).filter(|o| !o.kind.is_empty()) {
        out.push(ObjectRef { api_version: object.api_version.into(), kind: object.kind.into(), namespace: object.metadata.namespace.map(Into::into), name: object.metadata.name.into() });
    }
    out.sort_by(|a, b| (&a.kind, &a.name).cmp(&(&b.kind, &b.name)));
    Ok(out)
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().to_owned()
}

/// The limit of the YAML reader for a normal file is too low for the index of a large repository.
const MAX_NODES: usize = 20_000_000;

/// One version of a chart. The index has the newest first in most repositories, but that is not certain.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Version {
    pub name: String,
    pub version: String,
    pub app_version: Option<String>,
    pub description: Option<String>,
    pub deprecated: Option<bool>,
    pub keywords: Option<Vec<Option<String>>>,
    pub home: Option<String>,
    pub icon: Option<String>,
    pub maintainers: Option<Vec<Maintainer>>,
}

impl Version {
    pub fn is_deprecated(&self) -> bool {
        self.deprecated == Some(true)
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Maintainer {
    pub name: Option<String>,
    pub email: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Index<T> {
    entries: Entries<T>,
}

/// What is kept of the versions of each chart.
type Entries<T> = BTreeMap<String, Option<T>>;

/// The newest version of a chart. The others go away while the index is read, because a large one has thousands of them.
/// `None` when all versions are deprecated.
#[derive(Default)]
struct Newest(Option<Version>);

impl<'de> Deserialize<'de> for Newest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_seq(Self::default())
    }
}

impl<'de> Visitor<'de> for Newest {
    type Value = Self;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a list of versions")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut versions: A) -> std::result::Result<Self, A::Error> {
        let (mut newest, mut is_alive) = (None::<Version>, false);
        while let Some(version) = versions.next_element::<Version>()? {
            is_alive |= !version.is_deprecated();
            if newest.as_ref().is_none_or(|n| order(&version.version, &n.version).is_ge()) {
                newest = Some(version);
            }
        }
        Ok(Self(newest.filter(|_| is_alive)))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub repository: Arc<str>,
    /// The newest version.
    pub newest: Version,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Repository {
    pub name: String,
    pub url: String,
}

/// What a new repository needs besides its name and address. Empty texts are not used.
#[derive(Clone, Default)]
pub struct NewRepository {
    pub name: String,
    pub url: String,
    pub username: String,
    pub password: String,
    pub skip_tls: bool,
    pub ca_file: String,
    pub cert_file: String,
    pub key_file: String,
}

/// One line of the history of a release.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Revision {
    pub revision: i64,
    pub updated: String,
    pub status: String,
    pub chart: String,
    pub app_version: String,
    pub description: String,
}

fn entries<T: DeserializeOwned + Default>(yaml: &str) -> Result<Entries<T>> {
    let options = serde_saphyr::options! { budget: serde_saphyr::budget! { max_nodes: MAX_NODES, max_events: 2 * MAX_NODES } };
    let index: Index<T> = serde_saphyr::from_str_with_options(yaml, options).map_err(|e| Error::Invalid(first_line(&e.to_string())))?;
    Ok(index.entries)
}

/// Semantic versions, also with a `v` in front. The newest is the greatest.
pub fn order(a: &str, b: &str) -> Ordering {
    let parts = |text: &str| {
        let text = text.trim_start_matches('v').split('+').next().unwrap_or_default().to_owned();
        match text.split_once('-') {
            Some((core, pre)) => (core.to_owned(), Some(pre.to_owned())),
            None => (text, None),
        }
    };
    let ((core_a, pre_a), (core_b, pre_b)) = (parts(a), parts(b));
    let number = |text: &str| text.starts_with(|c: char| c.is_ascii_digit());
    // A text that is not a version is the oldest.
    number(&core_a).cmp(&number(&core_b)).then_with(|| natural(&core_a, &core_b)).then_with(|| match (&pre_a, &pre_b) {
        (Some(a), Some(b)) => natural(a, b),
        // A version without a suffix comes after its candidates.
        (a, b) => a.is_none().cmp(&b.is_none()),
    })
}

/// The entry of `versions` that a release was made from. Another repository can have a different chart with the same name.
pub fn source<'a>(versions: &'a [(Arc<str>, Version)], chart: &Version) -> Option<&'a (Arc<str>, Version)> {
    let same = versions.iter().filter(|(_, v)| v.version == chart.version && v.app_version == chart.app_version);
    same.max_by_key(|(_, v)| (v.home == chart.home, v.description == chart.description))
}

/// The arguments that change a release.
#[derive(Clone, Debug, Default)]
pub struct Change {
    /// Empty for an installation whose name Helm chooses.
    pub name: String,
    pub namespace: String,
    /// `repository/chart`.
    pub chart: String,
    pub version: String,
    /// The text of the editor.
    pub values: String,
    pub force: bool,
}

/// The notes of a chart are short. This only stops a program that prints without an end.
const OUTPUT: u64 = 16 << 20;

/// How long a change may take before Rens stops to wait. Helm itself waits five minutes for each step.
const CHANGE_TIME: Duration = Duration::from_secs(30 * 60);

/// The `helm` program with the kubeconfig of one cluster.
#[derive(Clone)]
pub struct Helm {
    program: PathBuf,
    /// Also keeps the kubeconfig until the last call has ended.
    cli: Arc<Cli>,
    server_side: bool,
}

impl Helm {
    pub fn new(cli: Arc<Cli>, server_side: bool) -> Result<Self> {
        let program = cli.helm.clone().ok_or_else(|| Error::Command("Rens has no helm. It is not in the PATH of the login shell, and it could not be downloaded. Set its path in the settings.".into()))?;
        Ok(Self { program, cli, server_side })
    }

    /// `driver` is where the release is. A variable of the user could name another place.
    fn env(&self, driver: Option<&str>) -> Env {
        let mut env = self.cli.helm_env.clone();
        // These would send a command to another cluster or namespace.
        env.retain(|key, _| !key.starts_with("HELM_KUBE") && key != "HELM_NAMESPACE" && key != "HELM_DEBUG");
        if let Some(driver) = driver {
            env.insert("HELM_DRIVER".into(), driver.to_lowercase());
        }
        env
    }

    fn command(&self, args: &[&str], driver: Option<&str>) -> Command {
        let mut command = Command::new(&self.program);
        command.args(args).arg("--kubeconfig").arg(&self.cli.kubeconfig).env_clear().envs(self.env(driver));
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    /// Runs a command that only reads, or that changes files of this computer.
    async fn call(&self, args: &[&str], input: Option<String>, driver: Option<&str>, seconds: u64) -> Result<String> {
        let mut command = self.command(args, driver);
        command.kill_on_drop(true);
        let work = finish(command, input);
        let what = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        tokio::time::timeout(Duration::from_secs(seconds), work).await.map_err(|_| Error::Command(format!("helm {what} did not finish in {seconds} s")))?.map_err(|e| self.failed(e))
    }

    /// Runs a command that changes a release.
    ///
    /// A killed Helm leaves the release in a state that refuses the next change. So nothing here ends the program:
    /// not a closed tab, not the end of the waiting time. Its output goes to files, because a closed pipe would end it too.
    async fn change(&self, args: &[&str], input: Option<String>, driver: Option<&str>) -> Result<String> {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let number = NUMBER.fetch_add(1, Relaxed);
        // The folder goes away with the kubeconfig.
        let (out, err) = (self.cli.kubeconfig.with_file_name(format!("helm-{number}.out")), self.cli.kubeconfig.with_file_name(format!("helm-{number}.err")));
        let mut command = self.command(args, driver);
        command.stdout(std::fs::File::create(&out)?).stderr(std::fs::File::create(&err)?);
        // The interrupt of a terminal that runs Rens must not reach Helm.
        #[cfg(unix)]
        command.process_group(0);
        let status = match tokio::time::timeout(CHANGE_TIME, finish(command, input)).await {
            Ok(result) => result.map(drop),
            Err(_) => return Err(Error::Command("helm still runs after 30 minutes. Look at the status of the release.".into())),
        };
        match status {
            Ok(()) => files::read_text(&out, OUTPUT),
            Err(Failure::Output(_)) => Err(Error::Command(message(&files::read_text(&err, OUTPUT)?))),
            Err(failure) => Err(self.failed(failure)),
        }
    }

    fn failed(&self, failure: Failure) -> Error {
        match failure {
            Failure::Start(e) => Error::Command(format!("cannot run {}: {e}", self.program.display())),
            Failure::Output(text) => Error::Command(message(&text)),
        }
    }

    /// Helm 3 does not know the arguments of the apply on the server.
    async fn is_new(&self) -> Result<bool> {
        let text = self.call(&["version", "--short"], None, None, 30).await?;
        let major = text.trim().trim_start_matches('v').split('.').next().and_then(|n| n.parse::<u32>().ok());
        Ok(major.is_some_and(|m| m >= 4))
    }

    async fn apply_args(&self, force: bool) -> Result<Vec<&'static str>> {
        Ok(match (self.is_new().await?, force) {
            (true, true) => vec!["--force-conflicts", "--server-side=true"],
            (true, false) if self.server_side => vec!["--server-side=true"],
            (true, false) => vec!["--server-side=false"],
            (false, false) => Vec::new(),
            (false, true) => return Err(Error::Command("Force conflicts needs Helm 4.".into())),
        })
    }

    /// Returns the name of the release and what Helm printed.
    pub async fn install(&self, change: Change) -> Result<(String, String)> {
        let mut args = vec!["install"];
        args.push(if change.name.is_empty() { "--generate-name" } else { &change.name });
        args.extend([change.chart.as_str(), "--version", &change.version, "--namespace", &change.namespace, "--values", "-"]);
        args.extend(self.apply_args(change.force).await?);
        let log = self.change(&args, Some(change.values.clone()), None).await?;
        let name = log.lines().find_map(|l| l.strip_prefix("NAME: ")).unwrap_or(&change.name).trim().to_owned();
        Ok((name, log))
    }

    /// `kind` is where the release is, see `Release`.
    pub async fn upgrade(&self, change: Change, kind: &str) -> Result<()> {
        // Without `--reset-values` an empty editor would keep the values of the last revision.
        let mut args = vec!["upgrade", &change.name, &change.chart, "--version", &change.version, "--namespace", &change.namespace, "--reset-values", "--values", "-"];
        args.extend(self.apply_args(change.force).await?);
        self.change(&args, Some(change.values.clone()), Some(kind)).await.map(drop)
    }

    pub async fn rollback(&self, name: &str, namespace: &str, revision: i64, kind: &str) -> Result<()> {
        self.change(&["rollback", name, &revision.to_string(), "--namespace", namespace], None, Some(kind)).await.map(drop)
    }

    pub async fn uninstall(&self, name: &str, namespace: &str, kind: &str) -> Result<()> {
        self.change(&["uninstall", name, "--namespace", namespace], None, Some(kind)).await.map(drop)
    }

    /// The newest first.
    pub async fn history(&self, name: &str, namespace: &str, kind: &str) -> Result<Vec<Revision>> {
        let text = self.call(&["history", name, "--output", "json", "--namespace", namespace], None, Some(kind), 60).await?;
        let mut all: Vec<Revision> = json(&text)?;
        all.sort_by_key(|r| std::cmp::Reverse(r.revision));
        Ok(all)
    }

    pub async fn repositories(&self) -> Result<Vec<Repository>> {
        match self.call(&["repo", "list", "--output", "json"], None, None, 30).await {
            Ok(text) => json(&text),
            // Helm 3 has an error for an empty list.
            Err(Error::Command(text)) if text.contains("no repositories") => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    pub async fn add_repository(&self, new: NewRepository) -> Result<()> {
        let mut args = vec!["repo", "add", new.name.trim(), new.url.trim()];
        let options = [("--username", &new.username), ("--ca-file", &new.ca_file), ("--cert-file", &new.cert_file), ("--key-file", &new.key_file)];
        for (option, value) in options {
            if !value.trim().is_empty() {
                args.extend([option, value.trim()]);
            }
        }
        if new.skip_tls {
            args.push("--insecure-skip-tls-verify");
        }
        let password = (!new.password.is_empty()).then(|| new.password.clone());
        if password.is_some() {
            args.push("--password-stdin");
        }
        self.call(&args, password, None, 180).await.map(drop)
    }

    pub async fn remove_repository(&self, name: &str) -> Result<()> {
        self.call(&["repo", "remove", name], None, None, 30).await.map(drop)
    }

    /// Loads the index files again.
    pub async fn update(&self) -> Result<()> {
        match self.call(&["repo", "update"], None, None, 300).await {
            Err(Error::Command(text)) if text.contains("no repositories") => Ok(()),
            other => other.map(drop),
        }
    }

    /// `readme` or `values` of a chart, as it wrote them.
    pub async fn show(&self, what: &str, chart: &str, version: &str) -> Result<String> {
        self.call(&["show", what, chart, "--version", version], None, None, 120).await
    }

    async fn cache(&self) -> Result<PathBuf> {
        let text = self.call(&["env"], None, None, 30).await?;
        let value = text.lines().find_map(|l| l.strip_prefix("HELM_REPOSITORY_CACHE="));
        value.map(|v| PathBuf::from(v.trim_matches('"'))).ok_or_else(|| Error::Command("helm env does not name the folder of the repositories".into()))
    }

    /// Runs `read` on the index of each repository. A bad one gives a problem and does not hide the others.
    async fn indexes<E: DeserializeOwned + Default, T: Send + 'static>(&self, only: Option<&str>, read: impl Fn(&Arc<str>, Entries<E>) -> T + Clone + Send + 'static) -> Result<(Vec<T>, Vec<String>)> {
        let (repositories, cache) = tokio::try_join!(self.repositories(), self.cache())?;
        let work = repositories.into_iter().filter(|r| only.is_none_or(|o| o == r.name)).map(|repository| {
            let (path, read) = (cache.join(format!("{}-index.yaml", repository.name)), read.clone());
            let name: Arc<str> = repository.name.into();
            tokio::task::spawn_blocking(move || {
                let index = files::read_text(&path, 256 << 20).and_then(|text| entries(&text));
                index.map(|index| read(&name, index)).map_err(|e| format!("{name}: {e}"))
            })
        });
        let (mut good, mut bad) = (Vec::new(), Vec::new());
        // One large index takes 30 to 50 MB while it is read, so only a few are read at the same time.
        let mut work = futures::stream::iter(work).buffered(3);
        while let Some(result) = work.next().await {
            match result.unwrap_or_else(|e| Err(e.to_string())) {
                Ok(value) => good.push(value),
                Err(text) => bad.push(text),
            }
        }
        Ok((good, bad))
    }

    /// All charts, and the problems with their repositories. A chart that is deprecated in all its versions is left out.
    pub async fn charts(&self) -> Result<(Vec<Chart>, Vec<String>)> {
        let (lists, problems) = self
            .indexes(None, |repository, index| {
                index.into_values().flatten().filter_map(|Newest(version)| version).map(|newest| Chart { repository: repository.clone(), newest }).collect::<Vec<_>>()
            })
            .await?;
        Ok((lists.into_iter().flatten().collect(), problems))
    }

    /// The versions of a chart in one repository or in all, the newest first.
    pub async fn versions(&self, repository: Option<&str>, chart: &str) -> Result<Vec<(Arc<str>, Version)>> {
        let chart = chart.to_owned();
        let read = move |repository: &Arc<str>, mut index: Entries<Vec<Version>>| {
            let versions = index.remove(&chart).flatten().unwrap_or_default();
            versions.into_iter().map(|v| (repository.clone(), v)).collect::<Vec<_>>()
        };
        let (lists, problems) = self.indexes(repository, read).await?;
        let mut all: Vec<_> = lists.into_iter().flatten().collect();
        if let (true, Some(problem)) = (all.is_empty(), problems.into_iter().next()) {
            return Err(Error::Invalid(problem));
        }
        all.sort_by(|(_, a), (_, b)| order(&b.version, &a.version));
        Ok(all)
    }
}

/// A name that Helm accepts, that cannot be an option and that names one file.
pub fn is_repository_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// The repositories that Artifact Hub knows, by name.
pub async fn public_repositories(net: &http::Net) -> Result<Vec<Repository>> {
    #[derive(Deserialize)]
    struct Answer {
        data: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        attributes: Attributes,
    }
    #[derive(Deserialize)]
    struct Attributes {
        repo: Repository,
    }
    // The answer has all charts and no way to ask for less. It has 8 MB now.
    let bytes = http::get("https://hub.helm.sh/api/chartsvc/v1/charts/search?q=", net, 64 << 20, Duration::from_secs(30)).await?;
    let answer: Answer = serde_json::from_slice(&bytes).map_err(|e| Error::Invalid(format!("the list of public repositories cannot be read: {e}")))?;
    let all: BTreeMap<_, _> = answer.data.into_iter().map(|i| i.attributes.repo).filter(|r| !r.name.is_empty()).map(|r| (r.name.clone(), r)).collect();
    Ok(all.into_values().collect())
}

enum Failure {
    Start(std::io::Error),
    /// The program ended with an error and printed this.
    Output(String),
}

async fn finish(mut command: Command, input: Option<String>) -> std::result::Result<String, Failure> {
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().map_err(Failure::Start)?;
    let stdin = child.stdin.take();
    let write = async move {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            // When Helm stops early this fails, and its own message says why.
            let _ = stdin.write_all(input.as_bytes()).await;
        }
    };
    let output = tokio::join!(write, child.wait_with_output()).1.map_err(Failure::Start)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(Failure::Output(String::from_utf8_lossy(&output.stderr).into_owned()))
    }
}

/// The error without the warnings about plugins, which Helm prints before it.
fn message(stderr: &str) -> String {
    let lines = stderr.lines().filter(|l| !l.starts_with("level=") && !l.starts_with("WARNING: Kubernetes configuration file"));
    let text = lines.collect::<Vec<_>>().join("\n");
    let text = text.trim().trim_start_matches("Error: ");
    if text.is_empty() { "helm ended with an error and gave no reason".into() } else { text.to_owned() }
}

fn json<T: DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_str(text).map_err(|e| Error::Command(format!("helm printed JSON that cannot be read: {e}")))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;

    fn encode(bytes: &[u8]) -> String {
        serde_json::to_value(k8s_openapi::ByteString(bytes.to_vec())).unwrap().as_str().unwrap().to_owned()
    }

    fn object(kind: &str, release: &Value) -> Value {
        let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        packed.write_all(release.to_string().as_bytes()).unwrap();
        let text = encode(&packed.finish().unwrap());
        let data = if kind == "Secret" { encode(text.as_bytes()) } else { text };
        json!({"metadata": {"uid": "u", "namespace": "n", "name": "sh.helm.release.v1.a.v2"}, "data": {"release": data}})
    }

    #[test]
    fn a_release_from_its_object() {
        let release = json!({"name": "a", "version": 2, "config": null, "info": {"last_deployed": "2026-12-27T06:00:00.5+01:00", "status": "deployed"},
            "chart": {"metadata": {"name": "web", "version": "1.2.3-rc.1", "appVersion": "7", "maintainers": [{"name": "m", "url": "x"}]}, "values": {"b": 1}}});
        for kind in ["Secret", "ConfigMap"] {
            let read = Release::read(kind, &object(kind, &release));
            assert_eq!((&*read.name, read.revision, &*read.chart, &*read.version, &*read.app_version, &*read.status), ("a", 2, "web", "1.2.3-rc.1", "7", "deployed"));
            assert_eq!(read.updated, 1_798_347_600);
        }
        // Helm also reads a release that is not packed.
        let plain = json!({"data": {"release": encode(encode(release.to_string().as_bytes()).as_bytes())}});
        assert_eq!(&*Release::read("Secret", &plain).name, "a");
        for bad in [json!({}), json!({"data": {"release": 5}}), json!({"data": {"release": "%%"}}), json!({"data": {"release": encode(encode(&[0x1f, 0x8b, 1]).as_bytes())}})] {
            assert_eq!(&*Release::read("Secret", &bad).name, "");
        }
    }

    #[test]
    fn the_last_revision_counts() {
        let release = |uid: &str, name: &str, namespace: &str, revision| Arc::new(Release { uid: uid.into(), name: name.into(), namespace: Some(namespace.into()), revision, ..Release::default() });
        let all = [release("1", "a", "x", 9), release("2", "a", "x", 10), release("3", "a", "y", 1), release("4", "", "x", 3)];
        let last: Vec<_> = latest(all.iter()).iter().map(|r| r.uid.to_string()).collect();
        assert_eq!(last, ["2", "3"]);
    }

    #[test]
    fn values_of_the_user_over_the_chart() {
        let mut all = json!({"a": {"b": 1, "c": 2}, "d": [1, 2], "e": {"f": 1}, "g": 1});
        merge(&mut all, &json!({"a": {"b": 5, "c": null}, "d": [3], "e": "text", "g": {"h": null}, "z": null}));
        assert_eq!(all, json!({"a": {"b": 5}, "d": [3], "e": "text", "g": {"h": null}}));
        merge(&mut all, &Value::Null);
        assert_eq!(all["d"], json!([3]));
    }

    #[test]
    fn only_changed_values_go_to_helm() {
        let defaults = json!({"image": {"repository": "demo", "tag": "1.0"}, "replicas": 1, "on": true, "list": [1, 2], "none": null, "pinned": "x", "gone": 1, "probe": {"path": "/", "port": 80}});
        let own = json!({"replicas": 3, "pinned": "x", "probe": {"port": 80}, "extra": {"a": 1}});
        let given = |edit: &dyn Fn(&mut Value)| {
            let mut all = defaults.clone();
            merge(&mut all, &own);
            edit(&mut all);
            read_values(&overrides(&defaults, &own, &crate::edit::text(&all, true).unwrap()).unwrap()).unwrap()
        };
        // The tag of the chart stays free, and a value that the user set stays also when it is the same as the default.
        assert_eq!(given(&|_| ()), own);
        let changed = given(&|all| {
            all["image"]["tag"] = "2.0".into();
            all["replicas"] = 1.into();
            all.as_object_mut().unwrap().remove("gone");
            all["probe"].as_object_mut().unwrap().remove("path");
            all["list"] = json!([]);
        });
        assert_eq!(changed, json!({"image": {"tag": "2.0"}, "replicas": 1, "pinned": "x", "probe": {"port": 80, "path": null}, "extra": {"a": 1}, "list": [], "gone": null}));
        // What Helm makes of the answer is what the user sees.
        let mut all = defaults.clone();
        merge(&mut all, &changed);
        assert_eq!((&all["image"], all.get("gone"), &all["probe"]), (&json!({"repository": "demo", "tag": "2.0"}), None, &json!({"port": 80})));
        for empty in ["", "# only a comment\n", "{}"] {
            assert_eq!(overrides(&defaults, &own, empty).unwrap(), "", "{empty}");
        }
        // Without known defaults all of the text counts.
        assert_eq!(overrides(&Value::Null, &Value::Null, "a: 1").unwrap(), "a: 1\n");
        for bad in ["a: [", "just text", "- 1", "a: 1\n---\nb: 2"] {
            assert!(overrides(&defaults, &own, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn values_have_the_types_of_helm() {
        // The answer of `helm template` with `{{ .Values | toJson }}` for this text.
        let text = "a: yes\nb: No\nc: on\ne: 0644\nf: 0o14\ng: 1_000\nh: 12:30:45\ni: 2020-01-01\nj: 1e3\nk: ~\nm: .5\no: 0x1F\np: 0b11\nbase: &b {x: 1, z: 2}\nmerged: {<<: *b, z: 3}\n5: num\nd: 1\nd: 2\n";
        let mut read = read_values(text).unwrap();
        assert_eq!(read["j"].as_f64(), Some(1000.));
        read.as_object_mut().unwrap().remove("j");
        assert_eq!(read, json!({"a": true, "b": false, "c": true, "e": 420, "f": 12, "g": 1000, "h": "12:30:45", "i": "2020-01-01", "k": null, "m": 0.5, "o": 31, "p": 3,
            "base": {"x": 1, "z": 2}, "merged": {"x": 1, "z": 3}, "5": "num", "d": 2}));
        // A text that looks like another type stays a text on the way to the editor and back.
        let texts = json!({"a": ["yes", "on", "n", "012", "1e3", "null", "~", "1.10", "0x1F", "0o14", "1_000", "2020-01-01", "=", "<<", ".inf", "true", "", " x ", "a: b", "# c", "+1"]});
        assert_eq!(read_values(&crate::edit::text(&texts, true).unwrap()).unwrap(), texts);
    }

    #[test]
    fn objects_of_a_manifest() {
        let text = "---\n# Source: x\napiVersion: v1\nkind: Service\nmetadata: {name: b, namespace: n}\n---\n---\napiVersion: v1\nkind: List\nitems:\n- {apiVersion: v1, kind: ConfigMap, metadata: {name: 5}}\n---\nx: 1\n";
        let all = resources(text).unwrap();
        assert_eq!(all.iter().map(|o| (&*o.kind, &*o.name, o.namespace.as_deref())).collect::<Vec<_>>(), [("ConfigMap", "5", None), ("Service", "b", Some("n"))]);
        assert!(resources("a: [").is_err());
        assert!(resources("").unwrap().is_empty());
    }

    #[test]
    fn an_index_with_gaps() {
        let text = "apiVersion: v1\nentries:\n  a:\n  - {name: a, version: 1.10, appVersion: 1.10, keywords: null, maintainers: [{name: m}], urls: [x]}\n  - {name: a, version: 1.9.0, deprecated: true, keywords: [k, ~]}\n  b: ~\n";
        let index = entries::<Vec<Version>>(text).unwrap();
        let first = &index["a"].as_ref().unwrap()[0];
        assert_eq!((&*first.version, first.app_version.as_deref()), ("1.10", Some("1.10")));
        assert!(index["b"].is_none());
        assert!(entries::<Newest>("entries: 5").is_err() && entries::<Newest>("- a").is_err() && entries::<Newest>("entries: {a: 5}").is_err());
    }

    #[test]
    fn the_newest_version_of_each_chart() {
        let text = "entries:\n  a: [{version: 1.9.0}, {version: 1.10.0, home: x}, {version: v1.10.0, home: y}, {version: 1.2.0}]\n  \
            b: [{version: 1.0.0}, {version: 2.0.0, deprecated: true}]\n  c: [{version: 1.0.0, deprecated: true}]\n  d: []\n  e: ~\n";
        let index = entries::<Newest>(text).unwrap();
        let newest: Vec<_> = index.iter().map(|(name, n)| (&**name, n.as_ref().and_then(|n| n.0.as_ref()).map(|v| &*v.version))).collect();
        // Of two equal ones the last counts. A deprecated one counts when an older one is not deprecated.
        assert_eq!(newest, [("a", Some("v1.10.0")), ("b", Some("2.0.0")), ("c", None), ("d", None), ("e", None)]);
    }

    #[test]
    fn the_order_of_versions() {
        let mut all = ["1.2.0", "v1.10.0", "1.10.0-rc.2", "1.10.0-rc.10", "1.9.9+build", "text"];
        all.sort_by(|a, b| order(b, a));
        assert_eq!(all, ["v1.10.0", "1.10.0-rc.10", "1.10.0-rc.2", "1.9.9+build", "1.2.0", "text"]);
    }

    #[test]
    fn the_repository_of_a_release() {
        let version = |version: &str, app: &str, home: &str| Version { version: version.into(), app_version: Some(app.into()), home: Some(home.into()), ..Version::default() };
        let all: [(Arc<str>, Version); 4] = [("a".into(), version("2", "1", "x")), ("b".into(), version("1", "1", "y")), ("c".into(), version("1", "1", "x")), ("d".into(), version("1", "2", "x"))];
        let from = |chart| source(&all, &chart).map(|(r, _)| &**r);
        assert_eq!(from(version("1", "1", "x")), Some("c"));
        assert_eq!(from(version("1", "1", "y")), Some("b"));
        assert_eq!(from(version("1", "3", "x")), None);
    }

    #[test]
    fn the_reason_of_an_error() {
        assert_eq!(message("level=WARN msg=\"plugin\"\nError: UPGRADE FAILED: x\nmore\n"), "UPGRADE FAILED: x\nmore");
        assert!(message("level=WARN x").contains("no reason"));
    }
}
