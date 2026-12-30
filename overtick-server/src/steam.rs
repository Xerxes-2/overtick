use std::{fmt, time::Duration};

use cyper::Client;
use serde::Deserialize;

const APP_ID: u32 = 464_350;
const MAX_TICKET_HEX: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(10);

/// Steam Web API access, as the official server's `STEAM_KEY` gives it.
#[derive(Clone)]
pub struct SteamConfig {
    pub key: String,
    pub api_url: String,
}

impl SteamConfig {
    #[must_use]
    pub fn new(key: String) -> Self {
        Self { key, api_url: "https://api.steampowered.com".to_owned() }
    }
}

impl fmt::Debug for SteamConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SteamConfig").field("api_url", &self.api_url).finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Reply {
    response: ReplyBody,
}

#[derive(Deserialize)]
struct ReplyBody {
    params: Option<TicketParams>,
}

#[derive(Deserialize)]
struct TicketParams {
    result: String,
    steamid: String,
}

pub(crate) const REJECTED: &str = "could not authenticate";

pub(crate) fn is_ticket(ticket: &str) -> bool {
    !ticket.is_empty()
        && ticket.len() <= MAX_TICKET_HEX
        && ticket.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The Steam id that `ticket` proves, or the error to show the client.
pub(crate) async fn verify_ticket(
    config: SteamConfig,
    ticket: String,
) -> Result<u64, &'static str> {
    // axum wants a `Send` future, which a compio client's is not.
    let (tx, rx) = futures_channel::oneshot::channel();
    compio::runtime::spawn(async move {
        let _ = tx.send(compio::time::timeout(TIMEOUT, request(&config, &ticket)).await);
    })
    .detach();
    match rx.await {
        Ok(Ok(Ok(reply))) => steam_id(reply).ok_or(REJECTED),
        Ok(Ok(Err(e))) => {
            eprintln!("Steam Web API: {e}");
            Err("could not reach Steam")
        }
        _ => {
            eprintln!("Steam Web API: no answer");
            Err("could not reach Steam")
        }
    }
}

async fn request(config: &SteamConfig, ticket: &str) -> Result<Reply, String> {
    let url = format!("{}/ISteamUserAuth/AuthenticateUserTicket/v1/", config.api_url);
    let app_id = APP_ID.to_string();
    let query = [("key", config.key.as_str()), ("appid", &app_id), ("ticket", ticket)];
    let request = Client::new()
        .and_then(|c| c.get(url))
        .and_then(|r| r.query(&query))
        .map_err(|e| e.to_string())?;
    let response = request.send().await.map_err(|e| e.to_string())?;
    let status = response.status();
    if status.as_u16() == 403 {
        return Err("STEAM_KEY was refused".to_owned());
    }
    response.json().await.map_err(|_| format!("unexpected answer with status {status}"))
}

fn steam_id(reply: Reply) -> Option<u64> {
    let params = reply.response.params.filter(|p| p.result == "OK")?;
    params.steamid.parse().ok()
}
