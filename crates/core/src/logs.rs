//! The logs of one container, or of the pods of a workload merged by time.

use std::time::Duration;

use futures::channel::mpsc;
use futures::io::AsyncBufRead;
use futures::{AsyncBufReadExt, SinkExt, StreamExt};
use jiff::Timestamp;
use k8s_openapi::api::core::v1::Pod;
use kube::api::LogParams;
use kube::{Api, Client};
use tokio::io::AsyncWriteExt;

use crate::json::Json;
use crate::watch::{Subscription, subscribe};
use crate::{Result, cluster::timed};

/// Freelens keeps as many lines in a tab.
pub const MAX_LINES: usize = 100_000;
/// The first request asks for these, and "load more" for as many again.
pub const PAGE: i64 = 500;
/// The rest of a longer line is dropped.
const MAX_LINE: usize = 64 << 10;
const BATCH: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub time: Timestamp,
    /// Index in the list of sources.
    pub source: u16,
    pub text: Box<str>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub pod: String,
    pub container: String,
}

impl Line {
    /// The time as the log shows it, in the time zone of this computer.
    pub fn stamp(&self) -> String {
        self.time.to_zoned(jiff::tz::TimeZone::system()).strftime("%Y-%m-%dT%H:%M:%S%.3f%:z").to_string()
    }
}

/// `web-2026-01-02T03-04-05-678Z.log`
pub fn file_name(prefix: &str) -> String {
    format!("{prefix}-{}.log", Timestamp::now().strftime("%Y-%m-%dT%H-%M-%S-%3fZ"))
}

pub enum Update {
    Lines(Vec<Line>),
    /// The first lines of all sources are here.
    Loaded,
    /// The log of a source cannot be read now. k8r tries again.
    Failed(u16, String),
}

/// Reads the last `tail` lines of each source and follows them. `previous` reads the container before the last restart.
pub fn follow(client: Client, namespace: &str, sources: Vec<Source>, tail: i64, previous: bool) -> Subscription<Update> {
    let pods: Api<Pod> = Api::namespaced(client, namespace);
    subscribe(move |mut out| async move {
        let (sender, mut lines) = mpsc::channel(1024);
        let count = sources.len();
        let mut readers = futures::stream::FuturesUnordered::new();
        for (index, source) in sources.into_iter().enumerate() {
            readers.push(read(pods.clone(), index as u16, source, tail, previous, sender.clone()));
        }
        drop(sender);
        let gather = async move {
            let (mut batch, mut loaded) = (Vec::new(), 0);
            loop {
                let next = if batch.is_empty() { Ok(lines.next().await) } else { tokio::time::timeout(BATCH, lines.next()).await };
                let update = match next {
                    Ok(Some(Item::Line(line))) if batch.len() < 5000 => {
                        batch.push(line);
                        continue;
                    }
                    Ok(None) => {
                        // Nothing follows, so an error here changes nothing.
                        let _ = out.send(Update::Lines(batch)).await;
                        return;
                    }
                    Ok(Some(Item::Line(line))) => Update::Lines(std::mem::replace(&mut batch, vec![line])),
                    Ok(Some(Item::Loaded)) => {
                        loaded += 1;
                        if loaded != count {
                            continue;
                        }
                        if out.send(Update::Lines(std::mem::take(&mut batch))).await.is_err() {
                            return;
                        }
                        Update::Loaded
                    }
                    Ok(Some(Item::Failed(source, text))) => Update::Failed(source, text),
                    Err(_) => Update::Lines(std::mem::take(&mut batch)),
                };
                if out.send(update).await.is_err() {
                    return;
                }
            }
        };
        tokio::join!(gather, async { while readers.next().await.is_some() {} });
    })
}

enum Item {
    Line(Line),
    Loaded,
    Failed(u16, String),
}

async fn read(pods: Api<Pod>, index: u16, source: Source, tail: i64, previous: bool, mut out: mpsc::Sender<Item>) {
    // The last line and how many lines had its time. A new request starts at that time and gives them again.
    let mut last: Option<(Timestamp, usize)> = None;
    let mut loaded = false;
    loop {
        let params = LogParams {
            container: Some(source.container.clone()).filter(|c| !c.is_empty()),
            follow: !previous,
            previous,
            timestamps: true,
            tail_lines: last.is_none().then_some(tail),
            // The API server cuts this to seconds, so more lines than needed come.
            since_time: last.map(|(time, _)| time),
            ..Default::default()
        };
        match pods.log_stream(&source.pod, &params).await {
            Err(error) => {
                if out.send(Item::Failed(index, crate::Error::from(error).to_string())).await.is_err() {
                    return;
                }
            }
            Ok(stream) => {
                let mut stream = std::pin::pin!(stream);
                let mut skip = last.map_or(0, |(_, n)| n);
                let since = last.map(|(time, _)| time);
                let mut part = Vec::new();
                loop {
                    let next = read_line(&mut stream, &mut part);
                    // The API does not say where the old lines end. A pause of the stream is the end of them.
                    let text = if loaded {
                        next.await
                    } else {
                        match tokio::time::timeout(BATCH * 3, next).await {
                            Ok(text) => text,
                            Err(_) => {
                                loaded = true;
                                if out.send(Item::Loaded).await.is_err() {
                                    return;
                                }
                                continue;
                            }
                        }
                    };
                    let Some(text) = text else { break };
                    // A message of the kubelet itself has no time.
                    let (time, text) = split(&text).unwrap_or_else(|| (last.map_or_else(Timestamp::now, |(time, _)| time), &text));
                    if since.is_some_and(|s| time < s) {
                        continue;
                    }
                    if since == Some(time) && skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    last = match last {
                        Some((t, n)) if t == time => Some((t, n + 1)),
                        _ => Some((time, 1)),
                    };
                    if out.send(Item::Line(Line { time, source: index, text: text.into() })).await.is_err() {
                        return;
                    }
                }
            }
        }
        if !loaded {
            loaded = true;
            if out.send(Item::Loaded).await.is_err() {
                return;
            }
        }
        if previous {
            return;
        }
        // The container ended, is not started yet, or the connection was lost.
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// `None` at the end of the stream or after an error of the connection.
/// `line` keeps the start of a line when the caller stops waiting.
async fn read_line(stream: &mut (impl AsyncBufRead + Unpin), line: &mut Vec<u8>) -> Option<String> {
    loop {
        let part = stream.fill_buf().await.ok()?;
        if part.is_empty() {
            return (!line.is_empty()).then(|| String::from_utf8_lossy(&std::mem::take(line)).into_owned());
        }
        let end = part.iter().position(|b| *b == b'\n');
        let text = &part[..end.unwrap_or(part.len())];
        line.extend_from_slice(&text[..text.len().min(MAX_LINE.saturating_sub(line.len()))]);
        let used = end.map_or(part.len(), |n| n + 1);
        stream.consume_unpin(used);
        if end.is_some() {
            return Some(String::from_utf8_lossy(&std::mem::take(line)).trim_end_matches('\r').to_owned());
        }
    }
}

fn split(line: &str) -> Option<(Timestamp, &str)> {
    let (time, text) = line.split_once(' ').unwrap_or((line, ""));
    Some((time.parse().ok()?, text))
}

/// Puts new lines in their place by time and keeps the newest ones. Returns how many old lines went away at the top.
pub fn merge(lines: &mut Vec<Line>, mut new: Vec<Line>) -> usize {
    new.sort_by_key(|l| l.time);
    let Some(first) = new.first() else { return 0 };
    let start = lines.partition_point(|l| l.time <= first.time);
    let sorted = start == lines.len();
    lines.append(&mut new);
    if !sorted && let Some(tail) = lines.get_mut(start..) {
        tail.sort_by_key(|l| l.time);
    }
    let extra = lines.len().saturating_sub(MAX_LINES);
    lines.drain(..extra);
    extra
}

/// Writes the whole log of each source to a file. The text of several pods is tagged with the pod.
pub async fn save(client: Client, namespace: &str, sources: &[Source], previous: bool, timestamps: bool, path: &std::path::Path) -> Result<()> {
    let pods: Api<Pod> = Api::namespaced(client, namespace);
    let mut file = tokio::io::BufWriter::new(tokio::fs::File::create(path).await?);
    for source in sources {
        let params = LogParams { container: Some(source.container.clone()).filter(|c| !c.is_empty()), previous, timestamps, ..Default::default() };
        let mut stream = std::pin::pin!(timed(pods.log_stream(&source.pod, &params)).await?);
        let mut part = Vec::new();
        while let Some(line) = read_line(&mut stream, &mut part).await {
            let tag = if sources.len() > 1 { format!("[{}] ", source.pod) } else { String::new() };
            file.write_all(format!("{tag}{line}\n").as_bytes()).await?;
        }
    }
    file.flush().await?;
    Ok(())
}

/// The container that `kubectl` takes: the one of the annotation, else the first.
pub fn default_container<'a>(pod: &serde_json::Value, names: &[&'a str]) -> Option<&'a str> {
    let wanted = pod.str("/metadata/annotations/kubectl.kubernetes.io~1default-container");
    names.iter().find(|n| **n == wanted).or(names.first()).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(second: i64, text: &str) -> Line {
        Line { time: Timestamp::from_second(second).unwrap(), source: 0, text: text.into() }
    }

    #[test]
    fn lines_go_to_their_time() {
        let mut lines = Vec::new();
        merge(&mut lines, vec![line(3, "c"), line(1, "a")]);
        merge(&mut lines, vec![line(2, "b"), line(3, "d"), line(4, "e")]);
        merge(&mut lines, vec![]);
        assert_eq!(lines.iter().map(|l| &*l.text).collect::<String>(), "abcde");
        let gone = merge(&mut lines, (5..5 + MAX_LINES as i64).map(|i| line(i, "x")).collect());
        assert_eq!((gone, lines.len(), lines[0].time.as_second()), (5, MAX_LINES, 5));
    }

    #[test]
    fn lines_of_a_stream() {
        futures::executor::block_on(async {
            let long = "x".repeat(MAX_LINE + 10);
            let text = format!("one\r\n\n{long}\nlast \u{e9}");
            let mut stream = futures::io::BufReader::with_capacity(7, text.as_bytes());
            let mut part = Vec::new();
            assert_eq!(read_line(&mut stream, &mut part).await.unwrap(), "one");
            assert_eq!(read_line(&mut stream, &mut part).await.unwrap(), "");
            assert_eq!(read_line(&mut stream, &mut part).await.unwrap().len(), MAX_LINE);
            assert_eq!(read_line(&mut stream, &mut part).await.unwrap(), "last \u{e9}");
            assert_eq!(read_line(&mut stream, &mut part).await, None);
        });
        assert_eq!(split("2026-12-26T18:43:44.5Z a b").unwrap().1, "a b");
        assert_eq!(split("2026-12-26T18:43:44.5Z").unwrap().1, "");
        assert!(split("unable to retrieve logs").is_none());
    }

    #[test]
    fn container_of_a_pod() {
        let pod = serde_json::json!({"metadata": {"annotations": {"kubectl.kubernetes.io/default-container": "b"}}});
        assert_eq!(default_container(&pod, &["a", "b"]), Some("b"));
        assert_eq!(default_container(&pod, &["a"]), Some("a"));
        assert_eq!(default_container(&pod, &[]), None);
    }
}
