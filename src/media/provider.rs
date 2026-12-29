//! One anonymous exchange with a host-approved media service per operation.
//! Never follow a provider-supplied URL or expose upstream diagnostics.
use http::{HeaderMap, Method, StatusCode, header};
use netune::{ClientConfig, Limits, RequestBody, RequestHead, Target};
use nuo_model_wire::transport::direct_client;
use nuo_protocol::{knowledge::artifact::validate_id, media::Kind};
use serde::Deserialize;
use std::time::Duration;

const MAX_CONTENT: usize = 16 * 1024 * 1024;
const MAX_STATUS: usize = 4096;
const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Error {
    Invalid,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Status {
    Pending,
    Ready,
    Failed,
    Cancelled,
}

pub(super) async fn submit(
    endpoint: &str,
    id: &str,
    model: &str,
    kind: Kind,
    prompt: &str,
) -> Result<(), Error> {
    let body = serde_json::to_vec(&serde_json::json!({
        "id": id, "model": model, "kind": kind, "prompt": prompt,
    }))
    .map_err(|_| Error::Invalid)?;
    exchange(endpoint, id, Operation::Submit(body))
        .await
        .map(|_| ())
}

pub(super) async fn poll(endpoint: &str, id: &str) -> Result<Status, Error> {
    let data = exchange(endpoint, id, Operation::Poll).await?;
    status(id, &data)
}

pub(super) async fn cancel(endpoint: &str, id: &str) -> Result<(), Error> {
    exchange(endpoint, id, Operation::Cancel).await.map(|_| ())
}

pub(super) async fn content(endpoint: &str, id: &str, kind: Kind) -> Result<Vec<u8>, Error> {
    let data = exchange(endpoint, id, Operation::Content(kind)).await?;
    // Parsing a large container must not monopolize an async worker.
    tokio::task::spawn_blocking(move || {
        validate_content(kind, &data)?;
        Ok(data)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

fn status(expected: &str, data: &[u8]) -> Result<Status, Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        id: String,
        status: String,
    }
    // serde accepts positional fields for a struct. This protocol requires a JSON object.
    if data.len() > MAX_STATUS || data.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(Error::Invalid);
    }
    let reply: Reply = serde_json::from_slice(data).map_err(|_| Error::Invalid)?;
    if reply.id != expected {
        return Err(Error::Invalid);
    }
    match reply.status.as_str() {
        "queued" | "running" => Ok(Status::Pending),
        "ready" => Ok(Status::Ready),
        "failed" => Ok(Status::Failed),
        "cancelled" => Ok(Status::Cancelled),
        _ => Err(Error::Invalid),
    }
}

enum Operation {
    Submit(Vec<u8>),
    Poll,
    Cancel,
    Content(Kind),
}

fn transport(error: netune::AttemptError) -> Error {
    if error.error().is_retryable() {
        Error::Unavailable
    } else {
        Error::Invalid
    }
}

async fn exchange(endpoint: &str, id: &str, operation: Operation) -> Result<Vec<u8>, Error> {
    validate_id(id).map_err(|_| Error::Invalid)?;
    let mut url = format!("{}/jobs/{id}", endpoint.trim_end_matches('/'));
    let (method, body, mime, limit) = match operation {
        Operation::Submit(bytes) => (Method::PUT, RequestBody::from(bytes), None, MAX_STATUS),
        Operation::Cancel => (Method::DELETE, RequestBody::Empty, None, MAX_STATUS),
        Operation::Poll => (
            Method::GET,
            RequestBody::Empty,
            Some("application/json"),
            MAX_STATUS,
        ),
        Operation::Content(kind) => {
            url.push_str("/content");
            (
                Method::GET,
                RequestBody::Empty,
                Some(kind.media_type()),
                MAX_CONTENT,
            )
        }
    };
    let (target, path) = Target::from_url(&url).map_err(|_| Error::Invalid)?;
    let delete = method == Method::DELETE;
    let put = method == Method::PUT;
    let mut head = RequestHead::new(method, path)
        .with_header("accept-encoding", "identity")
        .with_header("cache-control", "no-store")
        .with_header("connection", "close");
    if put {
        head = head
            .with_header("content-type", "application/json")
            .with_header("idempotency-key", id);
    }
    if let Some(expected) = mime {
        head = head.with_header("accept", expected);
    }
    // One fresh HTTP/1 connection precludes pooled-socket and HTTP/2 replay.
    let limits = Limits::for_ingress()
        .with_max_chunk_bytes(limit as u64)
        .with_max_body_bytes(limit as u64);
    let config = ClientConfig::default()
        .with_limits(limits)
        .with_enable_http2(false)
        .with_max_redirects(0)
        .with_request_timeout(Some(DEADLINE));
    let client = direct_client(config);
    tokio::time::timeout(DEADLINE, async {
        let mut response = client
            .request(&target, head, body)
            .await
            .map_err(transport)?;
        let code = response.head.status;
        // Accepted cancellation is not confirmation. DELETE is idempotent,
        // so retry it within the persisted cancellation deadline.
        if code.is_server_error()
            || matches!(
                code,
                StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
            )
            || (delete && code == StatusCode::ACCEPTED)
        {
            return Err(Error::Unavailable);
        }
        let Some(expected) = mime else {
            return if code.is_success() || (delete && code == StatusCode::NOT_FOUND) {
                Ok(Vec::new())
            } else {
                Err(Error::Invalid)
            };
        };
        if code != StatusCode::OK || !matches_type(&response.head.headers, expected) {
            return Err(Error::Invalid);
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.body.next_chunk().await.map_err(transport)? {
            if chunk.len() > limit - data.len() {
                return Err(Error::Invalid);
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

fn matches_type(headers: &HeaderMap, expected: &str) -> bool {
    let mut values = headers.get_all(header::CONTENT_TYPE).iter();
    let Some(value) = values.next().and_then(|v| v.to_str().ok()) else {
        return false;
    };
    values.next().is_none()
        && value
            .split(';')
            .next()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case(expected))
        && !headers.contains_key(header::CONTENT_RANGE)
        && headers
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .all(|encoding| encoding.as_bytes().eq_ignore_ascii_case(b"identity"))
}

// Validate container structure without inflating image data or decoding video.
fn validate_content(kind: Kind, data: &[u8]) -> Result<(), Error> {
    if data.is_empty() || data.len() > MAX_CONTENT {
        return Err(Error::Invalid);
    }
    match kind {
        Kind::Image => png(data),
        Kind::Video => mp4(data),
    }
    .ok_or(Error::Invalid)
}

fn word(data: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(..4)?.try_into().ok()?))
}

// PNG uses the IEEE polynomial, not the CRC-32C used in the database.
fn png_crc(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < table.len() {
            let mut v = i as u32;
            let mut bit = 0;
            while bit < 8 {
                v = (v >> 1) ^ if v & 1 != 0 { 0xedb88320 } else { 0 };
                bit += 1;
            }
            table[i] = v;
            i += 1;
        }
        table
    };
    !data.iter().fold(u32::MAX, |crc, &b| {
        (crc >> 8) ^ TABLE[(crc as u8 ^ b) as usize]
    })
}

fn png(data: &[u8]) -> Option<()> {
    let mut rest = data.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let mut color = None;
    let mut palette = false;
    let mut image_bytes = 0;
    let mut ended = false;
    while !rest.is_empty() {
        let len = word(rest)? as usize;
        let body_end = 8usize.checked_add(len)?;
        let name = rest.get(4..8)?;
        let body = rest.get(8..body_end)?;
        if !name.iter().all(u8::is_ascii_alphabetic)
            || !name[2].is_ascii_uppercase()
            || png_crc(&rest[4..body_end]) != word(rest.get(body_end..)?)?
        {
            return None;
        }
        rest = rest.get(body_end + 4..)?;
        if color.is_none() {
            if name != b"IHDR"
                || len != 13
                || !(1..=0x7fff_ffff).contains(&word(body)?)
                || !(1..=0x7fff_ffff).contains(&word(&body[4..])?)
                || !matches!(
                    (body[9], body[8]),
                    (0, 1 | 2 | 4 | 8 | 16) | (3, 1 | 2 | 4 | 8) | (2 | 4 | 6, 8 | 16)
                )
                || body[10..12] != [0, 0]
                || body[12] > 1
            {
                return None;
            }
            color = Some(body[9]);
            continue;
        }
        match name {
            b"PLTE"
                if !palette
                    && image_bytes == 0
                    && !matches!(color, Some(0 | 4))
                    && (3..=768).contains(&len)
                    && len.is_multiple_of(3) =>
            {
                palette = true
            }
            b"IDAT" if !ended && (color != Some(3) || palette) => image_bytes += len,
            b"IEND" => return (len == 0 && image_bytes > 0 && rest.is_empty()).then_some(()),
            _ if name[0].is_ascii_lowercase() => ended |= image_bytes != 0,
            _ => return None,
        }
    }
    None
}

// A box may use a 64-bit extended length or consume the remainder of its parent.
fn mp4_box<'a>(rest: &mut &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
    let name = rest.get(4..8)?;
    let (header, size) = match word(rest)? {
        0 => (8, rest.len()),
        1 => (
            16,
            usize::try_from(u64::from_be_bytes(rest.get(8..16)?.try_into().ok()?)).ok()?,
        ),
        n => (8, n as usize),
    };
    let payload = rest.get(header..size)?;
    *rest = rest.get(size..)?;
    Some((name, payload))
}

fn video_track(mut track: &[u8]) -> Option<bool> {
    let mut video = false;
    while !track.is_empty() {
        let (name, mut media) = mp4_box(&mut track)?;
        if name == b"mdia" {
            while !media.is_empty() {
                let (name, payload) = mp4_box(&mut media)?;
                if name == b"hdlr" {
                    video |= payload.get(8..12)? == b"vide";
                }
            }
        }
    }
    Some(video)
}

fn mp4(mut rest: &[u8]) -> Option<()> {
    let (name, file_type) = mp4_box(&mut rest)?;
    if name != b"ftyp" || file_type.len() < 8 || !file_type.len().is_multiple_of(4) {
        return None;
    }
    let mut movie = false;
    let mut media = false;
    while !rest.is_empty() {
        let (name, mut payload) = mp4_box(&mut rest)?;
        match name {
            b"ftyp" => return None,
            b"mdat" => media |= !payload.is_empty(),
            b"moov" => {
                if movie {
                    return None;
                }
                let mut header = false;
                let mut video = false;
                while !payload.is_empty() {
                    let (name, child) = mp4_box(&mut payload)?;
                    match name {
                        b"mvhd" => header = !child.is_empty(),
                        b"trak" => video |= video_track(child)?,
                        _ => {}
                    }
                }
                movie = header && video;
                if !movie {
                    return None;
                }
            }
            _ => {}
        }
    }
    (media && movie).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn status_is_bound_to_the_job_and_schema() {
        let id = "5fc24aad-002b-40a8-a03a-b793a34205be";
        for (wire, expected) in [
            ("queued", Status::Pending),
            ("running", Status::Pending),
            ("ready", Status::Ready),
            ("failed", Status::Failed),
            ("cancelled", Status::Cancelled),
        ] {
            let reply = serde_json::json!({"id":id, "status":wire}).to_string();
            assert_eq!(status(id, reply.as_bytes()), Ok(expected));
            assert_eq!(status("other", reply.as_bytes()), Err(Error::Invalid));
        }
        for bad in [
            r#"{"id":"x","status":"done"}"#,
            r#"{"id":"x","status":"ready","url":"https://elsewhere.example"}"#,
            r#"{"id":"x","status":"queued","status":"ready"}"#,
            r#"{"id":"x","status":{"ready":null}}"#,
            r#"["x","ready"]"#,
            r#"{"status":"ready"}"#,
            r#"{"id":"x","status":"ready"} trailing"#,
        ] {
            assert_eq!(status("x", bad.as_bytes()), Err(Error::Invalid));
        }
        let padded = " ".repeat(MAX_STATUS) + r#"{"id":"x","status":"ready"}"#;
        assert_eq!(status("x", padded.as_bytes()), Err(Error::Invalid));
    }

    fn atom(name: &[u8; 4], bytes: &[u8]) -> Vec<u8> {
        let size = (8 + bytes.len() as u32).to_be_bytes();
        [size.as_slice(), name, bytes].concat()
    }

    #[test]
    fn content_requires_matching_type_and_complete_container() {
        let mut headers = HeaderMap::new();
        let mime = Kind::Image.media_type();
        assert!(!matches_type(&headers, mime));
        headers.insert(header::CONTENT_TYPE, "image/png".parse().unwrap());
        assert!(matches_type(&headers, mime));
        assert!(!matches_type(&headers, Kind::Video.media_type()));
        headers.append(header::CONTENT_TYPE, "text/html".parse().unwrap());
        assert!(!matches_type(&headers, mime));

        let png = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")
            .unwrap();
        assert_eq!(validate_content(Kind::Image, &png), Ok(()));
        let mut corrupt = png.clone();
        corrupt[42] ^= 1;
        assert_eq!(validate_content(Kind::Image, &corrupt), Err(Error::Invalid));
        assert_eq!(validate_content(Kind::Video, &png), Err(Error::Invalid));
        let mut trailing = png.clone();
        trailing.push(0);
        assert_eq!(
            validate_content(Kind::Image, &trailing),
            Err(Error::Invalid)
        );

        let file = atom(b"ftyp", b"isom\0\0\0\0mp42");
        let media = atom(b"mdat", b"sample");
        let movie = |handler| {
            let track = atom(b"trak", &atom(b"mdia", &atom(b"hdlr", handler)));
            atom(b"moov", &[atom(b"mvhd", &[0; 100]), track].concat())
        };
        let mp4 = [file.clone(), media.clone(), movie(b"\0\0\0\0\0\0\0\0vide")].concat();
        assert_eq!(validate_content(Kind::Video, &mp4), Ok(()));
        assert_eq!(validate_content(Kind::Image, &mp4), Err(Error::Invalid));
        let audio = [file, media, movie(b"\0\0\0\0\0\0\0\0soun")].concat();
        assert_eq!(validate_content(Kind::Video, &audio), Err(Error::Invalid));
        for (kind, bytes) in [(Kind::Video, mp4), (Kind::Image, png)] {
            for end in 0..bytes.len() {
                assert_eq!(validate_content(kind, &bytes[..end]), Err(Error::Invalid));
            }
        }
        for malformed in [
            b"\0\0\0\x04ftyp".as_slice(),
            b"\0\0\0\x01ftyp\xff\xff\xff\xff\xff\xff\xff\xff",
        ] {
            assert_eq!(
                validate_content(Kind::Video, malformed),
                Err(Error::Invalid)
            );
        }
    }
}
