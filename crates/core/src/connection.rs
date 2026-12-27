//! The connection to a cluster. It can break and come back, and those who use its client do not have to know that.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use http::{Method, Request, Response, header};
use kube::client::Body;
use kube::config::KubeConfigOptions;
use kube::{Client, Config};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::sync::watch::Sender;

use crate::shell_env::Env;
use crate::state::ClusterSettings;
use crate::{Error, Result, kubeconfig};

/// How long the API server can take to say its version. It answers this from memory.
/// A slow network must not look like a lost one, because that ends all requests.
const ANSWER: Duration = Duration::from_secs(10);
const CONNECT: Duration = Duration::from_secs(10);
/// A program that gets the credentials can wait for the user in a browser.
const LOGIN: Duration = Duration::from_secs(120);

/// The client of now, and how many times it changed. There is no client while the connection is broken.
struct State {
    client: Option<Client>,
    number: u64,
}

struct Recipe {
    path: PathBuf,
    context: String,
    settings: ClusterSettings,
    env: Env,
    /// Held while a program gets the credentials. Nobody can stop it, so the next try waits for its end.
    login: Arc<Mutex<()>>,
}

#[derive(Clone)]
pub struct Connection {
    state: Arc<Sender<State>>,
    recipe: Arc<Recipe>,
    pub namespace: String,
}

impl Connection {
    /// `progress` gets short texts for the connection screen.
    pub async fn open(path: &Path, context: &str, settings: &ClusterSettings, env: &Env, progress: impl Fn(&str)) -> Result<Self> {
        let recipe = Recipe { path: path.to_owned(), context: context.to_owned(), settings: settings.clone(), env: env.clone(), login: Arc::default() };
        let (client, namespace) = new_client(&recipe, progress).await?;
        let state = Arc::new(Sender::new(State { client: Some(client), number: 0 }));
        Ok(Self { state, recipe: Arc::new(recipe), namespace })
    }

    /// A client for all of the app. While the connection is broken, its reads wait and its changes fail at once.
    pub fn client(&self) -> Client {
        let state = self.state.clone();
        Client::new(tower::service_fn(move |request| send(state.clone(), request)), self.namespace.clone())
    }

    /// Whether the API server answers. An answer that says no is an answer too.
    pub async fn check(&self) -> Result<()> {
        let client = self.state.borrow().client.clone();
        answers(&client.ok_or_else(|| Error::Kube("there is no connection".into()))?).await
    }

    /// Ends all streams, also those that are dead and do not know it.
    pub fn close(&self) {
        self.state.send_modify(|state| *state = State { client: None, number: state.number + 1 });
    }

    /// Connects again with the kubeconfig of now. Then the reads go on.
    pub async fn restore(&self) -> Result<()> {
        let login = tokio::time::timeout(LOGIN, new_client(&self.recipe, |_| ())).await;
        let (client, _) = login.map_err(|_| Error::Kube(format!("the credentials did not come in {} s", LOGIN.as_secs())))??;
        answers(&client).await?;
        self.state.send_modify(|state| *state = State { client: Some(client), number: state.number + 1 });
        Ok(())
    }
}

async fn answers(client: &Client) -> Result<()> {
    match tokio::time::timeout(ANSWER, client.apiserver_version()).await {
        Ok(Ok(_) | Err(kube::Error::Api(_))) => Ok(()),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => Err(Error::Kube(format!("the API server did not answer in {} s", ANSWER.as_secs()))),
    }
}

async fn new_client(recipe: &Recipe, progress: impl Fn(&str)) -> Result<(Client, String)> {
    progress("Reading kubeconfig ...");
    let mut file = kubeconfig::read(&recipe.path)?;
    kubeconfig::prepare(&mut file, &recipe.env);
    let options = KubeConfigOptions { context: Some(recipe.context.clone()), ..Default::default() };
    let mut config = Config::from_custom_kubeconfig(file, &options).await.map_err(|e| Error::Kubeconfig(e.to_string()))?;
    config.connect_timeout = Some(CONNECT);
    // The cluster writes this name into the managed fields of what the user changes.
    if let (Ok(name), Ok(value)) = ("user-agent".parse(), "k8r".parse()) {
        config.headers.push((name, value));
    }
    let proxy = recipe.settings.preferences.https_proxy.trim();
    if !proxy.is_empty() {
        config.proxy_url = Some(proxy.parse().map_err(|e| Error::Invalid(format!("the HTTPS proxy {proxy} is not a URL: {e}")))?);
    }
    let namespace = config.default_namespace.clone();

    // Without a network the programs that get the credentials would start again and again for nothing.
    if config.proxy_url.is_none() && let Some(host) = config.cluster_url.host() {
        let port = config.cluster_url.port_u16().unwrap_or(if config.cluster_url.scheme_str() == Some("http") { 80 } else { 443 });
        let connected = tokio::time::timeout(CONNECT, TcpStream::connect((host.trim_matches(['[', ']']), port))).await;
        connected.map_err(|_| Error::Kube(format!("{host}:{port} did not answer in {} s", CONNECT.as_secs())))?.map_err(|e| Error::Kube(format!("cannot connect to {host}:{port}: {e}")))?;
    }

    progress("Getting credentials ...");
    // A credential plugin is a program, and kube waits for it on the calling thread.
    let login = recipe.login.clone().lock_owned().await;
    let work = move || {
        let _login = login;
        Client::try_from(config)
    };
    let client = tokio::task::spawn_blocking(work).await.map_err(|e| Error::Kube(format!("the connection stopped: {e}")))??;
    Ok((client, namespace))
}

/// Sends a request through the client of now. A read starts again when the connection breaks before the answer.
async fn send(state: Arc<Sender<State>>, request: Request<Body>) -> kube::Result<Response<Cut>> {
    let lost = |text: &str| kube::Error::Service(text.into());
    let is_read = request.method() == Method::GET && !request.headers().contains_key(header::UPGRADE);
    let (parts, body) = request.into_parts();
    let mut body = Some(body);
    let mut changes = state.subscribe();
    loop {
        if is_read {
            // The sender lives as long as `state`, so this cannot fail.
            _ = changes.wait_for(|s| s.client.is_some()).await;
        }
        let (client, number) = {
            let now = state.borrow();
            (now.client.clone(), now.number)
        };
        let Some(client) = client else {
            if is_read {
                continue;
            }
            return Err(lost("there is no connection to the cluster now"));
        };
        let mut watched = state.subscribe();
        let mut end = async move { _ = watched.wait_for(|s| s.number != number).await }.boxed();
        let request = Request::from_parts(parts.clone(), body.take().unwrap_or_else(Body::empty));
        tokio::select! {
            response = client.send(request) => return response.map(|r| r.map(|body| Cut { body: Some(body), end })),
            () = &mut end => {
                if !is_read {
                    return Err(lost("the connection to the cluster was lost. It is not known whether the change was made"));
                }
            }
        }
    }
}

/// A body that fails when the connection breaks, so that nobody takes a part for the whole. A watcher then asks for the changes after the last one that it has.
struct Cut {
    body: Option<Body>,
    end: BoxFuture<'static, ()>,
}

impl http_body::Body for Cut {
    type Data = <Body as http_body::Body>::Data;
    type Error = <Body as http_body::Body>::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<kube::Result<http_body::Frame<Self::Data>>>> {
        let this = &mut *self;
        let Some(body) = &mut this.body else { return Poll::Ready(None) };
        if this.end.poll_unpin(cx).is_ready() {
            this.body = None;
            return Poll::Ready(Some(Err(kube::Error::Service("the connection to the cluster was lost".into()))));
        }
        Pin::new(body).poll_frame(cx)
    }
}

#[cfg(test)]
mod tests {
    use futures::AsyncBufReadExt;
    use futures::StreamExt;

    use super::*;
    use crate::cluster::RUNTIME;

    fn connection(client: Client) -> Connection {
        let recipe = Recipe { path: PathBuf::new(), context: String::new(), settings: ClusterSettings::default(), env: Env::new(), login: Arc::default() };
        Connection { state: Arc::new(Sender::new(State { client: Some(client), number: 0 })), recipe: Arc::new(recipe), namespace: String::new() }
    }

    fn silent() -> Client {
        Client::new(tower::service_fn(|_: Request<Body>| std::future::pending::<kube::Result<Response<Body>>>()), "")
    }

    fn talking(text: &'static str) -> Client {
        Client::new(tower::service_fn(move |_: Request<Body>| async move { Ok::<_, kube::Error>(Response::new(Body::from(text.as_bytes().to_vec()))) }), "")
    }

    fn get() -> Request<Vec<u8>> {
        Request::get("/").body(Vec::new()).unwrap()
    }

    fn replace(connection: &Connection, client: Client) {
        connection.state.send_modify(|s| *s = State { client: Some(client), number: s.number + 1 });
    }

    #[test]
    fn a_read_goes_on_with_the_new_connection() {
        RUNTIME.block_on(async {
            let connection = connection(silent());
            let client = connection.client();
            let read = tokio::spawn(async move { client.request_text(get()).await });
            tokio::time::sleep(Duration::from_millis(50)).await;
            connection.close();
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!read.is_finished());
            replace(&connection, talking("hello"));
            assert_eq!(read.await.unwrap().unwrap(), "hello");
        });
    }

    #[test]
    fn a_change_is_not_sent_later() {
        RUNTIME.block_on(async {
            let connection = connection(silent());
            let client = connection.client();
            let post = || Request::post("/").body(Vec::new()).unwrap();
            let sent = tokio::spawn({
                let client = client.clone();
                async move { client.request_text(post()).await }
            });
            tokio::time::sleep(Duration::from_millis(50)).await;
            connection.close();
            assert!(sent.await.unwrap().unwrap_err().to_string().contains("not known"));
            assert!(client.request_text(post()).await.unwrap_err().to_string().contains("no connection"));
            replace(&connection, talking("done"));
            assert_eq!(client.request_text(post()).await.unwrap(), "done");
        });
    }

    #[test]
    fn a_dead_stream_ends() {
        struct Dead;
        impl http_body::Body for Dead {
            type Data = <Body as http_body::Body>::Data;
            type Error = kube::Error;
            fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<kube::Result<http_body::Frame<Self::Data>>>> {
                Poll::Pending
            }
        }
        RUNTIME.block_on(async {
            let connection = connection(Client::new(tower::service_fn(|_: Request<Body>| async { Ok::<_, kube::Error>(Response::new(Dead)) }), ""));
            let mut lines = Box::pin(connection.client().request_stream(get()).await.unwrap().lines());
            assert!(tokio::time::timeout(Duration::from_millis(50), lines.next()).await.is_err());
            connection.close();
            assert!(tokio::time::timeout(Duration::from_secs(5), lines.next()).await.unwrap().unwrap().is_err());
        });
    }
}
