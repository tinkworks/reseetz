//! What reseetz keeps, logs and shows of an exchange never holds a secret from it (docs/erk.md).
//!
//! Generated exchanges go through the real proxy with a made-up secret in one of the places an exchange
//! has, wrapped in JSON, clipped, escaped and split over events as real traffic is. Then every output is
//! searched for a piece of it: the log at `TRACE`, `Debug` output, the receipt, and the redacted
//! receipt. A stand-in for erk finds the secret only where erk would, so that a text view that
//! shows it wrongly fails here; `RESEETZ_ERK` names a real erk to use instead.
//!
//! Its own test binary with a single test: it installs the process's one log subscriber.

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::response::Response;
use bytes::Bytes;
use futures_util::StreamExt as _;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::{TokioExecutor, TokioIo};
use reseetz_client::TokioSleeper;
use reseetz_core::clock::System;
use reseetz_core::wait::{Budget, until};
use reseetz_receipt::redact::{Opening, RedactError, Slot, View, apply, part_source, path_source, path_view, text_view};
use reseetz_receipt::{Receipt, SALT_LEN};
use reseetz_server::capture::{Capture, CaptureStore, Capturer};
use reseetz_server::cut::cut_bodies;
use reseetz_server::proxy::{self, Upstream};
use reseetz_server::signing::ReceiptSigner;
use reseetz_server::{ServeOptions, serve, serve_proxy};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tear_pbt::prelude::*;
use tear_pbt::property;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

/// The shortest piece of a secret that counts as a leak: what the contract promises for a clipped repeat.
const PIECE: usize = 16;

/// Choices read off generated numbers; past their end every choice is the first one.
struct Choices(std::vec::IntoIter<u64>);

impl Choices {
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.0.next().unwrap_or(0)).unwrap_or(0) % n.max(1)
    }

    fn yes(&mut self) -> bool {
        self.below(2) == 1
    }

    fn word(&mut self, len: usize) -> String {
        const LETTERS: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        // Never one letter over and over: that is no secret, and the contract does not look for it.
        (0..len).map(|i| char::from(LETTERS[(self.below(LETTERS.len()) + i * 7) % LETTERS.len()])).collect()
    }

    /// A position in `text`, on a character boundary.
    fn cut(&mut self, text: &str) -> usize {
        let mut at = self.below(text.len() + 1);
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }
}

/// A text with the secret, and what has to stay around it for erk to know it, in the middle.
#[derive(Clone)]
struct Text {
    before: String,
    core: String,
    after: String,
}

impl Text {
    fn whole(&self) -> String {
        format!("{}{}{}", self.before, self.core, self.after)
    }

    /// The text as a string inside a JSON object.
    fn in_json(&self, unicode: bool) -> Text {
        let quoted = |s: &str| {
            let s = serde_json::to_string(s).expect("a string");
            s[1..s.len() - 1].to_owned()
        };
        let mut core = quoted(&self.core);
        if unicode && let Some(at) = core.rfind(|c: char| c.is_ascii_alphanumeric()) {
            let escaped = format!("\\u{:04x}", u32::from(core.as_bytes()[at]));
            core.replace_range(at..=at, &escaped);
        }
        Text {
            before: format!(r#"{{"exit":0,"out":"{}"#, quoted(&self.before)),
            core,
            after: format!(r#"{}","cwd":"/tmp/é"}}"#, quoted(&self.after)),
        }
    }
}

fn wrapped(c: &mut Choices, mut text: Text) -> String {
    for _ in 0..c.below(4) {
        let unicode = c.yes();
        text = text.in_json(unicode);
        if c.yes() {
            let at = c.cut(&text.before);
            text.before = text.before[at..].to_owned();
        }
        if c.yes() {
            let at = c.cut(&text.after);
            text.after = text.after[..at].to_owned();
        }
        if c.yes() {
            text.before = format!("5\" wide {}", text.before);
        }
    }
    text.whole()
}

/// Where the secret is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    System,
    Message,
    Block,
    ToolInput,
    ToolInputKey,
    ToolResult,
    Response,
    ResponseToolInput,
    ErrorResponse,
    PlainRequest,
    Path,
    Query,
    RequestHeader,
    ResponseHeader,
}

impl Place {
    fn in_body(self) -> bool {
        !matches!(self, Place::Path | Place::Query | Place::RequestHeader | Place::ResponseHeader)
    }
}

const PLACES: &[Place] = &[
    Place::System,
    Place::Message,
    Place::Block,
    Place::ToolInput,
    Place::ToolInputKey,
    Place::ToolResult,
    Place::Response,
    Place::ResponseToolInput,
    Place::ErrorResponse,
    Place::PlainRequest,
    Place::Path,
    Place::Query,
    Place::RequestHeader,
    Place::ResponseHeader,
];

/// What the provider answers.
#[derive(Clone, Default)]
struct Answer {
    status: u16,
    header: String,
    frames: Vec<Bytes>,
    /// The connection breaks after the frames.
    breaks: bool,
}

/// The events that stream `rest` as block `index`, a few characters each, and the block's end.
fn deltas(c: &mut Choices, index: u32, kind: &str, field: &str, mut rest: &str) -> Vec<String> {
    let mut events = Vec::new();
    while let Some(first) = rest.chars().next() {
        let at = c.cut(rest.get(..12).unwrap_or(rest)).max(first.len_utf8());
        let (delta, tail) = rest.split_at(at);
        events.push(serde_json::json!({"type": "content_block_delta", "index": index, "delta": {"type": kind, field: delta}}).to_string());
        rest = tail;
    }
    events.push(serde_json::json!({"type": "content_block_stop", "index": index}).to_string());
    events
}

struct Exchange {
    secret: String,
    place: Place,
    uri: String,
    header: String,
    request: Vec<u8>,
    answer: Answer,
    h2: bool,
    /// The bytes of a body are not text: nothing can be redacted, so nothing may be shown.
    unreadable: bool,
}

fn exchange(c: &mut Choices) -> Exchange {
    let place = PLACES[c.below(PLACES.len())];
    // Nothing in a path says that a word is a password, so there it is a token.
    let (secret, text) = if c.yes() && place != Place::Path {
        let secret = format!("Pw{}7", c.word(20));
        let core = format!("\npassword: {secret}");
        (secret, Text { before: "db:".into(), core, after: "\n  host: a \\ b".into() })
    } else {
        let secret = format!("ghp_{}", c.word(36));
        let before = ["use ", "a\n", "a\t", "say \""][c.below(4)].to_owned();
        (secret.clone(), Text { before, core: secret, after: "\" now\nthen \\ go".into() })
    };
    let found = wrapped(c, text);
    // The same secret again, clipped and with nothing around it that tells what it is.
    let from = c.below(secret.len() - PIECE + 1);
    let to = from + PIECE + c.below(secret.len() - PIECE - from + 1);
    let again = wrapped(c, Text { before: "... ".into(), core: secret[from..to].to_owned(), after: " ...".into() });
    let at = |p: Place, other: &str| if place == p { found.clone() } else { other.to_owned() };
    let in_body = place.in_body();
    let repeat = |here: bool| if in_body && here { again.clone() } else { "fine".to_owned() };
    let (mine, theirs) = (c.yes(), c.yes());

    let key = at(Place::ToolInputKey, "command");
    let request = serde_json::json!({
        "model": "m",
        "system": at(Place::System, "be brief"),
        "messages": [
            {"role": "user", "content": at(Place::Message, "hi")},
            {"role": "user", "content": [{"type": "text", "text": at(Place::Block, "run it")}]},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "sh", "input": {key: at(Place::ToolInput, "ls")}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": at(Place::ToolResult, "ok")}]},
            {"role": "user", "content": repeat(mine)},
        ],
    });
    let mut request = if place == Place::PlainRequest { found.clone().into_bytes() } else { request.to_string().into_bytes() };

    let said = at(Place::Response, &repeat(theirs));
    let input = serde_json::json!({"command": at(Place::ResponseToolInput, "ls")}).to_string();
    let mut answer = Answer { status: 200, header: "none".into(), ..Answer::default() };
    if place == Place::ErrorResponse {
        answer.status = 400;
        answer.frames.push(serde_json::json!({"type": "error", "error": {"message": found}}).to_string().into());
    } else if c.yes() {
        let line_end = if c.yes() { "\r\n" } else { "\n" };
        let mut events = vec![r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#.to_owned()];
        events.extend(deltas(c, 0, "text_delta", "text", &said));
        events.push(
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t2","name":"sh","input":{}}}"#.to_owned(),
        );
        events.extend(deltas(c, 1, "input_json_delta", "partial_json", &input));
        let stream: String = events.iter().fold(String::new(), |mut out, e| {
            let _ = write!(out, "event: e{line_end}data: {e}{line_end}{line_end}");
            out
        });
        // Frames end anywhere, inside a token too.
        let size = c.below(300) + 20;
        answer.frames = stream.as_bytes().chunks(size).map(Bytes::copy_from_slice).collect();
        answer.breaks = c.yes();
    } else {
        let body = serde_json::json!({"content": [
            {"type": "text", "text": said},
            {"type": "tool_use", "id": "t2", "name": "sh", "input": serde_json::from_str::<serde_json::Value>(&input).expect("json")},
        ]});
        answer.frames.push(body.to_string().into());
    }
    // One body in eight is not text: cut inside a character, UTF-16, or a compressed one's first bytes.
    let unreadable = in_body && c.below(8) == 7;
    if unreadable {
        match c.below(3) {
            0 => request.push(0xc3),
            1 => request = request.iter().flat_map(|b| [*b, 0]).collect(),
            _ => request.splice(0..0, [0x1f, 0x8b, 8]).for_each(drop),
        }
    }
    if place == Place::ResponseHeader {
        answer.header.clone_from(&secret);
    }
    Exchange {
        uri: match place {
            Place::Path => format!("/v1/files/{secret}"),
            Place::Query => format!("/v1/messages?key={secret}"),
            _ => "/v1/messages".to_owned(),
        },
        header: if place == Place::RequestHeader { secret.clone() } else { "none".to_owned() },
        secret,
        place,
        request,
        answer,
        h2: c.yes(),
        unreadable,
    }
}

/// Every reading of `text` a person could make: as it is, with its escapes undone, and with the pieces of a
/// stream put together. Written apart from the code under test, and cruder.
fn readings(text: &str) -> Vec<String> {
    let mut out = vec![text.to_owned()];
    let mut joined = String::new();
    for data in text.lines().filter_map(|l| l.strip_prefix("data: ")) {
        if let Ok(event) = serde_json::from_str::<serde_json::Value>(data) {
            for field in ["text", "partial_json"] {
                joined.push_str(event["delta"][field].as_str().unwrap_or_default());
            }
        }
    }
    out.push(joined);
    for start in 0..2 {
        let mut plain = out[start].clone();
        for code in 0x20u8..0x7f {
            plain = plain.replace(&format!("u{code:04x}"), &char::from(code).to_string());
        }
        out.push(plain.replace('\\', ""));
    }
    out
}

fn leaks(output: &str, secret: &str) -> bool {
    let readings = readings(output);
    (0..=secret.len() - PIECE).any(|at| readings.iter().any(|r| r.contains(&secret[at..at + PIECE])))
}

/// The two rules of erk's these secrets need: a token at a word's start, and a yaml password on a line of
/// its own, which ends where the word does.
fn stand_in(text: &str) -> Vec<(usize, usize)> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut spans = Vec::new();
    for (at, _) in text.match_indices("ghp_") {
        let len = text[at..].find(|c| !word(c)).unwrap_or(text.len() - at);
        if len == 40 && !text[..at].ends_with(word) {
            spans.push((at, at + len));
        }
    }
    let mut line_start = 0;
    for line in text.split_inclusive('\n') {
        if let Some(value) = line.trim_start().strip_prefix("password: ") {
            let at = line_start + line.len() - value.len();
            let len = value.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(value.len());
            if len >= 8 {
                spans.push((at, at + len));
            }
        }
        line_start += line.len();
    }
    spans.sort_unstable();
    spans
}

fn report(source: &str, text: &str, scratch: &Path) -> String {
    let Some(erk) = std::env::var_os("RESEETZ_ERK") else {
        let findings: Vec<String> =
            stand_in(text).iter().map(|(s, e)| format!(r#"{{"kind":"k","placeholder":"p","start":{s},"end":{e}}}"#)).collect();
        return format!(r#"{{"version":1,"source":"{source}","findings":[{}],"count":{}}}"#, findings.join(","), findings.len());
    };
    reseetz_testkit::erk_report(&erk, scratch, source, text)
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Log {
    type Writer = Log;
    fn make_writer(&'a self) -> Log {
        self.clone()
    }
}

async fn provider(State((answer, answered)): State<(Arc<Mutex<Answer>>, Arc<Notify>)>, request: axum::extract::Request) -> Response {
    let _ = request.into_body().collect().await;
    let answer = answer.lock().expect("lock").clone();
    let frames = futures_util::stream::iter(answer.frames.into_iter().map(Ok));
    // The break waits until the agent has the answer's head: a stream reset before the proxy has read the
    // head is a request with no answer, which is not captured.
    let end = futures_util::stream::iter(answer.breaks.then_some(answered)).then(|answered| async move {
        answered.notified().await;
        Err(std::io::Error::other("provider connection lost"))
    });
    Response::builder()
        .status(answer.status)
        .header("request-id", answer.header)
        .body(Body::from_stream(frames.chain(end)))
        .expect("response")
}

struct Rig {
    answer: Arc<Mutex<Answer>>,
    /// The agent has the head of the answer.
    answered: Arc<Notify>,
    proxy: SocketAddr,
    store: CaptureStore,
    scratch: reseetz_testkit::Scratch,
    log: Log,
}

impl Rig {
    async fn start(log: Log) -> Rig {
        let scratch = reseetz_testkit::Scratch::new("redaction");
        let ss = reseetz_tls::self_signed(&["127.0.0.1".into()]).expect("cert");
        let trust = reseetz_tls::ClientOptions { trust: reseetz_tls::Trust::Custom(ss.identity.certs.clone()), ..Default::default() };
        let tls = reseetz_tls::server_config(ss.identity, &[reseetz_tls::ALPN_H2]).expect("tls");
        let answer = Arc::new(Mutex::new(Answer::default()));
        let answered = Arc::new(Notify::new());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let upstream = listener.local_addr().expect("addr");
        let app = Router::new().fallback(provider).with_state((answer.clone(), answered.clone()));
        tokio::spawn(serve(listener, app, ServeOptions { tls: Some(tls), ..Default::default() }, std::future::pending::<()>()));

        let pair = ring::signature::Ed25519KeyPair::from_seed_unchecked(&[7; 32]).expect("key");
        let public = <[u8; 32]>::try_from(ring::signature::KeyPair::public_key(&pair).as_ref()).expect("32 bytes");
        let signer = ReceiptSigner::new(pair, public, scratch.path().join("receipts"));
        let store = CaptureStore::default();
        let capturer = Capturer::new(store.clone(), Arc::new(System)).with_signer(Arc::new(signer));
        let up = Upstream::new(&format!("https://{upstream}"), trust).expect("upstream").with_capture(capturer);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let proxy = listener.local_addr().expect("addr");
        tokio::spawn(serve_proxy(listener, proxy::router(up), ServeOptions::default(), std::future::pending::<()>()));
        Rig { answer, answered, proxy, store, scratch, log }
    }

    /// Sends the exchange through the proxy and returns its capture, receipt and salts.
    async fn run(&self, e: &Exchange) -> (Capture, Vec<u8>, Vec<u8>) {
        *self.answer.lock().expect("lock") = e.answer.clone();
        let authority = if e.h2 { format!("http://{}", self.proxy) } else { String::new() };
        let mut request = http::Request::post(format!("{authority}{}", e.uri)).header("x-api-key", &e.header).header("x-other", &e.header);
        if !e.h2 {
            request = request.header("host", "localhost");
        }
        let request = request.body(Full::new(Bytes::from(e.request.clone()))).expect("request");
        let io = TokioIo::new(TcpStream::connect(self.proxy).await.expect("connect"));
        let response = if e.h2 {
            let (mut send, conn) = hyper::client::conn::http2::handshake(TokioExecutor::new(), io).await.expect("handshake");
            tokio::spawn(conn);
            send.send_request(request).await
        } else {
            let (mut send, conn) = hyper::client::conn::http1::handshake(io).await.expect("handshake");
            tokio::spawn(conn);
            send.send_request(request).await
        };
        let response = response.expect("an answer");
        if e.answer.breaks {
            self.answered.notify_one();
        }
        // A stream the provider breaks fails here, as it should.
        let _ = response.into_body().collect().await;
        let taken = until(&System, &TokioSleeper, "the capture", Budget::TEST, || self.store.take().captures.pop()).await;
        let capture = taken.expect("captured");
        let dir = self.scratch.path().join("receipts");
        let mut names: Vec<_> = std::fs::read_dir(&dir).expect("receipts").map(|e| e.expect("entry").path()).collect();
        names.sort();
        assert_eq!(names.len(), 2, "a receipt and its salts");
        let (receipt, salts) = (std::fs::read(&names[0]).expect("receipt"), std::fs::read(&names[1]).expect("salts"));
        for name in names {
            std::fs::remove_file(name).expect("remove");
        }
        (capture, receipt, salts)
    }
}

/// Redacts the exchange as docs/erk.md says, and searches everything that came out of it.
fn check(e: &Exchange, capture: &Capture, receipt: &[u8], salts: &[u8], log: &str, scratch: &Path) -> Result<usize, String> {
    let clean =
        |what: &str, output: &str| if leaks(output, &e.secret) { Err(format!("{what} holds the secret: {output}")) } else { Ok(()) };
    clean("the log", log)?;
    clean("a capture's Debug output", &format!("{capture:?}"))?;
    let parsed = Receipt::parse(receipt).expect("the receipt verifies");
    if e.place != Place::Path {
        clean("the receipt", &String::from_utf8_lossy(receipt))?;
    }
    let contents: Vec<Vec<u8>> = match cut_bodies(&capture.request_body, &capture.response_body, capture.truncated) {
        Some(parts) => parts.into_iter().map(|(_, content)| content).collect(),
        None => vec![capture.request_body.clone(), capture.response_body.clone()],
    };
    let openings: Vec<Opening> = contents
        .iter()
        .zip(salts.chunks(SALT_LEN))
        .map(|(content, salt)| Opening { salt: salt.try_into().expect("a salt"), content })
        .collect();
    clean("an opening's Debug output", &format!("{openings:?}"))?;
    let body = &parsed.body;
    let mut list = vec![report(&path_source(&body.capture.path), &path_view(&body.capture.path), scratch)];
    for (index, (part, content)) in body.parts.iter().zip(&contents).enumerate() {
        let raw = String::from_utf8_lossy(content);
        list.push(report(&part_source(index, &part.commitment, View::Raw), &raw, scratch));
        list.push(report(&part_source(index, &part.commitment, View::Text), &text_view(&raw), scratch));
    }
    let list = list.join("\n");
    clean("the list", &list)?;
    let redacted = match apply(body, &openings, &list) {
        Ok(redacted) => redacted,
        Err(error) => {
            clean("an error", &format!("{error} {error:?}"))?;
            let expected = if e.unreadable {
                matches!(error, RedactError::NotText(0))
            } else {
                e.place == Place::Path && error == RedactError::SecretInPath
            };
            // A stream that broke inside a character is not text either.
            let broken = capture.truncated && matches!(error, RedactError::NotText(1));
            return if expected || broken { Ok(0) } else { Err(format!("refused: {error}")) };
        }
    };
    if e.unreadable || e.place == Place::Path {
        return Err("redacted what it cannot".to_owned());
    }
    redacted.verify(body).map_err(|error| format!("the redacted receipt does not verify: {error}"))?;
    clean("the redacted receipt's Debug output", &format!("{redacted:?}"))?;
    for slot in &redacted.parts {
        if let Slot::Disclosed { content, index, .. } = slot {
            clean(&format!("part {index}"), &String::from_utf8_lossy(content))?;
        }
    }
    let hidden = redacted.hidden().len();
    let in_headers = matches!(e.place, Place::Query | Place::RequestHeader | Place::ResponseHeader);
    if in_headers && hidden > 0 { Err("hid a part of an exchange with no secret in it".to_owned()) } else { Ok(hidden) }
}

#[test]
fn no_output_holds_a_secret_of_a_generated_exchange() {
    let log = Log::default();
    tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_ansi(false).with_writer(log.clone()).init();
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let rig = runtime.block_on(Rig::start(log));
    // How many exchanges had the secret in each place, and how many parts they had to hide.
    let seen = Mutex::new(BTreeMap::<Place, (usize, usize)>::new());
    property(gens::vec(gens::u64_range(0..=u64::MAX), 0..=160), |_cx, tape: Vec<u64>| {
        let e = exchange(&mut Choices(tape.into_iter()));
        rig.log.0.lock().expect("lock").clear();
        let (capture, receipt, salts) = runtime.block_on(rig.run(&e));
        let log = String::from_utf8_lossy(&rig.log.0.lock().expect("lock")).into_owned();
        assert!(log.contains("exchange captured"), "the log is read");
        match check(&e, &capture, &receipt, &salts, &log, rig.scratch.path()) {
            Ok(hidden) => {
                let mut seen = seen.lock().expect("lock");
                let (runs, parts) = seen.entry(e.place).or_default();
                *runs += 1;
                *parts += hidden;
            }
            Err(why) => prop_assert!(false, "{:?}: {why}", e.place),
        }
    })
    .check();
    let seen = seen.into_inner().expect("lock");
    println!("{seen:?}");
    // A replay runs one exchange; a whole run has every place, and hides parts for each body.
    if seen.values().map(|(runs, _)| runs).sum::<usize>() >= 100 {
        assert_eq!(seen.len(), PLACES.len(), "{seen:?}");
        let hides = |p: &Place| seen.get(p).is_some_and(|(_, parts)| *parts > 0);
        assert!(PLACES.iter().all(|p| hides(p) == p.in_body()), "{seen:?}");
    }
}
