//! `cargo deploy [SERVER]` builds the bot and uploads it to a server of `screeps.toml`.
//! `cargo log [SERVER]` prints what it logged last, on an overtick server.

mod api;
mod start;

use std::{
    collections::BTreeMap,
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

use base64::{Engine, prelude::BASE64_STANDARD};
use overtick_sdk::BRIDGE_JS;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::Api;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const CONFIG: &str = "screeps.toml";

/// Written on the first run. Git ignores it, as it holds passwords.
const DEFAULT_CONFIG: &str = r#"# Where `cargo deploy NAME` uploads to. Without a name it is `local`.

# An overtick server on this computer. The first upload makes the account and places a spawn.
[local]
url = "http://127.0.0.1:21025"
username = "starter"
password = "starter"
raw_wasm = true

# The official server. Make a token at https://screeps.com/a/#!/account/auth-tokens
# The upload replaces the code of the branch; without `branch` it is the active one.
# [official]
# url = "https://screeps.com"
# token = ""
# branch = "default"
"#;

const MAIN_JS: &str = r#"const { createBridge } = require("bridge");
module.exports.loop = createBridge(require("bot"));
"#;

#[derive(Deserialize)]
struct Server {
    url: String,
    token: Option<String>,
    /// Instead of a token, on a server of your own.
    username: Option<String>,
    password: Option<String>,
    branch: Option<String>,
    /// Without JavaScript around it: faster, but only overtick servers take that.
    #[serde(default)]
    raw_wasm: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().ok_or("no project around deploy")?;
    let (flags, names): (Vec<_>, Vec<_>) = env::args().skip(1).partition(|arg| arg == "--log");
    let name = names.first().map_or("local", String::as_str);
    let server = read_server(&root.join(CONFIG), name)?;
    if !flags.is_empty() {
        return print_log(&connect(&server, name)?);
    }

    let wasm = fs::read(build(root)?)?;
    let api = connect(&server, name)?;
    if server.raw_wasm {
        api.upload_wasm(&wasm)?;
    } else {
        api.post("/api/user/code", &modules(&wasm, server.branch.as_deref()))?;
    }
    println!("Uploaded {} KiB to {} ({name}).", wasm.len() / 1024, server.url);

    // Elsewhere the first spawn is for the player to place, in the game.
    if let (Some(username), None) = (&server.username, &server.token) {
        let room = start::room(&api, username)?;
        println!("Watch it at {}/#{room}", server.url);
    }
    Ok(())
}

fn connect(server: &Server, name: &str) -> Result<Api> {
    match (&server.token, &server.username, &server.password) {
        (Some(token), ..) => Ok(Api::new(&server.url, token)),
        (None, Some(username), Some(password)) => Api::sign_in(&server.url, username, password),
        _ => Err(format!("[{name}] needs a `token`, or a `username` and `password`").into()),
    }
}

fn print_log(api: &Api) -> Result<()> {
    let answer = api.get("/api/user/console")?;
    let lines = answer["log"].as_array().ok_or("the server gave no log")?;
    lines.iter().filter_map(Value::as_str).for_each(|line| println!("{line}"));
    Ok(())
}

fn read_server(path: &Path, name: &str) -> Result<Server> {
    if !path.exists() {
        fs::write(path, DEFAULT_CONFIG)?;
        println!("Made {CONFIG}: add your other servers there.");
    }
    let text = fs::read_to_string(path)?;
    let mut servers: BTreeMap<String, Server> = toml::from_str(&text).map_err(|error| {
        // Not its message, which may quote a password.
        let before = error.span().and_then(|span| text.get(..span.start)).unwrap_or_default();
        format!("{CONFIG}: cannot read line {}", before.matches('\n').count() + 1)
    })?;
    let known = servers.keys().cloned().collect::<Vec<_>>().join(", ");
    let server = servers.remove(name);
    let mut server = server.ok_or_else(|| {
        format!("{CONFIG} has no [{name}] that is not commented out, only: {known}")
    })?;
    server.url = server.url.trim_end_matches('/').to_owned();
    Ok(server)
}

/// The path of the `.wasm`.
fn build(root: &Path) -> Result<PathBuf> {
    let output = Command::new(env!("CARGO"))
        .current_dir(root)
        .args(["build", "--lib", "--release", "--target", "wasm32-unknown-unknown"])
        .arg("--message-format=json-render-diagnostics")
        .stderr(Stdio::inherit())
        .output()?;
    if !output.status.success() {
        return Err("the bot does not build".into());
    }
    let messages = String::from_utf8(output.stdout)?;
    let mut messages = messages.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok());
    let bot = messages.rfind(|message| message["target"]["name"] == "bot");
    let files = bot.as_ref().and_then(|message| message["filenames"].as_array());
    let wasm = files.into_iter().flatten().filter_map(Value::as_str);
    Ok(wasm.map(PathBuf::from).find(|file| file.ends_with("bot.wasm")).ok_or("no bot.wasm")?)
}

/// For a server that runs JavaScript: the `.wasm` and the bridge to it.
fn modules(wasm: &[u8], branch: Option<&str>) -> Value {
    let wasm = json!({ "binary": BASE64_STANDARD.encode(wasm) });
    let mut code = json!({ "modules": { "main": MAIN_JS, "bridge": BRIDGE_JS, "bot": wasm } });
    if let Some(branch) = branch {
        code["branch"] = branch.into();
    }
    code
}
