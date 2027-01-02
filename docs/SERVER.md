# Running and joining a server

- [Run a server](#run-a-server): install, run, configure, operate, troubleshoot
- [Play on a server](#play-on-a-server): connect, upload code, watch, compare ranks

## Run a server

### 1. Install

**With Cargo**:

```bash
cargo install overtick --locked
```

Or run from a clone of this repository by replacing `overtick` below with
`cargo run --release -p overtick --`.

On Linux with glibc, if untrusted players upload JavaScript, build against
[our patched V8](https://github.com/Xerxes-2/rusty_v8/tree/overtick/v158.1.0) (newer
security fixes than the upstream `v8` crate). Export `RUSTY_V8_MIRROR`, leave
`RUSTY_V8_ARCHIVE` unset, and on `arm64` pass `--features pointer-compression` to
`cargo install` or `cargo run`. `cargo run` needs the variable every time, or Cargo goes
back to the crate's V8:

```bash
export RUSTY_V8_MIRROR='https://github.com/Xerxes-2/rusty_v8/releases/download/v{version}-overtick.3/{file}'
```

**With Nix** (already uses the patched V8 on glibc Linux; first run compiles the
server): replace `overtick` below with `nix run github:Xerxes-2/overtick#overtick --`.

### 2. Start it

Players in the official client sign in through Steam, verified with a
[Steam Web API key](https://steamcommunity.com/dev/apikey) in `STEAM_KEY` (one key
serves all players; keep it out of command lines and Git). With `STEAM_KEY` set, nobody
can sign in or register with a password, and the server refuses to start with
`--load-password`. Without it, password accounts are the only ones.

**From a shell**, with `STEAM_KEY` exported:

```bash
overtick serve --sector --director \
    --tick-ms 1000 --db world.redb --bind 0.0.0.0:21025
```

Check that the startup banner prints `steam=true`.

**On NixOS**:

```nix
{
  inputs.overtick.url = "github:Xerxes-2/overtick";

  outputs = { nixpkgs, overtick, ... }: {
    nixosConfigurations.myhost = nixpkgs.lib.nixosSystem {
      modules = [
        overtick.nixosModules.overtick
        {
          services.overtick = {
            enable = true;
            address = "0.0.0.0";
            environmentFile = "/etc/overtick.env"; # STEAM_KEY=...
          };
          # Restrict to Tailscale; `openFirewall = true` opens every interface.
          networking.firewall.interfaces.tailscale0.allowedTCPPorts = [ 21025 ];
        }
      ];
    };
  };
}
```

Create `/etc/overtick.env` readable by root only. The database lives at
`/var/lib/overtick/world.redb`; logs are in `journalctl -u overtick`.

**In a custom systemd unit**, set `Restart=on-failure`, `OOMPolicy=continue`, and
`FileDescriptorStoreMax=1`. Holding the listening socket across `systemctl restart`
keeps connected clients signed in. Without it, a player who opens another page during a
restart is signed out and told to restart Steam; opening the map again is enough.

### 3. Configure

Common `overtick serve` flags (`overtick serve --help` lists all). On NixOS, put them in
`services.overtick.settings` (for example `settings.sectors = "2x2"`); setting any key
replaces all module defaults (`sector = true`, `director = true`, `tick-ms = 1000`).

| Flag | Effect |
| :--- | :--- |
| `--db FILE` | Persist the world to `FILE` (without it, stopping loses all state) |
| `--sector`, `--sectors WxH` | Generate one 10×10 sector, or a `W×H` grid centered around `(0, 0)` |
| `--seed N` | Map generation seed |
| `--director` | Spawn invaders, strongholds, power banks, and deposits |
| `--tick-ms N` | Milliseconds per tick (default `200`) |
| `--season12` | Enable Season 12 rules; adds highway keeper lairs (including when loading a world created without `--season12`, where they stay if the flag is later removed) |
| `--load FILE` | Initialize a new `--db` from an official `db.json` or scenario JSON (pair with `--load-user`, `--load-password`, `--load-code`) |
| `--rules FILE` | Rules of a new world that are not the official ones; see below |
| `--mod FILE` | A `.wasm` that changes the world after each tick; see below. Give it on every start |
| `--closed-registration` | Block new account creation |
| `--wasm-only` | Run only raw `.wasm` bots; reject JS uploads and console commands (except blackbox keyframe requests) while keeping saved JS inert |
| `--start-at TIME` | Hold a new world at tick 1 until `TIME` (UTC offset required, e.g. `2026-12-31T20:00+11:00`) |
| `--paused` | Hold the world until `overtick admin resume` (requires `--db`) |
| `--history-dir DIR`, `--history-ticks N` | Save room replays to `DIR`, keeping all ticks or the latest `N` |
| `--cpu-limit N`, `--heap-mb N` | Per-player `Game.cpu.limit` (default `20`) and bot memory cap in MiB (default `256`, min `16`) |

Map flags, `--rules`, and `--start-at` apply only when creating a new world; once `--db` holds a
world, that world continues. Leave `--load` out after the first start: the server refuses
to start with it once `--db` holds a world.

**Rules (`--rules`).** A TOML file says what the world does differently. What it leaves out
stays official, and a name it does not know is an error:

```toml
[start]
gcl = 3            # global control level of a new player
level = 1          # of the controller in the room where a player places a spawn
safe_mode = 10_000 # ticks of safe mode in the room where a player places a spawn

[tower]
capacity = 300     # energy in a tower that a player builds
```

Who starts above level 1 has no safe modes in stock for the levels skipped.

The world keeps its rules: later starts need no `--rules`, and `new-world` takes them over
unless `serve` runs with another file. Players and towers from `--load` stay as that file has
them. Bots see the effect in the game, as in `tower.store.getCapacity(RESOURCE_ENERGY)`, but
constants such as `TOWER_CAPACITY` stay official.

**Mods (`--mod`).** For more than numbers, such as a boss with loot or points for holding a
room, write a function in Rust that runs after each tick:

```rust
use overtick_sdk::mods::{ModCommand, ModInput, ModOutput};

overtick_sdk::export_mod!(turn);

fn turn(input: &ModInput<'_>) -> ModOutput { /* … */ }
```

It sees every room and user, and answers with commands: put or change a creep, drop a
resource, add control points. It remembers only the `state` it returns, which is saved with
the world. Build it for `wasm32-unknown-unknown` as a `cdylib`, with the version of
`overtick-sdk` that the server was made with. When it fails, the log says so, and the world
goes on without that turn; a panic shows its message only in the simulator, where the same
function runs with `SimRunner::with_rule_mod(Box::new(CodeMod(turn)))`.
[`boss-mod`](/overtick-runtime-wasm/fixtures/boss-mod/src/lib.rs) is an example.

**Scheduled start (`--start-at`).** Before `TIME`, the world stays at tick 1 so nobody
gets a head start. Players can sign in, place or respawn-move a spawn, upload code, and
edit `Memory`. Construction sites, flags, and console commands wait for the first tick and are
lost if the server restarts first. Restarting preserves the start time, or runs
immediately once `TIME` has passed. To postpone, run `admin pause` (and pass `--paused`
across restarts), then `admin resume`.

**Replays.** Without `--history-dir`, the server keeps the latest 64 MiB of room replays
in memory and drops them on exit. `--history-dir` writes them to disk (roughly 1 GB/day
for a 4×4 map with 20 player rooms at 1 tick/s); `--history-ticks` prunes older chunks
(86,400 ticks/day at 1 tick/s). Replay writes pause with a log warning whenever free
disk space falls below 1 GiB. Use a dedicated directory per world (for example
`/var/lib/overtick/history` on NixOS); `admin backup` does not copy replays.

**JavaScript bots** each run in a worker process of their own (~120 MB for a mid-size
bot). On Linux that process can open no file or connection, so a player who breaks out of
V8 does not reach your tokens. This needs `/proc` and seccomp, which systemd and Docker
allow by default. On macOS the process is not locked, and on Windows there is none: let
only people you trust upload JavaScript there, or pass `--wasm-only`.

### 4. Let your friends in

The connection is not encrypted, so never open port `21025` to the internet. It is best to
share a LAN or a private network such as [Tailscale](https://tailscale.com), and give your
friends your address there and the port.

For strangers, put a proxy such as a Cloudflare Tunnel in front. It must also accept plain
HTTP, as the official client speaks nothing else. Whoever can read such a connection gets
the player's token and controls the account while it is valid (`admin revoke NAME` ends
it). If the proxy sets `X-Forwarded-Proto`, the server creates no lasting token over plain
HTTP; issue one with `admin token NAME`.

To encrypt the way to the proxy, the player runs [Caddy](https://caddyserver.com) and
connects the game to `localhost:21025`:

```bash
caddy reverse-proxy --from http://localhost:21025 --to https://HOST \
    --change-host-header --header-up "X-Forwarded-Proto: https"
```

Anyone who can reach the port can register while registration is open. Once all players
have joined, close registration via `overtick admin` and add `--closed-registration`.

### 5. Manage it while it runs

Run `overtick admin` on the server host as the OS user running `overtick serve`, pointing
at the same `--db`:

```bash
overtick admin --db world.redb status
# On NixOS:
sudo overtick admin --db /var/lib/overtick/world.redb status
```

| Command | Effect |
| :--- | :--- |
| `status` | Health, tick and phase timings, resource usage, and per-bot costs |
| `players` | Players, GCL, bot kind, owned rooms, and token prefixes |
| `token NAME` | Issue a persistent full-access token for `NAME` |
| `revoke NAME [PREFIX]` | Revoke all tokens and any password of `NAME`, or one token matching `PREFIX` |
| `say "TEXT"` | Pop up a message dialog for all connected game clients |
| `pause`, `resume` | Pause or resume ticks |
| `tick-ms N` | Change tick interval in milliseconds |
| `registration <open\|closed>` | Open or close account creation |
| `respawn NAME` | Remove all world objects of `NAME` (account and code remain) |
| `new-world [--seed N] [--sectors WxH] [--start-at TIME]` | Archive this world and generate a fresh map |
| `backup FILE` | Write a consistent database snapshot to a new `FILE` |

`pause`, `tick-ms`, and `registration` last until restart, when `serve` flags apply again.

#### A new world

`new-world` generates a fresh map using `serve`'s map flags, or `--sectors WxH`
(required when `serve` started without `--sector` or `--sectors`); `--seed N` and
`--start-at TIME` override seed and start time (`--start-at` clears an active pause;
otherwise `serve`'s `--start-at` or current pause stays in effect). For a fair start
without a fixed time, `pause`, then `new-world`, then `resume` once everybody has a spawn.

Accounts, tokens, badges, messages, and code carry over. Rooms, GCL, power, credits,
`Memory`, and segments reset to tick 1; clients reconnect after a few seconds to place a
new spawn.

The previous database is archived beside `--db` as `world-1.redb` (`world-2.redb`, ...),
and its replays move to `HISTORY_DIR/world-1`, exempt from `--history-ticks`. Both stay
until you delete them. To look at an old world, serve it on another port, held still:

```bash
overtick serve --db world-1.redb --history-dir history/world-1 \
    --paused --bind 0.0.0.0:21026
```

#### Tokens

External upload scripts require a token; the player must sign in once and pick a
username first. Admin- and player-created tokens never expire and can create further
tokens, so transmit them privately. Game-client session tokens expire after 24 hours
idle. On a leak, `revoke NAME` immediately invalidates every token and password and
drops token connections; the bot keeps ticking and Steam sign-in remains valid.

#### Back up and update

Use `overtick admin --db world.redb backup FILE` while live—never copy a running
`--db` file directly. Backups contain all auth tokens; keep them `0600`. To restore,
stop the server and replace `--db` with the backup.

Back up before updating. Stopping flushes the world cleanly, so upgrading only requires
restarting the binary. Raw `.wasm` bots need a rebuild only when a major server release
changes the wire format.

### 6. Troubleshoot

**Steam sign-in errors**:

| Client message / log | Cause and fix |
| :--- | :--- |
| `steam=false` in startup banner, or `authentication method is not supported` | `STEAM_KEY` is missing or empty in the server environment |
| `could not reach Steam` | Steam Web API failed or rejected `STEAM_KEY`; check server stderr |
| `could not authenticate` | Invalid or reused Steam ticket; restart Steam and Screeps |

**Reading `admin status`** (`watch -n 2` monitors live):

- `from tick to tick` stays near `--tick-ms` while `work in a tick` is below it.
  `fastest possible` can exceed `1000 / work` because game and web frames throttle to 5
  frames/s.
- Phases: `bots` (parallel bot execution), `world` (simulation), `replays`, `sending`,
  and `saving` (background database writes). Bots run side by side, so `bots` can be
  shorter than their CPU added up.
- Bots are sorted by `CPU avg` (code CPU alone on non-skipped ticks). `billed` adds
  `0.2 ms` for most intents. `skipped` counts ticks missed due to an empty bucket or
  failed startup; a JS bot whose worker repeatedly stalls the server rests for 5
  minutes.
- `server` memory excludes JS worker processes, listed per bot under `process MiB`.
  Each open game window or external tool counts as one connection; web viewers appear as
  `not signed in`.
- `SAVING FAILS` in `status` or `REPLAYS ARE NOT SAVED` in stderr means too little disk
  space (replays stop below 1 GiB free) or a write error.

## Play on a server

### 1. Connect

1. Launch Screeps from Steam and add the private server host and port (leave the server
   password blank).
2. Pick a username on first login.
3. Select a room and place your spawn.

If you cannot sign in, look the message up under [Troubleshoot](#6-troubleshoot).

### 2. Upload code

The in-game editor works as usual. Your own tools need a token:

1. Open a room, enter `overtick` in the console, and click `auth tokens` in the answer.
2. Generate a token with full access. It is shown once. Nothing happens if you ask for
   less than full access, or have 20 already.

If a token leaks, remove it on the same page, and all you do not know, since it could make
others. "Other sign-ins" there are those of the game itself, and all tokens from before
0.2.14. They expire after a day without use; then restart the game. Removing them keeps
the one you use.

The commands below read the token from `SCREEPS_TOKEN`. Replace `HOST` by the server's
address, and `http://HOST:21025` by `https://HOST` if the server is on the internet.

**Raw `.wasm` bot (`overtick-sdk`)**:

```bash
curl -H "X-Token: $SCREEPS_TOKEN" --data-binary @bot.wasm \
    http://HOST:21025/api/user/code
```

Runs directly in Wasmtime, replacing your JS branches. Console logs work; console
expressions are not evaluated.

**JavaScript bot** (or JS + `.wasm`, unless the host runs `--wasm-only`): point your
uploader at `http://HOST:21025`, or upload a single `main.js`:

```bash
jq -n --rawfile main main.js '{branch: "default", modules: {main: $main}}' |
    curl -H "X-Token: $SCREEPS_TOKEN" -H "Content-Type: application/json" \
        -d @- http://HOST:21025/api/user/code
```

Uploads return `{"ok":1,…}` or `{"error":…}`.

### 3. Compare yourselves

Open `http://HOST:21025/` in a browser (no login required) for the live world map:
territory, creeps, active fights, and zoomed room objects. Click a room to watch live or
scrub its replay slider (the URL links directly to that room); **Tour** cycles across
active rooms automatically.

Leaderboards rank control points and power beside the map. The game has them too: enter
`overtick` in the console of a room and click one in the answer. With `--season12`, the
Season 12 score (credits earned from NPC commodity buy orders) also appears on the web
page and in the client's left menu.
