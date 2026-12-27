//! The start of Rens after the user logs in.

use std::path::{Path, PathBuf};

use crate::{Error, Result, files};

fn file() -> PathBuf {
    if cfg!(target_os = "macos") { files::home().join("Library/LaunchAgents/dev.rens.app.plist") } else { files::home().join(".config/autostart/rens.desktop") }
}

pub fn set(on: bool) -> Result<()> {
    if cfg!(windows) {
        return Err(Error::Invalid("The start on login does not work on Windows yet.".into()));
    }
    write(&file(), &std::env::current_exe()?, on)
}

fn write(file: &Path, program: &Path, on: bool) -> Result<()> {
    if on {
        return files::write_private(file, content(&program.display().to_string(), cfg!(target_os = "macos")).as_bytes());
    }
    match std::fs::remove_file(file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

fn content(program: &str, is_mac: bool) -> String {
    if !is_mac {
        return format!("[Desktop Entry]\nType=Application\nName=Rens\nExec=\"{program}\"\n");
    }
    let program = program.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>dev.rens.app</string>\n<key>ProgramArguments</key><array><string>{program}</string></array>\n<key>RunAtLoad</key><true/>\n<key>ProcessType</key><string>Interactive</string>\n</dict></plist>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_and_off() {
        let folder = std::env::temp_dir().join(format!("rens-login-{}", std::process::id()));
        let file = folder.join("a/x.plist");
        write(&file, Path::new("/Apps/A & B/rens"), true).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains(if cfg!(target_os = "macos") { "<string>/Apps/A &amp; B/rens</string>" } else { "Exec=\"/Apps/A & B/rens\"" }));
        write(&file, Path::new("/x"), false).unwrap();
        write(&file, Path::new("/x"), false).unwrap();
        assert!(!file.exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
