//! Finds the clusters in kubeconfig files.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use kube::config::{ExecInteractiveMode, Kubeconfig};
use md5::{Digest, Md5};

use crate::shell_env::Env;
use crate::{Error, Result, files};

/// The limits of Freelens for a synced file.
const FILE_LIMIT: u64 = 16 << 20;
const FILE_IN_FOLDER_LIMIT: u64 = 2 << 20;

/// One context of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub path: PathBuf,
    pub context: String,
    pub server: String,
}

/// The id Freelens gives to a cluster, so its hotbars and settings keep their meaning.
pub fn id(path: &Path, context: &str) -> String {
    let digest = Md5::digest(format!("{}:{context}", path.display()));
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The files of a list as in `KUBECONFIG`. `None` for the path of one file or folder.
fn list(path: &Path) -> Option<Vec<PathBuf>> {
    let files: Vec<_> = std::env::split_paths(path).filter(|p| !p.as_os_str().is_empty()).collect();
    (files.len() > 1 && !path.exists()).then_some(files)
}

/// The files whose clusters `scan` finds in this file or list.
pub fn files(source: &Path) -> Vec<PathBuf> {
    list(source).unwrap_or_else(|| vec![source.to_owned()])
}

/// `path` can be a list of files. Then the first file with a name wins, as in kubectl, and a file that does not exist is empty.
pub fn read(path: &Path) -> Result<Kubeconfig> {
    let Some(files) = list(path) else { return parse(path, FILE_LIMIT) };
    let mut all = Kubeconfig::default();
    for file in files.iter().filter(|file| file.exists()) {
        all = all.merge(parse(file, FILE_LIMIT)?).map_err(|e| Error::Kubeconfig(format!("{}: {e}", file.display())))?;
    }
    Ok(all)
}

/// The clusters of a list of files. A context belongs to its file when that file has all that it needs.
/// Then it is the same cluster as without the list.
fn scan_list(source: &Path, files: &[PathBuf]) -> Result<Vec<Entry>> {
    let all = read(source)?;
    let of = |config: &Kubeconfig, name: &str| {
        let context = config.contexts.iter().find(|c| c.name == name)?.context.clone()?;
        let user = context.user.as_deref().unwrap_or_default();
        (user.is_empty() || config.auth_infos.iter().any(|a| a.name == user)).then_some((context.cluster, context.user))
    };
    let mut out = entries(source, &all);
    // The first file with a context has it, and the names in it can still belong to another file.
    let mut seen = HashSet::new();
    for file in files.iter().filter(|file| file.exists()) {
        let config = parse(file, FILE_LIMIT)?;
        for own in entries(file, &config) {
            let is_whole = seen.insert(own.context.clone()) && of(&config, &own.context).is_some();
            if let Some(entry) = out.iter_mut().find(|e| is_whole && e.context == own.context && e.server == own.server) {
                *entry = own;
            }
        }
    }
    Ok(out)
}

fn parse(path: &Path, limit: u64) -> Result<Kubeconfig> {
    let text = files::read_text(path, limit)?;
    // Relative paths of certificates start at the folder of the file, so kube reads the file itself.
    Kubeconfig::from_yaml(&text)
        .and_then(|_| Kubeconfig::read_from(path))
        .map_err(|e| Error::Invalid(format!("{}: {}", path.display(), without_content(&e.to_string()))))
}

/// The YAML error shows the lines around the fault and the wrong value. Both can hold a token.
fn without_content(error: &str) -> String {
    let line = error.lines().next().unwrap_or_default();
    line.split('"').next().unwrap_or_default().trim_end().to_owned()
}

fn entries(path: &Path, config: &Kubeconfig) -> Vec<Entry> {
    config
        .contexts
        .iter()
        .filter_map(|context| {
            let cluster = &context.context.as_ref()?.cluster;
            let server = config.clusters.iter().find(|c| c.name == *cluster)?.cluster.as_ref()?.server.clone()?;
            Some(Entry { id: id(path, &context.name), path: path.into(), context: context.name.clone(), server })
        })
        .collect()
}

/// The clusters of a file, or of the files that are directly in a folder.
/// A file in a folder that is not a kubeconfig is normal there, so it is not an error.
pub fn scan(source: &Path) -> Result<Vec<Entry>> {
    if let Some(files) = list(source) {
        return scan_list(source, &files);
    }
    if !source.is_dir() {
        return Ok(entries(source, &read(source)?));
    }
    let mut files: Vec<_> = std::fs::read_dir(source)?.flatten().map(|e| e.path()).filter(|p| p.is_file() && !ignored(p)).collect();
    files.sort();
    Ok(files.iter().filter_map(|f| Some(entries(f, &parse(f, FILE_IN_FOLDER_LIMIT).ok()?))).flatten().collect())
}

/// The names of the usable contexts in a pasted kubeconfig.
pub fn contexts(text: &str) -> Result<Vec<String>> {
    let config = Kubeconfig::from_yaml(text).map_err(|e| Error::Kubeconfig(without_content(&e.to_string())))?;
    let names: Vec<_> = entries(Path::new(""), &config).into_iter().map(|e| e.context).collect();
    if names.is_empty() {
        return Err(Error::Kubeconfig("no context has a cluster with a server".into()));
    }
    Ok(names)
}

/// Keeps a pasted kubeconfig as a file of its own. The same text always gets the same file.
pub fn add_pasted(text: &str, folder: &Path) -> Result<Vec<Entry>> {
    contexts(text)?;
    let path = folder.join(id(Path::new(""), text));
    files::write_private(&path, text.as_bytes())?;
    scan(&path)
}

fn ignored(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.ends_with(".lock") || name.ends_with('~') || name.starts_with('.') && name.contains(".sw") || name == ".DS_Store"
}

/// Changes when a file of the source is added, removed or written.
pub fn stamp(source: &Path) -> Vec<(PathBuf, Option<SystemTime>)> {
    if let Some(files) = list(source) {
        return files.iter().flat_map(|file| stamp(file)).collect();
    }
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut out = vec![(source.to_owned(), modified(source))];
    if let Ok(list) = std::fs::read_dir(source) {
        out.extend(list.flatten().map(|e| e.path()).filter(|p| !ignored(p)).map(|p| (p.clone(), modified(&p))));
        out.sort();
    }
    out
}

/// Gives credential plugins the environment of the login shell, and keeps their error text for the UI.
pub fn prepare(config: &mut Kubeconfig, env: &Env) {
    for user in &mut config.auth_infos {
        let Some(exec) = user.auth_info.as_mut().and_then(|i| i.exec.as_mut()) else { continue };
        // With another mode kube sends the errors of the plugin to our own stderr, where nobody sees them.
        exec.interactive_mode = Some(ExecInteractiveMode::Never);
        let own = exec.env.take().unwrap_or_default();
        let shell = env.iter().map(|(k, v)| [("name".into(), k.clone()), ("value".into(), v.clone())].into());
        exec.env = Some(shell.chain(own).collect());
        if exec.api_version.is_none() {
            exec.api_version = Some("client.authentication.k8s.io/v1".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::TempDir;

    const CONFIG: &str = "
apiVersion: v1
kind: Config
clusters:
- {name: c1, cluster: {server: 'https://one:6443'}}
contexts:
- {name: dev, context: {cluster: c1, user: u1}}
- {name: broken, context: {cluster: nope, user: u1}}
users:
- name: u1
  user: {exec: {command: aws, args: [eks], env: [{name: AWS_PROFILE, value: mine}]}}
";

    #[test]
    fn a_list_of_files_is_one_kubeconfig() {
        let dir = TempDir::new("kubeconfig-list");
        let write = |name: &str, text: &str| {
            let path = dir.0.join(name).join("config");
            files::write_private(&path, text.as_bytes()).unwrap();
            path
        };
        let one = write("one", "contexts: [{name: split, context: {cluster: c, user: u}}, {name: whole, context: {cluster: own, user: v}}]\nclusters: [{name: own, cluster: {server: 'https://own'}}]\nusers: [{name: v, user: {token: a}}]\n");
        let two = write("two", "clusters: [{name: c, cluster: {server: 'https://c', certificate-authority: ca.crt}}, {name: own, cluster: {server: 'https://wrong'}}]\nusers: [{name: u, user: {token: b}}]\n");
        let source = PathBuf::from(std::env::join_paths([&one, &dir.0.join("none"), &two]).unwrap());
        let found: Vec<_> = scan(&source).unwrap().into_iter().map(|e| (e.context, e.server, e.path)).collect();
        // The whole one is the same cluster as in a scan of its own file.
        assert_eq!(found, [("split".into(), "https://c".into(), source.clone()), ("whole".into(), "https://own".to_owned(), one)]);
        let all = read(&source).unwrap();
        // A relative path starts at the folder of its own file.
        let ca = all.clusters.iter().find(|c| c.name == "c").and_then(|c| c.cluster.as_ref()?.certificate_authority.clone()).unwrap();
        assert_eq!(ca, two.with_file_name("ca.crt").display().to_string());
        assert_eq!((all.auth_infos.len(), stamp(&source).len()), (2, 3));
        files::write_private(&two, b"a: [").unwrap();
        assert!(scan(&source).is_err());
    }

    #[test]
    fn folder_scan_skips_other_files() {
        let dir = TempDir::new("scan");
        std::fs::write(dir.0.join("config"), CONFIG).unwrap();
        std::fs::write(dir.0.join("config.lock"), CONFIG).unwrap();
        std::fs::write(dir.0.join("notes.txt"), "a: [").unwrap();
        std::fs::write(dir.0.join("binary"), [0xff, 0xfe, 0]).unwrap();
        std::fs::create_dir_all(dir.0.join("cache")).unwrap();
        let found = scan(&dir.0).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].context.as_str(), found[0].server.as_str()), ("dev", "https://one:6443"));
        assert!(scan(&dir.0.join("notes.txt")).is_err());
        assert!(scan(&dir.0.join("missing")).is_err());
    }

    #[test]
    fn pasted_text_becomes_one_private_file() {
        let dir = TempDir::new("pasted");
        let first = add_pasted(CONFIG, &dir.0).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first, add_pasted(CONFIG, &dir.0).unwrap());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
        for bad in ["", "a: [", "just text", "contexts: []", "contexts: 5"] {
            assert!(add_pasted(bad, &dir.0).is_err(), "{bad}");
        }
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn id_is_the_same_as_in_freelens() {
        // md5 -s "/Users/me/.kube/config:dev"
        assert_eq!(id(Path::new("/Users/me/.kube/config"), "dev"), "7fcf984af6fc03c51058ddf6a480c3b7");
    }

    #[test]
    fn plugins_get_the_shell_environment_and_keep_their_own() {
        let mut config = Kubeconfig::from_yaml(CONFIG).unwrap();
        prepare(&mut config, &[("PATH".to_owned(), "/opt/bin".to_owned()), ("AWS_PROFILE".to_owned(), "shell".to_owned())].into());
        let exec = config.auth_infos[0].auth_info.as_ref().unwrap().exec.as_ref().unwrap();
        let env = exec.env.as_ref().unwrap();
        // The later value wins, and that is the one from the kubeconfig.
        assert_eq!(env.last().unwrap().get("value").unwrap(), "mine");
        assert!(env.iter().any(|v| v.get("value").unwrap() == "/opt/bin"));
        assert_eq!(exec.interactive_mode, Some(ExecInteractiveMode::Never));
    }

    #[test]
    fn an_error_does_not_show_the_content_of_the_file() {
        for text in ["users:\n- name: u\n  user: s3cret-token\n", "users: [ {token: s3cret-token\n", "clusters: s3cret-token"] {
            let error = contexts(text).unwrap_err().to_string();
            assert!(!error.contains("s3cret") && error.contains("line"), "{error}");
        }
    }
}
