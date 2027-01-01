# Running and joining a server

- [Run a server](#run-a-server): for the person hosting
- [Play on a server](#play-on-a-server): for everyone, the host included

## Run a server

### 1. Get a Steam key

Players sign in through Steam, which the server checks with a
[Steam Web API key](https://steamcommunity.com/dev/apikey). One key serves
everybody. Treat it like a password: the server reads it from the environment
variable `STEAM_KEY`, so keep it out of command lines and Git.

### 2. Start it

**With Cargo**, from a clone of this repository, once `STEAM_KEY` is exported:

```bash
cargo run --release -p overtick -- serve --sector --director \
    --tick-ms 1000 --db world.redb --bind 0.0.0.0:21025
```

**With Nix**, without a clone: replace `cargo run --release -p overtick --` by
`nix run github:Xerxes-2/overtick#overtick --`, here and below. The first run
compiles the server.

On Linux with glibc, Nix takes a V8 with newer security fixes than the `v8` crate
brings, from [our build of it](https://github.com/Xerxes-2/rusty_v8/tree/overtick/v158.1.0).
If strangers upload JavaScript, take it with Cargo too: set this for every
`cargo run`, here and below, as one without it goes back to the V8 of the crate.
On arm64, add `--features pointer-compression` after each `--release`. Leave
`RUSTY_V8_ARCHIVE` unset.

```bash
export RUSTY_V8_MIRROR='https://github.com/Xerxes-2/rusty_v8/releases/download/v{version}-overtick.2/{file}'
```

**On NixOS**, as a service that starts at boot:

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
          # Only over Tailscale; `openFirewall = true` opens every interface.
          networking.firewall.interfaces.tailscale0.allowedTCPPorts = [ 21025 ];
        }
      ];
    };
  };
}
```

Create `/etc/overtick.env` yourself, readable by root only. The world is saved
in `/var/lib/overtick/world.redb`, and `journalctl -u overtick` shows the log.

**In your own systemd unit**, set `Restart=on-failure`, `OOMPolicy=continue` and
`FileDescriptorStoreMax=1`. With the last, the port stays open during
`systemctl restart`. Without it the official client signs out whoever opens
another page meanwhile, and says to restart Steam; opening the map again once
the server is back signs in.

The first line the server prints must say `steam=true`. If it says
`steam=false`, it did not get the key.

### 3. Choose the world

These flags matter most; `overtick serve --help` lists the rest. On NixOS they
go in `services.overtick.settings`, as in `settings.sectors = "2x2"`. Setting
any replaces the module's defaults, `sector`, `director` and `tick-ms = 1000`.

| Flag | Effect |
| :--- | :--- |
| `--db FILE` | Saves the world. Without it, stopping the server loses everything |
| `--sector`, `--sectors WxH` | One 10×10 sector, or a grid of them around the middle of the map |
| `--seed N` | Another number gives another map |
| `--director` | Adds invaders, power banks and deposits |
| `--tick-ms N` | Milliseconds per tick; the default is 200 |
| `--season12` | Season 12 rules. A world made without it gets the keeper lairs on its highways; they stay if you leave the flag out again |
| `--closed-registration` | Nobody new can make an account; see step 4 |
| `--wasm-only` | Runs only bots uploaded as a raw `.wasm`. JavaScript uploads and console commands are refused, but for the keyframe request of the blackbox; saved scripts stay, but do not run |
| `--start-at TIME` | Holds a new world still until then; see below |
| `--paused` | Holds the world still until `overtick admin resume` |
| `--history-dir DIR`, `--history-ticks N` | Keeps room replays on disk, all of them or the last `N` ticks; see below |

**JavaScript bots** each run in a process of their own, of about 120 MB for a
mid-size bot. On Linux it can open no file or connection, so a player who breaks
out of V8 does not reach your tokens. That needs `/proc` and seccomp, which
Docker and systemd allow by default. On macOS the process is not locked, and on
Windows there is none: let only people you trust upload JavaScript there, or use
`--wasm-only`.

The map flags and `--start-at` only apply to a new world: once the `--db` file
holds one, that one continues.

**A common start.** With `--start-at 2026-12-31T20:00+11:00` (the offset from UTC
is required) a new world stays at tick 1 until that moment, so nobody gets a
head start. Until then players can sign in, place a spawn, move it by
respawning, upload code and edit Memory. Construction sites, flags and console
commands wait for the first tick, and are lost if the server restarts before
it. Restarting is otherwise safe: the server waits again, or runs at once if
the time has passed. To put the start off, `pause`, and `resume` at the new time;
`--paused` in the flags keeps it so if the server restarts.

**Replays.** The server remembers the last 64 MiB of room replays and forgets
them when it stops. With `--history-dir` it keeps them all: expect about 1 GB a
day on a 4x4 map with 20 player rooms at a tick a second, or limit them with
`--history-ticks`: a day is 86400 ticks at that speed. It stops writing them
while less than 1 GiB of the disk is free, and says so in the log. Give each
world its own directory, as `new-world` does; `backup` does not copy it. On
NixOS use one under `/var/lib/overtick`, such as
`settings.history-dir = "/var/lib/overtick/history"`.

### 4. Let your friends in

The connection is not encrypted, so do not open the port to the internet. It is best
to share a local network, or a private one such as
[Tailscale](https://tailscale.com), and give your friends your address there and
the port, 21025.

For strangers you need a proxy, such as a Cloudflare Tunnel. It has to accept
plain HTTP: the official client speaks nothing else. Whoever can read a player's
connection then sees the token of the game and controls the account while it is
valid; `revoke NAME` ends it. The server gives such a player no token that lasts,
if the proxy sets `X-Forwarded-Proto`; `admin token` makes one. To encrypt it all,
the player runs [Caddy](https://caddyserver.com) and joins `localhost`, port 21025:

```bash
caddy reverse-proxy --from http://localhost:21025 --to https://HOST \
    --change-host-header --header-up "X-Forwarded-Proto: https"
```

Anyone who can reach the port can register. Once everybody has signed in, run
`registration closed` as in step 5, and add `--closed-registration` so that it
stays closed after a restart.

### 5. Manage it while it runs

`overtick admin` talks to the running server, so nothing has to stop. Run it on
the same machine, as the user who runs the server, with the same `--db`:

```bash
cargo run --release -p overtick -- admin --db world.redb status
```

On NixOS:

```bash
sudo overtick admin --db /var/lib/overtick/world.redb status
```

| Command | Effect |
| :--- | :--- |
| `status` | Whether all is well, and what the last ticks and each bot cost; see below |
| `players` | Each player's rooms, code, and how their tokens start |
| `token NAME` | Prints a new token |
| `revoke NAME` | Ends all of a player's tokens and their password |
| `revoke NAME PREFIX` | Ends only the token that starts with `PREFIX` |
| `say "TEXT"` | Opens a dialog in the game of every player who is connected |
| `pause`, `resume` | Holds the world still, and lets it go on |
| `tick-ms N` | Another speed |
| `registration closed`, `registration open` | Whether anyone new can make an account |
| `respawn NAME` | Takes everything a player has out of the world |
| `new-world` | Ends this world and starts another; see below |
| `backup FILE` | Copies the world to a new file |

A pause, a speed and the registration setting last until the server restarts;
the flags of `serve` decide what it starts with.

**Is it fast enough?** In `status`, the time from tick to tick stays near the
wanted one while the work in a tick is shorter than that; `fastest possible` is
the rate at which there would be no pause between ticks. That can be higher than
the work in a tick suggests, as the game and the web page get at most five
frames a second. The work is split: `bots` runs the code, `world` applies the
rules, `replays`, `sending` and `saving` are for the history, the connections
and the database, whose disk works beside the ticks. The bots are in the order
of their CPU per tick that they ran. As in the game, most intents add 0.2 ms to
that, and bots run side by side, so `bots` can be shorter. They are `skipped`
with an empty bucket, or if they do not start. A player has a connection for
each window of the game and each tool; who only watches the web page is not
signed in. The memory of the server is without the processes of JavaScript bots,
which the table has. `watch -n 2` before the command keeps it on the screen.

**A new world.** `new-world` generates another map with the map flags the server
runs with, or the size in `--sectors WxH`, which a server without `--sector` or
`--sectors` needs; `--seed N` picks one again. Accounts, tokens, badges, messages
and code stay. Everything else starts afresh at tick 1: rooms, GCL, power,
credits, Memory and segments. Players are disconnected for a few seconds and
then have to place a spawn. For a common start give a
`--start-at TIME`, which also ends a pause, or `pause` first and `resume` once
everybody has. Without one, a `--start-at` among the flags still counts.

The old world goes to `world-1.redb` beside `world.redb`, the next to
`world-2.redb`, and its replays to `world-1` in the `--history-dir`, where
`--history-ticks` does not delete them. Both stay until you delete them. To look
at an old world, serve it on another port, held still:

```bash
overtick serve --db world-1.redb --history-dir history/world-1 \
    --paused --bind 0.0.0.0:21026
```

**Tokens.** A player who uploads code from outside the game needs one. They must
have signed in once and picked a name. Send it privately: it controls the
account and does not expire. Those that the game gets for itself do, after a day
without use. Players can also make and remove their own, see "Upload your code"
below. A token can make others, so if one leaks, `revoke NAME`
ends them all. They stop working at once, and so do the connections that use
them. The player's bot keeps running, and they can still sign in through Steam,
which gives the game a new token.

### Back up and update

`backup` works while the server runs. Do not copy the `--db` file of a running
server yourself. The backup holds every token, so keep it private. To go back
to one, stop the server and put it in place of the `--db` file.

Before an update, take a backup. Stopping the server saves the world, so an
update only needs a restart. Bots uploaded as a raw `.wasm` may need a rebuild
from the same overtick commit.

## Play on a server

### 1. Connect

1. Start Screeps from Steam and add a private server with the address and port
   the host gave you. Leave the server password empty.
2. The first time, pick a user name.
3. Choose a room and place your spawn.

### 2. Upload your code

The in-game editor works as usual. To upload from your own tools, make a token:
open a room, enter `overtick` in the console, click "auth tokens" in the answer,
and generate one with full access. It is shown once. Nothing happens if you ask
for less than full access, or have 20 already. The commands below expect the
token in `SCREEPS_TOKEN`; replace `HOST` by the server's address, and
`http://HOST:21025` by `https://HOST` if the server is on the internet.

The same page removes tokens. If one leaks, remove it and all you do not know,
since it could make others. "Other sign-ins" are those of the game itself, which
gets a token each time it connects, and all tokens from before overtick 0.2.14.
They expire after a day without use; then restart the game.
Removing them keeps the one you use.

**An overtick SDK bot**, as a raw `.wasm`:

```bash
curl -H "X-Token: $SCREEPS_TOKEN" --data-binary @bot.wasm \
    http://HOST:21025/api/user/code
```

This runs in Wasmtime and replaces your JavaScript branches on the server. The
console shows its log but cannot run commands.

**A JavaScript bot**, or a `.wasm` loaded by JavaScript, as on the official
server, unless the host allows only raw `.wasm`: point your upload script at `http://HOST:21025` with the token. Or, for
a single file:

```bash
jq -n --rawfile main main.js '{branch: "default", modules: {main: $main}}' |
    curl -H "X-Token: $SCREEPS_TOKEN" -H "Content-Type: application/json" \
        -d @- http://HOST:21025/api/user/code
```

Both answer `{"ok":1,…}` on success, and `{"error":…}` with the reason
otherwise.

### 3. Watch, and compare yourselves

`http://HOST:21025/` in a browser shows the world live, to anyone who can open it:
the land and creeps of each player, and who is fighting. Zoom in for sources and the
like. Click a room to watch it, and drag its slider to see what happened before; the
address then leads others to the same room. **Tour** goes from room to room by
itself.

Beside the map are the ranks by control points and by power. The game has these too:
enter `overtick` in the console of a room and click one in the answer.

With `--season12` there is also the season score, the credits you got for
commodities sold to NPC orders. In the game it is in the menu on the left.

### If you cannot sign in

| Message | Cause |
| :--- | :--- |
| `authentication method is not supported` | The server has no `STEAM_KEY` |
| `could not reach Steam` | The server got no usable answer from Steam; its log has the reason, such as a refused key |
| `could not authenticate` | Steam rejected your ticket; restart Steam and the game |
