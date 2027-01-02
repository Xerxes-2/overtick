#![forbid(unsafe_code)]

pub mod export;
pub mod http;
pub mod inspect;
pub mod reassemble;
#[cfg(feature = "render")]
pub mod render;
#[cfg(feature = "replay")]
pub mod replay;
pub mod schema;
pub mod screeps;
pub mod store;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum BlackboxError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("parquet error: {0}")]
    Parquet(#[from] parquet::errors::ParquetError),
    #[error("arrow error: {0}")]
    Arrow(#[from] arrow_schema::ArrowError),
    #[error("wire decode error: {0}")]
    Wire(#[from] overtick_wire::WireError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("HTTP client error: {0}")]
    Http(#[from] cyper::Error),
    #[error("WebSocket error: {0}")]
    Ws(String),
    #[error("{0}")]
    Msg(String),
}
