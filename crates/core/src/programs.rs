//! Loads the kubectl that fits a cluster, and helm when the computer has none.
//!
//! The expected checksums are in the app. A checksum from the server of the file would prove nothing.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use futures::channel::mpsc::UnboundedSender;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::cli::find;
use crate::http::{self, Net};
use crate::shell_env::Env;
use crate::state::Preferences;
use crate::{Error, Result, files};

const LIMIT: usize = 256 << 20;
const TIME: Duration = Duration::from_secs(900);

/// The paths of the programs from the internet. An empty one was not needed, or could not be loaded.
#[derive(Clone, Default)]
pub struct Loaded {
    pub kubectl: String,
    pub helm: String,
}

/// A program this app may load for this computer.
struct Pin {
    name: &'static str,
    version: &'static str,
    /// The SHA-256 of the program.
    program: &'static str,
    /// The one of the archive it comes in, or nothing.
    archive: &'static str,
}

fn pins() -> impl Iterator<Item = Pin> {
    include_str!("programs.tsv").lines().filter_map(|line| {
        let mut parts = line.split('\t');
        let (name, version) = (parts.next()?, parts.next()?);
        let is_here = parts.next()? == std::env::consts::OS && parts.next()? == std::env::consts::ARCH;
        is_here.then_some(Pin { name, version, program: parts.next()?, archive: parts.next()? })
    })
}

/// The last kubectl of the minor version of the cluster.
fn kubectl_for(version: &str) -> Option<Pin> {
    let mut numbers = version.trim_start_matches('v').split('.');
    let start = format!("{}.{}.", numbers.next()?, numbers.next()?.trim_end_matches('+'));
    pins().find(|p| p.name == "kubectl" && p.version.starts_with(&start))
}

/// `own` is the kubectl from the settings of the cluster. `say` gets what happens, and if it is a problem.
pub async fn load(version: Option<&str>, own: &str, preferences: &Preferences, env: &Env, net: &Net, folder: &Path, say: &UnboundedSender<(String, bool)>) -> Loaded {
    let is_set = |path: &str| !path.trim().is_empty();
    let folder = if is_set(&preferences.download_binaries_path) { files::expand(preferences.download_binaries_path.trim()) } else { folder.to_owned() };
    let tell = |text: String, is_problem| {
        // Without the window nobody listens.
        _ = say.unbounded_send((text, is_problem));
    };
    let kubectl = async {
        let Some(version) = version.filter(|_| preferences.download_kubectl_binaries && !is_set(own)) else { return String::new() };
        let has_other = is_set(&preferences.kubectl_binaries_path) || find("kubectl", env).is_some();
        let pin = kubectl_for(version).or_else(|| pins().filter(|p| p.name == "kubectl" && !has_other).last());
        // Without a checksum for this version, the kubectl of the user is the better one.
        let Some(pin) = pin else { return String::new() };
        let mirror = if preferences.download_mirror == "custom" { preferences.download_custom_mirror.trim() } else { "" };
        match pin.get(mirror, net, &folder, &tell).await {
            Ok(path) => path.display().to_string(),
            Err(error) => {
                let instead = if has_other { " The kubectl of this computer is used." } else { "" };
                tell(format!("kubectl {} could not be loaded: {error}.{instead}", pin.version), true);
                String::new()
            }
        }
    };
    let helm = async {
        let pin = pins().find(|p| p.name == "helm").filter(|_| !is_set(&preferences.helm_binaries_path) && find("helm", env).is_none());
        let Some(pin) = pin else { return String::new() };
        match pin.get("", net, &folder, &tell).await {
            Ok(path) => path.display().to_string(),
            Err(error) => {
                tell(format!("helm {} could not be loaded: {error}.", pin.version), true);
                String::new()
            }
        }
    };
    let (kubectl, helm) = tokio::join!(kubectl, helm);
    Loaded { kubectl, helm }
}

/// The names of the system and the processor in the addresses.
fn platform() -> (&'static str, &'static str) {
    let system = if std::env::consts::OS == "macos" { "darwin" } else { std::env::consts::OS };
    (system, if std::env::consts::ARCH == "aarch64" { "arm64" } else { "amd64" })
}

impl Pin {
    fn url(&self, mirror: &str) -> String {
        let ((system, processor), version) = (platform(), self.version);
        if self.name == "helm" {
            return format!("https://get.helm.sh/helm-v{version}-{system}-{processor}.tar.gz");
        }
        let mirror = if mirror.is_empty() { "https://dl.k8s.io/release" } else { mirror.trim_end_matches('/') };
        format!("{mirror}/v{version}/bin/{system}/{processor}/kubectl")
    }

    async fn get(&self, mirror: &str, net: &Net, folder: &Path, tell: &impl Fn(String, bool)) -> Result<PathBuf> {
        // Two terminals that open together need one download. A second app writes the same bytes in one step.
        // It knows the files that had the right checksum, because each forward and each terminal asks for one.
        static CHECKED: Mutex<BTreeMap<PathBuf, (SystemTime, u64)>> = Mutex::const_new(BTreeMap::new());
        let mut checked = CHECKED.lock().await;
        let path = folder.join(self.name).join(self.version).join(self.name);
        // Another file in the same place gets its own check.
        let stamp = fs::metadata(&path).and_then(|m| Ok((m.modified()?, m.len()))).ok();
        if let Some(stamp) = stamp
            && (checked.get(&path) == Some(&stamp) || sum_of(&path).is_ok_and(|sum| sum == self.program))
        {
            checked.insert(path.clone(), stamp);
            return Ok(path);
        }
        tell(format!("Downloading {} {} ...", self.name, self.version), false);
        let mut bytes = http::get(&self.url(mirror), net, LIMIT, TIME).await?;
        if !self.archive.is_empty() {
            check(&bytes, self.archive)?;
            bytes = unpack(bytes, self.name).await?;
        }
        self.keep(&bytes, &path)?;
        Ok(path)
    }

    /// Only a program with the right checksum gets its name and can start.
    fn keep(&self, bytes: &[u8], path: &Path) -> Result<()> {
        check(bytes, self.program)?;
        let new = path.with_extension(format!("{}.new", std::process::id()));
        files::write_private(&new, bytes)?;
        #[cfg(unix)]
        fs::set_permissions(&new, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        Ok(fs::rename(&new, path)?)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn check(bytes: &[u8], expected: &str) -> Result<()> {
    let sum = hex(&Sha256::digest(bytes));
    if sum == expected { Ok(()) } else { Err(Error::Invalid(format!("the file has the wrong checksum {sum}"))) }
}

fn sum_of(path: &Path) -> Result<String> {
    let (mut file, mut hash, mut part) = (File::open(path)?, Sha256::new(), vec![0; 1 << 16]);
    loop {
        match file.read(&mut part)? {
            0 => return Ok(hex(&hash.finalize())),
            n => hash.update(part.get(..n).unwrap_or_default()),
        }
    }
}

/// One file of an archive. `tar` is a part of macOS and Linux.
async fn unpack(archive: Vec<u8>, name: &str) -> Result<Vec<u8>> {
    let (system, processor) = platform();
    let mut command = Command::new("tar");
    command.args(["-xzOf", "-"]).arg(format!("{system}-{processor}/{name}"));
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
    let mut stdin = child.stdin.take();
    let write = async move {
        if let Some(stdin) = &mut stdin {
            // When tar stops early this fails, and its own message says why.
            _ = stdin.write_all(&archive).await;
        }
    };
    let output = tokio::join!(write, child.wait_with_output()).1?;
    if output.status.success() { Ok(output.stdout) } else { Err(Error::Command(String::from_utf8_lossy(&output.stderr).trim().to_owned())) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::TempDir;
    use std::sync::Arc;

    #[test]
    fn finds_the_version_of_the_cluster() {
        if cfg!(windows) {
            // Windows uses tools installed on PATH. The manifest contains no Windows downloads.
            assert!(pins().next().is_none());
            assert!(kubectl_for("v1.35.2").is_none());
            return;
        }
        let of = |version: &str| kubectl_for(version).map(|p| p.version);
        assert_eq!(of("v1.35.2"), Some("1.35.12"));
        assert_eq!(of("v1.30.1-eks-abc"), Some("1.30.14"));
        assert_eq!(of("1.31+"), Some("1.31.14"));
        for unknown in ["v1.3.0", "v1.21.0", "v9.99.1", "", "v1", "x.y.z"] {
            assert_eq!(of(unknown), None, "{unknown}");
        }
        assert!(pins().all(|p| p.program.len() == 64 && [0, 64].contains(&p.archive.len())));
        assert_eq!(pins().filter(|p| p.name == "helm" && !p.archive.is_empty()).count(), 1);
        assert!(kubectl_for("v1.35.0").unwrap().url("https://m.example/k/").starts_with("https://m.example/k/v1.35.12/bin/"));
    }

    #[test]
    fn keeps_only_the_right_file() {
        let folder = TempDir::new("programs");
        let path = folder.0.join("a/kubectl");
        // printf hello | shasum -a 256
        let pin = Pin { name: "kubectl", version: "1", program: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824", archive: "" };
        assert!(pin.keep(b"hellO", &path).is_err());
        assert!(!path.exists() && !path.parent().unwrap().exists());
        pin.keep(b"hello", &path).unwrap();
        assert_eq!(sum_of(&path).unwrap(), pin.program);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn loads_programs_that_start() {
        let folder = TempDir::new("programs-net");
        let env = Env::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]);
        let net = Net { env: Arc::new(std::env::vars().collect()), any_certificate: false };
        let (say, said) = futures::channel::mpsc::unbounded();
        let preferences = Preferences::default();
        let get = || load(Some("v1.35.1"), "", &preferences, &env, &net, &folder.0, &say);
        let (first, second) = tokio::join!(get(), get());
        assert_eq!(first.kubectl, second.kubectl);
        for (program, args) in [(&first.kubectl, ["version", "--client"]), (&first.helm, ["version", "--short"])] {
            let output = Command::new(program).args(args).output().await.unwrap();
            assert!(output.status.success(), "{program}");
            println!("{}", String::from_utf8_lossy(&output.stdout));
        }
        drop(say);
        let said: Vec<_> = futures::StreamExt::collect(said).await;
        assert_eq!(said.len(), 2, "{said:?}");
    }
}
