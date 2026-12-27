//! Asks GitHub for the version of the last release.

use std::time::Duration;

use crate::http::{self, Net};
use crate::{Error, Result};

/// The names in this file have the version. It comes after the packages, so a release without them is not a new version yet.
const LIST: &str = "https://github.com/rvvg/rens/releases/latest/download/SHA256SUMS";
const LIMIT: usize = 64 << 10;

/// The version of the last release, if it is newer than `current`.
pub async fn newer(current: &str, net: &Net) -> Result<Option<String>> {
    let list = http::get(LIST, net, LIMIT, Duration::from_secs(20)).await?;
    let last = version_in(&String::from_utf8_lossy(&list)).ok_or_else(|| Error::Invalid(format!("{LIST} names no version")))?;
    Ok((Some(last) > parse(current)).then(|| format!("{}.{}.{}", last.0, last.1, last.2)))
}

/// The page with the packages of a version.
pub fn page(version: &str) -> String {
    format!("https://github.com/rvvg/rens/releases/tag/v{version}")
}

type Version = (u32, u32, u32);

fn version_in(list: &str) -> Option<Version> {
    parse(list.split_once("  Rens-")?.1.split_once('-')?.0)
}

fn parse(text: &str) -> Option<Version> {
    let mut numbers = text.split('.').map(|n| n.parse().ok());
    let version = (numbers.next()??, numbers.next()??, numbers.next()??);
    numbers.next().is_none().then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version_of_a_release() {
        let sum = "0".repeat(64);
        assert_eq!(version_in(&format!("{sum}  Rens-0.10.2-macos-arm64.dmg\n{sum}  Rens-0.10.2-linux-x64.tar.gz\n")), Some((0, 10, 2)));
        for bad in ["", "Not Found", "  Rens-", "  Rens-1.2-x", "  Rens-1.2.3.4-x", "  Rens-1.2.x-y", "  Rens--1.2.3-x", "  Rens-1.2.99999999999-x"] {
            assert_eq!(version_in(bad), None, "{bad}");
        }
        assert!(parse("0.10.0") > parse("0.9.9") && parse("1.0.0") > parse("0.99.99"));
        assert!(parse(env!("CARGO_PKG_VERSION")).is_some());
    }

    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn asks_github() {
        let net = Net { env: std::sync::Arc::new(std::env::vars().collect()), any_certificate: false };
        assert!(newer("0.0.1", &net).await.unwrap().is_some());
        assert_eq!(newer("999.0.0", &net).await.unwrap(), None);
    }
}
