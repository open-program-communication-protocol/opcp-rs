//! `targets`, `target` in `deliver` and `not_found`, end to end and against
//! raw peers.

mod common;

use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use common::*;
use opcp_core::{
    Admission, Deliver, Error, ErrorCode, MediaRange, Op, Receiver, SendError, Target, TargetId,
};
use opcp_http_unix::{Channel, ClientError, Endpoint, Limits, serve};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

/// A receiver with targets that accept `text/*`.
#[derive(Default)]
struct Panels {
    ids: Vec<&'static str>,
    deny: bool,
    got: Mutex<Vec<Option<String>>>,
}

impl Panels {
    fn exposed(&self) -> Vec<Target> {
        self.ids
            .iter()
            .map(|i| {
                Target::new(
                    TargetId::new(*i).unwrap(),
                    format!("Panel {i}"),
                    vec![MediaRange::parse("text/*").unwrap()],
                )
            })
            .collect()
    }
}

impl Receiver<u32, Bytes, OwnedFd> for Panels {
    fn implements(&self, _: &u32, op: &Op<'_>) -> bool {
        matches!(op, Op::Deliver | Op::Targets)
    }
    fn admit(&self, _: &u32, _: &Admission<'_>) -> Result<(), Error> {
        if self.deny {
            return Err(Error::denied("no"));
        }
        Ok(())
    }
    async fn deliver(&self, _: &u32, request: Deliver<Bytes, OwnedFd>) -> Result<(), Error> {
        let exposed = self.exposed();
        let target = request.target_in(&exposed)?;
        let accepts = target.map_or(vec![MediaRange::Any], |t| t.accepts.clone());
        for c in request.content() {
            if !accepts.iter().any(|r| r.matches(c.media_type())) {
                return Err(Error::not_accepted("no"));
            }
        }
        let id = request.target().map(|t| t.as_str().to_owned());
        self.got.lock().unwrap().push(id);
        Ok(())
    }
    async fn targets(&self, _: &u32) -> Result<Vec<Target>, Error> {
        Ok(self.exposed())
    }
}

fn start_panels(name: &str, panels: Panels) -> (std::path::PathBuf, Arc<Panels>) {
    let path = temp_socket(name);
    let endpoint = Endpoint::bind(&path).unwrap();
    let p = Arc::new(panels);
    let p2 = p.clone();
    tokio::spawn(async move { serve(&endpoint, p2, Arc::new(Cred), Limits::default()).await });
    (path, p)
}

/// `GET /targets`, without content.
const GET_TARGETS: &str = "GET /targets HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\n\r\n";

fn request(line: &str, content_type: &str, body: &str) -> String {
    format!(
        "{line} HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

async fn raw(path: &std::path::Path, req: &str) -> (String, String) {
    let mut s = UnixStream::connect(path).await.unwrap();
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    let status = out[9..12].to_owned();
    let body = out.split_once("\r\n\r\n").map_or("", |(_, b)| b).to_owned();
    (status, body)
}

fn code_of(body: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(body).unwrap();
    v["code"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn targets_are_listed() {
    let (path, _) = start_panels(
        "targets-list",
        Panels {
            ids: vec!["a", "b"],
            ..Default::default()
        },
    );
    let (status, body) = raw(&path, GET_TARGETS).await;
    assert_eq!(status, "200");
    assert_eq!(
        body,
        r#"{"targets":[{"id":"a","name":"Panel a","accepts":["text/*"]},{"id":"b","name":"Panel b","accepts":["text/*"]}]}"#
    );
    let got = Channel::connect(&path)
        .await
        .unwrap()
        .targets()
        .await
        .unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[1].id.as_str(), "b");
    assert_eq!(got[1].accepts, vec![MediaRange::parse("text/*").unwrap()]);
}

/// A `GET` request has no content: a `Content-Length` other than `0` or a
/// `Transfer-Encoding` is `invalid`.
#[tokio::test]
async fn targets_has_no_content() {
    let (path, _) = start_panels("targets-args", Panels::default());
    let head = "GET /targets HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\n";
    for (extra, status) in [
        ("\r\n", "200"),
        ("Content-Length: 0\r\n\r\n", "200"),
        (
            "Content-Type: text/plain\r\nContent-Length: 0\r\n\r\n",
            "200",
        ),
        (
            "Content-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
            "400",
        ),
        ("Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n", "400"),
    ] {
        let (got, out) = raw(&path, &format!("{head}{extra}")).await;
        assert_eq!(got, status, "{extra:?}: {out}");
    }
}

#[tokio::test]
async fn targets_unsupported_before_permission() {
    // A receiver that does not implement `targets`, even when it would deny.
    let (path, _) = start(
        "targets-unsupported",
        Recorder {
            deny_uid: Some(uid()),
            ..Default::default()
        },
    );
    let (status, body) = raw(&path, GET_TARGETS).await;
    assert_eq!(
        (status.as_str(), code_of(&body).as_str()),
        ("501", "unsupported")
    );
    let r = Channel::connect(&path).await.unwrap().targets().await;
    assert!(
        matches!(&r, Err(SendError::Rejected(e)) if e.code == ErrorCode::Unsupported),
        "{r:?}"
    );

    // One that implements it and denies: `denied`.
    let (path, _) = start_panels(
        "targets-denied",
        Panels {
            deny: true,
            ..Default::default()
        },
    );
    let (status, body) = raw(&path, GET_TARGETS).await;
    assert_eq!(
        (status.as_str(), code_of(&body).as_str()),
        ("403", "denied")
    );
}

#[tokio::test]
async fn deliver_to_a_target() {
    let (path, panels) = start_panels(
        "target-deliver",
        Panels {
            ids: vec!["a"],
            ..Default::default()
        },
    );
    let to = |t: &str| {
        Deliver::new(vec![text("hi")])
            .unwrap()
            .with_target(Some(TargetId::new(t).unwrap()))
    };
    let c = Channel::connect(&path).await.unwrap();
    c.deliver(to("a")).await.unwrap();
    let c = Channel::connect(&path).await.unwrap();
    c.deliver(Deliver::new(vec![text("hi")]).unwrap())
        .await
        .unwrap();
    assert_eq!(*panels.got.lock().unwrap(), [Some("a".into()), None]);

    let c = Channel::connect(&path).await.unwrap();
    let r = c.deliver(to("zz")).await;
    assert!(
        matches!(&r, Err(SendError::Rejected(e)) if e.code == ErrorCode::NotFound),
        "{r:?}"
    );
    let body = r#"{"content":[{"media_type":"text/plain","text":"x"}],"target":"zz"}"#;
    let (status, out) = raw(&path, &request("POST /", "application/json", body)).await;
    assert_eq!(
        (status.as_str(), code_of(&out).as_str()),
        ("404", "not_found")
    );
}

/// For `deliver`: `invalid`, then `not_found`, then `not_accepted`.
#[tokio::test]
async fn order_of_deliver_arguments() {
    let (path, _) = start_panels(
        "target-order",
        Panels {
            ids: vec!["a"],
            ..Default::default()
        },
    );
    for (body, expected) in [
        (
            r#"{"content":[{"media_type":"text/*","text":"x"}],"target":"zz"}"#,
            "invalid",
        ),
        (
            r#"{"content":[{"media_type":"text/plain","text":"x"}],"target":""}"#,
            "invalid",
        ),
        (
            r#"{"content":[{"media_type":"image/png","text":"x"}],"target":"zz"}"#,
            "not_found",
        ),
        (
            r#"{"content":[{"media_type":"image/png","text":"x"}],"target":"a"}"#,
            "not_accepted",
        ),
    ] {
        let (_, out) = raw(&path, &request("POST /", "application/json", body)).await;
        assert_eq!(code_of(&out), expected, "{body}");
    }
}

/// A raw receiver that answers every request with `response`.
async fn answering(name: &str, response: &'static str) -> std::path::PathBuf {
    let path = temp_socket(name);
    let listener = UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            let _ = s.write_all(response.as_bytes()).await;
        }
    });
    path
}

#[tokio::test]
async fn sender_checks_the_result() {
    fn ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }
    let cases: [(&'static str, Option<usize>); 5] = [
        (
            r#"{"targets":[{"id":"a","name":"A","x":1}],"y":2}"#,
            Some(1),
        ),
        (r#"{"targets":[]}"#, Some(0)),
        (
            r#"{"targets":[{"id":"a","name":"A"},{"id":"a","name":"B"}]}"#,
            None,
        ),
        (r#"{"targets":[{"id":"","name":"A"}]}"#, None),
        (r#"{"targets":[{"id":"a","name":"A"}],"targets":[]}"#, None),
    ];
    for (i, (body, expected)) in cases.into_iter().enumerate() {
        let response: &'static str = Box::leak(ok(body).into_boxed_str());
        let path = answering(&format!("result-{i}"), response).await;
        let r = Channel::connect(&path).await.unwrap().targets().await;
        match expected {
            Some(n) => assert_eq!(r.unwrap().len(), n, "{body}"),
            None => assert!(
                matches!(
                    &r,
                    Err(SendError::Interrupted(ClientError::MalformedResult(_)))
                ),
                "{body}: {r:?}"
            ),
        }
    }

    // A `deliver` result that is not a JSON object leaves the outcome
    // unknown.
    for (i, body) in ["", "[]", "{", r#"{"a":1,"a":2}"#].into_iter().enumerate() {
        let response: &'static str = Box::leak(ok(body).into_boxed_str());
        let path = answering(&format!("deliver-result-{i}"), response).await;
        let r = Channel::connect(&path)
            .await
            .unwrap()
            .deliver(Deliver::new(vec![text("x")]).unwrap())
            .await;
        assert!(
            matches!(
                &r,
                Err(SendError::Interrupted(ClientError::MalformedResult(_)))
            ),
            "{body:?}: {r:?}"
        );
    }
    let response: &'static str = Box::leak(ok(r#"{"future":1}"#).into_boxed_str());
    let path = answering("deliver-result-ok", response).await;
    let c = Channel::connect(&path).await.unwrap();
    c.deliver(Deliver::new(vec![text("x")]).unwrap())
        .await
        .unwrap();

    // `404` is `not_found` with it in the body, and `unsupported` without.
    for (response, expected) in [
        (
            "HTTP/1.1 404 Not Found\r\nContent-Length: 20\r\nConnection: close\r\n\r\n{\"code\":\"not_found\"}",
            ErrorCode::NotFound,
        ),
        (
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ErrorCode::Unsupported,
        ),
    ] {
        let path = answering(&format!("404-{expected:?}"), response).await;
        let r = Channel::connect(&path).await.unwrap().targets().await;
        assert!(
            matches!(&r, Err(SendError::Rejected(e)) if e.code == expected),
            "{r:?}"
        );
    }
}
