use std::io::{Read as _, Write as _};

use axum::{
    body::{Body, HttpBody as _, to_bytes},
    extract::Request,
    http::{HeaderMap, HeaderValue, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::{
    Compression,
    read::{MultiGzDecoder, ZlibDecoder},
    write::{GzEncoder, ZlibEncoder},
};
use overtick_types::constants::RAW_MEMORY_MAX_BYTES;

use crate::http_game::blocking;

/// Compresses `input` into official Screeps HTTP `"gz:<base64(gzip)>"` format (RFC 1952).
#[must_use]
pub fn encode_gz_base64(input: &[u8]) -> String {
    format!("gz:{}", STANDARD.encode(gzip(input)))
}

pub(crate) fn gzip(input: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    let _ = enc.write_all(input);
    enc.finish().unwrap_or_default()
}

/// The page at `/` asks for the whole map every second.
pub(crate) async fn compress(req: Request, next: Next) -> Response {
    let is_wanted = takes_gzip(req.headers());
    // Code and Memory are seldom asked for, and would take memory as they wait for their turn.
    let most = if req.uri().path().starts_with("/api/user/") { 2 << 20 } else { u64::MAX };
    let mut response = next.run(req).await;
    let is_text = response.headers().get(header::CONTENT_TYPE).is_some_and(|kind| {
        [&b"application/json"[..], b"text/html"].iter().any(|t| kind.as_bytes().starts_with(t))
    });
    // Less would fit in one packet anyway.
    if !is_text || !(1400..most).contains(&response.body().size_hint().lower()) {
        return response;
    }
    response.headers_mut().append(header::VARY, HeaderValue::from_static("accept-encoding"));
    if !is_wanted {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(body) = to_bytes(body, usize::MAX).await else {
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let plain = body.clone();
    let packed = blocking(move || gzip(&plain)).await;
    let Ok(packed) = packed else {
        return Response::from_parts(parts, Body::from(body));
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    Response::from_parts(parts, Body::from(packed))
}

fn takes_gzip(headers: &HeaderMap) -> bool {
    let accepted = headers.get_all(header::ACCEPT_ENCODING).into_iter();
    accepted.filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).any(|coding| {
        let mut parts = coding.split(';').map(str::trim);
        let is_gzip = parts.next().is_some_and(|name| name.eq_ignore_ascii_case("gzip"));
        let weight = parts.find_map(|p| p.strip_prefix("q=")?.parse::<f32>().ok());
        is_gzip && weight != Some(0.0)
    })
}

pub(crate) fn gunzip(input: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    MultiGzDecoder::new(input).read_to_end(&mut out)?;
    Ok(out)
}

/// Compresses `input` into official Screeps SockJS `"gz:<base64(zlib)>"` format (RFC 1950).
#[must_use]
pub fn encode_zlib_base64(input: &[u8]) -> String {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    let _ = enc.write_all(input);
    let zl = enc.finish().unwrap_or_default();
    format!("gz:{}", STANDARD.encode(&zl))
}

/// Decodes official Screeps `"gz:<base64>"` payload (RFC 1952 gzip or RFC 1950 zlib), bounded by `RAW_MEMORY_MAX_BYTES`.
#[must_use]
pub fn decode_gz_base64(encoded: &str) -> Option<Vec<u8>> {
    let b64 = encoded.strip_prefix("gz:")?;
    let raw = STANDARD.decode(b64.trim()).ok()?;
    let limit = (RAW_MEMORY_MAX_BYTES as u64).saturating_add(1);
    let mut out = Vec::new();
    if MultiGzDecoder::new(raw.as_slice()).take(limit).read_to_end(&mut out).is_ok()
        && out.len() <= RAW_MEMORY_MAX_BYTES
    {
        return Some(out);
    }
    out.clear();
    ZlibDecoder::new(raw.as_slice()).take(limit).read_to_end(&mut out).ok()?;
    (out.len() <= RAW_MEMORY_MAX_BYTES).then_some(out)
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, header};

    use super::{decode_gz_base64, encode_gz_base64, takes_gzip};

    #[test]
    fn only_who_takes_gzip_gets_it() {
        for (accepted, takes) in [
            ("gzip, deflate, br", true),
            ("br;q=1.0, GZIP;q=0.8", true),
            ("gzip;q=0", false),
            ("identity", false),
        ] {
            let headers =
                HeaderMap::from_iter([(header::ACCEPT_ENCODING, accepted.parse().unwrap())]);
            assert_eq!(takes_gzip(&headers), takes, "{accepted}");
        }
        assert!(!takes_gzip(&HeaderMap::new()));
    }

    #[test]
    fn gzip_base64_round_trips_and_rejects_corrupt_crc() {
        let sample = br#"{"creeps":{"harvester1":{"role":"miner"}},"ticks":12345}"#;
        let encoded = encode_gz_base64(sample);
        assert!(encoded.starts_with("gz:"));
        assert_eq!(decode_gz_base64(&encoded).as_deref(), Some(sample.as_slice()));
        assert_eq!(decode_gz_base64("not-gz"), None);

        // Corrupt last byte (trailer CRC/ISIZE) -> must reject
        let mut raw = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            encoded.strip_prefix("gz:").unwrap(),
        )
        .unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0xff;
        let bad = format!(
            "gz:{}",
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &raw)
        );
        assert_eq!(decode_gz_base64(&bad), None);
    }
}
