//! Port-forwards: a port of this computer that leads to a port in the cluster.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::FutureExt;
use k8s_openapi::api::authorization::v1::ResourceAttributes;
use k8s_openapi::api::core::v1::{Pod, Service};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::api::{ListParams, Portforwarder};
use kube::{Api, Client};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::task::{JoinHandle, JoinSet};

use crate::cli::{Cli, KubectlForward};
use crate::access::may;
use crate::cluster::{RUNTIME, timed};
use crate::connection::Connection;
use crate::{Error, Result};

/// How long an answer can go on without data after the client sent all that it has.
const QUIET: Duration = Duration::from_secs(30);

/// A running forward. It stops when this is dropped.
pub struct Forward {
    /// The port on this computer.
    pub port: u16,
    work: Work,
}

enum Work {
    Own(JoinHandle<()>),
    Kubectl(KubectlForward),
}

impl Drop for Forward {
    fn drop(&mut self) {
        if let Work::Own(task) = &self.work {
            task.abort();
        }
    }
}

/// What to forward.
#[derive(Clone, Debug)]
pub struct Wanted {
    pub namespace: String,
    /// `Pod` or `Service`.
    pub kind: String,
    pub name: String,
    pub port: u16,
    /// 0 means any free port.
    pub local: u16,
    /// IP addresses or `localhost`, with a comma between them.
    pub addresses: String,
}

impl Forward {
    /// `None` when the user has no right for the WebSocket request. An older role can still allow the request of kubectl.
    pub async fn start(connection: Connection, wanted: Wanted) -> Result<Option<Self>> {
        let client = connection.client();
        let route = Route { connection, client, wanted, place: Mutex::default() };
        // Mistakes in the target show now, and not in the browser of the user.
        route.place().await?;
        let right = ResourceAttributes {
            namespace: Some(route.wanted.namespace.clone()),
            resource: Some("pods".into()),
            subresource: Some("portforward".into()),
            verb: Some("get".into()),
            ..Default::default()
        };
        // A server that cannot tell says no to the request itself.
        if may(&route.client, right).await.is_ok_and(|allowed| allowed != Some(true)) {
            return Ok(None);
        }
        let listeners = listen(&route.wanted.addresses, route.wanted.local).await?;
        let port = listeners.first().ok_or_else(|| Error::Invalid("there is no address to listen on".into()))?.local_addr()?.port();
        Ok(Some(Self { port, work: Work::Own(RUNTIME.spawn(serve(Arc::new(route), listeners))) }))
    }

    pub async fn with_kubectl(cli: &Cli, wanted: &Wanted) -> Result<Self> {
        let target = format!("{}/{}", wanted.kind.to_lowercase(), wanted.name);
        let child = KubectlForward::start(cli, &wanted.namespace, &target, &wanted.port.to_string(), wanted.local, &wanted.addresses).await?;
        Ok(Self { port: child.port, work: Work::Kubectl(child) })
    }

    pub fn is_running(&mut self) -> bool {
        match &mut self.work {
            Work::Own(task) => !task.is_finished(),
            Work::Kubectl(child) => child.is_running(),
        }
    }

    /// Whether it must start again after the connection to the cluster came back.
    pub fn is_kubectl(&self) -> bool {
        matches!(self.work, Work::Kubectl(_))
    }
}

/// The addresses to listen on, and whether this computer can be without each of them.
fn addresses(text: &str) -> Result<Vec<(IpAddr, bool)>> {
    let mut out = Vec::new();
    for name in text.split(',').map(str::trim).filter(|name| !name.is_empty()) {
        if name == "localhost" {
            out.extend([(IpAddr::from([127, 0, 0, 1]), false), (IpAddr::from(std::net::Ipv6Addr::LOCALHOST), true)]);
        } else {
            out.push((name.parse().map_err(|_| Error::Invalid(format!("{name} is not an IP address and not localhost")))?, false));
        }
    }
    Ok(out)
}

async fn listen(text: &str, local: u16) -> Result<Vec<TcpListener>> {
    let (mut listeners, mut port) = (Vec::<TcpListener>::new(), local);
    for (address, optional) in addresses(text)? {
        let mut tries = 0;
        let bound = loop {
            match TcpListener::bind((address, port)).await {
                Ok(listener) => break Some(listener),
                // The forward that this one replaces can need a moment to let go of the port.
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && tries < 10 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                // Without IPv6 the other address is enough. A busy port is an error, because `localhost` could lead to another program.
                Err(e) if optional && e.kind() != std::io::ErrorKind::AddrInUse => break None,
                Err(e) => return Err(Error::Invalid(format!("unable to listen on {address} port {port}: {e}"))),
            }
        };
        if let Some(listener) = bound {
            port = listener.local_addr()?.port();
            listeners.push(listener);
        }
    }
    Ok(listeners)
}

/// A pod and its port.
type Place = (String, u16);

struct Route {
    connection: Connection,
    client: Client,
    wanted: Wanted,
    /// Where the last connection went to.
    place: Mutex<Option<Place>>,
}

impl Route {
    /// The pod for the next connection. A service gets another one when its pod is gone.
    async fn place(&self) -> Result<Place> {
        let mut place = self.place.lock().await;
        if let Some(place) = &*place {
            return Ok(place.clone());
        }
        let found = self.find().await?;
        *place = Some(found.clone());
        Ok(found)
    }

    async fn find(&self) -> Result<Place> {
        let Wanted { namespace, kind, name, port, .. } = &self.wanted;
        let pods = Api::<Pod>::namespaced(self.client.clone(), namespace);
        if kind == "Pod" {
            let pod = timed(pods.get(name)).await?;
            return if is_running(&pod) { Ok((name.clone(), *port)) } else { Err(Error::Gone(format!("The pod {name} does not run."))) };
        }
        let service = timed(Api::<Service>::namespaced(self.client.clone(), namespace).get(name)).await?;
        let labels = service.spec.as_ref().and_then(|s| s.selector.clone()).unwrap_or_default();
        if labels.is_empty() {
            return Err(Error::Invalid(format!("The service {name} has no selector, so it has no pods to forward to.")));
        }
        let labels: Vec<_> = labels.iter().map(|(key, value)| format!("{key}={value}")).collect();
        let wanted = ListParams::default().labels(&labels.join(",")).fields("status.phase=Running").limit(100);
        let pods = timed(pods.list(&wanted)).await?.items;
        let pod = pods.iter().filter(|p| is_running(p)).max_by_key(|p| is_ready(p));
        let pod = pod.ok_or_else(|| Error::Invalid(format!("The service {name} has no running pod.")))?;
        Ok((pod.metadata.name.clone().unwrap_or_default(), pod_port(&service, pod, *port)?))
    }

    /// Opens a stream to the pod. `Error::Gone` when there will be no other pod.
    async fn open(&self) -> Result<Portforwarder> {
        let mut last = None;
        for _ in 0..2 {
            let (pod, port) = self.place().await?;
            match timed(Api::<Pod>::namespaced(self.client.clone(), &self.wanted.namespace).portforward(&pod, &[port])).await {
                Ok(streams) => return Ok(streams),
                Err(error) => last = Some(error),
            }
            *self.place.lock().await = None;
        }
        // This pod is gone, but the service can get another one.
        Err(Error::Kube(last.map_or_else(|| "the port-forward did not open".into(), |e| e.to_string())))
    }
}

fn is_running(pod: &Pod) -> bool {
    pod.metadata.deletion_timestamp.is_none() && pod.status.as_ref().is_some_and(|s| s.phase.as_deref() == Some("Running"))
}

fn is_ready(pod: &Pod) -> bool {
    pod.status.iter().flat_map(|s| s.conditions.iter().flatten()).any(|c| c.type_ == "Ready" && c.status == "True")
}

/// The port of the pod behind a port of the service.
fn pod_port(service: &Service, pod: &Pod, port: u16) -> Result<u16> {
    let wrong = |text: &str| Error::Invalid(format!("The service port {port} {text}."));
    let spec = service.spec.as_ref();
    let own = spec.into_iter().flat_map(|s| s.ports.iter().flatten()).find(|p| p.port == i32::from(port)).ok_or_else(|| wrong("does not exist"))?;
    // Clients of a headless service talk to the pods themselves.
    if spec.is_some_and(|s| s.cluster_ip.as_deref() == Some("None")) {
        return Ok(port);
    }
    match &own.target_port {
        None | Some(IntOrString::Int(0)) => Ok(port),
        Some(IntOrString::Int(number)) => u16::try_from(*number).map_err(|_| wrong("has a wrong target port")),
        Some(IntOrString::String(name)) => {
            let spec = pod.spec.iter();
            let containers = spec.flat_map(|s| s.containers.iter().chain(s.init_containers.iter().flatten()));
            let mut ports = containers.flat_map(|c| c.ports.iter().flatten());
            let found = ports.find(|p| p.name.as_deref() == Some(name)).ok_or_else(|| wrong(&format!("leads to {name}, and the pod has no such port")))?;
            u16::try_from(found.container_port).map_err(|_| wrong("has a wrong target port"))
        }
    }
}

/// Takes connections until the target is gone. The connections end together with this.
async fn serve(route: Arc<Route>, listeners: Vec<TcpListener>) {
    let mut open = JoinSet::new();
    loop {
        let next = futures::future::select_all(listeners.iter().map(|l| l.accept().boxed()));
        tokio::select! {
            (accepted, ..) = next => match accepted {
                Ok((stream, _)) => _ = open.spawn(carry(route.clone(), stream)),
                // Such as too many open files. The next connection can work.
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
            Some(ended) = open.join_next() => if matches!(ended, Ok(Err(Error::Gone(_)))) {
                return;
            },
        }
    }
}

/// Ends the WebSocket. Without this a dead one would stay.
struct Streams(Portforwarder);

impl Drop for Streams {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn carry(route: Arc<Route>, client: TcpStream) -> Result<()> {
    // It only makes small messages slower.
    _ = client.set_nodelay(true);
    let lost = route.connection.lost();
    let mut streams = Streams(route.open().await?);
    let port = route.place().await?.1;
    let (Some(pod), Some(error)) = (streams.0.take_stream(port), streams.0.take_error(port)) else { return Ok(()) };
    tokio::select! {
        ended = pipe(client, pod) => Ok(ended?),
        // The pod can have a new address or no program at this port. The next connection looks for a pod again.
        Some(_) = error => {
            *route.place.lock().await = None;
            Ok(())
        }
        () = lost => Ok(()),
    }
}

/// Copies in both directions until the pod ends the answer.
/// The protocol cannot say that only one direction ended. So the end of the client is kept from the pod, or the rest of the answer would be lost.
async fn pipe(client: impl AsyncRead + AsyncWrite, pod: impl AsyncRead + AsyncWrite) -> std::io::Result<()> {
    let ((mut from_client, mut to_client), (mut from_pod, mut to_pod)) = (tokio::io::split(client), tokio::io::split(pod));
    let count = AtomicU64::new(0);
    let up = async {
        tokio::io::copy(&mut from_client, &mut to_pod).await?;
        loop {
            let before = count.load(Ordering::Relaxed);
            tokio::time::sleep(QUIET).await;
            if count.load(Ordering::Relaxed) == before {
                return Ok(());
            }
        }
    };
    let down = async {
        let mut buffer = vec![0; 32 << 10];
        loop {
            let size = from_pod.read(&mut buffer).await?;
            let Some(part) = buffer.get(..size).filter(|part| !part.is_empty()) else { return to_client.shutdown().await };
            to_client.write_all(part).await?;
            count.fetch_add(1, Ordering::Relaxed);
        }
    };
    tokio::select! {
        ended = up => ended,
        ended = down => ended,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as Shared;

    use futures::{SinkExt, StreamExt};
    use kube::Config;
    use serde_json::{Value, json};
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    use super::*;

    /// What the API server has.
    struct State {
        pod: &'static str,
        allowed: bool,
    }

    fn pod(name: &str) -> Value {
        json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name}, "spec": {"containers": [{"name": "c", "ports": [{"name": "web", "containerPort": 8080}]}]},
            "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}})
    }

    fn answer(path: &str, state: &State) -> (u16, Value) {
        if path.contains("selfsubjectaccessreviews") {
            return (201, json!({"apiVersion": "authorization.k8s.io/v1", "kind": "SelfSubjectAccessReview", "spec": {}, "status": {"allowed": state.allowed}}));
        }
        if path.contains("/services/web") {
            return (200, json!({"apiVersion": "v1", "kind": "Service", "metadata": {"name": "web"}, "spec": {"selector": {"app": "web"}, "ports": [{"port": 80, "targetPort": "web"}]}}));
        }
        if path.contains("/pods?") {
            assert!(path.contains("app%3Dweb"), "{path}");
            return (200, json!({"apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": [pod(state.pod)]}));
        }
        if path.ends_with(&format!("/pods/{}", state.pod)) {
            return (200, pod(state.pod));
        }
        (404, json!({"apiVersion": "v1", "kind": "Status", "status": "Failure", "message": "not found", "reason": "NotFound", "code": 404}))
    }

    /// Answers `<pod>:<text>` to each text, and `end` with a lot of data and the end of the stream.
    async fn talk(stream: TcpStream, name: &str) {
        #[allow(clippy::result_large_err)]
        let protocol = |_: &Request, mut response: Response| {
            response.headers_mut().insert("sec-websocket-protocol", "v4.channel.k8s.io".parse().unwrap());
            Ok(response)
        };
        let mut socket = tokio_tungstenite::accept_hdr_async(stream, protocol).await.unwrap();
        for channel in [0, 1] {
            socket.send(Message::binary([[channel].as_slice(), &8080_u16.to_le_bytes()].concat())).await.unwrap();
        }
        while let Some(Ok(message)) = socket.next().await {
            let Message::Binary(bytes) = message else { return };
            let text = String::from_utf8(bytes[1..].to_vec()).unwrap();
            if text == "end" {
                // The client has already said that it sends no more.
                tokio::time::sleep(Duration::from_millis(100)).await;
                socket.send(Message::binary([b"\0".as_slice(), &vec![b'x'; 300_000]].concat())).await.unwrap();
                socket.close(None).await.unwrap();
                return;
            }
            socket.send(Message::binary(format!("\0{name}:{text}"))).await.unwrap();
        }
    }

    async fn api(mut stream: TcpStream, state: Arc<Shared<State>>) {
        let mut head = vec![0; 8192];
        let text = loop {
            let size = stream.peek(&mut head).await.unwrap();
            let text = String::from_utf8_lossy(&head[..size]).into_owned();
            if size == 0 || text.contains("\r\n\r\n") {
                break text;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let path = text.split(' ').nth(1).unwrap_or_default();
        let name = path.split("/pods/").nth(1).and_then(|rest| rest.strip_suffix("/portforward?&ports=8080").or(rest.strip_suffix("/portforward?ports=8080")));
        let own = state.lock().unwrap().pod;
        if name == Some(own) {
            return talk(stream, own).await;
        }
        let (status, body) = answer(path, &state.lock().unwrap());
        let body = body.to_string();
        // A close with unread bytes would cut the answer.
        _ = stream.read(&mut head).await;
        _ = stream.write_all(format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
    }

    async fn server(allowed: bool) -> (Connection, Arc<Shared<State>>) {
        let state = Arc::new(Shared::new(State { pod: "one", allowed }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}", listener.local_addr().unwrap()).parse().unwrap();
        let own = state.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(api(stream, own.clone()));
            }
        });
        (crate::connection::tests::connection(Client::try_from(Config::new(uri)).unwrap()), state)
    }

    fn wanted(kind: &str, name: &str, port: u16) -> Wanted {
        Wanted { namespace: "demo".into(), kind: kind.into(), name: name.into(), port, local: 0, addresses: "localhost".into() }
    }

    async fn ask(stream: &mut TcpStream, text: &str) -> String {
        stream.write_all(text.as_bytes()).await.unwrap();
        let mut buffer = vec![0; 100];
        let size = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer)).await.unwrap().unwrap();
        String::from_utf8(buffer[..size].to_vec()).unwrap()
    }

    #[test]
    fn a_service_gets_a_new_pod_and_a_new_connection() {
        RUNTIME.block_on(async {
            let (connection, state) = server(true).await;
            let mut forward = Forward::start(connection.clone(), wanted("Service", "web", 80)).await.unwrap().unwrap();
            let connect = || TcpStream::connect(("127.0.0.1", forward.port));
            let mut first = connect().await.unwrap();
            assert_eq!(ask(&mut first, "a").await, "one:a");
            assert_eq!(ask(&mut first, "b").await, "one:b");

            // The answer is whole when the client says first that it sends no more.
            let mut half = connect().await.unwrap();
            half.write_all(b"end").await.unwrap();
            half.shutdown().await.unwrap();
            let mut all = Vec::new();
            tokio::time::timeout(Duration::from_secs(5), half.read_to_end(&mut all)).await.unwrap().unwrap();
            assert_eq!(all.len(), 300_000);

            state.lock().unwrap().pod = "two";
            assert_eq!(ask(&mut connect().await.unwrap(), "c").await, "two:c");

            // A lost connection ends the streams, and not the forward.
            let mut open = connect().await.unwrap();
            assert_eq!(ask(&mut open, "d").await, "two:d");
            connection.close();
            assert_eq!(tokio::time::timeout(Duration::from_secs(5), open.read(&mut [0; 9])).await.unwrap().unwrap_or(0), 0);
            assert!(forward.is_running() && !forward.is_kubectl());

            let port = forward.port;
            drop(forward);
            // The next forward can have the same port at once.
            let (connection, _) = server(true).await;
            let again = Wanted { local: port, ..wanted("Pod", "one", 8080) };
            let forward = Forward::start(connection.clone(), again.clone()).await.unwrap().unwrap();
            assert_eq!(forward.port, port);
            let busy = Forward::start(connection, again).await.err().unwrap().to_string();
            assert!(busy.contains("unable to listen on 127.0.0.1"), "{busy}");
        });
    }

    #[test]
    fn a_forward_ends_with_its_pod() {
        RUNTIME.block_on(async {
            let (connection, state) = server(true).await;
            let mut forward = Forward::start(connection.clone(), wanted("Pod", "one", 8080)).await.unwrap().unwrap();
            state.lock().unwrap().pod = "two";
            let mut stream = TcpStream::connect(("127.0.0.1", forward.port)).await.unwrap();
            assert_eq!(tokio::time::timeout(Duration::from_secs(5), stream.read(&mut [0; 9])).await.unwrap().unwrap_or(0), 0);
            for _ in 0..100 {
                if !forward.is_running() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(!forward.is_running());
            assert!(matches!(Forward::start(connection, wanted("Pod", "one", 8080)).await, Err(Error::Gone(_))));
            // An old role allows only the request of kubectl.
            let (connection, _) = server(false).await;
            assert!(Forward::start(connection, wanted("Pod", "one", 8080)).await.unwrap().is_none());
        });
    }

    #[test]
    fn ports_of_a_service() {
        let service = |spec: Value| serde_json::from_value::<Service>(json!({"spec": spec})).unwrap();
        let pod: Pod = serde_json::from_value(pod("one")).unwrap();
        let ports = json!([{"port": 80, "targetPort": "web"}, {"port": 81, "targetPort": 9000}, {"port": 82}, {"port": 83, "targetPort": "other"}]);
        let normal = service(json!({"ports": ports}));
        assert_eq!([80, 81, 82].map(|p| pod_port(&normal, &pod, p).unwrap()), [8080, 9000, 82]);
        assert!(pod_port(&normal, &pod, 83).is_err() && pod_port(&normal, &pod, 84).is_err());
        assert_eq!(pod_port(&service(json!({"clusterIP": "None", "ports": ports})), &pod, 80).unwrap(), 80);
    }

    #[test]
    fn addresses_to_listen_on() {
        let v4 = |text: &str| (text.parse::<IpAddr>().unwrap(), false);
        assert_eq!(addresses("localhost, 10.0.0.1,").unwrap(), [v4("127.0.0.1"), ("::1".parse().unwrap(), true), v4("10.0.0.1")]);
        assert!(addresses("example.com").is_err());
    }
}
