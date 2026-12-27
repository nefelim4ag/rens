//! The environment of the login shell. An app started from Finder has a short `PATH`,
//! so credential plugins such as `aws` would not be found without it.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::{Error, Result};

pub type Env = BTreeMap<String, String>;

const MARK: &str = "__rens_env__";

/// Runs the shell of the user once and reads what its start-up files export.
pub async fn load(shell: Option<&str>) -> Result<Env> {
    let shell = shell.filter(|s| !s.is_empty()).map_or_else(|| std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into()), Into::into);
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
    // An interactive shell must not take the terminal that Rens may have been started from.
    #[cfg(unix)]
    command.process_group(0);
    let output = tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .map_err(|_| Error::Command(format!("{shell} did not finish in 30 s. Check its start-up files.")))?
        .map_err(|e| Error::Command(format!("cannot start {shell}: {e}")))?;
    parse(&output.stdout).ok_or_else(|| Error::Command(format!("{shell} did not print its environment")))
}

/// The shell may print greetings before and after the variables.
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

    #[tokio::test]
    async fn a_real_shell() {
        assert!(load(Some("/bin/sh")).await.unwrap().contains_key("PATH"));
        assert!(load(Some("/no/such/shell")).await.is_err());
    }
}
