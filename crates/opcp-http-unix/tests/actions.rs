//! `describe` and `call`, end to end and against raw peers.

mod common;

use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use common::*;
use opcp_core::{
    Bytes as B, Call, Content, Decision, Deliver, Error, ErrorCode, Manifest, Name, Object, Op,
    Operation, Pointer, ProgramId, Receiver, Schema, SendError,
};
use opcp_http_unix::{Channel, ClientError, Endpoint, Limits, serve};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

/// A receiver with program operations:
/// - `echo` answers its arguments, with `_seen` listing the marked items;
/// - `busy` fails with a code that the program names;
/// - `bad` answers a result whose fields are not names;
/// - `secret` is denied, and `ask` asks the user, who answers `answer`.
// A marked item as the receiver saw it: pointer, media type and bytes.
type Seen = (String, String, Vec<u8>);

#[derive(Default)]
struct Tools {
    /// Arguments received, with the bytes of each marked item.
    calls: Mutex<Vec<(Object, Vec<Seen>)>>,
    duplicate: bool,
    answer: bool,
    asked: Mutex<u32>,
}

const OPS: &[&str] = &["echo", "busy", "bad", "secret", "ask"];

impl Receiver<u32, Bytes, OwnedFd> for Tools {
    fn implements(&self, _: &u32, op: &Op<'_>) -> bool {
        match op {
            Op::Describe | Op::Deliver => true,
            Op::Call(n) => OPS.contains(&n.as_str()),
            Op::Targets => false,
        }
    }
    fn permission(&self, _: &u32, op: &Op<'_>) -> Decision {
        match op {
            Op::Call(n) if n.as_str() == "secret" => Decision::Deny,
            Op::Call(n) if n.as_str() == "ask" => Decision::Ask,
            _ => Decision::Allow,
        }
    }
    async fn ask(&self, _: &u32, _: &Op<'_>) -> bool {
        *self.asked.lock().unwrap() += 1;
        self.answer
    }
    async fn describe(&self, _: &u32) -> Result<Manifest, Error> {
        let mut m = Manifest::new(ProgramId::new("org.example.Tools").unwrap());
        m.name = Some("Tools".into());
        let mut echo = Operation::new(Name::new("echo").unwrap()).unwrap();
        echo.read_only = true;
        echo.input_schema = Some(
            Schema::new(json!({"type": "object", "properties": {"file": {"$ref": opcp_core::operation::CONTENT_REF}}}))
                .unwrap(),
        );
        m.operations.push(echo.clone());
        if self.duplicate {
            m.operations.push(echo);
        }
        Ok(m)
    }
    async fn deliver(&self, _: &u32, _: Deliver<Bytes, OwnedFd>) -> Result<(), Error> {
        Ok(())
    }
    async fn call(&self, _: &u32, request: Call<Bytes, OwnedFd>) -> Result<Object, Error> {
        let (name, mut args, content) = request.into_parts();
        let mut seen = Vec::new();
        for m in content {
            let mt = m.content.media_type().as_str().to_owned();
            let bytes = match m.content.into_bytes() {
                Some(B::Data(d)) => d.to_vec(),
                Some(B::Handle(fd)) => read_fd(fd),
                _ => unreachable!("marked items have data or handle"),
            };
            seen.push((m.pointer.to_string(), mt, bytes));
        }
        self.calls
            .lock()
            .unwrap()
            .push((args.clone(), seen.clone()));
        match name.as_str() {
            "busy" => Err(Error::program("busy", "try later").unwrap()),
            "bad" => Ok(json!({"a b": 1}).as_object().unwrap().clone()),
            _ => {
                let marks: Vec<Value> = seen.iter().map(|(p, _, _)| p.clone().into()).collect();
                args.insert("_seen".into(), marks.into());
                Ok(args)
            }
        }
    }
}

fn start_tools(name: &str, tools: Tools) -> (std::path::PathBuf, Arc<Tools>) {
    let path = temp_socket(name);
    let endpoint = Endpoint::bind(&path).unwrap();
    let t = Arc::new(tools);
    let t2 = t.clone();
    tokio::spawn(async move { serve(&endpoint, t2, Arc::new(Cred), Limits::default()).await });
    (path, t)
}

fn obj(v: Value) -> Object {
    v.as_object().unwrap().clone()
}

fn call(op: &str, args: Value) -> Call<Bytes, OwnedFd> {
    Call::new(Name::new(op).unwrap(), obj(args)).unwrap()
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

fn post(path: &str, headers: &str, body: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

const JSON: &str = "Content-Type: application/json\r\n";

#[tokio::test]
async fn describe_gives_the_manifest() {
    let (path, _) = start_tools("describe", Tools::default());
    let (status, body) = raw(
        &path,
        "GET / HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\n\r\n",
    )
    .await;
    assert_eq!(status, "200");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["id"], "org.example.Tools");
    assert_eq!(v["operations"][0]["name"], "echo");
    assert_eq!(v["operations"][0]["read_only"], true);

    let m = Channel::connect(&path)
        .await
        .unwrap()
        .describe()
        .await
        .unwrap();
    assert_eq!(m.name.as_deref(), Some("Tools"));
    assert!(m.operation("echo").unwrap().input_schema.is_some());

    // A receiver that gives a manifest that repeats an operation fails.
    let (path, _) = start_tools(
        "describe-dup",
        Tools {
            duplicate: true,
            ..Default::default()
        },
    );
    let r = Channel::connect(&path).await.unwrap().describe().await;
    assert!(
        matches!(&r, Err(SendError::Rejected(e)) if e.code == ErrorCode::Failed),
        "{r:?}"
    );

    // One that does not implement it answers `unsupported`.
    let (path, _) = start("describe-none", Recorder::default());
    let r = Channel::connect(&path).await.unwrap().describe().await;
    assert!(
        matches!(&r, Err(SendError::Rejected(e)) if e.code == ErrorCode::Unsupported),
        "{r:?}"
    );
}

#[tokio::test]
async fn call_with_arguments_and_content() {
    let (path, tools) = start_tools("call", Tools::default());
    let r = Channel::connect(&path)
        .await
        .unwrap()
        .call(call("echo", json!({"n": 1, "nested": {"any key": [1]}})))
        .await
        .unwrap();
    // `_seen` is removed by the sender: it starts with `_`.
    assert_eq!(
        Value::Object(r),
        json!({"n": 1, "nested": {"any key": [1]}})
    );

    let p = |s: &str| Pointer::parse(s).unwrap();
    let request = call("echo", json!({"pages": [null, null]}))
        .attach(
            p("/file"),
            Content::handle(mt("application/pdf"), pipe_with(b"%PDF")).unwrap(),
        )
        .unwrap()
        .attach(
            p("/pages/1"),
            Content::data(mt("image/png"), Bytes::from_static(b"PNG")).unwrap(),
        )
        .unwrap()
        .attach(p("/pages/0"), text("inline"))
        .unwrap();
    Channel::connect(&path)
        .await
        .unwrap()
        .call(request)
        .await
        .unwrap();
    let calls = tools.calls.lock().unwrap();
    let (args, seen) = &calls[1];
    assert_eq!(
        args["file"],
        json!({"media_type": "application/pdf", "handle": 0})
    );
    assert_eq!(
        args["pages"][0],
        json!({"media_type": "text/plain", "text": "inline"})
    );
    assert_eq!(
        *seen,
        [
            ("/file".into(), "application/pdf".into(), b"%PDF".to_vec()),
            ("/pages/1".into(), "image/png".into(), b"PNG".to_vec()),
        ]
    );
}

/// Empty content is the arguments `{}`, whatever its `Content-Type`,
/// including content with neither `Content-Length` nor `Transfer-Encoding`.
#[tokio::test]
async fn empty_content_is_empty_arguments() {
    let (path, tools) = start_tools("call-empty", Tools::default());
    let head = "POST /echo HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\n";
    for extra in [
        "\r\n",
        "Content-Length: 0\r\n\r\n",
        "Content-Type: text/plain\r\nContent-Length: 0\r\n\r\n",
        "Content-Type: multipart/form-data; boundary=b\r\nContent-Length: 0\r\n\r\n",
        "Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        "Content-Type: multipart/form-data; boundary=b\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        "Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n",
    ] {
        let (status, body) = raw(&path, &format!("{head}{extra}")).await;
        assert_eq!(
            (status.as_str(), body.as_str()),
            ("200", r#"{"_seen":[]}"#),
            "{extra:?}"
        );
    }
    assert!(
        tools
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|(a, s)| a.is_empty() && s.is_empty())
    );
    // Content that is not empty needs its media type.
    for extra in [
        "Transfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n",
        "Content-Type: text/plain\r\nContent-Length: 2\r\n\r\n{}",
    ] {
        let (status, _) = raw(&path, &format!("{head}{extra}")).await;
        assert_eq!(status, "400", "{extra:?}");
    }
}

#[tokio::test]
async fn arguments_and_results_follow_the_names() {
    let (path, tools) = start_tools("call-names", Tools::default());
    // A top-level field that is not a name is `invalid`; nested keys are free.
    let (status, body) = raw(&path, &post("/echo", JSON, r#"{"a b":1}"#)).await;
    assert_eq!(status, "400", "{body}");
    for bad in ["[]", "1", r#"{"a":1,"a":2}"#] {
        let (status, _) = raw(&path, &post("/echo", JSON, bad)).await;
        assert_eq!(status, "400", "{bad}");
    }
    // Fields that start with `_` are removed before the receiver sees them.
    let (status, body) = raw(&path, &post("/echo", JSON, r#"{"_meta":{"x":1},"a":2}"#)).await;
    assert_eq!(
        (status.as_str(), body.as_str()),
        ("200", r#"{"a":2,"_seen":[]}"#)
    );
    assert_eq!(
        Value::Object(tools.calls.lock().unwrap()[0].0.clone()),
        json!({"a": 2})
    );
    // A receiver that answers fields that are not names fails.
    let (status, body) = raw(&path, &post("/bad", JSON, "{}")).await;
    assert_eq!(status, "500", "{body}");
}

#[tokio::test]
async fn program_codes_and_permissions() {
    let (path, tools) = start_tools("call-codes", Tools::default());
    let (status, body) = raw(&path, &post("/busy", JSON, "{}")).await;
    assert_eq!(
        (status.as_str(), body.as_str()),
        ("422", r#"{"code":"busy","message":"try later"}"#)
    );
    let r = Channel::connect(&path)
        .await
        .unwrap()
        .call(call("busy", json!({})))
        .await;
    match r {
        Err(SendError::Rejected(e)) => {
            assert_eq!(e.code.as_str(), "busy");
            assert_eq!(e.code.or_failed(), ErrorCode::Failed);
        }
        other => panic!("{other:?}"),
    }
    let (status, _) = raw(&path, &post("/nothing", JSON, "{}")).await;
    assert_eq!(status, "501");
    // Denied before the arguments are read; asking the user who says no.
    let (status, _) = raw(&path, &post("/secret", JSON, "{")).await;
    assert_eq!(status, "403");
    let (status, _) = raw(&path, &post("/ask", JSON, "{")).await;
    assert_eq!(status, "403");
    assert_eq!(*tools.asked.lock().unwrap(), 1);
    let (path, tools) = start_tools(
        "call-ask",
        Tools {
            answer: true,
            ..Default::default()
        },
    );
    let (status, _) = raw(&path, &post("/ask", JSON, "{}")).await;
    assert_eq!(status, "200");
    assert_eq!(*tools.asked.lock().unwrap(), 1);
}

/// A raw receiver that answers every request with `response`.
async fn answering(name: &str, status: &str, body: &str) -> std::path::PathBuf {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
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

fn unknown<T: std::fmt::Debug>(r: &Result<T, SendError<ClientError>>) -> bool {
    matches!(
        r,
        Err(SendError::Interrupted(ClientError::MalformedResult(_)))
    )
}

#[tokio::test]
async fn sender_checks_results() {
    // `describe`: an invalid manifest leaves the outcome unknown; invalid
    // and repeated operations are ignored.
    for (i, body) in [
        r#"{"id":""}"#,
        r#"{"name":"x"}"#,
        "[]",
        r#"{"id":"x","operations":{}}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let path = answering(&format!("describe-bad-{i}"), "200 OK", body).await;
        let r = Channel::connect(&path).await.unwrap().describe().await;
        assert!(unknown(&r), "{body}: {r:?}");
    }
    let body = r#"{"id":"x","operations":[{"name":"a"},{"name":"b","read_only":1},{"name":"c"},{"name":"c"}]}"#;
    let path = answering("describe-ops", "200 OK", body).await;
    let m = Channel::connect(&path)
        .await
        .unwrap()
        .describe()
        .await
        .unwrap();
    assert_eq!(m.operations.len(), 1);

    // `call`: a result that is not an object of names leaves the outcome
    // unknown.
    for (i, body) in ["[]", r#"{"a b":1}"#, "", r#"{"a":1,"a":1}"#]
        .into_iter()
        .enumerate()
    {
        let path = answering(&format!("call-bad-{i}"), "200 OK", body).await;
        let r = Channel::connect(&path)
            .await
            .unwrap()
            .call(call("x", json!({})))
            .await;
        assert!(unknown(&r), "{body}: {r:?}");
    }
    // Codes that a program cannot name are `failed`; `422` without an
    // error in the body is `failed`.
    for (i, (status, body, code)) in [
        (
            "422 Unprocessable Entity",
            r#"{"code":"org.example.busy"}"#,
            "org.example.busy",
        ),
        (
            "422 Unprocessable Entity",
            r#"{"code":"_future"}"#,
            "failed",
        ),
        (
            "422 Unprocessable Entity",
            r#"{"code":"launched"}"#,
            "failed",
        ),
        ("422 Unprocessable Entity", "", "failed"),
        ("403 Forbidden", r#"{"code":"denied"}"#, "denied"),
    ]
    .into_iter()
    .enumerate()
    {
        let path = answering(&format!("call-code-{i}"), status, body).await;
        let r = Channel::connect(&path)
            .await
            .unwrap()
            .call(call("x", json!({})))
            .await;
        match r {
            Err(SendError::Rejected(e)) => assert_eq!(e.code.as_str(), code, "{body}"),
            other => panic!("{body}: {other:?}"),
        }
    }
    // For the operations of the core, a code that a program names is
    // `failed`.
    let path = answering(
        "deliver-code",
        "422 Unprocessable Entity",
        r#"{"code":"busy"}"#,
    )
    .await;
    let r = Channel::connect(&path)
        .await
        .unwrap()
        .deliver(Deliver::new(vec![text("x")]).unwrap())
        .await;
    assert!(
        matches!(&r, Err(SendError::Rejected(e)) if e.code == ErrorCode::Failed),
        "{r:?}"
    );
}

/// What the sender puts on the socket: `GET` without content, and `POST`
/// to `/<name>` with the arguments, or `multipart/form-data` with the
/// pointers to the marked items.
#[tokio::test]
async fn requests_on_the_socket() {
    let path = temp_socket("call-wire");
    let listener = UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        let mut seen = Vec::new();
        for _ in 0..3 {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 65536];
            let mut got = Vec::new();
            loop {
                let n = s.read(&mut buf).await.unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).into_owned();
                if text.contains("100-continue") && !text.contains("\r\n\r\n--") {
                    s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await.unwrap();
                }
                if text.starts_with("GET") && text.ends_with("\r\n\r\n")
                    || text.ends_with("}") && !text.contains("multipart")
                    || text.ends_with("--\r\n")
                {
                    break;
                }
            }
            let body = if got.starts_with(b"GET") {
                r#"{"id":"x"}"#
            } else {
                "{}"
            };
            let r = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            s.write_all(r.as_bytes()).await.unwrap();
            seen.push(String::from_utf8_lossy(&got).into_owned());
        }
        seen
    });
    Channel::connect(&path)
        .await
        .unwrap()
        .describe()
        .await
        .unwrap();
    Channel::connect(&path)
        .await
        .unwrap()
        .call(call("zoom.in", json!({"by": 2})))
        .await
        .unwrap();
    let request = call("zoom.in", json!({}))
        .attach(
            Pointer::parse("/f").unwrap(),
            Content::data(mt("text/csv"), Bytes::from_static(b"a,b")).unwrap(),
        )
        .unwrap();
    Channel::connect(&path)
        .await
        .unwrap()
        .call(request)
        .await
        .unwrap();
    let seen = server.await.unwrap();
    assert!(seen[0].starts_with("GET / HTTP/1.1\r\n"), "{}", seen[0]);
    assert!(
        !seen[0].to_ascii_lowercase().contains("content-type"),
        "{}",
        seen[0]
    );
    assert!(
        seen[1].starts_with("POST /zoom.in HTTP/1.1\r\n"),
        "{}",
        seen[1]
    );
    assert!(seen[1].ends_with("\r\n\r\n{\"by\":2}"), "{}", seen[1]);
    assert!(
        seen[2].contains("multipart/form-data; boundary="),
        "{}",
        seen[2]
    );
    assert!(
        seen[2].contains("{\"f\":{\"media_type\":\"text/csv\",\"data\":0}}"),
        "{}",
        seen[2]
    );
    assert!(seen[2].contains("[\"/f\"]"), "{}", seen[2]);
}
