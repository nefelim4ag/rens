//! The environment of the login shell. An app started from Finder has a short `PATH`,
//! so credential plugins such as `aws` would not be found without it.

use std::collections::BTreeMap;
#[cfg(unix)]
use std::process::Stdio;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use tokio::process::Command;

#[cfg(unix)]
use crate::Error;
use crate::Result;

pub type Env = BTreeMap<String, String>;

#[cfg(any(unix, test))]
const MARK: &str = "__rens_env__";

/// Use the same shell for environment discovery and both kinds of local terminal.
pub fn shell_path(configured: &str) -> String {
    if !configured.is_empty() {
        return configured.to_owned();
    }
    #[cfg(windows)]
    {
        std::env::var("COMSPEC").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "cmd.exe".into())
    }
    #[cfg(unix)]
    {
        use nix::unistd::{Uid, User};
        unix_shell(std::env::var_os("SHELL").map(Into::into), || {
            User::from_uid(Uid::current()).ok().flatten().map(|user| user.shell)
        })
    }
}

#[cfg(unix)]
fn unix_shell(inherited: Option<std::path::PathBuf>, account: impl FnOnce() -> Option<std::path::PathBuf>) -> String {
    use nix::unistd::{AccessFlags, access};
    let executable = |path: &std::path::PathBuf| path.is_absolute() && path.is_file() && access(path, AccessFlags::X_OK).is_ok();
    inherited.filter(executable).or_else(|| account().filter(executable))
        .and_then(|path| path.into_os_string().into_string().ok())
        .unwrap_or_else(|| "/bin/sh".into())
}

/// Windows GUI apps inherit the user's environment directly.
#[cfg(windows)]
pub async fn load(_shell: Option<&str>) -> Result<Env> {
    let mut env = Env::new();
    for (name, value) in std::env::vars_os() {
        if let (Ok(name), Ok(value)) = (name.into_string(), value.into_string()) {
            let key = if name.eq_ignore_ascii_case("PATH") { "PATH".to_owned() } else { name };
            env.insert(key, value);
        }
    }
    Ok(env)
}

/// The environment of the login shell, or the one of Rens when the shell does not give it.
/// The error is only a warning: a cluster without a credential plugin needs nothing from the shell.
pub async fn load_or_own(shell: Option<&str>) -> (Env, Option<crate::Error>) {
    match load(shell).await {
        Ok(env) => (env, None),
        Err(error) => {
            let own = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
            (own.collect(), Some(error))
        }
    }
}

/// An interactive shell must not take the terminal that Rens, or a test of it, was started from.
/// A new process group is not enough: zsh finds the terminal through `/dev/tty` and stops until it is in the foreground.
/// A new session has no terminal.
#[cfg(unix)]
pub(crate) fn without_terminal(command: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::unix::process::CommandExt;
    // SAFETY: the closure runs between fork and exec, and `setsid` is async-signal-safe and allocates nothing.
    unsafe { command.pre_exec(|| nix::unistd::setsid().map(drop).map_err(Into::into)) }
}

/// Runs the shell of the user once and reads what its start-up files export.
#[cfg(unix)]
pub async fn load(shell: Option<&str>) -> Result<Env> {
    let shell = shell_path(shell.unwrap_or_default());
    let mut command = Command::new(&shell);
    command
        // csh and tcsh accept `-l` only without other flags.
        .args(if shell.ends_with("csh") { &["-ic"][..] } else { &["-l", "-i", "-c"] })
        .arg(format!("echo {MARK}; /usr/bin/env -0; echo {MARK}"))
        // These stop the shell integrations that would start another program.
        .envs([("ITERM_SHELL_INTEGRATION_INSTALLED", "1"), ("TERM", "screen-256color-bce"), ("VSCODE_SHELL_INTEGRATION", "1")])
        .current_dir(crate::files::home())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    without_terminal(command.as_std_mut());
    let output = tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .map_err(|_| Error::Command(format!("{shell} did not finish in 30 s. Check its start-up files.")))?
        .map_err(|e| Error::Command(format!("cannot start {shell}: {e}")))?;
    parse(&output.stdout).ok_or_else(|| Error::Command(format!("{shell} did not print its environment")))
}

/// The shell may print greetings before and after the variables.
#[cfg(any(unix, test))]
fn parse(output: &[u8]) -> Option<Env> {
    let text = String::from_utf8_lossy(output);
    let (_, rest) = text.split_once(&format!("{MARK}\n"))?;
    let (vars, _) = rest.rsplit_once(MARK)?;
    let ours = ["ITERM_SHELL_INTEGRATION_INSTALLED", "TERM", "VSCODE_SHELL_INTEGRATION", "SHLVL", "_", "PWD", "OLDPWD"];
    Some(
        vars.split('\0')
            .filter_map(|v| v.split_once('='))
            .filter(|(key, _)| !ours.contains(key))
            .map(|(key, value)| (key.into(), value.into()))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_with_noise() {
        let env = parse(b"hello\n__rens_env__\nPATH=/a:/b\0MULTI=1\n2=3\0TERM=x\0EMPTY=\0__rens_env__\nbye").unwrap();
        assert_eq!(env.get("PATH").unwrap(), "/a:/b");
        assert_eq!(env.get("MULTI").unwrap(), "1\n2=3");
        assert_eq!(env.get("EMPTY").unwrap(), "");
        assert!(!env.contains_key("TERM"));
        assert!(parse(b"no marks").is_none());
        assert!(parse(b"__rens_env__\nPATH=/a").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn shell_selection_respects_the_account_and_missing_executables() {
        assert_eq!(shell_path("/custom/shell"), "/custom/shell");
        let valid = std::env::current_exe().unwrap();
        let fallback = || Some(valid.clone());
        assert_eq!(unix_shell(Some(valid.clone()), || panic!("unexpected lookup")), valid.to_str().unwrap());
        assert_eq!(unix_shell(None, fallback), valid.to_str().unwrap());
        assert_eq!(unix_shell(Some("/no/such/shell".into()), fallback), valid.to_str().unwrap());
        assert_eq!(unix_shell(None, || None), "/bin/sh");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_real_shell() {
        assert!(load(None).await.unwrap().contains_key("PATH"));
        assert!(load(Some("/bin/sh")).await.unwrap().contains_key("PATH"));
        assert!(load(Some("/no/such/shell")).await.is_err());
        let (env, error) = load_or_own(Some("/no/such/shell")).await;
        assert!(env.contains_key("PATH") && error.is_some());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn inherits_the_windows_search_path() {
        let env = load(None).await.unwrap();
        assert_eq!(env["PATH"], std::env::var("PATH").unwrap());
        assert_eq!(env.keys().filter(|k| k.eq_ignore_ascii_case("PATH")).count(), 1);
    }
}
