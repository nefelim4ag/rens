//! Small downloads from the internet, with the TLS of the cluster client.

use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use http::{Request, Response, Uri, header};
use http_body::Body as _;
use kube::client::Body;
use kube::{Client, Config};

use crate::shell_env::Env;
use crate::{Error, Result};

const REDIRECTS: usize = 5;
/// A server that sends nothing for this time is lost.
const STALL: Duration = Duration::from_secs(30);

/// How the app reaches the internet. The clusters have their own settings.
#[derive(Clone)]
pub struct Net {
    /// Names the proxy.
    pub env: Arc<Env>,
    /// For a company proxy that signs all traffic again.
    pub any_certificate: bool,
}

/// Loads a file of at most `limit` bytes.
pub async fn get(url: &str, net: &Net, limit: usize, time: Duration) -> Result<Vec<u8>> {
    let work = async {
        let mut url: Uri = url.parse().map_err(|_| Error::Invalid(format!("{url} is not an address")))?;
        for _ in 0..REDIRECTS {
            match step(&url, net, limit).await? {
                Step::Done(bytes) => return Ok(bytes),
                Step::Redirect(to) => url = follow(&url, &to)?,
            }
        }
        Err(Error::Invalid(format!("{url} redirects too often")))
    };
    tokio::time::timeout(time, work).await.unwrap_or_else(|_| Err(Error::Invalid(format!("{url} did not answer in {} s", time.as_secs()))))
}

/// If a server gives an answer for this address, but no error of its own.
pub async fn answers(url: &str, net: &Net) -> bool {
    let work = async { Ok::<_, Error>(send(&url.parse().map_err(|_| Error::Invalid(String::new()))?, net).await?.status()) };
    tokio::time::timeout(Duration::from_secs(20), work).await.is_ok_and(|status| status.is_ok_and(|s| !s.is_server_error()))
}

enum Step {
    Done(Vec<u8>),
    Redirect(String),
}

/// The address of a redirect. It must not leave HTTPS.
fn follow(from: &Uri, to: &str) -> Result<Uri> {
    let wrong = || Error::Invalid(format!("{from} redirects to a wrong address"));
    let full = match (from.scheme_str(), from.authority()) {
        (Some(scheme), _) if to.starts_with("//") => format!("{scheme}:{to}"),
        (Some(scheme), Some(host)) if to.starts_with('/') => format!("{scheme}://{host}{to}"),
        _ => to.to_owned(),
    };
    let to: Uri = full.parse().map_err(|_| wrong())?;
    let kept = to.scheme_str() == Some("https") || to.scheme_str() == Some("http") && from.scheme_str() == Some("http");
    if kept && to.host().is_some() { Ok(to) } else { Err(wrong()) }
}

async fn send(url: &Uri, net: &Net) -> Result<Response<Body>> {
    let (Some(scheme), Some(authority)) = (url.scheme_str(), url.authority()) else { return Err(Error::Invalid(format!("{url} is not a full address"))) };
    let base = format!("{scheme}://{authority}").parse().map_err(|_| Error::Invalid(format!("{url} is not an address")))?;
    let mut config = Config::new(base);
    config.connect_timeout = Some(Duration::from_secs(10));
    config.accept_invalid_certs = net.any_certificate;
    config.proxy_url = proxy(url, &net.env);
    let client = Client::try_from(config)?;
    let path = url.path_and_query().map_or("/", |p| p.as_str());
    // Some servers, such as the one of GitHub, refuse a request without a name of the client.
    let request = Request::get(path).header(header::USER_AGENT, "rens").body(Body::empty()).map_err(|e| Error::Invalid(e.to_string()))?;
    client.send(request).await.map_err(Into::into)
}

async fn step(url: &Uri, net: &Net, limit: usize) -> Result<Step> {
    let lost = |_| Error::Invalid(format!("{url} sends nothing for {} s", STALL.as_secs()));
    let answer = tokio::time::timeout(STALL, send(url, net)).await.map_err(lost)??;
    let status = answer.status();
    if status.is_redirection() {
        let to = answer.headers().get(header::LOCATION).and_then(|v| v.to_str().ok());
        return to.map(|to| Step::Redirect(to.to_owned())).ok_or_else(|| Error::Invalid(format!("{url} redirects to nothing")));
    }
    if !status.is_success() {
        return Err(Error::Invalid(format!("{url} answers {status}")));
    }
    let (mut body, mut bytes) = (answer.into_body(), Vec::new());
    while let Some(frame) = tokio::time::timeout(STALL, poll_fn(|cx| Pin::new(&mut body).poll_frame(cx))).await.map_err(lost)? {
        if let Ok(data) = frame?.into_data() {
            if bytes.len() + data.len() > limit {
                return Err(Error::Invalid(format!("{url} is larger than {limit} bytes")));
            }
            bytes.extend_from_slice(&data);
        }
    }
    Ok(Step::Done(bytes))
}

/// Puts the proxy of the settings in the place of the one of the shell. `direct` is a host that must not use it.
pub fn set_proxy(env: &mut Env, proxy: &str, direct: Option<&str>) {
    if proxy.trim().is_empty() {
        return;
    }
    let old = env.get("NO_PROXY").or_else(|| env.get("no_proxy")).cloned();
    let direct = old.into_iter().chain(["localhost,127.0.0.1,::1".to_owned()]).chain(direct.map(str::to_owned));
    let direct = direct.filter(|d| !d.is_empty()).collect::<Vec<_>>().join(",");
    env.retain(|key, _| !["https_proxy", "http_proxy", "no_proxy"].contains(&key.as_str()));
    env.insert("HTTPS_PROXY".into(), proxy.trim().into());
    env.insert("HTTP_PROXY".into(), proxy.trim().into());
    env.insert("NO_PROXY".into(), direct);
}

fn proxy(url: &Uri, env: &Env) -> Option<Uri> {
    let get = |name: &str| env.get(name).or_else(|| env.get(&name.to_lowercase())).map(|v| v.trim()).filter(|v| !v.is_empty());
    let host = url.host()?;
    let direct = get("NO_PROXY").is_some_and(|list| list.split(',').map(|e| e.trim().trim_start_matches('.')).any(|e| e == "*" || !e.is_empty() && (host == e || host.ends_with(&format!(".{e}")))));
    if direct {
        return None;
    }
    let own = if url.scheme_str() == Some("https") { "HTTPS_PROXY" } else { "HTTP_PROXY" };
    let value = get(own).or_else(|| get("ALL_PROXY"))?;
    if value.contains("://") { value.parse().ok() } else { format!("http://{value}").parse().ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects() {
        let from: Uri = "https://a.example/x/y".parse().unwrap();
        for (to, full) in [("/z?q=1", "https://a.example/z?q=1"), ("//b.example/z", "https://b.example/z"), ("https://c.example/", "https://c.example/")] {
            assert_eq!(follow(&from, to).unwrap(), full);
        }
        for bad in ["http://a.example/", "file:///etc/passwd", "z", ""] {
            assert!(follow(&from, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_proxy_of_the_shell() {
        let env = Env::from([("https_proxy", "p.example:1"), ("ALL_PROXY", "socks5://q.example:2"), ("NO_PROXY", "localhost, .in.example")].map(|(k, v)| (k.to_owned(), v.to_owned())));
        let of = |url: &str| proxy(&url.parse().unwrap(), &env).map(|p| p.to_string());
        assert_eq!(of("https://a.example/").as_deref(), Some("http://p.example:1/"));
        assert_eq!(of("http://a.example/").as_deref(), Some("socks5://q.example:2/"));
        assert_eq!(of("https://x.in.example/"), None);
        assert!(of("https://xin.example/").is_some());
        let mut env = env;
        set_proxy(&mut env, " http://own.example:3 ", Some("api.example"));
        let of = |url: &str| proxy(&url.parse().unwrap(), &env).map(|p| p.to_string());
        assert_eq!(of("https://a.example/").as_deref(), Some("http://own.example:3/"));
        assert!(["https://api.example/", "http://127.0.0.1:1/", "https://x.in.example/"].iter().all(|u| of(u).is_none()));
    }

    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn downloads() {
        let net = Net { env: Arc::new(std::env::vars().collect()), any_certificate: false };
        let time = Duration::from_secs(20);
        // The first address answers with a redirect.
        let all = crate::helm::public_repositories(&net).await.unwrap();
        assert!(all.len() > 1000 && all.iter().any(|r| r.name == "prometheus-community"));
        assert!(get("https://kubernetes-sigs.github.io/metrics-server/index.yaml", &net, 1000, time).await.unwrap_err().to_string().contains("larger"));
        assert!(get("https://kubernetes-sigs.github.io/none", &net, 1000, time).await.unwrap_err().to_string().contains("404"));
    }
}
