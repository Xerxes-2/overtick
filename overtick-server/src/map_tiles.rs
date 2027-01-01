//! Terrain map tiles at the official CDN's paths (`/assets/map/{shard}/…`), as xxscreeps serves them:
//! a room (`W1N1.png`), a 4×4-room block (`zoom2/…`) and a 10×10-room sector (`zoom1/…`),
//! each named by its north-west room.

use std::io::Write;

use axum::{
    Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use flate2::{Compression, Crc, write::ZlibEncoder};
use overtick_types::RoomName;

use crate::runtime::ServerState;

const ROOM: usize = 50;
const PLAIN: [u8; 3] = [0x2b, 0x2b, 0x2b];
// lazycreep decodes a room tile back to terrain by these exact colours.
const WALL: [u8; 3] = [0, 0, 0];
const SWAMP: [u8; 3] = [0x23, 0x25, 0x13];

pub(crate) fn mount_map_tile_routes(router: Router<ServerState>) -> Router<ServerState> {
    router.route("/assets/map/{*path}", get(map_tile))
}

// A shardless client (lazycreep's unsharded server) asks `/assets/map//W1N1.png`, and a proxy may
// fold that to `/assets/map/W1N1.png`: the shard segment is optional and never read.
async fn map_tile(State(state): State<ServerState>, Path(path): Path<String>) -> Response {
    let mut parts = path.split('/').filter(|p| !p.is_empty()).rev();
    let file = parts.next().unwrap_or_default();
    let (rooms, size) = match parts.next() {
        Some("zoom2") => (4, 200),
        Some("zoom1") => (10, 200),
        _ => (1, 150),
    };
    match corner(file, rooms) {
        Some(c) if rooms > 1 || state.room_terrain_encoded(c).is_some() => {
            tile(&state, c, rooms as usize, size)
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The tile's north-west room, which must sit on the `rooms` grid as the CDN requires.
fn corner(file: &str, rooms: i16) -> Option<RoomName> {
    let name = crate::http::parse_room_name(file.strip_suffix(".png"))?;
    (name.wx.rem_euclid(rooms) == 0 && name.wy.rem_euclid(rooms) == 0).then_some(name)
}

fn tile(state: &ServerState, corner: RoomName, rooms: usize, size: usize) -> Response {
    let terrains: Vec<Option<Vec<u8>>> = (0..rooms * rooms)
        .map(|i| {
            let (dx, dy) = ((i % rooms) as i16, (i / rooms) as i16);
            let (wx, wy) = (corner.wx.checked_add(dx)?, corner.wy.checked_add(dy)?);
            state.room_terrain_encoded(RoomName::from_coords(wx, wy)).map(String::into_bytes)
        })
        .collect();
    let mut rgb = Vec::with_capacity(size * size * 3);
    for py in 0..size {
        let gy = py * rooms * ROOM / size;
        for px in 0..size {
            let gx = px * rooms * ROOM / size;
            let terrain = &terrains[(gy / ROOM) * rooms + gx / ROOM];
            let cell = terrain.as_ref().map(|t| t[(gy % ROOM) * ROOM + gx % ROOM] - b'0');
            rgb.extend_from_slice(match cell {
                Some(0) => &PLAIN,
                Some(2) => &SWAMP,
                _ => &WALL,
            });
        }
    }
    match png(size, &rgb) {
        // `new-world` changes them, and Cloudflare keeps a picture that does not say so.
        Ok(png) => {
            let headers =
                [(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "no-cache")];
            (headers, png).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn png(size: usize, rgb: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut zlib = ZlibEncoder::new(Vec::new(), Compression::fast());
    for row in rgb.chunks(size * 3) {
        zlib.write_all(&[0])?;
        zlib.write_all(row)?;
    }
    let side = (size as u32).to_be_bytes();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let ihdr = [&side[..], &side, &[8, 2, 0, 0, 0]].concat();
    for (kind, data) in [(b"IHDR", ihdr), (b"IDAT", zlib.finish()?), (b"IEND", vec![])] {
        let mut crc = Crc::new();
        crc.update(kind);
        crc.update(&data);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(&data);
        out.extend_from_slice(&crc.sum().to_be_bytes());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{corner, png};

    #[test]
    fn corners_sit_on_the_cdn_grid() {
        assert!(corner("W9N9.png", 10).is_some());
        assert!(corner("E0S0.png", 10).is_some());
        assert!(corner("E1S0.png", 10).is_none());
        assert!(corner("W3N3.png", 4).is_some());
        assert!(corner("W1N1.png", 1).is_some());
        assert!(corner("W1N1", 1).is_none());
    }

    #[test]
    fn png_has_signature_header_and_end() {
        let out = png(2, &[0; 12]).unwrap();
        assert_eq!(&out[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&out[12..16], b"IHDR");
        assert_eq!(&out[out.len() - 8..out.len() - 4], b"IEND");
    }
}
