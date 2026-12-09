//! `multipart/form-data` (RFC 7578) encoding for requests that mark content
//! items with `data` or `handle`.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

use bytes::{BufMut, Bytes, BytesMut};

/// A multipart body: the `arguments` part, the `content` part and one part
/// per `data`, in order.
#[derive(Debug)]
pub struct Multipart {
    pub boundary: String,
    pub body: Bytes,
}

impl Multipart {
    pub fn content_type(&self) -> String {
        format!("multipart/form-data; boundary={}", self.boundary)
    }
}

/// Encodes the arguments, the pointers to the marked content items and the
/// data parts. Part `i` of `data` is named `i`.
pub fn encode(arguments: &[u8], content: &[u8], data: &[Bytes]) -> Multipart {
    let boundary = loop {
        let b = random_boundary();
        let needle = b.as_bytes();
        let clash = [arguments, content]
            .into_iter()
            .chain(data.iter().map(|d| d.as_ref()))
            .any(|p| contains(p, needle));
        if !clash {
            break b;
        }
    };
    let len = arguments.len()
        + content.len()
        + data.iter().map(Bytes::len).sum::<usize>()
        + (data.len() + 2) * 160;
    let mut out = BytesMut::with_capacity(len);
    part(
        &mut out,
        &boundary,
        "arguments",
        "application/json",
        arguments,
    );
    part(&mut out, &boundary, "content", "application/json", content);
    for (i, d) in data.iter().enumerate() {
        part(
            &mut out,
            &boundary,
            &i.to_string(),
            "application/octet-stream",
            d,
        );
    }
    out.put_slice(format!("--{boundary}--\r\n").as_bytes());
    Multipart {
        boundary,
        body: out.freeze(),
    }
}

fn part(out: &mut BytesMut, boundary: &str, name: &str, content_type: &str, body: &[u8]) {
    out.put_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    out.put_slice(body);
    out.put_slice(b"\r\n");
}

/// 128 random bits as hex, from the standard library's per-process random keys.
fn random_boundary() -> String {
    let mut s = String::from("opcp-");
    for _ in 0..2 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(std::process::id().into());
        s.push_str(&format!("{:016x}", h.finish()));
    }
    s
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let m = encode(
            b"{}",
            b"[]",
            &[Bytes::from_static(b"AB"), Bytes::from_static(b"")],
        );
        let b = &m.boundary;
        let expected = format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"arguments\"\r\nContent-Type: application/json\r\n\r\n{{}}\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"content\"\r\nContent-Type: application/json\r\n\r\n[]\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"0\"\r\nContent-Type: application/octet-stream\r\n\r\nAB\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"1\"\r\nContent-Type: application/octet-stream\r\n\r\n\r\n\
             --{b}--\r\n"
        );
        assert_eq!(std::str::from_utf8(&m.body).unwrap(), expected);
        assert_ne!(random_boundary(), random_boundary());
    }
}
