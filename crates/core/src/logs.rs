//! The logs of one container, or of the pods of a workload merged by time.

use std::path::Path;
use std::time::Duration;

use futures::channel::mpsc;
use futures::io::AsyncBufRead;
use futures::{AsyncBufReadExt, SinkExt, StreamExt};
use jiff::Timestamp;
use k8s_openapi::api::core::v1::Pod;
use kube::api::LogParams;
use kube::{Api, Client};
use tokio::io::AsyncWriteExt;
use tokio::time::Instant;

use crate::json::Json;
use crate::watch::{Subscription, subscribe};
use crate::{Error, Result, cluster::timed};

/// Freelens keeps as many lines in a tab.
pub const MAX_LINES: usize = 100_000;
/// The most text of all lines in a tab. A long line can have 64 KiB, so the number of lines alone is no limit.
const MAX_BYTES: usize = 64 << 20;
/// The first request asks for these, and "load more" for as many again.
pub const PAGE: i64 = 500;
/// The rest of a longer line is not on the screen.
const MAX_LINE: usize = 64 << 10;
const BATCH: Duration = Duration::from_millis(100);
/// The first lines are on the screen after this time, also when the container never stops to write.
const LOAD: Duration = Duration::from_secs(3);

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
        self.time.to_zoned(crate::format::zone()).strftime("%Y-%m-%dT%H:%M:%S%.3f%:z").to_string()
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
    /// The log of a source cannot be read now. Rens tries again.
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
            // When the first line of the batch must be on the screen.
            let mut end = Instant::now();
            loop {
                let next = if batch.is_empty() {
                    Ok(lines.next().await)
                } else if batch.len() >= 5000 || Instant::now() >= end {
                    // `timeout_at` alone does not end when each line is ready at once.
                    Err(())
                } else {
                    tokio::time::timeout_at(end, lines.next()).await.map_err(drop)
                };
                let update = match next {
                    Ok(Some(Item::Line(line))) => {
                        if batch.is_empty() {
                            end = Instant::now() + BATCH;
                        }
                        batch.push(line);
                        continue;
                    }
                    Ok(None) => {
                        // Nothing follows, so an error here changes nothing.
                        let _ = out.send(Update::Lines(batch)).await;
                        return;
                    }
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
                    Ok(Some(Item::Failed(source, text))) => {
                        // Lines after an error mean that the log works again, so the lines before it go first.
                        if !batch.is_empty() && out.send(Update::Lines(std::mem::take(&mut batch))).await.is_err() {
                            return;
                        }
                        Update::Failed(source, text)
                    }
                    Err(()) => Update::Lines(std::mem::take(&mut batch)),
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
                let (start, mut count) = (Instant::now(), 0);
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
                    let text = match text {
                        Ok(Some(text)) => text,
                        Ok(None) => break,
                        Err(error) => {
                            // A followed log goes on with a new request.
                            if previous && out.send(Item::Failed(index, format!("The log is not complete: {error}"))).await.is_err() {
                                return;
                            }
                            break;
                        }
                    };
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
                    count += 1;
                    if !loaded && (count >= tail || start.elapsed() > LOAD) {
                        loaded = true;
                        if out.send(Item::Loaded).await.is_err() {
                            return;
                        }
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

/// `None` at the end of the stream.
/// `line` keeps the start of a line when the caller stops waiting.
async fn read_line(stream: &mut (impl AsyncBufRead + Unpin), line: &mut Vec<u8>) -> std::io::Result<Option<String>> {
    loop {
        let part = stream.fill_buf().await?;
        if part.is_empty() {
            return Ok((!line.is_empty()).then(|| String::from_utf8_lossy(&std::mem::take(line)).into_owned()));
        }
        let end = part.iter().position(|b| *b == b'\n');
        let text = &part[..end.unwrap_or(part.len())];
        line.extend_from_slice(&text[..text.len().min(MAX_LINE.saturating_sub(line.len()))]);
        let used = end.map_or(part.len(), |n| n + 1);
        stream.consume_unpin(used);
        if end.is_some() {
            return Ok(Some(String::from_utf8_lossy(&std::mem::take(line)).trim_end_matches('\r').to_owned()));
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
    let mut bytes = 0;
    let fits = |line: &&Line| {
        bytes += line.text.len();
        bytes <= MAX_BYTES
    };
    let extra = lines.len() - lines.iter().rev().take(MAX_LINES).take_while(fits).count();
    lines.drain(..extra);
    extra
}

/// Writes the whole log of each source to a file. The text of several pods is tagged with the pod.
/// After an error the file at `path` is as it was before.
pub async fn save(client: Client, namespace: &str, sources: &[Source], previous: bool, timestamps: bool, path: &Path) -> Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}.part", std::process::id()));
    let part = path.with_file_name(name);
    let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&part).await?;
    let written = async {
        write_all(Api::namespaced(client, namespace), sources, previous, timestamps, &mut file).await?;
        file.sync_all().await?;
        Ok(tokio::fs::rename(&part, path).await?)
    };
    let written = written.await;
    if written.is_err() {
        // The first error is the useful one.
        let _ = tokio::fs::remove_file(&part).await;
    }
    written
}

async fn write_all(pods: Api<Pod>, sources: &[Source], previous: bool, timestamps: bool, file: &mut tokio::fs::File) -> Result<()> {
    let mut file = tokio::io::BufWriter::new(file);
    for source in sources {
        let params = LogParams { container: Some(source.container.clone()).filter(|c| !c.is_empty()), previous, timestamps, ..Default::default() };
        let mut stream = std::pin::pin!(timed(pods.log_stream(&source.pod, &params)).await?);
        let tag = if sources.len() > 1 { format!("[{}] ", source.pod) } else { String::new() };
        let mut is_start = true;
        loop {
            let part = stream.fill_buf().await.map_err(|e| Error::Kube(format!("the log of {} is not complete: {e}", source.pod)))?;
            if part.is_empty() {
                break;
            }
            for piece in part.split_inclusive(|b| *b == b'\n') {
                if is_start {
                    file.write_all(tag.as_bytes()).await?;
                }
                file.write_all(piece).await?;
                is_start = piece.ends_with(b"\n");
            }
            let used = part.len();
            stream.consume_unpin(used);
        }
        if !is_start {
            file.write_all(b"\n").await?;
        }
    }
    Ok(file.flush().await?)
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
    fn long_lines_have_a_limit_of_their_own() {
        let mut lines = Vec::new();
        let long = "x".repeat(MAX_LINE);
        let fit = MAX_BYTES / MAX_LINE;
        merge(&mut lines, (0..fit as i64).map(|i| line(i, &long)).collect());
        assert_eq!(merge(&mut lines, vec![line(fit as i64, "end")]), 1);
        assert_eq!((lines.len(), &*lines[fit - 1].text), (fit, "end"));
    }

    #[test]
    fn lines_of_a_stream() {
        futures::executor::block_on(async {
            let long = "x".repeat(MAX_LINE + 10);
            let text = format!("one\r\n\n{long}\nlast \u{e9}");
            let mut stream = futures::io::BufReader::with_capacity(7, text.as_bytes());
            let mut part = Vec::new();
            assert_eq!(read_line(&mut stream, &mut part).await.unwrap().unwrap(), "one");
            assert_eq!(read_line(&mut stream, &mut part).await.unwrap().unwrap(), "");
            assert_eq!(read_line(&mut stream, &mut part).await.unwrap().unwrap().len(), MAX_LINE);
            assert_eq!(read_line(&mut stream, &mut part).await.unwrap().unwrap(), "last \u{e9}");
            assert_eq!(read_line(&mut stream, &mut part).await.unwrap(), None);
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

    fn log_line(i: usize) -> kube::Result<String> {
        Ok(format!("2026-01-01T00:00:{:02}.{:03}Z line {i}\n", i / 1000, i % 1000))
    }

    fn source(pod: &str) -> Source {
        Source { pod: pod.into(), container: String::new() }
    }

    /// The updates until `end` accepts one, and the time that they took.
    fn updates(server: Client, tail: i64, end: impl Fn(&Update) -> bool) -> (Vec<Update>, Duration) {
        crate::cluster::RUNTIME.block_on(async {
            let start = Instant::now();
            let mut log = follow(server, "ns", vec![source("p")], tail, false);
            let mut all = Vec::new();
            while let Some(update) = log.updates.next().await {
                let is_end = end(&update);
                all.push(update);
                if is_end {
                    break;
                }
            }
            (all, start.elapsed())
        })
    }

    fn count(all: &[Update]) -> usize {
        all.iter().map(|u| if let Update::Lines(lines) = u { lines.len() } else { 0 }).sum()
    }

    #[test]
    fn a_log_without_a_pause() {
        // A line each 50 ms: the first ones do not wait for the end.
        let slow = || crate::connection::tests::server(|_| futures::stream::iter(0..).then(|i| async move { tokio::time::sleep(Duration::from_millis(50)).await; log_line(i) }).boxed());
        let (_, time) = updates(slow(), 500, |u| matches!(u, Update::Lines(lines) if !lines.is_empty()));
        assert!(time < Duration::from_millis(600), "{time:?}");
        let (_, time) = updates(slow(), 500, |u| matches!(u, Update::Loaded));
        assert!(time > LOAD && time < LOAD * 2, "{time:?}");
        // Each line is ready at once.
        let fast = crate::connection::tests::server(|_| futures::stream::iter((0..).map(|i| log_line(i % 60_000))).boxed());
        let (all, _) = updates(fast, 500, |u| matches!(u, Update::Loaded));
        assert!((500..20_000).contains(&count(&all)), "{}", count(&all));
    }

    #[test]
    fn a_saved_log_is_complete_or_not_there() {
        let dir = crate::files::tests::TempDir::new("logs");
        let path = dir.0.join("a.log");
        let long = "x".repeat(MAX_LINE * 2);
        let text = format!("one\n{long}\nlast");
        let good = {
            let text = text.clone();
            crate::connection::tests::server(move |_| futures::stream::iter(text.as_bytes().chunks(1000).map(|c| Ok(String::from_utf8(c.to_vec()).unwrap())).collect::<Vec<_>>()).boxed())
        };
        let broken = crate::connection::tests::server(|_| futures::stream::iter([Ok("one\n".to_owned()), Err(kube::Error::Service("lost".into()))]).boxed());
        crate::cluster::RUNTIME.block_on(async {
            save(good.clone(), "ns", &[source("p")], false, false, &path).await.unwrap();
            assert!(std::fs::read_to_string(&path).unwrap() == format!("{text}\n"));
            assert!(save(broken, "ns", &[source("p")], false, false, &path).await.unwrap_err().to_string().contains("not complete"));
            assert!(std::fs::read_to_string(&path).unwrap() == format!("{text}\n"));
            save(good, "ns", &[source("p"), source("q")], false, false, &path).await.unwrap();
            assert!(std::fs::read_to_string(&path).unwrap() == format!("[p] one\n[p] {long}\n[p] last\n[q] one\n[q] {long}\n[q] last\n"));
        });
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn the_error_of_an_old_log_comes_last() {
        let broken = crate::connection::tests::server(|_| futures::stream::iter([log_line(1), Err(kube::Error::Service("lost".into()))]).boxed());
        let all: Vec<_> = crate::cluster::RUNTIME.block_on(follow(broken, "ns", vec![source("p")], 500, true).updates.by_ref().collect());
        let failed = all.iter().position(|u| matches!(u, Update::Failed(_, text) if text.contains("not complete"))).unwrap();
        assert_eq!((count(&all[..failed]), count(&all[failed..])), (1, 0));
    }
}
