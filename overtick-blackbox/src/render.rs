//! Draws a room, or a map of rooms, of one tick as a picture and, for what a reader cannot measure
//! in it, as text.

use std::{
    collections::BTreeMap,
    f64::consts::TAU,
    fmt::Write as _,
    iter::once,
    path::{Path, PathBuf},
};

use overtick_types::{
    BodyPart, BodyPartType, Pos, ROOM_SIZE, RoomName, StructureType, Terrain, TileTerrain,
    constants::BODYPART_HITS,
};
use resvg::{tiny_skia, usvg};
use serde::Deserialize;
use serde_json::Value;

pub use self::scene::read_json;
use self::{
    scene::{
        Players, Scene, is_creep, is_recording, is_spawning, kind_of, number, place,
        recorded_world, terrain_in, tick_of,
    },
    ways::Ground,
};
use crate::{BlackboxError, inspect::format_body, store::read_terrain};

mod scene;
mod ways;

const ROOM: i32 = ROOM_SIZE as i32;
const FONT: &str = "DejaVu Sans Mono, Noto Sans Mono, Liberation Mono, monospace";
const BACKGROUND: &str = "#26263a";
const PLAIN: &str = "#333";
const SWAMP: &str = "#2f3a1a";
const WALL: &str = "#0a0a0a";
const DEAD: &str = "#3a0d0d";
const SOURCE: &str = "#ffe56d";
/// A smaller room on a map shows nothing.
const MIN_ROOM_PIXELS: u32 = 10;

#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub room: RoomName,
    pub tick: Option<u32>,
    pub crop: Option<Crop>,
    pub terrain_dir: Option<PathBuf>,
    pub me: Option<String>,
    pub overlay: Overlay,
    /// The longer side of the picture, in pixels.
    pub size: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct Crop {
    pub middle: Pos,
    /// Tiles on each side of the middle.
    pub radius: u8,
}

/// What a bot adds to the picture. The renderer knows nothing of what it means.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Overlay {
    pub title: String,
    pub cells: Vec<OverlayCell>,
    pub arrows: Vec<OverlayArrow>,
    pub rooms: Vec<OverlayRoom>,
}

impl Overlay {
    fn tell_title(&self, text: &mut String) {
        if !self.title.is_empty() {
            let _ = writeln!(text, "overlay: {}", self.title);
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayRoom {
    pub room: RoomName,
    pub color: Option<String>,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayCell {
    pub x: i32,
    pub y: i32,
    pub color: Option<String>,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayArrow {
    pub from: (i32, i32),
    pub to: (i32, i32),
    pub color: String,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug)]
pub struct Picture {
    pub svg: String,
    /// Every creep by its number in the picture, and the structures with their hits.
    pub text: String,
}

fn msg(text: impl Into<String>) -> BlackboxError {
    BlackboxError::Msg(text.into())
}

pub fn render(input: &Path, opts: &RenderOptions) -> Result<Picture, BlackboxError> {
    let overlay = &opts.overlay;
    let tiles = overlay.cells.iter().map(|cell| (cell.x, cell.y));
    for (x, y) in tiles.chain(overlay.arrows.iter().flat_map(|arrow| [arrow.from, arrow.to])) {
        if !(0..ROOM).contains(&x) || !(0..ROOM).contains(&y) {
            return Err(msg(format!("overlay: {x},{y} is not in a room")));
        }
    }
    let scene = Scene::load(input, opts)?;
    Ok(Canvas::new(&scene, opts).draw())
}

/// Every room from `opts.room` to `to`, the two corners: who holds it and where the creeps are.
pub fn render_map(
    input: &Path,
    opts: &RenderOptions,
    to: RoomName,
) -> Result<Picture, BlackboxError> {
    let world = if is_recording(input) { recorded_world(input, opts)? } else { read_json(input)? };
    let rooms: BTreeMap<&str, &Value> = ["terrain", "rooms"]
        .iter()
        .flat_map(|key| world[*key].as_array().into_iter().flatten())
        .filter_map(|room| Some((room["name"].as_str()?, room)))
        .collect();
    if rooms.is_empty() {
        return Err(msg("a map needs a recording or a world file"));
    }
    let (left, right) = (opts.room.wx.min(to.wx), opts.room.wx.max(to.wx));
    let (top, bottom) = (opts.room.wy.min(to.wy), opts.room.wy.max(to.wy));
    let (columns, rows) =
        (u32::from(right.abs_diff(left)) + 1, u32::from(bottom.abs_diff(top)) + 1);
    if opts.size / columns.max(rows) < MIN_ROOM_PIXELS {
        return Err(msg(format!(
            "{columns} by {rows} rooms are too many for --size {}",
            opts.size
        )));
    }
    let shown: Vec<RoomName> = (top..=bottom)
        .flat_map(|wy| (left..=right).map(move |wx| RoomName::from_coords(wx, wy)))
        .collect();
    let mut tiles = Vec::new();
    for &name in &shown {
        let room = rooms.get(name.to_string().as_str()).copied().unwrap_or(&Value::Null);
        let filed = || read_terrain(opts.terrain_dir.as_deref()?, name);
        tiles.push(MapRoom {
            name,
            terrain: terrain_in(room)?.or_else(filed),
            objects: room["objects"].as_array().map(Vec::as_slice),
            overlay: opts.overlay.rooms.iter().find(|o| o.room == name),
        });
    }
    let mut players = Players::read(&world, opts.me.as_ref());
    players.give_colors(tiles.iter().filter_map(|tile| tile.objects).flatten());

    let scale = f64::from(opts.size) / f64::from(columns.max(rows)) / f64::from(ROOM);
    let side = f64::from(ROOM) * scale;
    let mut svg = svg_start(f64::from(columns) * side, f64::from(rows) * side);
    let tick = tick_of(&world, opts.tick)?.map_or_else(String::new, |tick| format!("t{tick}, "));
    let mut text = format!("{tick}rooms {} to {to}\n", opts.room);
    opts.overlay.tell_title(&mut text);
    text.push_str(&players.legend());
    text.push_str(MAP_KEY);
    for tile in &tiles {
        let corner = [tile.name.wx - left, tile.name.wy - top].map(|n| f64::from(n) * side);
        MapPen { players: &players, corner, scale, svg: &mut svg }.draw(tile);
        tile.describe(&players, &mut text);
    }
    let mut list = |what: &str, is_listed: fn(&MapRoom<'_>) -> bool| {
        let names: Vec<_> =
            tiles.iter().filter(|t| is_listed(t)).map(|t| t.name.to_string()).collect();
        if !names.is_empty() {
            let _ = writeln!(text, "{what}: {}", names.join(" "));
        }
    };
    list("terrain not known, drawn as plain", |tile| tile.terrain.is_none());
    list("out of sight", |tile| tile.objects.is_none());
    svg.push_str("</svg>\n");
    Ok(Picture { svg, text })
}

const MAP_KEY: &str = "\
terrain: black wall, green swamp, grey plain; a darker room was out of sight, so nobody knows what is there
square: spawn, tower or invader core; dot: creep; diamond: yellow source, white mineral; nothing else \
is drawn
under the name of a room: its holder and controller level, or who reserved it in brackets, then the overlay
a room has the tint of its holder's colour, or one that the overlay gives it
ways: the neighbours in reach of each other on foot inside the room; | parts those that are not; (x 3-9) \
only these tiles of the exit belong here; an exit that leads to no other still counts as a group; they \
tell nothing of the way to the middle of the room
as built: the ways that walls, buildings and our own sites of them, a foe's ramparts, portals (they \
take a creep away; a recording lacks those to another shard) and roads through terrain walls leave now, \
if these differ; creeps and danger do not count, nor does an object unknown to this tool, unless the \
recording calls it an obstacle; a room out of sight has only the ways of its terrain
ticks: the shortest path from exit to exit by the moves of PathFinder, as built, with a MOVE for each \
other part (a road or plain takes 1, a swamp 5): the least between their nearest tiles, and the most \
from any tile of one to the nearest of the other; the step into the next room is free, so the shortest \
path of a route lies between the sums over its rooms, unless one of them has only some tiles of an \
exit; PathFinder may settle for some ticks more; a controller, spawn or invader core stands for the \
tiles next to it, so a route may start or end there; without a leg from an exit to it there is no way \
between them inside the room, and none to it means from no exit: walls or buildings cut it off; to or \
from anything else add the walk
";

struct MapRoom<'a> {
    name: RoomName,
    terrain: Option<Terrain>,
    /// `None`: out of sight.
    objects: Option<&'a [Value]>,
    overlay: Option<&'a OverlayRoom>,
}

impl<'a> MapRoom<'a> {
    fn controller(&self) -> Option<&'a Value> {
        self.objects?.iter().find(|o| kind_of(o) == "controller")
    }

    fn shown_objects(&self) -> impl Iterator<Item = &'a Value> + use<'a> {
        let objects = self.objects.into_iter().flatten().filter(|o| !is_spawning(o));
        objects.filter(|o| is_creep(o) || matches!(kind_of(o), "spawn" | "tower" | "invaderCore"))
    }

    fn resources(&self) -> impl Iterator<Item = &'a Value> + use<'a> {
        let objects = self.objects.into_iter().flatten();
        objects.filter(|o| matches!(kind_of(o), "source" | "mineral"))
    }

    /// Who holds it, and the text of the overlay.
    fn notes(&self, players: &Players) -> impl Iterator<Item = String> + use<> {
        let holder = self.controller().and_then(|controller| {
            let reserver = &controller["reservation"];
            if controller["user"].is_string() {
                Some(format!("{} L{}", players.owner(controller), number(controller, "level")))
            } else {
                reserver["user"].is_string().then(|| format!("({})", players.owner(reserver)))
            }
        });
        let note = self.overlay.map(|o| o.text.clone()).filter(|text| !text.is_empty());
        holder.into_iter().chain(note)
    }

    fn ways(&self, players: &Players) -> Option<String> {
        let mut ground = Ground::new(self.name, self.terrain.as_ref()?);
        let by_terrain = ground.ways();
        let objects = || self.objects.into_iter().flatten();
        let at = |object: &Value| place(object).and_then(|(x, y)| Pos::new(x as u8, y as u8));
        // A road leads through a wall of the terrain.
        let roads = objects().filter(|o| kind_of(o) == "road");
        roads.filter_map(at).for_each(|at| ground.pave(at));
        let closed = objects().filter(|o| kind_of(o) == "portal" || players.are_blocked_by(o));
        closed.filter_map(at).for_each(|at| ground.close(at));
        let targets =
            objects().filter(|o| matches!(kind_of(o), "controller" | "spawn" | "invaderCore"));
        let name = |object, at: Pos| format!("{} {},{}", kind_of(object), at.x(), at.y());
        let targets: Vec<_> = targets.filter_map(|o| at(o).map(|at| (name(o, at), at))).collect();
        let (as_built, ticks) = (ground.ways(), ground.ticks(&targets));
        let mut text = format!("ways {by_terrain}");
        if as_built != by_terrain {
            let _ = write!(text, ", as built {as_built}");
        }
        if !ticks.is_empty() {
            let _ = write!(text, ", ticks {ticks}");
        }
        Some(text)
    }

    /// A room with nothing to say is left out.
    fn describe(&self, players: &Players, text: &mut String) {
        let mut counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        for object in self.shown_objects() {
            *counts.entry((players.owner(object), kind_of(object))).or_default() += 1;
        }
        let counts = counts.iter().map(|((owner, kind), n)| format!("{owner} {n} {kind}"));
        let resources = self.resources().filter_map(|object| {
            let (x, y) = place(object)?;
            let mineral = object["mineralType"].as_str().map(|kind| format!(" {kind}"));
            Some(format!("{}{} {x},{y}", kind_of(object), mineral.unwrap_or_default()))
        });
        let facts = self.notes(players).chain(counts).chain(resources).chain(self.ways(players));
        let facts: Vec<_> = facts.collect();
        if !facts.is_empty() {
            let _ = writeln!(text, "{}: {}", self.name, facts.join(", "));
        }
    }
}

struct MapPen<'a> {
    players: &'a Players,
    corner: [f64; 2],
    scale: f64,
    svg: &'a mut String,
}

impl MapPen<'_> {
    fn draw(&mut self, room: &MapRoom<'_>) {
        self.fill(&format!(r#"fill="{PLAIN}""#));
        if let Some(terrain) = &room.terrain {
            self.draw_terrain(terrain);
        }
        if let Some(controller) = room.controller().filter(|o| o["user"].is_string()) {
            let color = self.players.color(controller);
            self.fill(&format!(r#"fill="{color}" fill-opacity="0.16""#));
        }
        if let Some(color) = room.overlay.and_then(|o| o.color.as_deref()) {
            self.fill(&format!(r#"fill="{}" fill-opacity="0.3""#, escape(color)));
        }
        self.fill(r##"fill="none" stroke="#777""##);
        if room.objects.is_none() {
            self.fill(r##"fill="#000" fill-opacity="0.35""##);
        }
        self.draw_labels(room);
        // Last, or a name hides what is behind it.
        self.draw_resources(room);
        self.draw_objects(room);
    }

    /// The left, top, width and height are in tiles.
    fn rect(&mut self, tiles: [f64; 4], style: &str) {
        let [left, top, width, height] = tiles.map(|n| n * self.scale);
        rect(self.svg, [self.corner[0] + left, self.corner[1] + top, width, height], style);
    }

    fn fill(&mut self, style: &str) {
        self.rect([0.0, 0.0, f64::from(ROOM), f64::from(ROOM)], style);
    }

    fn draw_terrain(&mut self, terrain: &Terrain) {
        for y in 0..ROOM_SIZE {
            let tiles: Vec<_> = (0..ROOM_SIZE).map(|x| tile_at(terrain, x, y)).collect();
            let mut column = 0;
            for run in tiles.chunk_by(|a, b| a == b) {
                if run[0] != TileTerrain::Plain {
                    let color = terrain_color(run[0]);
                    let style = format!(r#"fill="{color}" shape-rendering="crispEdges""#);
                    // Rows overlap by a hair, or the plain shows through between them.
                    self.rect([f64::from(column), f64::from(y), run.len() as f64, 1.05], &style);
                }
                column += run.len() as u32;
            }
        }
    }

    fn draw_objects(&mut self, room: &MapRoom<'_>) {
        for object in room.shown_objects() {
            let size = if is_creep(object) { 1.8 } else { 3.0 };
            let Some((x, y)) = place(object) else { continue };
            let at = |tile: i32| f64::from(tile) + 0.5 - size / 2.0;
            let round = if is_creep(object) { size * self.scale } else { 0.0 };
            let color = self.players.color(object);
            let style = format!(r##"rx="{round:.1}" fill="{color}" stroke="#000""##);
            self.rect([at(x), at(y), size, size], &style);
        }
    }

    fn draw_resources(&mut self, room: &MapRoom<'_>) {
        for object in room.resources() {
            let color = if kind_of(object) == "source" { SOURCE } else { "#fff" };
            let Some((x, y)) = place(object) else { continue };
            let [x, y] = [(x, self.corner[0]), (y, self.corner[1])]
                .map(|(tile, corner)| corner + (f64::from(tile) + 0.5) * self.scale);
            let r = 2.0 * self.scale;
            let _ = writeln!(
                self.svg,
                r##"<path d="M{x:.1} {:.1}L{:.1} {y:.1}L{x:.1} {:.1}L{:.1} {y:.1}Z" fill="{color}" stroke="#000"/>"##,
                y - r,
                x + r,
                y + r,
                x - r
            );
        }
    }

    fn draw_labels(&mut self, room: &MapRoom<'_>) {
        let ([x, y], side) = (self.corner, f64::from(ROOM) * self.scale);
        for (index, line) in once(room.name.to_string()).chain(room.notes(self.players)).enumerate()
        {
            let size = if index == 0 { side * 0.13 } else { side * 0.1 };
            let down = (index as f64 * 0.12 + 0.13) * side;
            let _ = writeln!(
                self.svg,
                r##"<text x="{:.1}" y="{:.1}" font-size="{size:.1}" fill="#fff" stroke="#000" stroke-width="{:.1}" paint-order="stroke">{}</text>"##,
                x + side * 0.03,
                y + down,
                size * 0.2,
                escape(&line)
            );
        }
    }
}

fn tile_at(terrain: &Terrain, x: u8, y: u8) -> TileTerrain {
    Pos::new(x, y).map_or(TileTerrain::Wall, |at| terrain.get(at))
}

const fn terrain_color(tile: TileTerrain) -> &'static str {
    match tile {
        TileTerrain::Plain => PLAIN,
        TileTerrain::Swamp => SWAMP,
        TileTerrain::Wall => WALL,
    }
}

fn rect(svg: &mut String, [x, y, width, height]: [f64; 4], style: &str) {
    let _ = writeln!(
        svg,
        r#"<rect x="{x:.1}" y="{y:.1}" width="{width:.1}" height="{height:.1}" {style}/>"#
    );
}

fn svg_start(width: f64, height: f64) -> String {
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.0}" height="{height:.0}" font-family="{FONT}" font-weight="bold"><rect width="100%" height="100%" fill="{BACKGROUND}"/>"##
    )
}

pub fn to_png(svg: &str) -> Result<Vec<u8>, BlackboxError> {
    let mut fonts = usvg::fontdb::Database::new();
    fonts.load_system_fonts();
    if fonts.is_empty() {
        return Err(msg("no font on this machine: write an .svg instead"));
    }
    let fonts = usvg::FontdbResolver::new(move || fonts);
    let resolvers = usvg::Resolvers { font: &fonts, ..usvg::Resolvers::default() };
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default(), &resolvers)
        .map_err(|e| msg(format!("svg: {e}")))?;
    let size = tree.size().to_int_size();
    let mut pixels = tiny_skia::Pixmap::new(size.width(), size.height())
        .ok_or_else(|| msg("the picture has no size"))?;
    resvg::render(&tree, tiny_skia::Transform::default(), &mut pixels.as_mut());
    pixels.encode_png().map_err(|e| msg(format!("png: {e}")))
}

/// In the colours of the official client.
const PARTS: [(BodyPartType, &str); 8] = [
    (BodyPartType::Tough, "#ffffff"),
    (BodyPartType::Move, "#a9b7c6"),
    (BodyPartType::Work, "#ffe56d"),
    (BodyPartType::Carry, "#777777"),
    (BodyPartType::Attack, "#f93842"),
    (BodyPartType::RangedAttack, "#5d80ff"),
    (BodyPartType::Heal, "#65fd62"),
    (BodyPartType::Claim, "#b99cfb"),
];

fn key() -> String {
    let codes = |is_listed: fn(StructureType) -> bool| {
        let listed = StructureType::ALL.iter().filter(|kind| is_listed(**kind));
        let codes = listed.filter_map(|kind| Some((structure_code(*kind)?, kind.screeps_name())));
        codes.map(|(code, name)| format!("{code} {name}")).collect::<Vec<_>>().join(", ")
    };
    let (solid, open) = (codes(StructureType::is_obstacle), codes(|kind| !kind.is_obstacle()));
    format!(
        "\
terrain: black wall (no way through), green swamp (slow), grey plain
walkable: road (grey dot), container (hollow square), our own or a public rampart (frame, no cross), \
letters without a box ({open})
blocks the way: boxes ({solid}, D deposit), walls (brown, with their hits), a foe's rampart (crossed), \
large yellow source, mineral (an extractor is a ring around it), L controller with its level
may block: box with ?, unknown to this tool
construction site: dashed circle with the letters of the building, or R rampart, W wall, rd road, \
C container, X extractor; ours blocks us if the building will, a foe's is crushed by stepping on it
small yellow dot: dropped resource; x: tombstone or ruin; red circle Nk: a nuke lands here
creeps: numbered; the ring is the body: red attack, blue ranged, green heal, yellow work, \
dark grey carry, light grey move, white tough, purple claim, dark red destroyed; \
dark red in the middle: it died on this tick
arrows: red attack, dark red hit back, orange dismantle, blue ranged, green heal, yellow build, repair, \
harvest, upgrade or reserve, purple power, white transfer, the last of each kind; they point to where \
the target stands after its move, if the text names it; a ring in such a colour: on itself, a square: \
on what shares its tile; a dashed blue ring: a mass attack on all foes within 3; a dotted line is where \
a creep came from
no known action: a recording holds only the events that its bot asked for, and any other input tells \
of no transfer of a creep and of no hit back, and calls a dismantle an attack
below, creeps have hits, body (boosts in brackets), cargo and action; structures but roads have hits \
and store
"
    )
}

/// The `actionLog` keys that aim at a tile, and the colour of their arrows.
const ACTIONS: [(&str, &str); 14] = [
    ("attack", "#ff1744"),
    ("hitBack", "#b71c1c"),
    ("dismantle", "#ff9100"),
    ("rangedAttack", "#5d80ff"),
    ("heal", "#00e676"),
    ("rangedHeal", "#b9f6ca"),
    ("repair", "#ffee58"),
    ("build", "#ffee58"),
    ("harvest", "#ffee58"),
    ("upgradeController", "#ffee58"),
    ("reserveController", "#ffee58"),
    ("power", "#b99cfb"),
    ("transfer", "#e0e0e0"),
    ("transferEnergy", "#e0e0e0"),
];

/// Nothing for what has a sign of its own.
const fn structure_code(kind: StructureType) -> Option<&'static str> {
    Some(match kind {
        StructureType::Spawn => "S",
        StructureType::Extension => "E",
        StructureType::Tower => "T",
        StructureType::Storage => "St",
        StructureType::Terminal => "Tm",
        StructureType::Link => "Lk",
        StructureType::Lab => "Lb",
        StructureType::Factory => "F",
        StructureType::Observer => "O",
        StructureType::Nuker => "N",
        StructureType::PowerSpawn => "PS",
        StructureType::InvaderCore => "IC",
        StructureType::KeeperLair => "KL",
        StructureType::PowerBank => "PB",
        StructureType::Portal => "P",
        StructureType::TerminalNode => "TN",
        StructureType::Extractor
        | StructureType::Container
        | StructureType::Controller
        | StructureType::Rampart
        | StructureType::ConstructedWall
        | StructureType::Road => return None,
    })
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")
}

/// 48300 as `48k`: a tile has no room for more.
fn short_hits(hits: u64) -> String {
    match hits {
        0..1000 => hits.to_string(),
        1000..10_000 => format!("{:.1}k", hits as f64 / 1e3),
        10_000..1_000_000 => format!("{}k", hits / 1000),
        1_000_000..10_000_000 => format!("{:.1}M", hits as f64 / 1e6),
        _ => format!("{}M", hits / 1_000_000),
    }
}

/// What it holds, or how much of it lies on the ground.
fn store_text(object: &Value) -> String {
    let dropped = object["resourceType"].as_str().filter(|_| !object["store"].is_object());
    let held = object["store"].as_object().into_iter().flatten();
    held.map(|(resource, amount)| (resource.as_str(), amount.as_f64()))
        .chain(dropped.map(|resource| (resource, object[resource].as_f64())))
        .filter_map(|(resource, amount)| Some((resource, amount.filter(|a| *a > 0.0)?)))
        .map(|(resource, amount)| format!("{resource} {amount}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn body_of(creep: &Value) -> Vec<BodyPart> {
    let part = |part: &Value| {
        Some(BodyPart {
            kind: part["type"].as_str()?.parse().ok()?,
            hits: part["hits"].as_f64().map_or(BODYPART_HITS, |hits| hits as u8),
            boost: part["boost"].as_str().and_then(|boost| boost.parse().ok()),
        })
    };
    creep["body"].as_array().into_iter().flatten().filter_map(part).collect()
}

struct Canvas<'a> {
    scene: &'a Scene,
    opts: &'a RenderOptions,
    left: i32,
    top: i32,
    /// How many tiles it shows in a row.
    side: i32,
    cell: f64,
    svg: String,
    numbers: BTreeMap<&'a str, usize>,
}

impl<'a> Canvas<'a> {
    fn new(scene: &'a Scene, opts: &'a RenderOptions) -> Self {
        let (left, top, side) = opts.crop.map_or((0, 0, ROOM), |Crop { middle, radius }| {
            let radius = i32::from(radius);
            let side = (2 * radius + 1).min(ROOM);
            let start = |tile: u8| (i32::from(tile) - radius).clamp(0, ROOM - side);
            (start(middle.x()), start(middle.y()), side)
        });
        let cell = f64::from(opts.size) / f64::from(side + 2);
        Self { scene, opts, left, top, side, cell, svg: String::new(), numbers: BTreeMap::new() }
    }

    fn shows(&self, (x, y): (i32, i32)) -> bool {
        (self.left..self.left + self.side).contains(&x)
            && (self.top..self.top + self.side).contains(&y)
    }

    fn middle(&self, (x, y): (i32, i32)) -> (f64, f64) {
        let at = |tile: i32, start: i32| (f64::from(tile - start) + 1.5) * self.cell;
        (at(x, self.left), at(y, self.top))
    }

    fn square(&mut self, tile: (i32, i32), share: f64, style: &str) {
        let ((x, y), size) = (self.middle(tile), self.cell * share);
        rect(&mut self.svg, [x - size / 2.0, y - size / 2.0, size, size], style);
    }

    fn circle(&mut self, tile: (i32, i32), share: f64, style: &str) {
        let ((x, y), r) = (self.middle(tile), self.cell * share);
        let _ = writeln!(self.svg, r#"<circle cx="{x:.1}" cy="{y:.1}" r="{r:.1}" {style}/>"#);
    }

    /// `down` and `height` are shares of a tile. Dark edges keep it legible on any colour.
    fn text(&mut self, tile: (i32, i32), down: f64, height: f64, color: &str, text: &str) {
        let (x, y) = self.middle(tile);
        let (y, size) = (y + (down + height * 0.36) * self.cell, height * self.cell);
        let (edge, text, color) = (size * 0.18, escape(text), escape(color));
        let _ = writeln!(
            self.svg,
            r##"<text x="{x:.1}" y="{y:.1}" font-size="{size:.1}" fill="{color}" stroke="#000" stroke-width="{edge:.1}" paint-order="stroke" text-anchor="middle">{text}</text>"##
        );
    }

    fn arrow(&mut self, from: (i32, i32), to: (i32, i32), color: &str, width: f64) {
        if from == to {
            return;
        }
        let ((x1, y1), (x2, y2)) = (self.middle(from), self.middle(to));
        let length = (x2 - x1).hypot(y2 - y1);
        let (ux, uy) = ((x2 - x1) / length, (y2 - y1) / length);
        let (start, head) = (0.3 * self.cell, 0.24 * self.cell);
        let (sx, sy) = (ux.mul_add(start, x1), uy.mul_add(start, y1));
        let (tx, ty) = (ux.mul_add(-0.12 * self.cell, x2), uy.mul_add(-0.12 * self.cell, y2));
        let (bx, by) = (ux.mul_add(-head, tx), uy.mul_add(-head, ty));
        let (wx, wy) = (-uy * head * 0.6, ux * head * 0.6);
        let _ = writeln!(
            self.svg,
            r#"<path d="M{sx:.1} {sy:.1}L{bx:.1} {by:.1}" stroke="{color}" stroke-width="{width:.1}" fill="none"/><path d="M{tx:.1} {ty:.1}L{:.1} {:.1}L{:.1} {:.1}Z" fill="{color}"/>"#,
            bx + wx,
            by + wy,
            bx - wx,
            by - wy
        );
    }

    fn draw(mut self) -> Picture {
        let side = f64::from(self.side + 2) * self.cell;
        self.svg = svg_start(side, side);
        self.draw_terrain();
        for cell in &self.opts.overlay.cells {
            if let Some(color) = cell.color.as_deref().filter(|_| self.shows((cell.x, cell.y))) {
                let style = format!(r#"fill="{}" fill-opacity="0.45""#, escape(color));
                self.square((cell.x, cell.y), 1.0, &style);
            }
        }
        let scene = self.scene;
        let mut shown: Vec<(&Value, (i32, i32))> = scene
            .objects
            .iter()
            .filter_map(|o| Some((o, place(o)?)))
            .filter(|(o, at)| self.shows(*at) && !is_spawning(o))
            .collect();
        // Ramparts and creeps last: they lie over what shares their tile.
        let layer = |kind: &str| match kind {
            "road" => 0,
            "rampart" => 2,
            "creep" | "powerCreep" => 3,
            _ => 1,
        };
        shown.sort_by_key(|(o, (x, y))| (layer(kind_of(o)), !scene.players.owns(o), *y, *x));
        let creeps: Vec<_> =
            shown.iter().filter(|(o, _)| layer(kind_of(o)) == 3).copied().collect();
        let ids = creeps.iter().zip(1..).filter_map(|((o, _), n)| Some((o["_id"].as_str()?, n)));
        self.numbers = ids.collect();
        for &(object, at) in &shown {
            self.draw_object(object, at);
        }
        for (creep, at) in &creeps {
            self.draw_trail(creep, *at);
            self.draw_creep(creep, *at);
        }
        for object in &scene.objects {
            self.draw_actions(object);
        }
        for (object, at) in shown.iter().filter(|(o, _)| kind_of(o) == "rampart") {
            self.text(*at, 0.34, 0.27, "#fff", &short_hits(number(object, "hits")));
        }
        for (index, (_, at)) in creeps.iter().enumerate() {
            self.text(*at, 0.0, 0.4, "#fff", &(index + 1).to_string());
        }
        self.draw_overlay();
        self.draw_axes();
        self.svg.push_str("</svg>\n");
        let text = self.describe(&shown, &creeps);
        Picture { svg: self.svg, text }
    }

    fn draw_terrain(&mut self) {
        for y in self.top..self.top + self.side {
            for x in self.left..self.left + self.side {
                let tile = self.scene.terrain.as_ref().map(|t| tile_at(t, x as u8, y as u8));
                let color = tile.map_or(PLAIN, terrain_color);
                let style = format!(r##"fill="{color}" stroke="#262626" stroke-width="1""##);
                self.square((x, y), 1.0, &style);
            }
        }
    }

    fn draw_object(&mut self, object: &Value, at: (i32, i32)) {
        let color = self.scene.players.color(object);
        match kind_of(object) {
            "creep" | "powerCreep" => {}
            "source" => {
                let style = format!(r##"fill="{SOURCE}" stroke="#fff" stroke-width="2""##);
                self.circle(at, 0.3, &style);
            }
            "mineral" => {
                self.circle(at, 0.36, r##"fill="#616161" stroke="#fff" stroke-width="2""##);
                self.text(at, 0.0, 0.4, "#fff", object["mineralType"].as_str().unwrap_or("?"));
            }
            "tombstone" | "ruin" => self.text(at, 0.0, 0.5, "#8d8d8d", "x"),
            "nuke" => {
                self.circle(at, 0.44, r##"fill="none" stroke="#ff1744" stroke-width="4""##);
                self.text(at, 0.0, 0.4, "#ff1744", "Nk");
            }
            "constructionSite" => {
                let kind = object["structureType"].as_str().unwrap_or_default();
                let code = match kind.parse() {
                    Ok(StructureType::Rampart) => "R",
                    Ok(StructureType::ConstructedWall) => "W",
                    Ok(StructureType::Road) => "rd",
                    Ok(StructureType::Container) => "C",
                    Ok(StructureType::Extractor) => "X",
                    kind => kind.ok().and_then(structure_code).unwrap_or("?"),
                };
                let style = format!(
                    r#"fill="none" stroke="{color}" stroke-width="{:.1}" stroke-dasharray="{1:.1} {1:.1}""#,
                    self.cell * 0.06,
                    self.cell * 0.12
                );
                self.circle(at, 0.36, &style);
                self.text(at, 0.0, 0.34, color, code);
            }
            kind if object["resourceType"].is_string() || kind == "energy" => {
                self.circle(at, 0.13, r##"fill="#ffe56d""##);
            }
            kind => self.draw_structure(object, kind.parse().ok(), at),
        }
    }

    fn draw_structure(&mut self, object: &Value, kind: Option<StructureType>, at: (i32, i32)) {
        let color = self.scene.players.color(object);
        let hollow = |width: f64| {
            format!(r#"fill="none" stroke="{color}" stroke-width="{:.1}""#, self.cell * width)
        };
        match kind {
            Some(StructureType::Road) => self.circle(at, 0.14, r##"fill="#6b6b6b""##),
            Some(StructureType::ConstructedWall) => {
                self.square(at, 0.94, r##"fill="#5d4037" stroke="#a1887f" stroke-width="2""##);
                self.text(at, 0.0, 0.32, "#fff", &short_hits(number(object, "hits")));
            }
            Some(StructureType::Rampart) => self.draw_rampart(object, at),
            Some(StructureType::Container) => self.square(at, 0.5, &hollow(0.05)),
            Some(StructureType::Extractor) => self.circle(at, 0.46, &hollow(0.07)),
            Some(StructureType::Controller) => {
                let style = format!(r##"fill="#111" stroke="{color}" stroke-width="4""##);
                self.circle(at, 0.44, &style);
                self.text(at, 0.0, 0.4, "#fff", &format!("L{}", number(object, "level")));
            }
            Some(kind) if !kind.is_obstacle() => {
                self.text(at, 0.0, 0.5, color, structure_code(kind).unwrap_or("?"));
            }
            kind => {
                let code = if kind_of(object) == "deposit" { Some("D") } else { None };
                let code = code.or_else(|| kind.and_then(structure_code)).unwrap_or("?");
                let style = format!(r##"fill="#1e1e1e" stroke="{color}" stroke-width="3" rx="6""##);
                self.square(at, 0.8, &style);
                self.text(at, -0.02, 0.42, "#fff", code);
            }
        }
    }

    fn draw_rampart(&mut self, object: &Value, at: (i32, i32)) {
        let color = self.scene.players.color(object);
        let style = format!(
            r#"fill="{color}" fill-opacity="0.22" stroke="{color}" stroke-width="{:.1}""#,
            self.cell * 0.07
        );
        self.square(at, 0.93, &style);
        if self.scene.players.are_blocked_by(object) {
            let ((x, y), r) = (self.middle(at), self.cell * 0.46);
            let (left, right, top, bottom) = (x - r, x + r, y - r, y + r);
            let _ = writeln!(
                self.svg,
                r#"<path d="M{left:.1} {top:.1}L{right:.1} {bottom:.1}M{right:.1} {top:.1}L{left:.1} {bottom:.1}" stroke="{color}" stroke-opacity="0.7" stroke-width="{:.1}"/>"#,
                self.cell * 0.05
            );
        }
    }

    fn draw_creep(&mut self, creep: &Value, at: (i32, i32)) {
        let color = if self.scene.is_dead(creep) { DEAD } else { self.scene.players.color(creep) };
        self.circle(at, 0.3, &format!(r##"fill="{color}" stroke="#000" stroke-width="2""##));
        let body = body_of(creep);
        let (x, y) = self.middle(at);
        let (r, width) = (0.36 * self.cell, 0.13 * self.cell);
        let point = |turn: f64| {
            let (sin, cos) = (turn * TAU).sin_cos();
            (sin.mul_add(r, x), cos.mul_add(-r, y))
        };
        let mut from = 0.0;
        for (kind, part_color) in PARTS {
            for (live, paint) in [(true, part_color), (false, DEAD)] {
                let count = body.iter().filter(|p| p.kind == kind && (p.hits > 0) == live).count();
                if count == 0 {
                    continue;
                }
                // A full turn has no direction to draw in.
                let to = (from + count as f64 / body.len() as f64).min(from + 0.999);
                let ((x1, y1), (x2, y2)) = (point(from), point(to));
                let large = i32::from(to - from > 0.5);
                let _ = writeln!(
                    self.svg,
                    r#"<path d="M{x1:.1} {y1:.1}A{r:.1} {r:.1} 0 {large} 1 {x2:.1} {y2:.1}" fill="none" stroke="{paint}" stroke-width="{width:.1}"/>"#
                );
                from = to;
            }
        }
    }

    fn draw_trail(&mut self, creep: &Value, at: (i32, i32)) {
        let scene = self.scene;
        let points: Vec<String> = once(&at)
            .chain(scene.trail(creep))
            .map(|at| self.middle(*at))
            .map(|(x, y)| format!("{x:.1},{y:.1}"))
            .collect();
        let _ = writeln!(
            self.svg,
            r#"<polyline points="{}" fill="none" stroke="{}" stroke-opacity="0.6" stroke-width="{:.1}" stroke-linejoin="round" stroke-dasharray="{:.1}"/>"#,
            points.join(" "),
            scene.players.color(creep),
            self.cell * 0.1,
            self.cell * 0.12
        );
    }

    fn draw_actions(&mut self, object: &Value) {
        let Some(at) = place(object) else { return };
        let log = &object["actionLog"];
        for (key, color) in ACTIONS {
            let Some(target) = place(&log[key]) else { continue };
            if at == target && self.shows(at) {
                let style = format!(
                    r#"fill="none" stroke="{color}" stroke-width="{:.1}""#,
                    self.cell * 0.09
                );
                // Only a creep can be healed, and a power with no target is for its own good.
                let is_itself = log[key]["id"].as_str().map_or_else(
                    || matches!(key, "heal" | "rangedHeal" | "power"),
                    |id| object["_id"] == id,
                );
                if is_itself {
                    self.circle(at, 0.5, &style);
                } else {
                    self.square(at, 0.9, &style);
                }
            } else if self.shows(at) || self.shows(target) {
                self.arrow(at, target, color, self.cell * 0.09);
            }
        }
        if !log["rangedMassAttack"].is_null() && self.shows(at) {
            let style = format!(
                r##"fill="none" stroke="#5d80ff" stroke-width="{:.1}" stroke-dasharray="{:.1}""##,
                self.cell * 0.08,
                self.cell * 0.15
            );
            self.circle(at, 0.56, &style);
        }
    }

    fn draw_overlay(&mut self) {
        let overlay = &self.opts.overlay;
        for arrow in &overlay.arrows {
            if self.shows(arrow.from) || self.shows(arrow.to) {
                self.arrow(arrow.from, arrow.to, &escape(&arrow.color), self.cell * 0.06);
                self.text(arrow.to, -0.36, 0.26, &arrow.color, &arrow.text);
            }
        }
        for cell in overlay.cells.iter().filter(|cell| !cell.text.is_empty()) {
            if self.shows((cell.x, cell.y)) {
                self.text((cell.x, cell.y), -0.34, 0.26, "#fff", &cell.text);
            }
        }
    }

    /// Drawn last, over what an arrow or a volley throws into the margin.
    fn draw_axes(&mut self) {
        let (cell, side) = (self.cell, f64::from(self.side + 2) * self.cell);
        let far = side - cell;
        for (x, y, width, height) in [
            (0.0, 0.0, side, cell),
            (0.0, far, side, cell),
            (0.0, 0.0, cell, side),
            (far, 0.0, cell, side),
        ] {
            let style = format!(r#"fill="{BACKGROUND}""#);
            rect(&mut self.svg, [x, y, width, height], &style);
        }
        let (step, height) = if self.side > 25 { (5, 0.9) } else { (1, 0.42) };
        let (left, top, tiles) = (self.left, self.top, self.side);
        for i in 0..tiles {
            let (x, y) = (left + i, top + i);
            if x % step == 0 {
                self.text((x, top - 1), 0.0, height, "#ddd", &x.to_string());
                self.text((x, top + tiles), 0.0, height, "#ddd", &x.to_string());
            }
            if y % step == 0 {
                self.text((left - 1, y), 0.0, height, "#ddd", &y.to_string());
                self.text((left + tiles, y), 0.0, height, "#ddd", &y.to_string());
            }
        }
    }

    fn describe(&self, shown: &[(&Value, (i32, i32))], creeps: &[(&Value, (i32, i32))]) -> String {
        let mut out = format!("{}", self.opts.room);
        if let Some(tick) = self.scene.tick {
            let _ = write!(out, " t{tick}");
            if let Some(now) = self.scene.now.filter(|now| *now != tick) {
                let _ = write!(out, " as it ended, with the timers of t{now}");
            }
        }
        let (right, bottom) = (self.left + self.side - 1, self.top + self.side - 1);
        let _ = writeln!(out, ", tiles {},{} to {right},{bottom}", self.left, self.top);
        self.opts.overlay.tell_title(&mut out);
        out.push_str(&self.scene.players.legend());
        out.push_str(&key());
        out.push_str(&self.scene.recorded);
        if self.scene.terrain.is_none() {
            out.push_str("terrain not known: every tile is drawn as plain\n");
        }
        if self.has_unknown_targets() {
            out.push_str(
                "attacks and heals name the tile where the target stood before it moved\n",
            );
        }
        if let Some(terrain) = &self.scene.terrain {
            out.push_str(&Ground::new(self.opts.room, terrain).exits());
        }
        for (index, (creep, at)) in creeps.iter().enumerate() {
            out.push_str(&self.creep_line(index + 1, creep, *at, shown));
        }
        self.list_structures(&mut out, shown);
        out
    }

    fn actions_text(&self, object: &Value) -> String {
        let log = &object["actionLog"];
        let aimed = ACTIONS.iter().filter_map(|(key, _)| {
            let target = &log[*key];
            let Some((x, y)) = place(target) else {
                return target["id"].is_string().then(|| format!("{key} out of sight"));
            };
            let number = target["id"].as_str().and_then(|id| self.numbers.get(id));
            Some(match number {
                _ if target["id"].is_string() && target["id"] == object["_id"] => {
                    format!("{key} itself")
                }
                Some(number) => format!("{key} #{number} at {x},{y}"),
                None if let Some(maybe) = target["maybe"].as_str() => {
                    let who = self.numbers.get(maybe);
                    let who = who.map_or_else(|| "the creep there".to_owned(), |n| format!("#{n}"));
                    format!("{key} {x},{y} ({who} or what it stood on)")
                }
                None if target["gone"] == true => format!("{key} {x},{y} (gone since)"),
                None => format!("{key} {x},{y}"),
            })
        });
        let mass = (!log["rangedMassAttack"].is_null()).then(|| "rangedMassAttack".to_owned());
        aimed.chain(mass).collect::<Vec<_>>().join(", ")
    }

    fn reaches_into_view(&self, object: &Value, (x, y): (i32, i32)) -> bool {
        let log = &object["actionLog"];
        let mut targets = ACTIONS.iter().map(|(key, _)| &log[*key]);
        let is_near = |tile: i32, first: i32| (first - 3..first + self.side + 3).contains(&tile);
        targets.any(|target| {
            place(target).is_some_and(|at| self.shows(at))
                || target["maybe"].as_str().is_some_and(|id| self.numbers.contains_key(id))
        }) || !log["rangedMassAttack"].is_null() && is_near(x, self.left) && is_near(y, self.top)
    }

    /// Without the tick before nothing tells who stood on the tile.
    fn has_unknown_targets(&self) -> bool {
        let aims = |o: &Value| {
            ["attack", "rangedAttack", "heal", "rangedHeal"].iter().any(|key| {
                let target = &o["actionLog"][*key];
                target.is_object() && target["id"].is_null()
            })
        };
        self.scene.before.is_empty() && self.scene.objects.iter().any(aims)
    }

    fn creep_line(
        &self,
        index: usize,
        creep: &Value,
        (x, y): (i32, i32),
        shown: &[(&Value, (i32, i32))],
    ) -> String {
        let mut line = format!(
            "{index} {} {} {x},{y} {}/{}{} {}",
            self.scene.players.owner(creep),
            creep["name"].as_str().unwrap_or("?"),
            number(creep, "hits"),
            number(creep, "hitsMax"),
            if self.scene.is_dead(creep) { " died" } else { "" },
            format_body(&body_of(creep))
        );
        let (age, now) = (number(creep, "ageTime"), self.scene.now.map_or(0, u64::from));
        if age > now && now > 0 {
            let _ = write!(line, " ttl {}", age - now);
        }
        if number(creep, "fatigue") > 0 {
            let _ = write!(line, " fatigue {}", number(creep, "fatigue"));
        }
        if let Some((cover, _)) =
            shown.iter().find(|(o, at)| kind_of(o) == "rampart" && *at == (x, y))
        {
            let _ = write!(line, ", on a rampart of {}", number(cover, "hits"));
        }
        let cargo = store_text(creep);
        if !cargo.is_empty() {
            let _ = write!(line, " carries {cargo}");
        }
        if kind_of(creep) == "powerCreep" {
            line.push_str(" (power creep)");
        }
        if let Some(room) = self.scene.next_room(creep) {
            let _ = write!(line, ", leaves for {room}");
        }
        let trail = self.scene.trail(creep);
        if let Some((was_x, was_y)) = trail.last().filter(|from| **from != (x, y)) {
            let _ = write!(line, ", was at {was_x},{was_y} {} ticks ago", trail.len());
        }
        let actions = self.actions_text(creep);
        let _ =
            writeln!(line, ": {}", if actions.is_empty() { "no known action" } else { &actions });
        line
    }

    fn safe_mode_text(&self, controller: &Value) -> String {
        if !controller["user"].is_string() {
            return String::new();
        }
        let when = |key| self.scene.wait(number(controller, key));
        let mut text = format!(", safe mode {}", when("safeMode").as_deref().unwrap_or("off"));
        if let Some(left) = controller["safeModeAvailable"].as_u64() {
            let _ = write!(text, ", {left} more to use");
        }
        if let Some(wait) = when("safeModeCooldown") {
            let _ = write!(text, ", cooldown {wait}");
        }
        text
    }

    fn detail_text(&self, object: &Value, kind: &str) -> String {
        let wait = |end| self.scene.wait(end).unwrap_or_default();
        let hits = if object["hits"].is_number() {
            number(object, "hits").to_string()
        } else {
            String::new()
        };
        match kind {
            "constructionSite" => format!(
                "{} {}/{}",
                object["structureType"].as_str().unwrap_or("?"),
                number(object, "progress"),
                number(object, "progressTotal")
            ),
            "controller" if object["reservation"]["user"].is_string() => {
                let reserved = &object["reservation"];
                let (owner, left) =
                    (self.scene.players.owner(reserved), number(reserved, "endTime"));
                format!("reserved by {owner} {}", wait(left))
            }
            "controller" => {
                format!("level {}{}", number(object, "level"), self.safe_mode_text(object))
            }
            "mineral" => object["mineralType"].as_str().unwrap_or("?").to_owned(),
            "nuke" => format!("lands {}", wait(number(object, "landTime"))),
            "rampart" if object["isPublic"] == true => format!("{hits} public"),
            "spawn" if object["spawning"].is_object() => {
                let (name, end) = (&object["spawning"]["name"], &object["spawning"]["spawnTime"]);
                let left = wait(end.as_u64().unwrap_or_default());
                format!("{hits} spawns {} {left}", name.as_str().unwrap_or("?"))
            }
            _ => hits,
        }
    }

    fn list_structures(&self, out: &mut String, shown: &[(&Value, (i32, i32))]) {
        let mut groups: BTreeMap<(String, &str), Vec<String>> = BTreeMap::new();
        for (object, (x, y)) in shown {
            let kind = kind_of(object);
            if is_creep(object) || kind == "road" {
                continue;
            }
            let detail = self.detail_text(object, kind);
            let detail = [detail, store_text(object)];
            let detail: Vec<_> =
                detail.iter().filter(|d| !d.is_empty()).map(String::as_str).collect();
            let detail = detail.join(" holds ");
            let acts = self.actions_text(object);
            let acts = if acts.is_empty() { acts } else { format!(" [{acts}]") };
            let entry = format!("{x},{y} {detail}").trim_end().to_owned() + &acts;
            groups
                .entry((kind.to_owned(), self.scene.players.owner(object)))
                .or_default()
                .push(entry);
        }
        for ((kind, owner), entries) in groups {
            let _ = writeln!(out, "{kind} {owner}: {}", entries.join("; "));
        }
        for object in &self.scene.objects {
            let Some((x, y)) = place(object).filter(|at| !self.shows(*at)) else { continue };
            if self.reaches_into_view(object, (x, y)) {
                let (kind, owner) = (kind_of(object), self.scene.players.owner(object));
                let acts = self.actions_text(object);
                let _ = writeln!(out, "outside the picture: {kind} {owner} {x},{y} [{acts}]");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use overtick_types::{
        AttackType, Creep, EventKind, ObjId, RoomEvent, RoomState, Source, Store, Structure,
        StructureData, TILE_COUNT,
    };
    use serde_json::json;

    use super::*;
    use crate::{
        inspect::tests::{FOE, ME, recorded_row},
        schema::encode_ticks_parquet,
    };

    fn options(room: &str, tick: Option<u32>) -> RenderOptions {
        RenderOptions {
            room: room.parse().unwrap(),
            tick,
            crop: None,
            terrain_dir: None,
            me: None,
            overlay: Overlay::default(),
            size: 400,
        }
    }

    fn with_file<T>(name: &str, json: &Value, draw: impl FnOnce(&Path) -> T) -> T {
        let file = std::env::temp_dir().join(format!("otbb-{name}-{}.json", std::process::id()));
        std::fs::write(&file, json.to_string()).unwrap();
        let drawn = draw(&file);
        let _ = std::fs::remove_file(&file);
        drawn
    }

    fn line<'a>(text: &'a str, name: &str) -> &'a str {
        text.lines().find(|l| l.contains(&format!(" {name} "))).unwrap()
    }

    fn creep(id: &str, x: i32, y: i32) -> Value {
        json!({ "_id": id, "type": "creep", "name": id, "user": "u1", "x": x, "y": y, "hits": 100 })
    }

    #[test]
    fn a_directory_is_a_recording() {
        let room_name = "E13N26";
        let [scout, tower, mine] = [10, 20, 30].map(ObjId::from_u64);
        let seen_at = |x| {
            let mut room = RoomState::empty(room_name.parse().unwrap(), Terrain::plain());
            let at = Pos::new(x, 23).unwrap();
            room.creeps.push(Creep::new(scout, "scout", ME, at, &[BodyPartType::Move]));
            room.structures.push(Structure {
                id: tower,
                pos: Pos::new(28, 20).unwrap(),
                owner: Some(FOE),
                hits: 3000,
                hits_max: 3000,
                store: Store::default(),
                off: false,
                data: StructureData::Tower,
            });
            room.sources.push(Source {
                id: mine,
                pos: Pos::new(30, 30).unwrap(),
                energy: 3000,
                energy_capacity: 3000,
                next_regeneration_time: None,
                invader_harvested: 0,
            });
            room
        };
        let mut hit = seen_at(28);
        let attack =
            EventKind::Attack { target_id: scout, damage: 50, attack_type: AttackType::Ranged };
        hit.events.push(RoomEvent { object_id: tower, kind: attack });
        let harvest = EventKind::Harvest { target_id: mine, amount: 2 };
        hit.events.push(RoomEvent { object_id: scout, kind: harvest });
        hit.unknown_obstacles.push(Pos::new(40, 40).unwrap());
        let rows = [
            recorded_row(109, &seen_at(27), true, false).into(),
            recorded_row(110, &hit, false, false).into(),
        ];
        let dir = std::env::temp_dir().join(format!("otbb-render-{}", std::process::id()));
        let day = dir.join("2025-12-22");
        std::fs::create_dir_all(&day).unwrap();
        let archive = encode_ticks_parquet(&rows).unwrap();
        std::fs::write(day.join("t000000109-t000000110.parquet"), archive).unwrap();

        let room = render(&dir, &options(room_name, Some(110)));
        let map = render_map(&dir, &options(room_name, Some(110)), room_name.parse().unwrap());
        let without_tick = render(&dir, &options(room_name, None));
        let _ = std::fs::remove_dir_all(&dir);

        let text = room.unwrap().text;
        assert!(text.starts_with("E13N26 t110, tiles"), "{text}");
        assert!(text.contains("scout 28,23 100/100 M1, was at 27,23 1 ticks ago"), "{text}");
        assert!(text.contains("tower Shibdib: 28,20 3000 [attack #1 at 28,23]"), "{text}");
        assert!(text.contains("1 ticks ago: harvest 30,30"), "{text}");
        assert!(text.contains("unknown obstacle -: 40,40"), "{text}");
        assert!(text.contains("recorded here: EVENT_ATTACK, EVENT_HARVEST; 0 by"), "{text}");
        let text = map.unwrap().text;
        assert!(text.contains("Shibdib 1 tower"), "{text}");
        assert!(without_tick.is_err_and(|e| e.to_string().contains("--tick")));
    }

    #[test]
    fn an_action_names_its_target_after_the_move() {
        let aims = |key: &str, x: i32, y: i32| json!({ key: { "x": x, "y": y } });
        let chunk = json!({ "room": "W1N1", "ticks": {
            "100": {
                "hurt": creep("hurt", 10, 10), "next": creep("next", 9, 10),
                "medic": creep("medic", 10, 11), "foe": creep("foe", 12, 10),
                "safe": creep("safe", 20, 20), "archer": creep("archer", 22, 20),
                "wall": { "_id": "wall", "type": "rampart", "x": 20, "y": 20, "hits": 10 },
                "walker": creep("walker", 30, 30), "sniper": creep("sniper", 32, 30),
                "wrecker": creep("wrecker", 30, 31),
                "road": { "_id": "road", "type": "road", "x": 30, "y": 30, "hits": 10 },
            },
            "101": {
                "hurt": { "x": 11, "actionLog": aims("heal", 10, 10) },
                "next": { "x": 10, "actionLog": aims("attack", 12, 10) },
                "medic": { "actionLog": aims("heal", 10, 10) },
                "foe": null,
                "safe": { "x": 21, "actionLog": aims("upgradeController", 22, 22) },
                "archer": { "actionLog": aims("rangedAttack", 20, 20) },
                "wall": null,
                "walker": { "x": 31, "actionLog": aims("attacked", 32, 30) },
                "sniper": { "actionLog": aims("rangedAttack", 30, 30) },
                "wrecker": { "actionLog": aims("attack", 30, 30) },
            },
        }});
        let text = with_file("moved", &chunk, |file| render(file, &options("W1N1", Some(101))));
        let text = text.unwrap().text;
        let number = |name| line(&text, name).split(' ').next().unwrap();
        let ends = |name, end: &str| assert!(line(&text, name).ends_with(end), "{name}: {text}");
        ends("hurt", ": heal itself");
        ends("medic", &format!(": heal #{} at 11,10", number("hurt")));
        ends("next", ": attack 12,10 (gone since)");
        ends("safe", ": upgradeController 22,22");
        // The blow broke the rampart over the creep.
        ends("archer", ": rangedAttack 20,20");
        ends("sniper", &format!(": rangedAttack #{} at 31,30", number("walker")));
        // It may have hit the road.
        ends("wrecker", &format!(": attack 30,30 (#{} or what it stood on)", number("walker")));
    }

    #[test]
    fn a_history_chunk_draws_the_tick_asked_for() {
        let chunk = json!({ "room": "W1N1", "ticks": {
            "100": {
                "a": { "_id": "a", "type": "creep", "name": "archer", "user": "u1", "x": 10, "y": 10,
                    "hits": 200, "hitsMax": 200, "ageTime": 1603, "actionLog": { "rangedAttack": null },
                    "body": [{ "type": "move", "hits": 100 }, { "type": "ranged_attack", "hits": 100 }] },
                "w": { "_id": "w", "type": "rampart", "user": "u9", "x": 12, "y": 10, "hits": 5000 },
                "b": creep("back", 9, 9),
            },
            "101": {
                "a": { "x": 11, "actionLog": { "rangedAttack": { "x": 12, "y": 10 } } }, "b": null,
            },
            "102": {
                "w": null, "a": { "hits": 120, "body": { "0": { "hits": 20 } } },
                "b": creep("back", 8, 9),
            },
            "103": {
                "a": { "hits": -20, "body": { "0": { "hits": 0 } } },
                "b": { "x": 9, "ageTime": 104, "interRoom": { "room": "W1N2" } },
            },
            "104": null,
            "105": {},
        }});
        let middle = Pos::new(11, 10).unwrap();
        let drawn = |tick| {
            let opts = RenderOptions {
                crop: Some(Crop { middle, radius: 3 }),
                me: Some("u1".into()),
                ..options("W1N1", Some(tick))
            };
            with_file(&format!("history-{tick}"), &chunk, |file| render(file, &opts))
        };
        let text = drawn(101).unwrap().text;
        assert!(text.starts_with("W1N1 t101 as it ended, with the timers of t102,"), "{text}");
        let archer = "archer 11,10 200/200 M1 R1 ttl 1501, was at 10,10 1 ticks ago: rangedAttack";
        assert!(text.contains(&format!("{archer} 12,10")), "{text}");
        assert!(text.contains("rampart u9: 12,10 5000"), "{text}");
        let text = drawn(102).unwrap().text;
        assert!(!text.contains("rampart u9"), "{text}");
        assert!(text.contains("archer 11,10 120/200 M1 R1"), "{text}");
        let text = drawn(103).unwrap().text;
        assert!(text.contains("archer 11,10 0/200 died M0/1 R1"), "{text}");
        let back = line(&text, "back");
        assert!(back.contains("was at 8,9 1 ticks ago"), "it was away: {text}");
        assert!(back.contains(" died ") && !back.contains("leaves for"), "{text}");
        assert!(drawn(104).is_err_and(|e| e.to_string().contains("idle")));
        assert!(drawn(106).is_err());
    }

    #[test]
    fn a_creep_leaves_by_an_exit_or_a_portal() {
        let mut creeps = [creep("out", 49, 5), creep("warped", 8, 8), creep("back", 26, 48)];
        for creep in &mut creeps {
            creep["interRoom"] = json!({ "room": "W0N1" });
        }
        let [out, warped, back] = creeps;
        let portal = json!({ "type": "portal", "x": 8, "y": 8 });
        let file = json!({ "objects": [out, warped, back, portal] });
        let drawn = with_file("leaves", &file, |file| render(file, &options("W1N1", None)));
        let text = drawn.unwrap().text;
        let leaves = |name| line(&text, name).contains("leaves for W0N1");
        assert!(leaves("out") && leaves("warped") && !leaves("back"), "{text}");
    }

    #[test]
    fn a_crop_names_who_reaches_into_it() {
        let mut archer = creep("archer", 20, 10);
        archer["actionLog"] = json!({ "rangedMassAttack": {} });
        let mut far = creep("far", 30, 10);
        far["actionLog"] = archer["actionLog"].clone();
        let file = json!({ "objects": [archer, far, creep("hurt", 17, 10)] });
        let crop = Some(Crop { middle: Pos::new(14, 10).unwrap(), radius: 3 });
        let opts = RenderOptions { crop, ..options("W1N1", None) };
        let text = with_file("reach", &file, |file| render(file, &opts)).unwrap().text;
        assert!(text.contains("outside the picture: creep u1 20,10 [rangedMassAttack]"), "{text}");
        assert!(!text.contains("30,10"), "{text}");
    }

    #[test]
    fn no_name_breaks_the_text_or_the_picture() {
        let mut foe = creep("foe", 5, 5);
        foe["name"] = "x\n2 ours ghost <\u{1}".into();
        let file = json!({ "objects": [foe] });
        let drawn = with_file("names", &file, |file| render(file, &options("W1N1", None))).unwrap();
        assert!(line(&drawn.text, "ghost").starts_with("1 u1 x 2 ours ghost <  5,5"));
        assert!(drawn.text.contains("nobody said who we are"));
        assert!(!drawn.svg.contains('\u{1}'));
    }

    #[test]
    fn a_key_tells_what_blocks_by_the_rule_of_the_game() {
        let key = key();
        let (open, blocks) = key.split_once("blocks the way").unwrap();
        for kind in ["KL keeperLair", "P portal", "TN terminalNode"] {
            assert!(open.contains(kind) && !blocks.contains(kind), "{key}");
        }
        assert!(blocks.contains("S spawn") && !open.contains("S spawn"), "{key}");
        let rampart = |fields: Value| {
            let mut rampart = json!({ "type": "rampart", "user": "u9", "x": 5, "y": 5, "hits": 1 });
            merge_fields(&mut rampart, fields);
            let file = json!({ "objects": [rampart] });
            let name = format!("rampart-{}", file["objects"][0]["isPublic"]);
            with_file(&name, &file, |file| render(file, &options("W1N1", None))).unwrap()
        };
        let is_crossed = |drawn: &Picture| drawn.svg.contains(r#"stroke-opacity="0.7""#);
        assert!(is_crossed(&rampart(json!({ "isPublic": false }))));
        let public = rampart(json!({ "isPublic": true }));
        assert!(!is_crossed(&public) && public.text.contains("5,5 1 public"), "{}", public.text);
    }

    fn merge_fields(object: &mut Value, fields: Value) {
        for (key, value) in fields.as_object().into_iter().flatten() {
            object[key] = value.clone();
        }
    }

    #[test]
    fn a_controller_tells_its_safe_mode_and_who_reserved_it() {
        let text = |tick, controller: &Value| {
            let file = json!({ "objects": [controller] });
            let name = format!("controller-{tick:?}");
            with_file(&name, &file, |file| render(file, &options("W1N1", tick))).unwrap().text
        };
        let controller = json!({ "type": "controller", "user": "u1", "x": 5, "y": 5, "level": 5,
            "safeMode": 120, "safeModeAvailable": 1, "safeModeCooldown": 150 });
        let has = |tick, line: &str| {
            let text = text(tick, &controller);
            assert!(text.contains(&format!("5,5 level 5, safe mode {line}\n")), "{text}");
        };
        has(Some(100), "for 20, 1 more to use, cooldown for 50");
        has(Some(120), "off, 1 more to use, cooldown for 30");
        has(Some(150), "off, 1 more to use");
        has(None, "until t120, 1 more to use, cooldown until t150");
        let mut neutral = json!({ "type": "controller", "x": 5, "y": 5, "level": 0 });
        assert!(text(Some(1), &neutral).contains("controller -: 5,5 level 0\n"));
        neutral["reservation"] = json!({ "user": "u9", "endTime": 300 });
        assert!(text(Some(2), &neutral).contains("controller -: 5,5 reserved by u9 for 298\n"));
    }

    #[test]
    fn a_map_tells_who_is_in_it_and_what_is_not_known() {
        let world = json!({
            "time": 100,
            "users": { "u1": "near", "u9": "far" },
            "rooms": [
                { "name": "W1N1", "terrain": Terrain::plain().to_screeps_str(),
                    "objects": [
                        { "type": "creep", "user": "u1", "x": 2, "y": 2 },
                        { "type": "source", "x": 9, "y": 8 },
                        { "type": "mineral", "mineralType": "K", "x": 7, "y": 6 },
                    ] },
                { "name": "W5N5", "objects": [{ "type": "creep", "user": "u9", "x": 2, "y": 2 }] },
            ],
        });
        let map = |to: &str| {
            let to = to.parse().unwrap();
            with_file(&format!("map-{to}"), &world, |file| {
                render_map(file, &options("W1N1", None), to)
            })
        };
        let Picture { svg, text } = map("W2N1").unwrap();
        assert!(text.contains("near 1 creep, source 9,8, mineral K 7,6, ways"), "{text}");
        assert!(!text.contains("far"), "{text}");
        let unknown = "terrain not known, drawn as plain: W2N1\nout of sight: W2N1\n";
        assert!(text.ends_with(unknown), "{text}");
        assert!(svg.rfind("rx=") > svg.find(">W1N1<"), "the name hides the creep");
        assert!(map("E200N1").is_err_and(|e| e.to_string().contains("too many")));
    }

    /// A wall of the terrain from the top to the bottom at x 20.
    fn split_room() -> Terrain {
        let mut tiles = [0; TILE_COUNT];
        for y in 0..50 {
            tiles[y * 50 + 20] = 1;
        }
        Terrain::from_tiles(&tiles)
    }

    fn ways(test: &str, terrain: &Terrain, objects: &Value) -> String {
        let world = json!({ "rooms": [
            { "name": "W1N1", "terrain": terrain.to_screeps_str(), "objects": objects },
        ]});
        let opts = RenderOptions { me: Some("u1".into()), ..options("W1N1", None) };
        let text = with_file(test, &world, |file| render_map(file, &opts, opts.room)).unwrap().text;
        let room = text.lines().find(|l| l.starts_with("W1N1: ")).unwrap();
        room.split_once(" ways ").unwrap().1.to_owned()
    }

    fn without_ticks(ways: &str) -> &str {
        ways.split(", ticks ").next().unwrap()
    }

    #[test]
    fn a_map_tells_the_ways_through_a_room() {
        let ways = |terrain: &Terrain, objects: &Value| {
            without_ticks(&ways("ways", terrain, objects)).to_owned()
        };
        let all = "W1N2 W0N1 W1N0 W2N1";
        let cut = "W1N2(x 1-19) W1N0(x 1-19) W2N1 | W1N2(x 21-48) W0N1 W1N0(x 21-48)";
        assert_eq!(ways(&split_room(), &json!([])), cut);
        let road = json!([{ "type": "road", "x": 20, "y": 25 }]);
        assert_eq!(ways(&split_room(), &road), format!("{cut}, as built {all}"));

        let built = format!("{all}, as built {cut}");
        let across = |kind: &str, fields: Value| {
            let object = |y| {
                let mut object = json!({ "type": kind, "x": 20, "y": y });
                merge_fields(&mut object, fields.clone());
                object
            };
            ways(&Terrain::plain(), &(0..50).map(object).collect())
        };
        assert_eq!(across("constructedWall", json!({})), built);
        assert_eq!(across("portal", json!({})), built);
        assert_eq!(across("rampart", json!({ "user": "u9" })), built);
        assert_eq!(across("rampart", json!({ "user": "u1" })), all);
        assert_eq!(across("rampart", json!({ "user": "u9", "isPublic": true })), all);
        let site = |user: &str, kind: &str| {
            across("constructionSite", json!({ "user": user, "structureType": kind }))
        };
        assert_eq!(site("u1", "extension"), built);
        assert_eq!(site("u1", "road"), all);
        assert_eq!(site("u9", "extension"), all);
    }

    #[test]
    fn nobody_walks_along_an_exit() {
        let mut terrain = split_room();
        for y in 1..50 {
            terrain.set_raw_bits(Pos::new(21, y).unwrap(), 1);
        }
        terrain.set_raw_bits(Pos::new(20, 0).unwrap(), 0);
        let cut = "W1N2(x 1-20) W1N0(x 1-19) W2N1 | W1N2(x 21-48) W0N1 W1N0(x 22-48)";
        assert_eq!(without_ticks(&ways("edge", &terrain, &json!([]))), cut);

        // No path turns back on an exit, so both halves have the tile but do not join.
        let mut halves = split_room();
        halves.set_raw_bits(Pos::new(20, 0).unwrap(), 0);
        let text = ways("edge", &halves, &json!([]));
        assert!(text.contains("W1N2(x 1-20) ") && text.contains(" | W1N2(x 20-48) "), "{text}");
        assert!(!text.contains("W0N1 to W2N1"), "{text}");
    }

    #[test]
    fn a_map_tells_the_ticks_from_exit_to_exit() {
        let ticks = |terrain: &Terrain, objects: &Value| {
            ways("ticks", terrain, objects).split_once(", ticks ").unwrap().1.to_owned()
        };
        // A corridor from the left to the right, with swamp, and one from it to the top.
        let mut tiles = [1; TILE_COUNT];
        (0..50).for_each(|x| tiles[25 * 50 + x] = 0);
        (0..25).for_each(|y| tiles[y * 50 + 10] = 0);
        [0, 20, 21].iter().for_each(|x| tiles[25 * 50 + x] = 2);
        let corridors = Terrain::from_tiles(&tiles);
        let legs = "W1N2 to W0N1 71-71; W1N2 to W2N1 34-34; W0N1 to W2N1 57-57";
        assert_eq!(ticks(&corridors, &json!([])), legs);
        let road = json!([{ "type": "road", "x": 20, "y": 25 }]);
        let legs = "W1N2 to W0N1 67-67; W1N2 to W2N1 34-34; W0N1 to W2N1 53-53";
        assert_eq!(ticks(&corridors, &road), legs);

        // In a niche of swamp under the corridor, then walled up.
        tiles[26 * 50 + 30] = 2;
        let niche = Terrain::from_tiles(&tiles);
        let spawn = json!({ "type": "spawn", "user": "u9", "x": 30, "y": 27 });
        let legs = ticks(&niche, &json!([spawn]));
        assert!(legs.contains("W0N1 to spawn 30,27 19-23; "), "{legs}");
        let wall = json!({ "type": "constructedWall", "x": 30, "y": 26 });
        let legs = ticks(&niche, &json!([spawn, wall]));
        assert!(legs.ends_with("; none to spawn 30,27"), "{legs}");

        let text = ticks(&Terrain::plain(), &json!([]));
        assert!(text.contains("W1N2 to W0N1 1-48; W1N2 to W1N0 49-49;"), "{text}");
    }

    #[test]
    fn a_world_file_is_of_its_own_tick() {
        let world = json!({ "time": 100, "rooms": [{ "name": "W1N1", "objects": [] }] });
        with_file("world", &world, |file| {
            let drawn = |asked| {
                let opts = options("W1N1", asked);
                [render(file, &opts), render_map(file, &opts, opts.room)]
            };
            for asked in [None, Some(100)] {
                assert!(drawn(asked).into_iter().all(|p| p.unwrap().text.contains("t100, ")));
            }
            for wrong in drawn(Some(500)) {
                assert!(wrong.is_err_and(|e| e.to_string().contains("t100")));
            }
        });
    }

    #[test]
    fn every_foe_has_a_colour_of_its_own() {
        let creeps: Vec<_> = (0..12)
            .map(|n| json!({ "type": "creep", "user": format!("foe{n}"), "x": n, "y": 1 }))
            .collect();
        let mut players = Players::default();
        players.give_colors(creeps.iter());
        let colors: std::collections::BTreeSet<_> =
            creeps.iter().map(|c| players.color(c)).collect();
        assert_eq!(colors.len(), 12);
    }

    #[test]
    fn an_overlay_stays_in_its_room() {
        let overlay = json!({ "arrows": [{ "from": [1, 1], "to": [50, 1], "color": "red" }] });
        let overlay = serde_json::from_value(overlay).unwrap();
        let opts = RenderOptions { overlay, ..options("W1N1", None) };
        let drawn = with_file("overlay", &json!({ "objects": [] }), |file| render(file, &opts));
        assert!(drawn.is_err_and(|e| e.to_string().contains("50,1")));
    }
}
