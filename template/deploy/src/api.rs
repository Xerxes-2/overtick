use serde_json::{Value, json};
use ureq::{Agent, Body, http::Response};

use crate::Result;

/// The HTTP API that all Screeps servers have.
pub struct Api {
    agent: Agent,
    url: String,
    token: String,
}

impl Api {
    pub fn new(url: &str, token: &str) -> Self {
        // An error says why in its body.
        let agent = Agent::config_builder().http_status_as_error(false).build().into();
        Self { agent, url: url.to_owned(), token: token.to_owned() }
    }

    /// Makes the account if there is none.
    pub fn sign_in(url: &str, username: &str, password: &str) -> Result<Self> {
        let mut api = Self::new(url, "");
        let login = json!({ "username": username, "password": password });
        let (status, answer) = api.send_json("/api/auth/signin", &login)?;
        let answer = if status == 401 {
            let register = api.post("/api/register/submit", &login);
            register.map_err(|error| format!("wrong password for {username}? {error}"))?
        } else {
            accepted("/api/auth/signin", status, answer)?
        };
        api.token = answer["token"].as_str().ok_or("the server gave no token")?.to_owned();
        Ok(api)
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        let request = self.agent.get(format!("{}{path}", self.url));
        let (status, answer) = self.read(request.header("X-Token", &self.token).call())?;
        accepted(path, status, answer)
    }

    pub fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let (status, answer) = self.send_json(path, body)?;
        accepted(path, status, answer)
    }

    pub fn upload_wasm(&self, wasm: &[u8]) -> Result<Value> {
        let path = "/api/user/code";
        let request = self.agent.post(format!("{}{path}", self.url));
        let (status, answer) = self.read(request.header("X-Token", &self.token).send(wasm))?;
        accepted(path, status, answer)
    }

    fn send_json(&self, path: &str, body: &Value) -> Result<(u16, Value)> {
        let request = self.agent.post(format!("{}{path}", self.url));
        self.read(request.header("X-Token", &self.token).send_json(body))
    }

    fn read(
        &self,
        response: std::result::Result<Response<Body>, ureq::Error>,
    ) -> Result<(u16, Value)> {
        let mut response = response
            .map_err(|error| format!("no answer from {} ({error}): is it running?", self.url))?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string()?;
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::String(text))))
    }
}

fn accepted(path: &str, status: u16, answer: Value) -> Result<Value> {
    if answer["ok"] == 1 {
        return Ok(answer);
    }
    let reason = answer["error"].as_str().or_else(|| answer.as_str()).unwrap_or("refused");
    Err(format!("{path}: {reason} (HTTP {status})").into())
}
