// overtick-bridge-js: zero-wasm-bindgen Official Screeps JS runtime for unified overtick-wire .wasm bots.
"use strict";

const WIRE_MAGIC = 0x4f545707;
const ST_HDR_FULL = 0x00, ST_HDR_BARE_ROAD = 0x80, ST_HDR_BARE_WALL = 0x81, ST_HDR_EXT = 0x82;
const BODY_CACHED_TAG = 0xffffffff;
const CONTAINER_LOW_HITS = 10000, CONTAINER_CREWED_STRIDE = 5;
const CHANNEL_COUNT = 14;
const HOST_EXT_ROOM_STATUS = 0x4f540001;
const HOST_EXT_RECORD_EMIT = 0x4f540002;
const HOST_EXT_KEYFRAME_FLAG = 0x4f540003;
const FLUSH_ERR_REFUSAL_CAP = -2;

const FIND_HOSTILE_CREEPS = 103;
const FIND_SOURCES = 105;
const FIND_DROPPED_RESOURCES = 106;
const FIND_STRUCTURES = 107;
const FIND_CONSTRUCTION_SITES = 111;
const FIND_MINERALS = 116;
const FIND_NUKES = 117;
const FIND_TOMBSTONES = 118;
const FIND_POWER_CREEPS = 119;
const FIND_DEPOSITS = 122;
const FIND_RUINS = 123;

function depositHarvestedFromCooldown(lastCd) {
  if (!lastCd || lastCd <= 0) return 0;
  if (lastCd <= 1) return 1;
  let h = Math.max(1, Math.floor(Math.pow((lastCd - 1) / 0.001, 1 / 1.2)));
  while (h > 1 && Math.ceil(0.001 * Math.pow(h - 1, 1.2)) >= lastCd) h--;
  while (Math.ceil(0.001 * Math.pow(h, 1.2)) < lastCd) h++;
  return h;
}

const BODY_PARTS = ["move", "work", "carry", "attack", "ranged_attack", "tough", "heal", "claim"];
const BODY_PART_ID = Object.fromEntries(BODY_PARTS.map((k, i) => [k, i]));

const STRUCTURES = [
  "spawn", "extension", "road", "constructedWall", "rampart", "keeperLair", "portal",
  "controller", "link", "storage", "tower", "observer", "powerBank", "powerSpawn",
  "extractor", "lab", "terminal", "container", "nuker", "factory", "invaderCore", "terminalNode",
];
const STRUCTURE_ID = Object.fromEntries(STRUCTURES.map((k, i) => [k, i]));

const RESOURCES = [
  "energy", "power", "H", "O", "U", "K", "L", "Z", "X", "G",
  "OH", "ZK", "UL", "UH", "UO", "KH", "KO", "LH", "LO", "ZH", "ZO", "GH", "GO",
  "UH2O", "UHO2", "KH2O", "KHO2", "LH2O", "LHO2", "ZH2O", "ZHO2", "GH2O", "GHO2",
  "XUH2O", "XUHO2", "XKH2O", "XKHO2", "XLH2O", "XLHO2", "XZH2O", "XZHO2", "XGH2O", "XGHO2",
  "ops", "silicon", "metal", "biomass", "mist",
  "utrium_bar", "lemergium_bar", "zynthium_bar", "keanium_bar", "ghodium_melt",
  "oxidant", "reductant", "purifier", "battery", "composite", "crystal", "liquid",
  "wire", "switch", "transistor", "microchip", "circuit", "device",
  "cell", "phlegm", "tissue", "muscle", "organoid", "organism",
  "alloy", "tube", "fixtures", "frame", "hydraulics", "machine",
  "condensate", "concentrate", "extract", "spirit", "emanation", "essence",
  "token", "cpuUnlock", "pixel", "accessKey",
];
const RESOURCE_ID = Object.fromEntries(RESOURCES.map((k, i) => [k, i]));
// A resource outside RESOURCES (a season's own) travels as `Custom(id)`, ids in first-seen order.
const CUSTOM_TAG = 255;
const customResourceId = new Map();
const customResourceName = [];
function customId(name) {
  let id = customResourceId.get(name);
  if (id === undefined) {
    id = customResourceName.length;
    customResourceId.set(name, id);
    customResourceName.push(name);
  }
  return id;
}

const ENERGY_ONLY_ST = new Set(["spawn", "extension", "tower", "link"]);
const STORED_ST = new Set([
  "spawn", "extension", "tower", "container", "storage", "link",
  "terminal", "lab", "factory", "powerSpawn", "nuker", "invaderCore", "powerBank",
]);

const HAS_TEXT_DECODER = typeof TextDecoder === "function";
const HAS_TEXT_ENCODER = typeof TextEncoder === "function";
const HAS_BUFFER = typeof Buffer === "function";
const TEXT_DECODER = HAS_TEXT_DECODER ? new TextDecoder("utf-8", { ignoreBOM: true }) : null;
const TEXT_ENCODER = HAS_TEXT_ENCODER ? new TextEncoder() : null;
const ALL_EVENTS_MASK = 0x1ffe;
const ST_SPAWN = 0, ST_EXTENSION = 1, ST_ROAD = 2, ST_WALL = 3, ST_RAMPART = 4, ST_KEEPER_LAIR = 5,
  ST_PORTAL = 6, ST_CONTROLLER = 7, ST_LINK = 8, ST_STORAGE = 9, ST_TOWER = 10, ST_OBSERVER = 11,
  ST_POWER_BANK = 12, ST_POWER_SPAWN = 13, ST_EXTRACTOR = 14, ST_LAB = 15, ST_TERMINAL = 16,
  ST_CONTAINER = 17, ST_NUKER = 18, ST_FACTORY = 19, ST_INVADER_CORE = 20, ST_TERMINAL_NODE = 21;
const EFFECTLESS_ST = new Uint8Array(24);
for (const k of [ST_EXTENSION, ST_KEEPER_LAIR, ST_PORTAL, ST_LINK, ST_TERMINAL_NODE]) EFFECTLESS_ST[k] = 1;
const OWN_CACHEABLE_DYN = new Uint8Array(24);
for (const k of [ST_LAB, ST_TOWER, ST_LINK, ST_STORAGE, ST_FACTORY, ST_POWER_SPAWN, ST_NUKER, ST_EXTRACTOR]) OWN_CACHEABLE_DYN[k] = 1;

function utf8Decode(bytes, start, len) {
  if (len === 0) return "";
  if (len >= 32) {
    if (TEXT_DECODER !== null) return TEXT_DECODER.decode(bytes.subarray(start, start + len));
    if (HAS_BUFFER) return Buffer.from(bytes.buffer, bytes.byteOffset + start, len).toString("utf8");
  }
  let out = "";
  const end = start + len;
  for (let i = start; i < end; ) {
    let s = i;
    while (s < end && s - i < 8192 && bytes[s] < 0x80) s++;
    if (s > i) {
      out += String.fromCharCode.apply(null, bytes.subarray(i, s));
      i = s;
      continue;
    }
    const c = bytes[i++];
    if (c < 0xe0) out += String.fromCharCode(((c & 0x1f) << 6) | (bytes[i++] & 0x3f));
    else if (c < 0xf0)
      out += String.fromCharCode(((c & 0x0f) << 12) | ((bytes[i++] & 0x3f) << 6) | (bytes[i++] & 0x3f));
    else {
      const cp =
        (((c & 7) << 18) | ((bytes[i++] & 0x3f) << 12) | ((bytes[i++] & 0x3f) << 6) | (bytes[i++] & 0x3f)) -
        0x10000;
      out += String.fromCharCode(0xd800 + (cp >> 10), 0xdc00 + (cp & 0x3ff));
    }
  }
  return out;
}

function utf8EncodeInto(str, dst, pos) {
  const len = str.length;
  if (len >= 32 && TEXT_ENCODER !== null) {
    return pos + TEXT_ENCODER.encodeInto(str, dst.subarray(pos)).written;
  }
  let i = 0;
  for (; i < len; i++) {
    const c = str.charCodeAt(i);
    if (c >= 0x80) break;
    dst[pos++] = c;
  }
  for (; i < len; i++) {
    let c = str.charCodeAt(i);
    if (c >= 0xd800 && c <= 0xdbff && i + 1 < len) {
      const lo = str.charCodeAt(i + 1);
      if (lo >= 0xdc00 && lo <= 0xdfff) {
        c = ((c - 0xd800) << 10) + (lo - 0xdc00) + 0x10000;
        i++;
      } else c = 0xfffd;
    } else if (c >= 0xd800 && c <= 0xdfff) c = 0xfffd;
    if (c < 0x80) dst[pos++] = c;
    else if (c < 0x800) {
      dst[pos++] = 0xc0 | (c >> 6);
      dst[pos++] = 0x80 | (c & 0x3f);
    } else if (c < 0x10000) {
      dst[pos++] = 0xe0 | (c >> 12);
      dst[pos++] = 0x80 | ((c >> 6) & 0x3f);
      dst[pos++] = 0x80 | (c & 0x3f);
    } else {
      dst[pos++] = 0xf0 | (c >> 18);
      dst[pos++] = 0x80 | ((c >> 12) & 0x3f);
      dst[pos++] = 0x80 | ((c >> 6) & 0x3f);
      dst[pos++] = 0x80 | (c & 0x3f);
    }
  }
  return pos;
}

function utf8Bytes(str) {
  if (!str) return new Uint8Array(0);
  if (TEXT_ENCODER !== null) return TEXT_ENCODER.encode(str);
  const tmp = new Uint8Array(str.length * 3);
  const n = utf8EncodeInto(str, tmp, 0);
  return tmp.slice(0, n);
}

class WireWriter {
  constructor(initialCap = 65536) {
    this.buf = new Uint8Array(initialCap);
    this.dv = new DataView(this.buf.buffer);
    this.at = 0;
  }
  reset() {
    this.at = 0;
  }
  ensure(need) {
    if (this.at + need <= this.buf.length) return;
    let cap = this.buf.length * 2;
    while (this.at + need > cap) cap *= 2;
    const grown = new Uint8Array(cap);
    grown.set(this.buf.subarray(0, this.at));
    this.buf = grown;
    this.dv = new DataView(this.buf.buffer);
  }
  u8(v) {
    if (this.at >= this.buf.length) this.ensure(1);
    this.buf[this.at++] = v & 0xff;
  }
  bool(v) {
    if (this.at >= this.buf.length) this.ensure(1);
    this.buf[this.at++] = v ? 1 : 0;
  }
  u16(v) {
    if (this.at + 2 > this.buf.length) this.ensure(2);
    const b = this.buf;
    let a = this.at;
    b[a] = v & 0xff;
    b[a + 1] = (v >>> 8) & 0xff;
    this.at = a + 2;
  }
  i16(v) {
    if (this.at + 2 > this.buf.length) this.ensure(2);
    const b = this.buf;
    let a = this.at;
    b[a] = v & 0xff;
    b[a + 1] = (v >>> 8) & 0xff;
    this.at = a + 2;
  }
  u32(v) {
    if (this.at + 4 > this.buf.length) this.ensure(4);
    const b = this.buf;
    let a = this.at;
    b[a] = v & 0xff;
    b[a + 1] = (v >>> 8) & 0xff;
    b[a + 2] = (v >>> 16) & 0xff;
    b[a + 3] = (v >>> 24) & 0xff;
    this.at = a + 4;
  }
  i32(v) {
    if (this.at + 4 > this.buf.length) this.ensure(4);
    const b = this.buf;
    let a = this.at;
    b[a] = v & 0xff;
    b[a + 1] = (v >>> 8) & 0xff;
    b[a + 2] = (v >>> 16) & 0xff;
    b[a + 3] = (v >>> 24) & 0xff;
    this.at = a + 4;
  }
  u64(v) {
    if (this.at + 8 > this.buf.length) this.ensure(8);
    const b = this.buf;
    const a = this.at;
    if (typeof v === "number" && v >= 0 && v < 4294967296) {
      const lo = v >>> 0;
      b[a] = lo & 0xff; b[a + 1] = (lo >>> 8) & 0xff; b[a + 2] = (lo >>> 16) & 0xff; b[a + 3] = (lo >>> 24) & 0xff;
      b[a + 4] = 0; b[a + 5] = 0; b[a + 6] = 0; b[a + 7] = 0;
    } else {
      const n = typeof v === "number" ? Math.max(0, Math.floor(v)) : 0;
      this.dv.setUint32(a, n >>> 0, true);
      this.dv.setUint32(a + 4, Math.floor(n / 4294967296) >>> 0, true);
    }
    this.at = a + 8;
  }
  i64(v) {
    this.ensure(8);
    const n = typeof v === "number" ? Math.floor(v) : 0;
    const lo = n >>> 0;
    const hi = Math.floor((n - lo) / 4294967296) | 0;
    this.dv.setUint32(this.at, lo, true);
    this.dv.setInt32(this.at + 4, hi, true);
    this.at += 8;
  }
  u128Zero() {
    this.ensure(16);
    this.buf.fill(0, this.at, this.at + 16);
    this.at += 16;
  }
  raw(bytes) {
    this.ensure(bytes.length);
    this.buf.set(bytes, this.at);
    this.at += bytes.length;
  }
  strBytes(bytes) {
    const n = bytes.length;
    if (this.at + 4 + n > this.buf.length) this.ensure(4 + n);
    const b = this.buf;
    const a = this.at;
    b[a] = n & 0xff; b[a + 1] = (n >>> 8) & 0xff; b[a + 2] = (n >>> 16) & 0xff; b[a + 3] = (n >>> 24) & 0xff;
    if (n > 0) b.set(bytes, a + 4);
    this.at = a + 4 + n;
  }
  str(s) {
    if (!s) {
      this.u32(0);
      return;
    }
    this.ensure(4 + s.length * 3);
    const lenPos = this.at;
    this.at += 4;
    const end = utf8EncodeInto(s, this.buf, this.at);
    this.dv.setUint32(lenPos, end - this.at, true);
    this.at = end;
  }
  optStr(s) {
    if (s === undefined || s === null) this.u8(0);
    else {
      this.u8(1);
      this.str(String(s));
    }
  }
  optU32(v) {
    if (v === undefined || v === null) this.u8(0);
    else {
      this.u8(1);
      this.u32(v);
    }
  }
  optI32(v) {
    if (v === undefined || v === null || Number.isNaN(v)) this.u8(0);
    else {
      this.u8(1);
      this.i32(v);
    }
  }
  objIdWords(w0, w1, w2) {
    if (this.at + 12 > this.buf.length) this.ensure(12);
    const b = this.buf;
    let a = this.at;
    b[a] = w0 & 0xff; b[a + 1] = (w0 >>> 8) & 0xff; b[a + 2] = (w0 >>> 16) & 0xff; b[a + 3] = (w0 >>> 24) & 0xff;
    b[a + 4] = w1 & 0xff; b[a + 5] = (w1 >>> 8) & 0xff; b[a + 6] = (w1 >>> 16) & 0xff; b[a + 7] = (w1 >>> 24) & 0xff;
    b[a + 8] = w2 & 0xff; b[a + 9] = (w2 >>> 8) & 0xff; b[a + 10] = (w2 >>> 16) & 0xff; b[a + 11] = (w2 >>> 24) & 0xff;
    this.at = a + 12;
  }
  roomCoords(wx, wy) {
    if (this.at + 4 > this.buf.length) this.ensure(4);
    const b = this.buf;
    let a = this.at;
    b[a] = wx & 0xff; b[a + 1] = (wx >>> 8) & 0xff;
    b[a + 2] = wy & 0xff; b[a + 3] = (wy >>> 8) & 0xff;
    this.at = a + 4;
  }
  pos(x, y) {
    const idx = y * 50 + x;
    if (this.at + 2 > this.buf.length) this.ensure(2);
    const b = this.buf;
    let a = this.at;
    b[a] = idx & 0xff;
    b[a + 1] = (idx >>> 8) & 0xff;
    this.at = a + 2;
  }
  resource(name) {
    const tag = RESOURCE_ID[name];
    if (tag !== undefined) {
      this.u8(tag);
    } else {
      this.u8(CUSTOM_TAG);
      this.u16(customId(name));
    }
  }
}

class WireReader {
  constructor(buf, offset, len) {
    this.buf = buf;
    this.dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
    this.at = offset;
    this.end = offset + len;
  }
  u8() {
    return this.buf[this.at++];
  }
  i8() {
    const v = this.buf[this.at++];
    return v > 127 ? v - 256 : v;
  }
  bool() {
    return this.u8() !== 0;
  }
  u16() {
    const v = this.dv.getUint16(this.at, true);
    this.at += 2;
    return v;
  }
  i16() {
    const v = this.dv.getInt16(this.at, true);
    this.at += 2;
    return v;
  }
  u32() {
    const v = this.dv.getUint32(this.at, true);
    this.at += 4;
    return v;
  }
  u64() {
    const lo = this.dv.getUint32(this.at, true);
    const hi = this.dv.getUint32(this.at + 4, true);
    this.at += 8;
    return hi * 4294967296 + lo;
  }
  bytes() {
    const n = this.u32();
    const out = this.buf.subarray(this.at, this.at + n);
    this.at += n;
    return out;
  }
  str() {
    const n = this.u32();
    const s = n === 0 ? "" : utf8Decode(this.buf, this.at, n);
    this.at += n;
    return s;
  }
  opt(fn) {
    return this.bool() ? fn() : undefined;
  }
  objId() {
    const w0 = this.u32(), w1 = this.u32(), w2 = this.u32();
    return [w0, w1, w2];
  }
  roomName() {
    return formatRoomName(this.i16(), this.i16());
  }
  pos() {
    const idx = this.u16();
    return [idx % 50, Math.floor(idx / 50)];
  }
  resource() {
    const tag = this.u8();
    if (tag === CUSTOM_TAG) return customResourceName[this.u16()];
    return RESOURCES[tag];
  }
}

const roomCoordsCache = new Map();
function parseRoomName(name) {
  let c = roomCoordsCache.get(name);
  if (c !== undefined) return c;
  if (name === "sim") {
    c = [-32768, -32768];
    roomCoordsCache.set(name, c);
    return c;
  }
  const m = /^([EW])(\d+)([NS])(\d+)$/.exec(name);
  if (!m) return [-32768, -32768];
  const wx = m[1] === "W" ? -(Number(m[2]) + 1) : Number(m[2]);
  const wy = m[3] === "N" ? -(Number(m[4]) + 1) : Number(m[4]);
  c = [wx, wy];
  roomCoordsCache.set(name, c);
  return c;
}

function formatRoomName(wx, wy) {
  if (wx === -32768 && wy === -32768) return "sim";
  const hx = wx < 0 ? "W" : "E";
  const ax = wx < 0 ? -(wx + 1) : wx;
  const hy = wy < 0 ? "N" : "S";
  const ay = wy < 0 ? -(wy + 1) : wy;
  return `${hx}${ax}${hy}${ay}`;
}

function hex8(u) {
  return (u >>> 0).toString(16).padStart(8, "0");
}

// Ids shorter than 24 hex digits (private servers use 15) are zero-padded on the wire, so a
// leading zero is ambiguous: try the padded id, then each shorter suffix down to a nonzero digit.
function findByWords(w0, w1, w2, lookup) {
  const full = hex8(w0) + hex8(w1) + hex8(w2);
  for (let i = 0; i < full.length; i++) {
    const hit = lookup(full.slice(i));
    if (hit) return hit;
    if (full.charCodeAt(i) !== 48) break;
  }
  return undefined;
}
function orderIdRd(rd) {
  const [w0, w1, w2] = rd.objId();
  return findByWords(w0, w1, w2, (id) => (Game.market.getOrderById(id) ? id : undefined)) ?? hex8(w0) + hex8(w1) + hex8(w2);
}

function sameIds(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

const idWordsCache = new Map();
function parseHexIdRaw(id) {
  if (typeof id !== "string" || id.length === 0 || id.length > 24) return [0, 0, 0];
  const pad = id.length === 24 ? id : id.padStart(24, "0");
  return [
    parseInt(pad.slice(0, 8), 16) >>> 0,
    parseInt(pad.slice(8, 16), 16) >>> 0,
    parseInt(pad.slice(16, 24), 16) >>> 0,
  ];
}
function parseHexId(id) {
  if (typeof id !== "string" || id.length === 0 || id.length > 24) return [0, 0, 0];
  let cached = idWordsCache.get(id);
  if (cached !== undefined) return cached;
  const pad = id.length === 24 ? id : id.padStart(24, "0");
  cached = [
    parseInt(pad.slice(0, 8), 16) >>> 0,
    parseInt(pad.slice(8, 16), 16) >>> 0,
    parseInt(pad.slice(16, 24), 16) >>> 0,
  ];
  if (idWordsCache.size > 16384) idWordsCache.clear();
  idWordsCache.set(id, cached);
  return cached;
}

function isCompactEventLog(s) {
  const i = s.indexOf('"event":');
  if (i < 0) return false;
  let p = i + 8;
  const c0 = s.charCodeAt(p);
  if (c0 < 48 || c0 > 57) return false;
  p++;
  const c1 = s.charCodeAt(p);
  if (c1 >= 48 && c1 <= 57) p++;
  const end = s.charCodeAt(p);
  return end === 44 || end === 125;
}

function createBridge(wasmModuleOrBytes, opts = {}) {
  const wasmModule =
    wasmModuleOrBytes instanceof WebAssembly.Module
      ? wasmModuleOrBytes
      : new WebAssembly.Module(wasmModuleOrBytes);

  const writer = new WireWriter(65536);
  const chanWriter = new WireWriter(16384);

  // Persistent username <-> u64 UserId intern table matching overtick-types constants.
  let myUsername = "";
  const userToId = new Map([["Invader", 2], ["Source Keeper", 3]]);
  const idToUser = new Map([[2, "Invader"], [3, "Source Keeper"]]);
  let nextUserId = 4;
  let usernamesRev = 1;

  function internUser(name) {
    if (!name) return 0;
    if (name === myUsername) return 1;
    let id = userToId.get(name);
    if (id === undefined) {
      id = nextUserId++;
      userToId.set(name, id);
      idToUser.set(id, name);
      usernamesRev++;
    }
    return id;
  }

  function ownerId(obj) {
    if (obj.my === true) return 1;
    if (obj.owner && obj.owner.username) return internUser(obj.owner.username);
    return 0;
  }

  // Immutable per-object caches (like fabot read.js) + zero-alloc tick-scoped O(1) object handle table.
  let fixedStruct = new Map();
  let fixedCreep = new Map();
  let pass = 0;
  const tickByLo = new Map();
  const tickDup = new Map();
  const seenRoomTerrains = new Set();
  const roomGeomCache = new Map();
  const geomById = new Map();
  const roomLabCache = new Map();
  const roomSpawnCache = new Map();
  const roomRemainsCache = new Map();
  const roomEmptyDeposits = new Map();
  const roomRoadsCache = new Map();
  // Per room: the last frame it had no visitor, and the last one it held an armed foreign structure.
  const roomQuietAt = new Map();
  const roomArmedAt = new Map();
  // Per room: the frame its own creeps were last packed, and their fixed records.
  const roomOwn = new Map();
  // While packing a room: tiles creeps stepped onto (or may have, before they died), and own creeps.
  const movedTiles = [];
  let packedOwn = [];
  const roomStructsCache = new Map();
  const roadPatchIdx = new Uint16Array(2500);
  const roadPatchHits = new Uint32Array(2500);
  let stPatchIdx = new Uint16Array(2500);
  let stPatchFlags = new Uint8Array(2500);
  let stPatchHits = new Uint32Array(2500);
  let stPatchPub = new Uint8Array(2500);
  let stPatchEnergy = new Uint32Array(2500);
  function ensureStPatchCap(n) {
    if (n <= stPatchIdx.length) return;
    let cap = stPatchIdx.length;
    while (cap < n) cap <<= 1;
    stPatchIdx = new Uint16Array(cap);
    stPatchFlags = new Uint8Array(cap);
    stPatchHits = new Uint32Array(cap);
    stPatchPub = new Uint8Array(cap);
    stPatchEnergy = new Uint32Array(cap);
  }
  function isCacheableStatic(st, f, ctrlLevel, extAllActive) {
    if (!st.id) return false;
    const sid = f.stId;
    return (
      sid === ST_ROAD ||
      (sid === ST_WALL && f.hitsMax > 0) ||
      (sid === ST_RAMPART && f.owner === 1) ||
      (sid === ST_TERMINAL_NODE && skipTerminalNodeActive) ||
      (sid === ST_OBSERVER && ctrlLevel === 8 && f.owner === 1 && (effectStructureMask & (1 << ST_OBSERVER)) === 0) ||
      (sid === ST_EXTENSION && f.owner === 1 && extAllActive)
    );
  }
  function applyExtBulk(sc, eState, sEnergy, sCap) {
    if (sc.extIdx.length === 0) return 0;
    if (eState < 0) {
      sc.extState = -1;
      return 0;
    }
    if (sc.extState === eState) return 0;
    const eIdx = sc.extIdx;
    let sum = 0;
    if (eState === 1) {
      for (let k = 0; k < eIdx.length; k++) { const j = eIdx[k]; const c = sCap[j]; sEnergy[j] = c; sum += c; }
    } else {
      for (let k = 0; k < eIdx.length; k++) sEnergy[eIdx[k]] = 0;
    }
    sc.extEnergySum = sum;
    sc.extDirtyAll = false;
    sc.extState = eState;
    return eState === 1 ? 1 : 2;
  }
  function isCacheableDynamic(df) {
    const sid = df.stId;
    return sid === ST_CONTAINER || sid === ST_KEEPER_LAIR || (df.owner === 1 && OWN_CACHEABLE_DYN[sid] === 1);
  }
  function canReuseDynamic(df, now, uncrewed, ownXy) {
    if (df.structBytes === null || df.structTick !== now - 1 || df.hitsDirty || df.storeDirty || df.hasEffects || df.lastOff) return false;
    if (df.cooldownEnd > 0 && now >= df.cooldownEnd) return false;
    const sid = df.stId;
    const strideOff = (((now + df.w2) >>> 0) % roadHitsStride) !== 0;
    if (sid === ST_CONTAINER) {
      if (df.hitsCached <= CONTAINER_LOW_HITS) return false;
      if (uncrewed) return strideOff;
      if ((((now + df.w2) >>> 0) % CONTAINER_CREWED_STRIDE) === 0) return false;
      if (ownXy !== null) {
        const fx = df.x, fy = df.y;
        for (let j = 0; j < ownXy.length; j += 2) {
          const dx = ownXy[j] - fx, dy = ownXy[j + 1] - fy;
          if (dx >= -1 && dx <= 1 && dy >= -1 && dy <= 1) return false;
        }
      }
      return true;
    }
    if (!strideOff) return false;
    if (sid === ST_KEEPER_LAIR) return df.cooldownEnd > now;
    if (df.owner !== 1 || OWN_CACHEABLE_DYN[sid] !== 1) return false;
    if (sid === ST_LINK || sid === ST_EXTRACTOR) return df.cooldownEnd === 0;
    return true;
  }
  function cacheDynamicBytes(w, df, stStart, now, peaceful) {
    if (peaceful && isCacheableDynamic(df)) {
      df.structBytes = w.buf.slice(stStart, w.at);
      df.structTick = now;
      df.storeDirty = false;
      df.hitsDirty = false;
    } else {
      df.structBytes = null;
    }
  }
  function writeMode4(w, extBulk, patchCount) {
    w.u8(4);
    w.u8(extBulk);
    w.u32(patchCount);
    for (let k = 0; k < patchCount; k++) {
      const fl = stPatchFlags[k];
      w.u16(stPatchIdx[k]);
      w.u8(fl);
      if ((fl & 1) !== 0) w.u32(stPatchHits[k]);
      if ((fl & 2) !== 0) w.u8(stPatchPub[k]);
      if ((fl & 4) !== 0) w.u32(stPatchEnergy[k]);
    }
  }
  const roomStatusCache = new Map();
  const terrainRawBuf = new Uint8Array(2500);
  const terrainPackBuf = new Uint8Array(625);
  const stCounts = new Int32Array(24);
  const roomFixed = [];
  const ctrlCtx = { armed: false, hasCtrl: false, oid: 0, resOid: 0, level: 0, table: null, extCap: -1, energyState: -1, nearCtrl: true, peaceful: false, uncrewed: false, hasCore: false, pcsEmpty: true, ownXy: null };
  const eventMask = (typeof opts.eventMask === "number" ? opts.eventMask : ALL_EVENTS_MASK) & ALL_EVENTS_MASK;
  let eventCompactRe = null;
  let eventSpacedRe = null;
  if (eventMask > 0 && eventMask !== ALL_EVENTS_MASK) {
    const ids = [];
    for (let k = 1; k <= 12; k++) if (eventMask & (1 << k)) ids.push(k);
    if (ids.length) {
      const alt = ids.join("|");
      eventCompactRe = new RegExp(`"event":(?:${alt})[,}]`);
      eventSpacedRe = new RegExp(`"event"\\s*:\\s*(?:${alt})\\b`);
    }
  }
  const eventRoomFilter = typeof opts.eventRoomFilter === "function" ? opts.eventRoomFilter : null;
  const marketFilter = opts.marketFilter;
  const skipPowerCreeps = opts.skipPowerCreeps === true;
  const skipNukes = opts.skipNukes === true;
  const effectStructureMask = Number.isFinite(opts.effectStructureMask) ? (opts.effectStructureMask | 0) : -1;
  const skipNonStructEffects = opts.skipNonStructureEffects === true;
  const skipDecayTimers = opts.skipDecayTimers === true;
  const skipTerminalNodeActive = opts.skipTerminalNodeActive === true;
  const skipSaying = opts.skipSaying === true;
  const skipForeignTombBodies = opts.skipForeignTombBodies === true;
  const skipRuinStructures = opts.skipRuinStructures === true;
  const skipTombMeta = opts.skipTombMeta === true;
  const signOnlyNearOwnCreep = opts.signOnlyNearOwnCreep === true;
  const roadHitsStride = Number.isInteger(opts.roadHitsStride) && opts.roadHitsStride > 0 ? opts.roadHitsStride : 0;
  const emptyRemainsStride = Number.isInteger(opts.emptyRemainsStride) && opts.emptyRemainsStride > 0 ? opts.emptyRemainsStride : 0;
  const marketOrdersStride = Number.isInteger(opts.marketOrdersStride) && opts.marketOrdersStride > 1 ? opts.marketOrdersStride : 1;
  const structureScanStride = Number.isInteger(opts.structureScanStride) && opts.structureScanStride > 1 ? opts.structureScanStride : 0;
  const staticCacheOn =
    structureScanStride > 1 &&
    skipDecayTimers &&
    roadHitsStride > 0 &&
    (effectStructureMask & ((1 << ST_ROAD) | (1 << ST_WALL) | (1 << ST_RAMPART) | (1 << ST_EXTENSION))) === 0;
  const roadCacheOn = !staticCacheOn && skipDecayTimers && roadHitsStride > 0 && (effectStructureMask & (1 << ST_ROAD)) === 0;
  const prevSegs = new Map();
  let segmentsRev = 1;
  let roomStatusRev = 1;
  let rulesRev = 1;
  let pcEmptyRev = 1;
  let pcWasAny = false;
  // OwnOrder's id lists as of this frame; null until a bot first fetches the channel.
  let ownOrder = null;
  let ownOrderRev = 1;
  let lastCtrlStructs;
  // The wire carries expiry ticks; official APIs report epoch ms, so convert with the observed tick rate.
  let msPerTick = 3000;
  let lastLoopMs = 0;
  let lastLoopTick = -1;
  let coldStartTick = true;
  let keyframeEvery = (opts.keyframeEvery | 0);
  let requestNextKeyframe = false;
  let tickIsKeyframe = false;
  let tickIsColdStart = false;
  let keyframeRevBump = 0;

  function epochMsToTick(ms) {
    if (ms == null) return undefined;
    const remaining = ms - Date.now();
    return remaining <= 0 ? Game.time : (Game.time + Math.ceil(remaining / msPerTick)) >>> 0;
  }

  function lookupRoomStatus(rname) {
    try {
      return Game.map.getRoomStatus(rname) || null;
    } catch {
      return null;
    }
  }

  function refreshRoomStatuses() {
    for (const [rname, prev] of roomStatusCache) {
      const info = lookupRoomStatus(rname);
      if ((info && info.status) !== (prev && prev.status) || (info && info.timestamp) !== (prev && prev.timestamp)) roomStatusRev++;
      roomStatusCache.set(rname, info);
    }
  }

  function regTickObj(w0, w1, w2, obj) {
    const prev = tickByLo.get(w2);
    if (prev === undefined) {
      tickByLo.set(w2, obj);
    } else {
      let arr = tickDup.get(w2);
      if (arr === undefined) {
        const pw = parseHexId(prev.id);
        arr = [pw[0], pw[1], prev, w0, w1, obj];
        tickDup.set(w2, arr);
      } else {
        arr.push(w0, w1, obj);
      }
    }
  }

  function resolveObj3(w0, w1, w2) {
    const dup = tickDup.get(w2);
    if (dup !== undefined) {
      for (let i = 0; i < dup.length; i += 3) {
        if (dup[i] === w0 && dup[i + 1] === w1) return dup[i + 2];
      }
    } else {
      const obj = tickByLo.get(w2);
      if (obj !== undefined) {
        const ow = parseHexId(obj.id);
        if (ow[0] === w0 && ow[1] === w1) return obj;
      }
    }
    try {
      return findByWords(w0, w1, w2, (id) => Game.getObjectById(id));
    } catch {
      return undefined;
    }
  }

  function resolveObjRd(rd) {
    const w0 = rd.u32(), w1 = rd.u32(), w2 = rd.u32();
    const obj = resolveObj3(w0, w1, w2);
    markDirty(obj);
    return obj;
  }

  function resolvePowerCreepRd(rd) {
    const w0 = rd.u32(), w1 = rd.u32(), w2 = rd.u32();
    const live = resolveObj3(w0, w1, w2);
    markDirty(live);
    if (live) return live;
    const pcs = Game.powerCreeps;
    if (!pcs) return undefined;
    for (const k of Object.keys(pcs)) {
      const pc = pcs[k];
      if (!pc || !pc.id) continue;
      const ow = parseHexId(pc.id);
      if (ow[0] === w0 && ow[1] === w1 && ow[2] === w2) return pc;
    }
    return undefined;
  }

  // The engine's Store sets its resources before its methods, so its own names end the resources
  // at STORE_END; Object.keys walks its Proxy's slow path, twice as slow. The first Store with a
  // resource checks that order once and falls back to Object.keys, loudly, if an engine breaks it.
  const STORE_END = "getCapacity";
  let storeOrderChecked = false;
  let stopAtMethods = true;
  function storeKeys(st) {
    if (!storeOrderChecked) {
      const keys = Object.keys(st);
      if (keys.length > 0) {
        storeOrderChecked = true;
        const names = Object.getOwnPropertyNames(st);
        const end = names.indexOf(STORE_END);
        if (end >= 0 && keys.some((k) => names.indexOf(k) > end)) {
          stopAtMethods = false;
          console.log("bridge: a Store defines its methods before its resources; walking Object.keys");
        }
      }
    }
    return stopAtMethods ? Object.getOwnPropertyNames(st) : Object.keys(st);
  }

  // Officially a just-built extension holds 0 energy capacity and a level change reaches it a
  // tick late (processor extensions/tick.js), so the level's table value is trusted only once read.
  function extensionCap(f, s, ctx) {
    if (f.capLevel === ctx.level) return f.fixedEnergyCap;
    const raw = s.energyCapacity;
    if (typeof raw !== "number") return -1;
    if (ctx.extCap < 0 || raw === ctx.extCap) {
      f.fixedEnergyCap = raw;
      f.capLevel = ctx.level;
    }
    return raw;
  }

  function writeStore(w, st, energyFastObj, stId, f, capacityless, energyOverride, capOverride) {
    if (energyFastObj !== undefined) {
      const cap = capOverride >= 0 ? capOverride : (f !== undefined && f.fixedEnergyCap >= 0 ? f.fixedEnergyCap : energyFastObj.energyCapacity);
      if (typeof cap === "number") {
        const e = energyOverride >= 0 ? energyOverride : (energyFastObj.energy | 0);
        if (e > 0) {
          w.u32(1);
          w.u8(0);
          w.u32(e);
        } else {
          w.u32(0);
        }
        w.u8(1); // PerResource
        w.u32(1);
        w.u8(0);
        w.u32(cap);
        return;
      }
      st = energyFastObj.store;
    }
    if (!st) {
      w.u32(0);
      w.u8(0);
      w.u32(0);
      return;
    }
    const keys = storeKeys(st);
    const countPos = w.at;
    w.u32(0);
    let heldCount = 0;
    let hasNonEnergy = false;
    const extraKey = stId === ST_POWER_SPAWN ? "power" : stId === ST_NUKER ? "G" : null;
    let hasOtherKey = false;
    for (let i = 0; i < keys.length; i++) {
      const k = keys[i];
      if (k === STORE_END) break;
      const v = st[k];
      if (v > 0) {
        w.resource(k);
        w.u32(v);
        heldCount++;
        if (k !== "energy") {
          hasNonEnergy = true;
          if (k !== extraKey) hasOtherKey = true;
        }
      }
    }
    w.dv.setUint32(countPos, heldCount, true);
    if (capacityless) {
      w.u8(0);
      w.u32(0);
      return;
    }
    if (f !== undefined) {
      if (f.labCaps) {
        w.u8(1); // PerResource
        const pPos = w.at;
        w.u32(0);
        w.u8(0);
        w.u32(globalThis.LAB_ENERGY_CAPACITY);
        let pCount = 1;
        for (let i = 0; hasNonEnergy && i < keys.length; i++) {
          const k = keys[i];
          if (k === STORE_END) break;
          if (k === "energy" || !(st[k] > 0)) continue;
          w.resource(k);
          w.u32(globalThis.LAB_MINERAL_CAPACITY);
          pCount++;
        }
        w.dv.setUint32(pPos, pCount, true);
        return;
      }
      if (f.fixedGenCap > 0) {
        w.u8(0); // General (immutable capacity)
        w.u32(f.fixedGenCap);
        return;
      }
      if (!hasOtherKey && f.fixedEnergyCap > 0 && f.fixedExtraCap > 0) {
        w.u8(1); // PerResource (immutable PowerSpawn/Nuker caps)
        w.u32(2);
        w.u8(0);
        w.u32(f.fixedEnergyCap);
        w.resource(extraKey);
        w.u32(f.fixedExtraCap);
        return;
      }
    }
    const gen = st.getCapacity ? st.getCapacity() : null;
    if (typeof gen === "number" && gen > 0) {
      const eCap = st.getCapacity("energy");
      if (typeof eCap === "number" && eCap > 0 && eCap < gen) {
        w.u8(2); // Hybrid (empty lab)
        w.u32(gen);
        w.u32(1);
        w.u8(0);
        w.u32(eCap);
      } else {
        w.u8(0); // General
        w.u32(gen);
      }
      return;
    }
    if (st.getCapacity) {
      const eCap = st.getCapacity("energy");
      const hasE = typeof eCap === "number" && eCap > 0;
      const extraCap = extraKey ? st.getCapacity(extraKey) : null;
      const hasExtra = typeof extraCap === "number" && extraCap > 0;
      if (!hasNonEnergy && !hasExtra) {
        if (hasE) {
          w.u8(1);
          w.u32(1);
          w.u8(0);
          w.u32(eCap);
        } else {
          w.u8(0);
          w.u32(0);
        }
        return;
      }
      w.u8(1);
      const pPos = w.at;
      w.u32(0);
      let pCount = 0;
      if (hasE) {
        w.u8(0);
        w.u32(eCap);
        pCount++;
      }
      if (hasExtra) {
        w.resource(extraKey);
        w.u32(extraCap);
        pCount++;
      }
      for (let i = 0; i < keys.length; i++) {
        const k = keys[i];
        if (k === STORE_END) break;
        if (k === "energy" || k === extraKey || !(st[k] > 0)) continue;
        const c = st.getCapacity(k);
        if (typeof c === "number" && c > 0) {
          w.resource(k);
          w.u32(c);
          pCount++;
        }
      }
      w.dv.setUint32(pPos, pCount, true);
    } else {
      w.u8(0);
      w.u32(0);
    }
  }

  // Anything an own intent names may change by the next frame, so that frame reads it afresh.
  function markDirty(obj) {
    const id = obj && obj.id;
    if (!id) return;
    const fc = fixedCreep.get(id);
    if (fc !== undefined) {
      fc.storeDirty = true;
      fc.hitsDirty = true;
    }
    const fs = fixedStruct.get(id);
    if (fs !== undefined) {
      fs.storeDirty = true;
      fs.hitsDirty = true;
    }
    const g = geomById.get(id);
    if (g !== undefined) g.dirty = true;
  }

  function markRoomStructDirty(rwx, rwy) {
    const sc = roomStructsCache.get(((rwx & 0xffff) << 16) | (rwy & 0xffff));
    if (sc !== undefined) sc.dirty = true;
  }

  function markStaticDirty(rwx, rwy, id) {
    if (!id) return;
    const sc = roomStructsCache.get(((rwx & 0xffff) << 16) | (rwy & 0xffff));
    if (sc !== undefined) {
      const idx = sc.idToIdx.get(id);
      if (idx !== undefined) sc.dirtyIdx.push(idx);
    }
  }

  function markPileDirty(rwx, rwy) {
    const rem = roomRemainsCache.get(((rwx & 0xffff) << 16) | (rwy & 0xffff));
    if (rem !== undefined) rem.pileDirty = true;
  }

  function markExtDirtyAll(rwx, rwy) {
    const sc = roomStructsCache.get(((rwx & 0xffff) << 16) | (rwy & 0xffff));
    if (sc !== undefined) sc.extDirtyAll = true;
  }

  function markTileContainerDirty(rwx, rwy, obj) {
    const p = obj && obj.pos;
    if (!p) return;
    const sc = roomStructsCache.get(((rwx & 0xffff) << 16) | (rwy & 0xffff));
    if (sc === undefined) return;
    const px = p.x, py = p.y, dFix = sc.dFix;
    for (let k = 0; k < dFix.length; k++) {
      const df = dFix[k];
      if (df.stId === ST_CONTAINER && df.x === px && df.y === py) df.storeDirty = true;
    }
  }

  function markHits(rwx, rwy, tomb) {
    const rk = ((rwx & 0xffff) << 16) | (rwy & 0xffff);
    const sc = roomStructsCache.get(rk);
    if (sc !== undefined) sc.dirty = true;
    const rem = roomRemainsCache.get(rk);
    if (rem !== undefined) {
      rem.ruinDirty = true;
      rem.pileDirty = true;
      if (tomb) rem.tombDirty = true;
    }
  }

  function packCreep(w, c, now, rname, px, py, labXy, spawnXy, peaceful, pcsEmpty) {
    const id = c.id;
    let f = id ? fixedCreep.get(id) : undefined;
    if (f === undefined) {
      const words = parseHexId(id);
      const body = Array.isArray(c.body) ? c.body : [];
      const types = new Uint8Array(body.length);
      let carry = 0;
      for (let i = 0; i < body.length; i++) {
        const t = BODY_PART_ID[body[i].type] ?? 5;
        types[i] = t;
        if (t === 2) carry++;
      }
      f = {
        w0: words[0], w1: words[1], w2: words[2],
        nameBytes: utf8Bytes(c.name || ""), owner: ownerId(c), hitsMax: c.hitsMax | 0,
        hitsCached: -1, hitsDirty: false, prevX: -1, prevY: -1, prevRoom: "", prevFatigue: -1, prevTick: -2,
        ageTime: 0, nearSpawn: true, storeBytes: null, storeDirty: true,
        types, carryCap: carry * 50, spawned: false, bodyBytes: null, bodySentTick: -2, boostedCarry: false, nearLab: true, pass,
      };
      if (id) fixedCreep.set(id, f);
    } else f.pass = pass;
    if (id) regTickObj(f.w0, f.w1, f.w2, c);
    w.objIdWords(f.w0, f.w1, f.w2);
    w.strBytes(f.nameBytes);
    w.u64(f.owner);
    w.pos(px, py);
    const spawning = f.spawned ? false : (c.spawning === true);
    if (!spawning) f.spawned = true;
    const consecutive = f.prevTick === now - 1;
    if (!consecutive || f.prevRoom !== rname || px !== f.prevX || py !== f.prevY) movedTiles.push(py * 50 + px);
    if (f.owner === 1) packedOwn.push(f);
    const strideTick = roadHitsStride > 1 ? (((now + f.w2) >>> 0) % roadHitsStride) === 0 : true;
    let hits;
    if (spawning) {
      hits = f.hitsMax;
    } else if (peaceful && !strideTick && !f.hitsDirty && f.hitsCached === f.hitsMax) {
      hits = f.hitsMax;
    } else {
      hits = c.hits | 0;
      f.hitsCached = hits;
      f.hitsDirty = false;
    }
    w.u32(hits);
    w.u32(f.hitsMax);
    let fatigue;
    if (spawning) {
      fatigue = 0;
    } else if (consecutive && f.prevFatigue === 0 && px === f.prevX && py === f.prevY && f.prevRoom === rname) {
      fatigue = 0;
    } else {
      fatigue = c.fatigue | 0;
    }
    f.prevFatigue = fatigue;
    f.prevX = px;
    f.prevY = py;
    f.prevRoom = rname;
    f.prevTick = now;
    w.u32(fatigue);
    let nowNearSpawn = spawnXy === undefined;
    if (!nowNearSpawn && spawnXy.length > 0) {
      for (let i = 0; i < spawnXy.length; i += 2) {
        const dx = px - spawnXy[i], dy = py - spawnXy[i + 1];
        if (dx >= -1 && dx <= 1 && dy >= -1 && dy <= 1) {
          nowNearSpawn = true;
          break;
        }
      }
    }
    if (spawning) {
      w.u8(0);
    } else if (f.ageTime > 0 && !f.nearSpawn && !nowNearSpawn && !strideTick) {
      w.optU32(f.ageTime);
    } else {
      const ttl = c.ticksToLive;
      if (typeof ttl === "number") {
        const age = now + ttl;
        f.ageTime = age;
        w.optU32(age);
      } else {
        f.ageTime = 0;
        w.u8(0);
      }
    }
    f.nearSpawn = nowNearSpawn;
    w.bool(spawning);
    const len = f.types.length;
    const full = hits === f.hitsMax;
    let nowNearLab = labXy === undefined;
    if (!nowNearLab && labXy.length > 0) {
      for (let i = 0; i < labXy.length; i += 2) {
        const dx = px - labXy[i], dy = py - labXy[i + 1];
        if (dx >= -1 && dx <= 1 && dy >= -1 && dy <= 1) {
          nowNearLab = true;
          break;
        }
      }
    }
    let boostedCarry = false;
    if (roadHitsStride > 0 && full && f.bodySentTick === now - 1 && !f.nearLab && !nowNearLab) {
      w.u32(BODY_CACHED_TAG);
      boostedCarry = f.boostedCarry;
      f.bodySentTick = now;
    } else if (full && f.bodyBytes !== null && !f.nearLab && !nowNearLab) {
      w.raw(f.bodyBytes);
      boostedCarry = f.boostedCarry;
    } else {
      const body = spawning ? null : c.body;
      w.ensure(4 + len * 6);
      const b = w.buf;
      const start = w.at;
      let a = start;
      b[a] = len & 0xff; b[a + 1] = (len >>> 8) & 0xff; b[a + 2] = (len >>> 16) & 0xff; b[a + 3] = (len >>> 24) & 0xff;
      a += 4;
      const types = f.types;
      for (let i = 0; i < len; i++) {
        const p = body ? body[i] : null;
        const t = types[i];
        b[a++] = t;
        b[a++] = full ? 100 : (p ? p.hits | 0 : 0);
        if (p && p.boost) {
          if (t === 2) boostedCarry = true;
          b[a++] = 1;
          const tag = RESOURCE_ID[p.boost];
          if (tag !== undefined) {
            b[a++] = tag;
          } else {
            const id = customId(p.boost);
            b[a++] = CUSTOM_TAG; b[a++] = id & 0xff; b[a++] = id >>> 8;
          }
        } else b[a++] = 0;
      }
      w.at = a;
      if (full) {
        if (roadHitsStride > 0) f.bodySentTick = now;
        else f.bodyBytes = b.slice(start, a);
        f.boostedCarry = boostedCarry;
      } else {
        f.bodySentTick = -2;
        if (nowNearLab || f.nearLab) f.bodyBytes = null;
      }
    }
    f.nearLab = nowNearLab;
    if (f.carryCap === 0) {
      w.u32(0);
      w.u8(0);
      w.u32(0);
    } else if (spawning) {
      w.u32(0);
      w.u8(0);
      w.u32(f.carryCap);
    } else if (full && !boostedCarry) {
      if (
        f.owner === 1 && !f.storeDirty && f.storeBytes !== null &&
        consecutive && peaceful && pcsEmpty && !strideTick
      ) {
        w.raw(f.storeBytes);
      } else {
        const stStart = w.at;
        const st = c.store;
        if (!st) {
          w.u32(0);
          w.u8(0);
          w.u32(f.carryCap);
        } else {
          const keys = storeKeys(st);
          const cPos = w.at;
          w.u32(0);
          let n = 0;
          for (let i = 0; i < keys.length; i++) {
            const k = keys[i];
            if (k === STORE_END) break;
            const v = st[k];
            if (v > 0) {
              w.resource(k);
              w.u32(v);
              n++;
            }
          }
          w.dv.setUint32(cPos, n, true);
          w.u8(0);
          w.u32(f.carryCap);
        }
        if (f.owner === 1) {
          f.storeBytes = w.buf.slice(stStart, w.at);
          f.storeDirty = false;
        }
      }
    } else {
      f.storeBytes = null;
      writeStore(w, c.store, undefined);
    }
    const saying = skipSaying || spawning ? undefined : c.saying;
    if (saying !== undefined && saying !== null) {
      w.u8(1);
      w.str(saying);
      w.bool(true);
    } else w.u8(0);
    w.u8(0); // stronghold_id
    w.u8(0); // user_summoned
    return f.w2;
  }

  function resolveFixedStruct(s) {
    const id = s.id;
    let f = id ? fixedStruct.get(id) : undefined;
    if (f !== undefined) {
      f.pass = pass;
      return f;
    }
    const words = parseHexId(id);
    const stName = s.structureType;
    const stId = STRUCTURE_ID[stName];
    if (stId === undefined) return null;
    const unowned =
      stId === ST_ROAD || stId === ST_WALL || stId === ST_CONTAINER ||
      stId === ST_KEEPER_LAIR || stId === ST_PORTAL || stId === ST_POWER_BANK;
    const skipReg =
      Boolean(id) &&
      (stId === ST_ROAD || stId === ST_WALL || stId === ST_RAMPART || stId === ST_KEEPER_LAIR || stId === ST_PORTAL) &&
      hex8(words[0]) + hex8(words[1]) + hex8(words[2]) === id;
    let fixedEnergyCap = -1;
    let fixedGenCap = -1;
    let fixedExtraCap = -1;
    let labCaps = false;
    if (stId === ST_SPAWN || stId === ST_TOWER || stId === ST_LINK) {
      const cap = s.energyCapacity;
      if (typeof cap === "number" && cap > 0) fixedEnergyCap = cap;
    } else if (stId === ST_CONTAINER || stId === ST_STORAGE || stId === ST_TERMINAL || stId === ST_FACTORY) {
      const st = s.store;
      const gen = st && st.getCapacity ? st.getCapacity() : null;
      if (typeof gen === "number" && gen > 0) fixedGenCap = gen;
    } else if (stId === ST_LAB) {
      // Every engine path keeps a lab at LAB_ENERGY_CAPACITY energy and LAB_MINERAL_CAPACITY of
      // the mineral it holds, with no general capacity.
      const st = s.store;
      labCaps = Boolean(st && st.getCapacity) && st.getCapacity() === null &&
        st.getCapacity("energy") === globalThis.LAB_ENERGY_CAPACITY && globalThis.LAB_MINERAL_CAPACITY > 0;
    } else if (stId === ST_POWER_SPAWN || stId === ST_NUKER) {
      const st = s.store;
      if (st && st.getCapacity) {
        const ec = st.getCapacity("energy");
        const xc = st.getCapacity(stId === ST_POWER_SPAWN ? "power" : "G");
        if (typeof ec === "number" && ec > 0 && typeof xc === "number" && xc > 0) {
          fixedEnergyCap = ec;
          fixedExtraCap = xc;
        }
      }
    }
    const pos = s.pos;
    const hitsMax = stId === ST_RAMPART ? -1 : s.hitsMax | 0;
    const bareHdr = skipDecayTimers ? (stId === ST_ROAD ? ST_HDR_BARE_ROAD : (stId === ST_WALL && hitsMax > 0 ? ST_HDR_BARE_WALL : 0)) : 0;
    const noDecay =
      stId !== ST_ROAD && stId !== ST_RAMPART && stId !== ST_CONTAINER &&
      stId !== ST_POWER_BANK && stId !== ST_CONTROLLER;
    f = {
      w0: words[0], w1: words[1], w2: words[2],
      stName, stId, x: pos.x, y: pos.y, posIdx: pos.y * 50 + pos.x,
      unowned,
      skipReg,
      hitsMax,
      hitsCached: -1,
      hitsDirty: false,
      // The frame its hits next decay; read with them while strides cache them.
      decayAt: 0,
      isPublic: -1,
      energyCached: 0,
      capCached: 0,
      noDecay,
      resTick: -1,
      resUser: 0,
      resEnd: 0,
      storeBytes: null,
      storeDirty: true,
      storeTick: -2,
      structBytes: null,
      structTick: -2,
      cooldownEnd: 0,
      hasEffects: false,
      lastOff: false,
      bareHdr,
      owner: unowned ? 0 : stId === ST_CONTROLLER ? -1 : ownerId(s),
      energyFast: ENERGY_ONLY_ST.has(stName),
      hasStore: STORED_ST.has(stName),
      fixedEnergyCap,
      capLevel: -1,
      fixedGenCap,
      fixedExtraCap,
      labCaps,
      nameBytes: stId === ST_SPAWN ? utf8Bytes(s.name || "") : null,
      pass,
    };
    if (id) fixedStruct.set(id, f);
    return f;
  }

  function packStructure(w, s, f, now, ctx) {
    if (!f.skipReg) regTickObj(f.w0, f.w1, f.w2, s);
    const bareHdr = f.bareHdr;
    if (bareHdr !== 0) {
      w.ensure(23);
      const b = w.buf;
      const a = w.at;
      b[a] = bareHdr;
      const w0 = f.w0, w1 = f.w1, w2 = f.w2, posIdx = f.posIdx;
      b[a + 1] = w0 & 0xff; b[a + 2] = (w0 >>> 8) & 0xff; b[a + 3] = (w0 >>> 16) & 0xff; b[a + 4] = (w0 >>> 24) & 0xff;
      b[a + 5] = w1 & 0xff; b[a + 6] = (w1 >>> 8) & 0xff; b[a + 7] = (w1 >>> 16) & 0xff; b[a + 8] = (w1 >>> 24) & 0xff;
      b[a + 9] = w2 & 0xff; b[a + 10] = (w2 >>> 8) & 0xff; b[a + 11] = (w2 >>> 16) & 0xff; b[a + 12] = (w2 >>> 24) & 0xff;
      b[a + 13] = posIdx & 0xff; b[a + 14] = (posIdx >>> 8) & 0xff;
      const hits =
        ctx.peaceful && !f.hitsDirty && f.noDecay && roadHitsStride > 1 && f.hitsCached === f.hitsMax && (((now + w2) >>> 0) % roadHitsStride) !== 0
          ? f.hitsMax
          : (f.hitsDirty = false, f.hitsCached = s.hits | 0);
      const hMax = f.hitsMax;
      b[a + 15] = hits & 0xff; b[a + 16] = (hits >>> 8) & 0xff; b[a + 17] = (hits >>> 16) & 0xff; b[a + 18] = (hits >>> 24) & 0xff;
      b[a + 19] = hMax & 0xff; b[a + 20] = (hMax >>> 8) & 0xff; b[a + 21] = (hMax >>> 16) & 0xff; b[a + 22] = (hMax >>> 24) & 0xff;
      w.at = a + 23;
      return;
    }
    const stId = f.stId;
    if (stId === ST_ROAD) {
      w.ensure(39);
      const b = w.buf;
      const a = w.at;
      b[a] = ST_HDR_FULL;
      const w0 = f.w0, w1 = f.w1, w2 = f.w2;
      b[a + 1] = w0 & 0xff; b[a + 2] = (w0 >>> 8) & 0xff; b[a + 3] = (w0 >>> 16) & 0xff; b[a + 4] = (w0 >>> 24) & 0xff;
      b[a + 5] = w1 & 0xff; b[a + 6] = (w1 >>> 8) & 0xff; b[a + 7] = (w1 >>> 16) & 0xff; b[a + 8] = (w1 >>> 24) & 0xff;
      b[a + 9] = w2 & 0xff; b[a + 10] = (w2 >>> 8) & 0xff; b[a + 11] = (w2 >>> 16) & 0xff; b[a + 12] = (w2 >>> 24) & 0xff;
      const posIdx = f.y * 50 + f.x;
      b[a + 13] = posIdx & 0xff; b[a + 14] = (posIdx >>> 8) & 0xff;
      b[a + 15] = 0; // owner = None
      const hits =
        ctx.peaceful && !f.hitsDirty && f.noDecay && roadHitsStride > 1 && f.hitsCached === f.hitsMax && (((now + w2) >>> 0) % roadHitsStride) !== 0
          ? f.hitsMax
          : (f.hitsDirty = false, f.hitsCached = s.hits | 0);
      const hMax = f.hitsMax;
      b[a + 16] = hits & 0xff; b[a + 17] = (hits >>> 8) & 0xff; b[a + 18] = (hits >>> 16) & 0xff; b[a + 19] = (hits >>> 24) & 0xff;
      b[a + 20] = hMax & 0xff; b[a + 21] = (hMax >>> 8) & 0xff; b[a + 22] = (hMax >>> 16) & 0xff; b[a + 23] = (hMax >>> 24) & 0xff;
      b[a + 24] = 0; // off = false
      b[a + 25] = 0; b[a + 26] = 0; b[a + 27] = 0; b[a + 28] = 0; // store held_n = 0
      b[a + 29] = 0; // StoreCapacity::General
      b[a + 30] = 0; b[a + 31] = 0; b[a + 32] = 0; b[a + 33] = 0; // cap = 0
      b[a + 34] = ST_ROAD;
      const dec = now + (s.ticksToDecay | 0);
      b[a + 35] = dec & 0xff; b[a + 36] = (dec >>> 8) & 0xff; b[a + 37] = (dec >>> 16) & 0xff; b[a + 38] = (dec >>> 24) & 0xff;
      w.at = a + 39;
      return;
    }
    const isCtrl = stId === ST_CONTROLLER;
    const oid = f.owner >= 0 ? f.owner : isCtrl ? ctx.oid : ownerId(s);
    if (oid > 1) ctx.armed = true;
    let isOff = false;
    if (
      oid > 0 && !f.unowned &&
      stId !== ST_CONTROLLER && stId !== ST_INVADER_CORE && stId !== ST_TERMINAL_NODE
    ) {
      if (!ctx.hasCtrl || oid !== ctx.oid || ctx.level < 1) {
        isOff = true;
      } else if (ctx.table) {
        const row = ctx.table[f.stName];
        if (row) {
          const cap = row[ctx.level] | 0;
          if (cap === 0) isOff = true;
          else if (ctx.level < 8 && stCounts[stId] > cap) isOff = typeof s.isActive === "function" && !s.isActive();
        }
      } else {
        isOff = typeof s.isActive === "function" && !s.isActive();
      }
    }
    if (stId === ST_EXTENSION && oid > 0) {
      const cap = extensionCap(f, s, ctx);
      if (cap >= 0) {
        const e = !isOff && oid === 1 && ctx.energyState >= 0 ? (ctx.energyState === 1 ? cap : 0) : (s.energy | 0);
        f.energyCached = e;
        f.capCached = cap;
        w.ensure(40);
        const b = w.buf;
        let a = w.at;
        b[a] = ST_HDR_EXT;
        const w0 = f.w0, w1 = f.w1, w2 = f.w2;
        b[a + 1] = w0 & 0xff; b[a + 2] = (w0 >>> 8) & 0xff; b[a + 3] = (w0 >>> 16) & 0xff; b[a + 4] = (w0 >>> 24) & 0xff;
        b[a + 5] = w1 & 0xff; b[a + 6] = (w1 >>> 8) & 0xff; b[a + 7] = (w1 >>> 16) & 0xff; b[a + 8] = (w1 >>> 24) & 0xff;
        b[a + 9] = w2 & 0xff; b[a + 10] = (w2 >>> 8) & 0xff; b[a + 11] = (w2 >>> 16) & 0xff; b[a + 12] = (w2 >>> 24) & 0xff;
        const posIdx = f.y * 50 + f.x;
        b[a + 13] = posIdx & 0xff; b[a + 14] = (posIdx >>> 8) & 0xff;
        b[a + 15] = oid & 0xff; b[a + 16] = (oid >>> 8) & 0xff; b[a + 17] = (oid >>> 16) & 0xff; b[a + 18] = (oid >>> 24) & 0xff;
        b[a + 19] = 0; b[a + 20] = 0; b[a + 21] = 0; b[a + 22] = 0;
        const hits =
          ctx.peaceful && !f.hitsDirty && roadHitsStride > 1 && f.hitsCached === f.hitsMax && (((now + w2) >>> 0) % roadHitsStride) !== 0
            ? f.hitsMax
            : (f.hitsDirty = false, f.hitsCached = s.hits | 0);
        const hMax = f.hitsMax;
        b[a + 23] = hits & 0xff; b[a + 24] = (hits >>> 8) & 0xff; b[a + 25] = (hits >>> 16) & 0xff; b[a + 26] = (hits >>> 24) & 0xff;
        b[a + 27] = hMax & 0xff; b[a + 28] = (hMax >>> 8) & 0xff; b[a + 29] = (hMax >>> 16) & 0xff; b[a + 30] = (hMax >>> 24) & 0xff;
        b[a + 31] = isOff ? 1 : 0;
        b[a + 32] = e & 0xff; b[a + 33] = (e >>> 8) & 0xff; b[a + 34] = (e >>> 16) & 0xff; b[a + 35] = (e >>> 24) & 0xff;
        b[a + 36] = cap & 0xff; b[a + 37] = (cap >>> 8) & 0xff; b[a + 38] = (cap >>> 16) & 0xff; b[a + 39] = (cap >>> 24) & 0xff;
        w.at = a + 40;
        return;
      }
    }
    w.ensure(49);
    const b = w.buf;
    let a = w.at;
    b[a++] = ST_HDR_FULL;
    const w0 = f.w0, w1 = f.w1, w2 = f.w2;
    b[a] = w0 & 0xff; b[a + 1] = (w0 >>> 8) & 0xff; b[a + 2] = (w0 >>> 16) & 0xff; b[a + 3] = (w0 >>> 24) & 0xff;
    b[a + 4] = w1 & 0xff; b[a + 5] = (w1 >>> 8) & 0xff; b[a + 6] = (w1 >>> 16) & 0xff; b[a + 7] = (w1 >>> 24) & 0xff;
    b[a + 8] = w2 & 0xff; b[a + 9] = (w2 >>> 8) & 0xff; b[a + 10] = (w2 >>> 16) & 0xff; b[a + 11] = (w2 >>> 24) & 0xff;
    const posIdx = f.y * 50 + f.x;
    b[a + 12] = posIdx & 0xff; b[a + 13] = (posIdx >>> 8) & 0xff;
    a += 14;
    if (oid > 0) {
      b[a++] = 1;
      b[a] = oid & 0xff; b[a + 1] = (oid >>> 8) & 0xff; b[a + 2] = (oid >>> 16) & 0xff; b[a + 3] = (oid >>> 24) & 0xff;
      b[a + 4] = 0; b[a + 5] = 0; b[a + 6] = 0; b[a + 7] = 0;
      a += 8;
    } else b[a++] = 0;
    // The engine's controller has no hits; reading it re-runs an unmemoized getter every tick.
    let hitsRaw;
    if (isCtrl) {
      hitsRaw = undefined;
    } else if (
      ctx.peaceful && !f.hitsDirty && roadHitsStride > 1 && (((now + w2) >>> 0) % roadHitsStride) !== 0 &&
      (f.noDecay && f.hitsMax > 0 && f.hitsCached === f.hitsMax ||
        stId === ST_RAMPART && f.hitsCached >= 0 && now < f.decayAt)
    ) {
      hitsRaw = f.hitsCached;
    } else {
      hitsRaw = s.hits;
      const h = hitsRaw | 0;
      // A rampart's decay timer moves only when it decays, which its hits show.
      if (stId === ST_RAMPART && roadHitsStride > 1 && (h !== f.hitsCached || now >= f.decayAt)) f.decayAt = now + (s.ticksToDecay | 0);
      f.hitsCached = h;
      f.hitsDirty = false;
    }
    const hits = hitsRaw | 0;
    let hMax = f.hitsMax;
    if (stId === ST_RAMPART) {
      if (f.capLevel !== ctx.level || hMax < 0) {
        hMax = s.hitsMax | 0;
        f.hitsMax = hMax;
        f.capLevel = ctx.level;
      }
    } else if (hMax < 0) {
      hMax = s.hitsMax | 0;
    }
    b[a] = hits & 0xff; b[a + 1] = (hits >>> 8) & 0xff; b[a + 2] = (hits >>> 16) & 0xff; b[a + 3] = (hits >>> 24) & 0xff;
    b[a + 4] = hMax & 0xff; b[a + 5] = (hMax >>> 8) & 0xff; b[a + 6] = (hMax >>> 16) & 0xff; b[a + 7] = (hMax >>> 24) & 0xff;
    a += 8;
    b[a++] = isOff ? 1 : 0;
    f.lastOff = isOff;
    if (!f.hasStore && stId !== ST_POWER_BANK) {
      b[a] = 0; b[a + 1] = 0; b[a + 2] = 0; b[a + 3] = 0;
      b[a + 4] = 0;
      b[a + 5] = 0; b[a + 6] = 0; b[a + 7] = 0; b[a + 8] = 0;
      b[a + 9] = stId;
      w.at = a + 10;
    } else {
      w.at = a;
      if (stId === ST_POWER_BANK) {
        const pwr = s.power | 0;
        if (pwr > 0) {
          w.u32(1);
          w.u8(1); // ResourceType::Power
          w.u32(pwr);
        } else w.u32(0);
        w.u8(0);
        w.u32(pwr);
      } else if (f.energyFast) {
        const capOv = stId === ST_EXTENSION ? extensionCap(f, s, ctx) : -1;
        const eOv =
          !isOff && oid === 1 && ctx.energyState >= 0 && (stId === ST_SPAWN || stId === ST_EXTENSION)
            ? (ctx.energyState === 1 ? (capOv >= 0 ? capOv : f.fixedEnergyCap) : 0)
            : -1;
        writeStore(w, undefined, s, stId, f, false, eOv, capOv);
      } else {
        let canCache = false;
        if (roadHitsStride > 1 && f.storeBytes !== null && f.storeTick === now - 1) {
          if (stId === ST_CONTAINER) {
            if (ctx.uncrewed) {
              canCache = (((now + f.w2) >>> 0) % roadHitsStride) !== 0;
            } else if (ctx.peaceful && ctx.pcsEmpty && !f.storeDirty && (((now + f.w2) >>> 0) % 5) !== 0) {
              const oxy = ctx.ownXy;
              let adj = false;
              if (oxy !== null) {
                const fx = f.x, fy = f.y;
                for (let j = 0; j < oxy.length; j += 2) {
                  const dx = oxy[j] - fx, dy = oxy[j + 1] - fy;
                  if (dx >= -1 && dx <= 1 && dy >= -1 && dy <= 1) {
                    adj = true;
                    break;
                  }
                }
              }
              canCache = !adj;
            }
          } else if (
            (stId === ST_LAB || stId === ST_STORAGE || stId === ST_FACTORY || stId === ST_POWER_SPAWN || stId === ST_NUKER) &&
            oid === 1 && ctx.peaceful && ctx.pcsEmpty && !f.storeDirty && (((now + f.w2) >>> 0) % roadHitsStride) !== 0
          ) {
            canCache = true;
          }
        }
        if (canCache) {
          w.raw(f.storeBytes);
          f.storeTick = now;
        } else {
          const stStart = w.at;
          if (
            stId === ST_LAB && typeof s.mineralAmount === "number" &&
            globalThis.LAB_ENERGY_CAPACITY > 0 && globalThis.LAB_MINERAL_CAPACITY > 0
          ) {
            const e = s.energy | 0;
            const ma = s.mineralAmount | 0;
            const mt = ma > 0 ? s.mineralType : null;
            const hasM = ma > 0 && Boolean(mt);
            w.u32((e > 0 ? 1 : 0) + (hasM ? 1 : 0));
            if (e > 0) { w.u8(0); w.u32(e); }
            if (hasM) { w.resource(mt); w.u32(ma); }
            if (hasM) {
              w.u8(1); // PerResource
              w.u32(2);
              w.u8(0); w.u32(globalThis.LAB_ENERGY_CAPACITY);
              w.resource(mt); w.u32(globalThis.LAB_MINERAL_CAPACITY);
            } else {
              w.u8(2); // Hybrid (empty lab)
              w.u32(globalThis.LAB_ENERGY_CAPACITY + globalThis.LAB_MINERAL_CAPACITY);
              w.u32(1);
              w.u8(0); w.u32(globalThis.LAB_ENERGY_CAPACITY);
            }
          } else if (stId === ST_POWER_SPAWN && f.fixedEnergyCap > 0 && f.fixedExtraCap > 0 && typeof s.power === "number") {
            const e = s.energy | 0, p = s.power | 0;
            w.u32((e > 0 ? 1 : 0) + (p > 0 ? 1 : 0));
            if (e > 0) { w.u8(0); w.u32(e); }
            if (p > 0) { w.u8(1); w.u32(p); }
            w.u8(1); w.u32(2);
            w.u8(0); w.u32(f.fixedEnergyCap);
            w.u8(1); w.u32(f.fixedExtraCap);
          } else if (stId === ST_NUKER && f.fixedEnergyCap > 0 && f.fixedExtraCap > 0 && typeof s.ghodium === "number") {
            const e = s.energy | 0, g = s.ghodium | 0;
            w.u32((e > 0 ? 1 : 0) + (g > 0 ? 1 : 0));
            if (e > 0) { w.u8(0); w.u32(e); }
            if (g > 0) { w.resource("G"); w.u32(g); }
            w.u8(1); w.u32(2);
            w.u8(0); w.u32(f.fixedEnergyCap);
            w.resource("G"); w.u32(f.fixedExtraCap);
          } else {
            writeStore(w, s.store, undefined, stId, f);
          }
          if (stId !== ST_TERMINAL) {
            f.storeBytes = w.buf.slice(stStart, w.at);
            f.storeDirty = false;
            f.storeTick = now;
          }
        }
      }
      w.u8(stId);
    }
    packStructureData(w, stId, s, now, f, hitsRaw, ctx);
  }

  function packSpawning(w, sp, now) {
    w.str(sp.name);
    w.u32(sp.needTime | 0);
    w.u32(now + (sp.remainingTime | 0));
    const dirs = Array.isArray(sp.directions) ? sp.directions : [];
    w.u8(dirs.length);
    for (let i = 0; i < dirs.length; i++) w.u8(dirs[i]);
  }

  function packStructureData(w, stId, s, now, f, hitsRaw, ctx) {
    switch (stId) {
      case ST_SPAWN: {
        w.strBytes(f.nameBytes);
        const sp = s.spawning;
        if (sp) {
          w.u8(1);
          packSpawning(w, sp, now);
        } else w.u8(0);
        break;
      }
      case ST_CONTAINER:
        w.u32(skipDecayTimers ? 0 : now + (s.ticksToDecay | 0));
        break;
      case ST_WALL: {
        const ttd = skipDecayTimers ? null : s.ticksToDecay;
        w.optU32(ttd != null ? now + ttd : undefined);
        w.bool(hitsRaw == null);
        break;
      }
      case ST_RAMPART: {
        let pub;
        if (f.isPublic >= 0 && ctx.peaceful && roadHitsStride > 1 && (((now + f.w2) >>> 0) % roadHitsStride) !== 0) {
          pub = f.isPublic === 1;
        } else {
          pub = s.isPublic === true;
          f.isPublic = pub ? 1 : 0;
        }
        w.bool(pub);
        w.u32(skipDecayTimers ? 0 : now + (s.ticksToDecay | 0));
        break;
      }
      case ST_KEEPER_LAIR: {
        const tts = s.ticksToSpawn;
        f.cooldownEnd = tts != null ? now + (tts | 0) : 0;
        w.optU32(tts != null ? f.cooldownEnd : undefined);
        break;
      }
      case ST_PORTAL: {
        const dest = s.destination;
        if (dest && dest.roomName) {
          const [wx, wy] = parseRoomName(dest.roomName);
          w.roomCoords(wx, wy);
          w.pos(dest.x | 0, dest.y | 0);
        } else {
          w.roomCoords(0, 0);
          w.pos(25, 25);
        }
        const ttd = s.ticksToDecay;
        w.optU32(ttd != null ? now + ttd : undefined);
        w.u8(0);
        break;
      }
      case ST_CONTROLLER: {
        const lvl = ctx.level;
        w.u8(lvl);
        if (lvl > 0) {
          w.u32(s.progress | 0);
          const ttd = s.ticksToDowngrade;
          w.optU32(ttd != null ? now + ttd : undefined);
          const sm = s.safeMode;
          w.optU32(sm ? now + sm : undefined);
          w.u16(s.safeModeAvailable | 0);
          const smc = s.safeModeCooldown;
          w.optU32(smc ? now + smc : undefined);
          const ub = s.upgradeBlocked;
          w.optU32(ub ? now + ub : undefined);
          w.u8(0); // reservation (none when owned)
        } else {
          w.u32(0); // progress
          w.u8(0); // downgrade
          w.u8(0); // safeMode
          w.u16(0); // safeModeAvailable
          w.u8(0); // safeModeCooldown
          w.u8(0); // upgradeBlocked
          if (ctx.peaceful && !ctx.hasCore && f.resUser !== 2 && !f.storeDirty && roadHitsStride > 1 && f.resTick === now - 1 && (((now + f.w2) >>> 0) % roadHitsStride) !== 0) {
            f.resTick = now;
            if (f.resUser > 0 && f.resEnd > now) {
              w.u8(1);
              w.u64(f.resUser);
              w.u32(f.resEnd);
              ctx.resOid = f.resUser;
            } else {
              w.u8(0);
              ctx.resOid = 0;
            }
          } else {
            const res = s.reservation;
            f.resTick = now;
            f.storeDirty = false;
            if (res) {
              const ru = internUser(res.username);
              const re = now + (res.ticksToEnd | 0);
              f.resUser = ru;
              f.resEnd = re;
              ctx.resOid = ru;
              w.u8(1);
              w.u64(ru);
              w.u32(re);
            } else {
              f.resUser = 0;
              f.resEnd = 0;
              ctx.resOid = 0;
              w.u8(0);
            }
          }
        }
        const sign = !signOnlyNearOwnCreep || ctx.nearCtrl ? s.sign : undefined;
        if (sign) {
          w.u8(1);
          w.u64(internUser(sign.username));
          w.str(sign.text || "");
          w.u32(sign.time | 0);
          w.u64(sign.datetime ? +sign.datetime : 0);
        } else w.u8(0);
        break;
      }
      case ST_LINK:
      case ST_EXTRACTOR: {
        const cd = s.cooldown | 0;
        f.cooldownEnd = cd > 0 ? now + cd : 0;
        w.u16(cd);
        break;
      }
      case ST_LAB:
      case ST_TERMINAL:
      case ST_NUKER: {
        const cd = s.cooldown | 0;
        f.cooldownEnd = cd > 0 ? now + cd : 0;
        w.u32(f.cooldownEnd);
        break;
      }
      case ST_FACTORY: {
        w.u8(s.level | 0);
        const cd = s.cooldown | 0;
        f.cooldownEnd = cd > 0 ? now + cd : 0;
        w.u32(f.cooldownEnd);
        break;
      }
      case ST_INVADER_CORE: {
        w.u8(s.level | 0);
        const ttd = s.ticksToDeploy;
        w.optU32(ttd != null ? now + ttd : undefined);
        w.optStr(s.templateName);
        const dep = s.depositType;
        if (dep) {
          w.u8(1);
          w.resource(dep);
        } else w.u8(0);
        const sp = s.spawning;
        if (sp) {
          w.u8(1);
          packSpawning(w, sp, now);
        } else w.u8(0);
        const sh = s.strongholdId;
        if (sh) {
          w.u8(1);
          const [sw0, sw1, sw2] = parseHexId(sh);
          w.objIdWords(sw0, sw1, sw2);
        } else w.u8(0);
        const net = s.nextExpandTime;
        w.optU32(net != null ? net : undefined);
        break;
      }
      case ST_POWER_BANK:
        w.u32(now + (s.ticksToDecay | 0));
        break;
      case ST_TERMINAL_NODE:
        w.bool(skipTerminalNodeActive ? true : (typeof s.isActive === "function" ? s.isActive() : true));
        break;
      default:
        break;
    }
  }

  function packRoomTerrainBytes(roomName) {
    const raw = Game.map.getRoomTerrain(roomName).getRawBuffer(terrainRawBuf);
    const out = terrainPackBuf;
    for (let i = 0, o = 0; o < 625; i += 4, o++) {
      out[o] = (raw[i] & 3) | ((raw[i + 1] & 3) << 2) | ((raw[i + 2] & 3) << 4) | ((raw[i + 3] & 3) << 6);
    }
    return out;
  }

  function packRoom(w, r, now, myCreepsByRoom, myPcsByRoom) {
    const rname = r.name;
    const [wx, wy] = parseRoomName(rname);
    const roomKey = ((wx & 0xffff) << 16) | (wy & 0xffff);
    const roomHash = (((wx & 0xffff) * 31) + (wy & 0xffff)) >>> 0;
    w.roomCoords(wx, wy);
    const embedTerrain = !seenRoomTerrains.has(rname);
    w.bool(embedTerrain);
    if (embedTerrain) {
      w.raw(packRoomTerrainBytes(rname));
      seenRoomTerrains.add(rname);
    }
    const ctrl = r.controller;
    const ctrlLevel = ctrl ? (ctrl.level | 0) : 0;
    const ctrlOid = ctrlLevel > 0 ? ownerId(ctrl) : 0;
    const isPowerEnabled = ctrlLevel > 0 && Boolean(ctrl.isPowerEnabled);
    w.bool(isPowerEnabled);

    const effects = [];
    const pushEffects = (w0, w1, w2, obj, fix) => {
      const effs = obj.effects;
      const has = Array.isArray(effs) && effs.length > 0;
      if (fix !== undefined) fix.hasEffects = has;
      if (has) effects.push(w0, w1, w2, effs);
    };

    // Creeps: group Game.creeps by room + FIND_HOSTILE_CREEPS (avoids scanning own creeps twice).
    const ownEntry = myCreepsByRoom.get(rname);
    const own = ownEntry ? ownEntry.creeps : [];
    const ownXy = ownEntry ? ownEntry.xy : null;
    const labXy = roomLabCache.get(rname);
    const spawnXy = roomSpawnCache.get(rname);
    const hostile = r.find(FIND_HOSTILE_CREEPS) || [];
    const noHostiles = hostile.length === 0;
    const remainsStrideOff = emptyRemainsStride > 1 && (((now + roomHash) >>> 0) % emptyRemainsStride) !== 0;
    let rem = emptyRemainsStride > 1 ? roomRemainsCache.get(roomKey) : undefined;
    if (emptyRemainsStride > 1 && rem === undefined) {
      rem = { pilesEmpty: false, pileDirty: true, tombsEmpty: false, ruinsEmpty: false, nukesEmpty: false, pcsEmpty: false, prevPeaceful: false, tombBytes: null, ruinBytes: null, siteBytes: null, ownCount: 0, ownHash: 0, tombDirty: true, ruinDirty: true, siteDirty: true, seenTick: -2 };
      roomRemainsCache.set(roomKey, rem);
    }
    const remConsec = rem !== undefined && rem.seenTick === now - 1 && rem.prevPeaceful;
    let pcs;
    if (skipPowerCreeps) {
      pcs = [];
    } else if (ctrlOid !== 1 && noHostiles && !myPcsByRoom.has(rname) && remConsec && rem.pcsEmpty && remainsStrideOff) {
      pcs = [];
    } else {
      pcs = r.find(FIND_POWER_CREEPS) || [];
      if (rem !== undefined) rem.pcsEmpty = pcs.length === 0;
    }
    const pcsEmpty = pcs.length === 0;
    // A visitor acts in the tick a frame shows it and may be gone by the next, so a cache serves only a
    // room quiet in this frame and the last. Structures others own (towers, ramparts) act unseen.
    const quiet = noHostiles && pcsEmpty;
    const peaceful = quiet && roomQuietAt.get(roomKey) === now - 1 && roomArmedAt.get(roomKey) !== now - 1;
    if (quiet) roomQuietAt.set(roomKey, now);
    const uncrewed = peaceful && own.length === 0;
    w.u32(own.length + hostile.length);
    let ownHash = 0;
    movedTiles.length = 0;
    packedOwn.length = 0;
    for (let i = 0; i < own.length; i++) ownHash = (ownHash + packCreep(w, own[i], now, rname, ownXy[i * 2], ownXy[i * 2 + 1], labXy, spawnXy, peaceful, pcsEmpty)) | 0;
    // An own creep gone since the last frame may have stepped once before it died.
    let ownPrev = roomOwn.get(roomKey);
    if (ownPrev === undefined) {
      ownPrev = { at: -2, fs: [] };
      roomOwn.set(roomKey, ownPrev);
    } else if (ownPrev.at === now - 1) {
      for (let i = 0; i < ownPrev.fs.length; i++) {
        const f = ownPrev.fs[i];
        if (f.prevTick === now) continue;
        for (let dy = -1; dy <= 1; dy++) {
          for (let dx = -1; dx <= 1; dx++) movedTiles.push((f.prevY + dy) * 50 + f.prevX + dx);
        }
      }
    }
    const lastOwn = ownPrev.fs;
    ownPrev.fs = packedOwn;
    packedOwn = lastOwn;
    ownPrev.at = now;
    for (let i = 0; i < hostile.length; i++) {
      const hc = hostile[i];
      const hp = hc.pos;
      packCreep(w, hc, now, rname, hp.x, hp.y, labXy, spawnXy, false, pcsEmpty);
    }

    // PowerCreeps
    w.u32(pcs.length);
    for (let i = 0; i < pcs.length; i++) {
      const pc = pcs[i];
      const [w0, w1, w2] = parseHexId(pc.id);
      regTickObj(w0, w1, w2, pc);
      if (!skipNonStructEffects) pushEffects(w0, w1, w2, pc);
      w.objIdWords(w0, w1, w2);
      w.str(pc.name);
      w.u64(ownerId(pc));
      w.u8(0);
      const pp = pc.pos;
      w.pos(pp.x, pp.y);
      w.u8(pc.level | 0);
      w.u32(pc.hits | 0);
      w.u32(pc.hitsMax | 0);
      w.u32(now + (pc.ticksToLive | 0));
      writeStore(w, pc.store, undefined);
      const powers = pc.powers;
      const pkeys = powers ? Object.keys(powers) : [];
      w.u32(pkeys.length);
      for (let j = 0; j < pkeys.length; j++) {
        const pid = Number(pkeys[j]), ps = powers[pid];
        w.u16(pid);
        w.u8(ps.level | 0);
        const cd = ps.cooldown;
        w.u32(cd ? now + cd : 0);
      }
      const pcSay = skipSaying ? undefined : pc.saying;
      if (pcSay !== undefined && pcSay !== null) {
        w.u8(1);
        w.str(pcSay);
        w.bool(true);
      } else w.u8(0);
    }

    // Structures (include r.controller if omitted from FIND_STRUCTURES)
    const hasGetById = typeof Game.getObjectById === "function";
    const scPrev = staticCacheOn ? roomStructsCache.get(roomKey) : undefined;
    ctrlCtx.hasCtrl = Boolean(ctrl);
    ctrlCtx.oid = ctrlOid;
    ctrlCtx.resOid = 0;
    ctrlCtx.level = ctrlLevel;
    ctrlCtx.peaceful = peaceful;
    ctrlCtx.armed = false;
    ctrlCtx.uncrewed = uncrewed;
    ctrlCtx.hasCore = Boolean(scPrev && scPrev.hasVolatile);
    ctrlCtx.pcsEmpty = pcsEmpty;
    ctrlCtx.ownXy = ownXy;
    ctrlCtx.table =
      ctrlCtx.hasCtrl && ctrlCtx.oid > 0 && ctrlLevel > 0 && globalThis.CONTROLLER_STRUCTURES
        ? globalThis.CONTROLLER_STRUCTURES
        : null;
    ctrlCtx.extCap =
      ctrlLevel > 0 && globalThis.EXTENSION_ENERGY_CAPACITY
        ? (globalThis.EXTENSION_ENERGY_CAPACITY[ctrlLevel] | 0)
        : -1;
    ctrlCtx.energyState = -1;
    if (ctrlCtx.oid === 1 && ctrlLevel > 0) {
      const eAvail = r.energyAvailable;
      const eCap = r.energyCapacityAvailable;
      if (typeof eAvail === "number" && typeof eCap === "number" && eCap > 0) {
        if (eAvail === eCap) ctrlCtx.energyState = 1;
        else if (eAvail === 0) ctrlCtx.energyState = 0;
      }
    }
    if (ctrl && signOnlyNearOwnCreep) {
      let near = false;
      if (own.length > 0) {
        if (!ctrl.structureType) ctrl.structureType = "controller";
        const cf0 = resolveFixedStruct(ctrl);
        if (cf0 !== null) {
          const cx = cf0.x, cy = cf0.y;
          for (let i = 0; i < ownXy.length; i += 2) {
            const dx = ownXy[i] - cx, dy = ownXy[i + 1] - cy;
            if (dx >= -1 && dx <= 1 && dy >= -1 && dy <= 1) {
              near = true;
              break;
            }
          }
        }
      }
      ctrlCtx.nearCtrl = near;
    } else {
      ctrlCtx.nearCtrl = true;
    }
    const needCounts = ctrlCtx.table !== null && ctrlLevel < 8;
    let unknownObstacles = [];
    let scDone = false;
    if (
      scPrev !== undefined &&
      hasGetById &&
      peaceful &&
      pcsEmpty &&
      !scPrev.dirty &&
      !scPrev.hasVolatile &&
      scPrev.seenTick === now - 1 &&
      scPrev.ctrlLevel === ctrlLevel &&
      scPrev.ctrlOid === ctrlOid &&
      (((now + roomHash) >>> 0) % structureScanStride) !== 0
    ) {
      const dIds = scPrev.dIds, dFix = scPrev.dFix, dLen = dIds.length;
      const dObjs = new Array(dLen);
      let ok = true;
      let spawnEnergySum = 0;
      for (let i = 0; i < dLen; i++) {
        const df = dFix[i];
        df.pass = pass;
        if (df.stId === ST_CONTROLLER) {
          if (!ctrl) { ok = false; break; }
          dObjs[i] = ctrl;
        } else if (roadHitsStride > 1 && canReuseDynamic(df, now, uncrewed, ownXy)) {
          dObjs[i] = null;
        } else {
          const o = Game.getObjectById(dIds[i]);
          if (!o) { ok = false; break; }
          dObjs[i] = o;
          if (df.stId === ST_SPAWN && df.owner === 1 && !df.lastOff) spawnEnergySum += o.energy | 0;
        }
      }
      let extBulk = 0;
      let patchCount = 0;
      if (ok) {
        const sIds = scPrev.sIds, sTypes = scPrev.sTypes, sW2 = scPrev.sW2;
        const sHits = scPrev.sHits, sPub = scPrev.sPub, sEnergy = scPrev.sEnergy, sCap = scPrev.sCap;
        const sFix = scPrev.sFix, sLen = sIds.length;
        ensureStPatchCap(sLen);
        const eState = ctrlCtx.energyState;
        extBulk = applyExtBulk(scPrev, eState, sEnergy, sCap);
        const pollStatic = (j, needHits, needPub, needExtE) => {
          const pf = sFix[j];
          pf.pass = pass;
          const o = Game.getObjectById(sIds[j]);
          if (!o) { ok = false; return false; }
          if (!pf.skipReg) regTickObj(pf.w0, pf.w1, pf.w2, o);
          let flags = 0;
          if (needHits) {
            pf.hitsDirty = false;
            const h = o.hits | 0;
            pf.hitsCached = h;
            if (h !== sHits[j]) {
              sHits[j] = h;
              stPatchHits[patchCount] = h;
              flags |= 1;
            }
          }
          if (needPub) {
            const pub = o.isPublic === true ? 1 : 0;
            pf.isPublic = pub;
            if (pub !== sPub[j]) {
              sPub[j] = pub;
              stPatchPub[patchCount] = pub;
              flags |= 2;
            }
          }
          if (needExtE) {
            const e = o.energy | 0;
            pf.energyCached = e;
            if (e !== sEnergy[j]) {
              scPrev.extEnergySum += e - sEnergy[j];
              sEnergy[j] = e;
              stPatchEnergy[patchCount] = e;
              flags |= 4;
            }
          }
          if (flags !== 0) {
            stPatchIdx[patchCount] = j;
            stPatchFlags[patchCount] = flags;
            patchCount++;
          }
          return true;
        };
        const lowIdx = scPrev.lowIdx;
        if (roadHitsStride <= 1) {
          scPrev.dirtyIdx.length = 0;
          for (let j = 0; j < sLen; j++) {
            const pf = sFix[j];
            const sid = sTypes[j];
            const decays = sid === ST_ROAD || sid === ST_RAMPART;
            const needHits = pf.hitsDirty || decays;
            const needPub = sid === ST_RAMPART && (pf.isPublic < 0 || needHits);
            const needExtE = sid === ST_EXTENSION && eState < 0;
            if (!(needHits || needPub || needExtE)) continue;
            if (!pollStatic(j, needHits, needPub, needExtE)) break;
          }
        } else {
          const dirtyIdx = scPrev.dirtyIdx;
          if (dirtyIdx.length > 0) {
            for (let k = 0; k < dirtyIdx.length; k++) {
              const j = dirtyIdx[k];
              const pf = sFix[j];
              if (pf.pass === pass) continue;
              const sid = sTypes[j];
              const decays = sid === ST_ROAD || sid === ST_RAMPART;
              const wasLow = decays && sHits[j] <= 500;
              if (!pollStatic(j, true, sid === ST_RAMPART, sid === ST_EXTENSION && eState < 0)) break;
              if (decays && !wasLow && sHits[j] <= 500) lowIdx.push(j);
            }
            dirtyIdx.length = 0;
          }
          if (ok) {
            for (let k = lowIdx.length - 1; k >= 0; k--) {
              const j = lowIdx[k];
              if (sFix[j].pass === pass) {
                if (sHits[j] > 500) { lowIdx[k] = lowIdx[lowIdx.length - 1]; lowIdx.pop(); }
                continue;
              }
              if (sHits[j] > 500) {
                lowIdx[k] = lowIdx[lowIdx.length - 1];
                lowIdx.pop();
                continue;
              }
              if (!pollStatic(j, true, sTypes[j] === ST_RAMPART, false)) break;
              if (sHits[j] > 500) {
                lowIdx[k] = lowIdx[lowIdx.length - 1];
                lowIdx.pop();
              }
            }
          }
          if (ok) {
            const bucket = scPrev.buckets[now % roadHitsStride];
            for (let k = 0; k < bucket.length; k++) {
              const j = bucket[k];
              if (sFix[j].pass === pass || sHits[j] <= 500) continue;
              if (!pollStatic(j, true, sTypes[j] === ST_RAMPART, false)) break;
              if (sHits[j] <= 500) lowIdx.push(j);
            }
          }
          if (ok && eState < 0 && scPrev.extIdx.length > 0) {
            const extSumOk = !scPrev.extDirtyAll && scPrev.extEnergySum + spawnEnergySum === (r.energyAvailable | 0);
            if (!extSumOk) {
              const eIdx = scPrev.extIdx;
              for (let k = 0; k < eIdx.length; k++) {
                const j = eIdx[k];
                if (sFix[j].pass === pass) continue;
                if (!pollStatic(j, false, false, true)) break;
              }
              if (ok) scPrev.extDirtyAll = false;
            }
          }
        }
      }
      if (ok) {
        if (needCounts) stCounts.set(scPrev.stCounts);
        w.u32(dLen);
        for (let i = 0; i < dLen; i++) {
          const df = dFix[i];
          const dobj = dObjs[i];
          if (dobj === null) {
            w.raw(df.structBytes);
            df.structTick = now;
          } else {
            const stStart = w.at;
            packStructure(w, dobj, df, now, ctrlCtx);
            if (!EFFECTLESS_ST[df.stId] && (effectStructureMask & (1 << df.stId)) !== 0) {
              pushEffects(df.w0, df.w1, df.w2, dobj, df);
            } else {
              df.hasEffects = false;
            }
            cacheDynamicBytes(w, df, stStart, now, true);
          }
        }
        if (scPrev.sIds.length === 0) {
          w.u8(0);
        } else {
          writeMode4(w, extBulk, patchCount);
        }
        scPrev.seenTick = now;
        unknownObstacles = scPrev.unknownObstacles;
        scDone = true;
      } else if (rem !== undefined) {
        rem.pileDirty = true;
        rem.ruinDirty = true;
      }
    }
    if (!scDone) {
      const structs = r.find(FIND_STRUCTURES) || [];
      const needPrepass = needCounts || (Boolean(ctrl) && (effectStructureMask & (1 << ST_ROAD)) !== 0);
      let roomHasCore = false;
      const nStructs = structs.length;
      if (needPrepass) {
        if (needCounts) stCounts.fill(0);
        if (roomFixed.length < nStructs) roomFixed.length = nStructs;
        for (let i = 0; i < nStructs; i++) {
          const f = resolveFixedStruct(structs[i]);
          roomFixed[i] = f;
          if (f !== null) {
            const sid = f.stId;
            if (needCounts) stCounts[sid]++;
            if (sid === ST_INVADER_CORE) { roomHasCore = true; ctrlCtx.hasCore = true; }
          }
        }
      }
      const stCountPos = w.at;
      w.u32(0);
      let stWritten = 0;
      let sawController = false;
      let nextLabs = null;
      let nextSpawns = null;
      if (staticCacheOn) {
        const extTable = ctrlCtx.table && ctrlCtx.table.extension;
        const extAllActive =
          Boolean(extTable) &&
          ctrlCtx.oid === 1 &&
          ctrlLevel > 0 &&
          (!needCounts || stCounts[ST_EXTENSION] <= (extTable[ctrlLevel] | 0));
        const dIds = [], dFix = [];
        let hasVolatile = false;
        let reuse =
          scPrev !== undefined &&
          scPrev.seenTick === now - 1 &&
          scPrev.ctrlLevel === ctrlLevel &&
          scPrev.ctrlOid === ctrlOid &&
          scPrev.extAllActive === extAllActive &&
          scPrev.sIds.length > 0;
        const scanDirty = reuse && scPrev.dirty;
        const prevSIds = reuse ? scPrev.sIds : null;
        const prevSTypes = reuse ? scPrev.sTypes : null;
        const prevSW2 = reuse ? scPrev.sW2 : null;
        const prevSHits = reuse ? scPrev.sHits : null;
        const prevSPub = reuse ? scPrev.sPub : null;
        const prevSEnergy = reuse ? scPrev.sEnergy : null;
        const prevSCap = reuse ? scPrev.sCap : null;
        const prevSFix = reuse ? scPrev.sFix : null;
        const prevSLen = reuse ? prevSIds.length : 0;
        const eState = ctrlCtx.energyState;
        let extBulk = 0;
        if (reuse) {
          ensureStPatchCap(prevSLen);
          scPrev.lowIdx.length = 0;
          extBulk = applyExtBulk(scPrev, eState, prevSEnergy, prevSCap);
        }
        let sIdx = 0;
        let patchCount = 0;
        for (let i = 0; i < nStructs; i++) {
          const st = structs[i];
          if (reuse && sIdx < prevSLen && st.id === prevSIds[sIdx]) {
            const pf = prevSFix[sIdx];
            pf.pass = pass;
            if (!pf.skipReg) regTickObj(pf.w0, pf.w1, pf.w2, st);
            const sid = prevSTypes[sIdx];
            const decays = sid === ST_ROAD || sid === ST_RAMPART;
            const lowDecay = decays && prevSHits[sIdx] <= 500;
            const needHits = !peaceful || scanDirty || pf.hitsDirty || (decays && (lowDecay || roadHitsStride <= 1 || ((now + prevSW2[sIdx]) % roadHitsStride) === 0));
            const needPub = sid === ST_RAMPART && (pf.isPublic < 0 || needHits);
            const needExtE = sid === ST_EXTENSION && eState < 0;
            let flags = 0;
            if (needHits) {
              pf.hitsDirty = false;
              const h = st.hits | 0;
              pf.hitsCached = h;
              if (h !== prevSHits[sIdx]) {
                prevSHits[sIdx] = h;
                stPatchHits[patchCount] = h;
                flags |= 1;
              }
            }
            if (decays && prevSHits[sIdx] <= 500) scPrev.lowIdx.push(sIdx);
            if (needPub) {
              const pub = st.isPublic === true ? 1 : 0;
              pf.isPublic = pub;
              if (pub !== prevSPub[sIdx]) {
                prevSPub[sIdx] = pub;
                stPatchPub[patchCount] = pub;
                flags |= 2;
              }
            }
            if (needExtE) {
              const e = st.energy | 0;
              pf.energyCached = e;
              if (e !== prevSEnergy[sIdx]) {
                scPrev.extEnergySum += e - prevSEnergy[sIdx];
                prevSEnergy[sIdx] = e;
                stPatchEnergy[patchCount] = e;
                flags |= 4;
              }
            }
            if (flags !== 0) {
              stPatchIdx[patchCount] = sIdx;
              stPatchFlags[patchCount] = flags;
              patchCount++;
            }
            sIdx++;
            continue;
          }
          const f = needPrepass ? roomFixed[i] : resolveFixedStruct(st);
          if (f !== null) {
            const sid = f.stId;
            if (isCacheableStatic(st, f, ctrlLevel, extAllActive)) {
              reuse = false;
              continue;
            }
            const stStart = w.at;
            packStructure(w, st, f, now, ctrlCtx);
            if (sid === ST_CONTROLLER) sawController = true;
            else if (sid === ST_LAB) {
              if (nextLabs === null) nextLabs = [];
              nextLabs.push(f.x, f.y);
            } else if (sid === ST_SPAWN) {
              if (nextSpawns === null) nextSpawns = [];
              nextSpawns.push(f.x, f.y);
            } else if (sid === ST_INVADER_CORE) {
              hasVolatile = true;
              ctrlCtx.hasCore = true;
            }
            dIds.push(st.id);
            dFix.push(f);
            stWritten++;
            if (
              !EFFECTLESS_ST[sid] &&
              (effectStructureMask & (1 << sid)) !== 0 &&
              (sid !== ST_ROAD || !ctrl || roomHasCore)
            ) {
              pushEffects(f.w0, f.w1, f.w2, st, f);
            } else {
              f.hasEffects = false;
            }
            cacheDynamicBytes(w, f, stStart, now, peaceful);
          } else {
            const p = st.pos;
            if (p) unknownObstacles.push(p);
          }
        }
        if (nextLabs !== null) roomLabCache.set(rname, nextLabs);
        else if (labXy === undefined || labXy.length > 0) roomLabCache.set(rname, []);
        if (nextSpawns !== null) roomSpawnCache.set(rname, nextSpawns);
        else if (spawnXy === undefined || spawnXy.length > 0) roomSpawnCache.set(rname, []);
        if (needPrepass) roomFixed.length = 0;
        if (ctrl && !sawController) {
          if (!ctrl.structureType) ctrl.structureType = "controller";
          const cf = resolveFixedStruct(ctrl);
          if (cf !== null) {
            packStructure(w, ctrl, cf, now, ctrlCtx);
            dIds.push(ctrl.id);
            dFix.push(cf);
            stWritten++;
            if ((effectStructureMask & (1 << ST_CONTROLLER)) !== 0) {
              pushEffects(cf.w0, cf.w1, cf.w2, ctrl);
            }
          }
        }
        w.dv.setUint32(stCountPos, stWritten, true);
        if (reuse && sIdx === prevSLen) {
          writeMode4(w, extBulk, patchCount);
          scPrev.seenTick = now;
          scPrev.dirty = !peaceful;
          scPrev.extDirtyAll = false;
          scPrev.dirtyIdx.length = 0;
          scPrev.hasVolatile = hasVolatile;
          scPrev.dIds = dIds;
          scPrev.dFix = dFix;
          scPrev.unknownObstacles = unknownObstacles;
          if (needCounts) {
            if (scPrev.stCounts) scPrev.stCounts.set(stCounts);
            else scPrev.stCounts = new Int32Array(stCounts);
          }
        } else {
          const sObjs = [], sFix = [];
          for (let i = 0; i < nStructs; i++) {
            const st = structs[i];
            const f = resolveFixedStruct(st);
            if (f !== null && isCacheableStatic(st, f, ctrlLevel, extAllActive)) {
              sObjs.push(st);
              sFix.push(f);
            }
          }
          const sLen = sObjs.length;
          const sIds = new Array(sLen);
          const sTypes = new Uint8Array(sLen);
          const sW2 = new Uint32Array(sLen);
          const sHits = new Uint32Array(sLen);
          const sPub = new Uint8Array(sLen);
          const sEnergy = new Int32Array(sLen);
          const sCap = new Int32Array(sLen);
          const extIdxArr = [];
          let extEnergySum = 0;
          const idToIdx = new Map();
          const buckets = roadHitsStride > 1 ? Array.from({ length: roadHitsStride }, () => []) : null;
          const lowIdx = [];
          if (sLen === 0) {
            w.u8(0);
          } else {
            w.u8(3);
            w.u32(sLen);
            for (let j = 0; j < sLen; j++) {
              const st = sObjs[j], f = sFix[j];
              packStructure(w, st, f, now, ctrlCtx);
              sIds[j] = st.id;
              idToIdx.set(st.id, j);
              sTypes[j] = f.stId;
              sW2[j] = f.w2;
              sHits[j] = f.hitsCached >= 0 ? f.hitsCached : (st.hits | 0);
              if (f.stId === ST_ROAD || f.stId === ST_RAMPART) {
                if (buckets !== null) buckets[(roadHitsStride - (f.w2 % roadHitsStride)) % roadHitsStride].push(j);
                if (sHits[j] <= 500) lowIdx.push(j);
              }
              if (f.stId === ST_RAMPART) sPub[j] = f.isPublic === 1 ? 1 : 0;
              else if (f.stId === ST_EXTENSION) {
                sEnergy[j] = f.energyCached;
                sCap[j] = f.capCached;
                extEnergySum += f.energyCached;
                extIdxArr.push(j);
              }
            }
          }
          roomStructsCache.set(roomKey, {
            seenTick: now,
            dirty: !peaceful,
            dirtyIdx: [],
            idToIdx,
            hasVolatile,
            ctrlLevel,
            ctrlOid,
            extAllActive,
            stCounts: needCounts ? new Int32Array(stCounts) : null,
            dIds,
            dFix,
            sIds,
            sTypes,
            sW2,
            sHits,
            sPub,
            sEnergy,
            sCap,
            sFix,
            buckets,
            lowIdx,
            extIdx: Uint16Array.from(extIdxArr),
            extEnergySum,
            extDirtyAll: false,
            extState: extIdxArr.length > 0 ? ctrlCtx.energyState : -1,
            unknownObstacles,
          });
        }
      } else {
        const prevRoads = roadCacheOn ? roomRoadsCache.get(rname) : undefined;
        let useDelta = prevRoads !== undefined && prevRoads.seenTick === now - 1;
        // A step onto a road brings its decay forward (ROAD_WEAROUT), so a road a creep may have
        // stepped onto is read afresh, decay timer included.
        if (useDelta && roadHitsStride > 1) {
          for (let i = 0; i < movedTiles.length; i++) {
            const pf = prevRoads.byTile.get(movedTiles[i]);
            if (pf !== undefined) pf.hitsDirty = true;
          }
        }
        const prevIds = useDelta ? prevRoads.ids : null;
        const prevW2 = useDelta ? prevRoads.w2 : null;
        const prevHits = useDelta ? prevRoads.hits : null;
        const prevFix = useDelta ? prevRoads.fixed : null;
        const prevLen = useDelta ? prevIds.length : 0;
        let roadIdx = 0;
        let patchCount = 0;
        for (let i = 0; i < nStructs; i++) {
          const st = structs[i];
          if (useDelta && roadIdx < prevLen && st.id === prevIds[roadIdx]) {
            const pf = prevFix[roadIdx];
            if (
              roadHitsStride === 1 || !peaceful || pf.hitsDirty || now >= pf.decayAt ||
              (((now + prevW2[roadIdx]) >>> 0) % roadHitsStride) === 0
            ) {
              const h = st.hits | 0;
              if (roadHitsStride > 1) {
                // Steps a visitor took are unseen: learn the timer again once the room is calm.
                if (!peaceful) pf.decayAt = 0;
                else if (pf.hitsDirty || h !== prevHits[roadIdx] || now >= pf.decayAt) pf.decayAt = now + (st.ticksToDecay | 0);
              }
              pf.hitsDirty = false;
              if (h !== prevHits[roadIdx]) {
                prevHits[roadIdx] = h;
                roadPatchIdx[patchCount] = roadIdx;
                roadPatchHits[patchCount] = h;
                patchCount++;
              }
            }
            roadIdx++;
            continue;
          }
          const f = needPrepass ? roomFixed[i] : resolveFixedStruct(st);
          if (f !== null) {
            const sid = f.stId;
            if (roadCacheOn && sid === ST_ROAD) {
              useDelta = false;
              continue;
            }
            packStructure(w, st, f, now, ctrlCtx);
            if (sid === ST_CONTROLLER) sawController = true;
            else if (sid === ST_LAB) {
              if (nextLabs === null) nextLabs = [];
              nextLabs.push(f.x, f.y);
            } else if (sid === ST_SPAWN) {
              if (nextSpawns === null) nextSpawns = [];
              nextSpawns.push(f.x, f.y);
            }
            stWritten++;
            if (
              !EFFECTLESS_ST[sid] &&
              (effectStructureMask & (1 << sid)) !== 0 &&
              (sid !== ST_ROAD || !ctrl || roomHasCore)
            ) {
              pushEffects(f.w0, f.w1, f.w2, st);
            }
          } else {
            const p = st.pos;
            if (p) unknownObstacles.push(p);
          }
        }
        if (nextLabs !== null) roomLabCache.set(rname, nextLabs);
        else if (labXy === undefined || labXy.length > 0) roomLabCache.set(rname, []);
        if (nextSpawns !== null) roomSpawnCache.set(rname, nextSpawns);
        else if (spawnXy === undefined || spawnXy.length > 0) roomSpawnCache.set(rname, []);
        if (needPrepass) roomFixed.length = 0;
        if (ctrl && !sawController) {
          if (!ctrl.structureType) ctrl.structureType = "controller";
          const cf = resolveFixedStruct(ctrl);
          if (cf !== null) {
            packStructure(w, ctrl, cf, now, ctrlCtx);
            stWritten++;
            if ((effectStructureMask & (1 << ST_CONTROLLER)) !== 0) {
              pushEffects(cf.w0, cf.w1, cf.w2, ctrl);
            }
          }
        }
        w.dv.setUint32(stCountPos, stWritten, true);
        if (!roadCacheOn) {
          w.u8(0);
        } else if (useDelta && roadIdx === prevLen) {
          prevRoads.seenTick = now;
          if (prevLen === 0) {
            w.u8(0);
          } else {
            w.u8(2);
            w.u32(patchCount);
            if (patchCount > 0) {
              w.ensure(patchCount * 6);
              const b = w.buf;
              let a = w.at;
              for (let j = 0; j < patchCount; j++) {
                const idx = roadPatchIdx[j], h = roadPatchHits[j];
                b[a] = idx & 0xff; b[a + 1] = (idx >>> 8) & 0xff;
                b[a + 2] = h & 0xff; b[a + 3] = (h >>> 8) & 0xff; b[a + 4] = (h >>> 16) & 0xff; b[a + 5] = (h >>> 24) & 0xff;
                a += 6;
              }
              w.at = a;
            }
          }
        } else {
          const rIds = [], rObjs = [], rFix = [];
          for (let i = 0; i < nStructs; i++) {
            const st = structs[i];
            const f = resolveFixedStruct(st);
            if (f !== null && f.stId === ST_ROAD) {
              rIds.push(st.id);
              rObjs.push(st);
              rFix.push(f);
            }
          }
          const rc = rIds.length;
          const rW2 = new Uint32Array(rc);
          const rHits = new Uint32Array(rc);
          if (rc === 0) {
            w.u8(0);
          } else {
            w.u8(1);
            w.u32(rc);
            w.ensure(rc * 22);
            const b = w.buf;
            let a = w.at;
            for (let j = 0; j < rc; j++) {
              const f = rFix[j];
              const w0 = f.w0, w1 = f.w1, w2 = f.w2, posIdx = f.posIdx;
              const hits = rObjs[j].hits | 0;
              const hMax = f.hitsMax;
              if (roadHitsStride > 1) f.decayAt = now + (rObjs[j].ticksToDecay | 0);
              f.hitsDirty = false;
              rW2[j] = w2;
              rHits[j] = hits;
              b[a] = w0 & 0xff; b[a + 1] = (w0 >>> 8) & 0xff; b[a + 2] = (w0 >>> 16) & 0xff; b[a + 3] = (w0 >>> 24) & 0xff;
              b[a + 4] = w1 & 0xff; b[a + 5] = (w1 >>> 8) & 0xff; b[a + 6] = (w1 >>> 16) & 0xff; b[a + 7] = (w1 >>> 24) & 0xff;
              b[a + 8] = w2 & 0xff; b[a + 9] = (w2 >>> 8) & 0xff; b[a + 10] = (w2 >>> 16) & 0xff; b[a + 11] = (w2 >>> 24) & 0xff;
              b[a + 12] = posIdx & 0xff; b[a + 13] = (posIdx >>> 8) & 0xff;
              b[a + 14] = hits & 0xff; b[a + 15] = (hits >>> 8) & 0xff; b[a + 16] = (hits >>> 16) & 0xff; b[a + 17] = (hits >>> 24) & 0xff;
              b[a + 18] = hMax & 0xff; b[a + 19] = (hMax >>> 8) & 0xff; b[a + 20] = (hMax >>> 16) & 0xff; b[a + 21] = (hMax >>> 24) & 0xff;
              a += 22;
            }
            w.at = a;
          }
          const byTile = new Map();
          for (let j = 0; j < rc; j++) byTile.set(rFix[j].posIdx, rFix[j]);
          roomRoadsCache.set(rname, { ids: rIds, w2: rW2, hits: rHits, fixed: rFix, byTile, seenTick: now });
        }
      }
    }

    if (ctrlCtx.armed) roomArmedAt.set(roomKey, now);

    // Sources & Minerals (cache immutable map-geometry IDs + coords per room; self-heal on miss)
    let geom = roomGeomCache.get(rname);
    let srcObjs = null;
    let minObjs = null;
    if (geom !== undefined && hasGetById) {
      const geomConsec =
        geom.seenTick === now - 1 &&
        geom.prevPeaceful &&
        geom.ctrlOid === ctrlOid &&
        geom.resOid === ctrlCtx.resOid;
      srcObjs = new Array(geom.sources.length);
      minObjs = new Array(geom.minerals.length);
      let ok = true;
      for (let i = 0; i < geom.sources.length; i++) {
        const g = geom.sources[i];
        if (
          geomConsec && peaceful && pcsEmpty && !g.hasEffects && skipNonStructEffects && roadHitsStride > 1 &&
          (((now + g.w2) >>> 0) % roadHitsStride) !== 0 &&
          ((g.prevE === 0 && g.regenAt > now) || (!g.dirty && g.prevCap > 0 && g.prevE === g.prevCap))
        ) {
          srcObjs[i] = null;
          continue;
        }
        const o = Game.getObjectById(g.id);
        if (!o) { ok = false; break; }
        g.dirty = false;
        srcObjs[i] = o;
      }
      if (ok) {
        for (let i = 0; i < geom.minerals.length; i++) {
          const g = geom.minerals[i];
          if (
            geomConsec && peaceful && pcsEmpty && !g.hasEffects && !g.dirty && skipNonStructEffects && roadHitsStride > 1 &&
            g.density >= 0 && (g.prevAmt > 0 || g.regenAt > now) && (((now + g.w2) >>> 0) % roadHitsStride) !== 0
          ) {
            minObjs[i] = null;
            continue;
          }
          const o = Game.getObjectById(g.id);
          if (!o) { ok = false; break; }
          g.dirty = false;
          minObjs[i] = o;
        }
      }
      if (!ok) {
        for (let i = 0; i < geom.sources.length; i++) geomById.delete(geom.sources[i].id);
        for (let i = 0; i < geom.minerals.length; i++) geomById.delete(geom.minerals[i].id);
        roomGeomCache.delete(rname);
        geom = undefined;
      } else {
        geom.seenTick = now;
        geom.prevPeaceful = peaceful;
        geom.ctrlOid = ctrlOid;
        geom.resOid = ctrlCtx.resOid;
      }
    } else {
      geom = undefined;
    }
    if (geom === undefined) {
      srcObjs = r.find(FIND_SOURCES) || [];
      minObjs = r.find(FIND_MINERALS) || [];
      const gSrc = new Array(srcObjs.length);
      const gMin = new Array(minObjs.length);
      let cacheable = hasGetById;
      for (let i = 0; i < srcObjs.length; i++) {
        const s = srcObjs[i];
        const id = s.id;
        if (!id) cacheable = false;
        const [w0, w1, w2] = parseHexId(id);
        const p = s.pos;
        gSrc[i] = { id, w0, w1, w2, x: p.x, y: p.y, prevE: -1, prevCap: -1, regenAt: 0, dirty: false, hasEffects: false };
      }
      for (let i = 0; i < minObjs.length; i++) {
        const m = minObjs[i];
        const id = m.id;
        if (!id) cacheable = false;
        const [w0, w1, w2] = parseHexId(id);
        const p = m.pos;
        gMin[i] = { id, w0, w1, w2, x: p.x, y: p.y, mineralType: m.mineralType, density: -1, prevAmt: 0, regenAt: 0, dirty: false, hasEffects: false, isMineral: true };
      }
      geom = { sources: gSrc, minerals: gMin, seenTick: now, prevPeaceful: peaceful, ctrlOid, resOid: ctrlCtx.resOid };
      if (cacheable) {
        roomGeomCache.set(rname, geom);
        for (let i = 0; i < gSrc.length; i++) geomById.set(gSrc[i].id, gSrc[i]);
        for (let i = 0; i < gMin.length; i++) geomById.set(gMin[i].id, gMin[i]);
      }
    }

    // Sources
    const gSrc = geom.sources;
    w.u32(gSrc.length);
    for (let i = 0; i < gSrc.length; i++) {
      const s = srcObjs[i];
      const g = gSrc[i];
      w.objIdWords(g.w0, g.w1, g.w2);
      w.pos(g.x, g.y);
      if (s === null) {
        w.u32(g.prevE);
        w.u32(g.prevCap);
        if (g.prevE === 0 && g.regenAt > now) w.optU32(g.regenAt);
        else w.u8(0);
        w.u32(0);
        continue;
      }
      regTickObj(g.w0, g.w1, g.w2, s);
      if (!skipNonStructEffects) pushEffects(g.w0, g.w1, g.w2, s);
      const sef = s.effects;
      g.hasEffects = Boolean(sef && sef.length > 0);
      const e = s.energy | 0;
      const cap = s.energyCapacity | 0;
      g.prevE = e;
      g.prevCap = cap;
      w.u32(e);
      w.u32(cap);
      if (e === cap) {
        g.regenAt = 0;
        w.u8(0);
      } else {
        const regen = s.ticksToRegeneration;
        g.regenAt = regen != null ? now + regen : 0;
        w.optU32(regen != null ? g.regenAt : undefined);
      }
      w.u32(0);
    }

    // Minerals
    const gMin = geom.minerals;
    w.u32(gMin.length);
    for (let i = 0; i < gMin.length; i++) {
      const m = minObjs[i];
      const g = gMin[i];
      w.objIdWords(g.w0, g.w1, g.w2);
      w.pos(g.x, g.y);
      w.resource(g.mineralType);
      if (m === null) {
        w.u32(g.prevAmt);
        w.u8(g.density);
        if (g.prevAmt > 0) w.u8(0);
        else w.optU32(g.regenAt > now ? g.regenAt : undefined);
        continue;
      }
      regTickObj(g.w0, g.w1, g.w2, m);
      if (!skipNonStructEffects) pushEffects(g.w0, g.w1, g.w2, m);
      const mef = m.effects;
      g.hasEffects = Boolean(mef && mef.length > 0);
      const amt = m.mineralAmount | 0;
      w.u32(amt);
      if (amt > 0) {
        if (g.density < 0 || g.prevAmt === 0) g.density = m.density | 0;
        g.regenAt = 0;
        w.u8(g.density);
        w.u8(0); // ticksToRegeneration is null while mineralAmount > 0
      } else {
        g.density = m.density | 0;
        w.u8(g.density);
        const regen = m.ticksToRegeneration;
        g.regenAt = regen != null ? now + regen : 0;
        w.optU32(regen != null ? g.regenAt : undefined);
      }
      g.prevAmt = amt;
    }

    // Deposits (only exist in controllerless highway rooms)
    let deposits;
    if (ctrl) {
      deposits = [];
    } else if (uncrewed && remainsStrideOff && roomEmptyDeposits.get(rname) === now - 1) {
      deposits = [];
      roomEmptyDeposits.set(rname, now);
    } else {
      deposits = r.find(FIND_DEPOSITS) || [];
      if (emptyRemainsStride > 1) {
        if (deposits.length === 0) roomEmptyDeposits.set(rname, now);
        else roomEmptyDeposits.delete(rname);
      }
    }
    w.u32(deposits.length);
    for (let i = 0; i < deposits.length; i++) {
      const d = deposits[i];
      const [w0, w1, w2] = parseHexId(d.id);
      regTickObj(w0, w1, w2, d);
      if (!skipNonStructEffects) pushEffects(w0, w1, w2, d);
      w.objIdWords(w0, w1, w2);
      const p = d.pos;
      w.pos(p.x, p.y);
      w.resource(d.depositType);
      w.u32(depositHarvestedFromCooldown(d.lastCooldown | 0));
      const cd = d.cooldown;
      w.u32(cd ? now + cd : 0);
      w.u32(now + (d.ticksToDecay | 0));
    }

    // Dropped resources
    if (
      remConsec && rem.pilesEmpty && remainsStrideOff &&
      ((uncrewed && ctrlOid !== 1) ||
        (peaceful && pcsEmpty && !rem.pileDirty && rem.tombsEmpty && rem.ruinsEmpty &&
          own.length === rem.ownCount && ownHash === rem.ownHash))
    ) {
      w.u32(0);
    } else {
      const piles = r.find(FIND_DROPPED_RESOURCES) || [];
      if (rem !== undefined) { rem.pilesEmpty = piles.length === 0; rem.pileDirty = false; }
      w.u32(piles.length);
      for (let i = 0; i < piles.length; i++) {
        const p = piles[i];
        const [w0, w1, w2] = parseHexId(p.id);
        regTickObj(w0, w1, w2, p);
        w.objIdWords(w0, w1, w2);
        const pos = p.pos;
        w.pos(pos.x, pos.y);
        w.resource(p.resourceType);
        w.u32(p.amount | 0);
      }
    }

    // Tombstones
    if (
      remConsec && peaceful && pcsEmpty && !rem.tombDirty && own.length === rem.ownCount &&
      ownHash === rem.ownHash && rem.tombBytes !== null && remainsStrideOff
    ) {
      w.raw(rem.tombBytes);
    } else {
      const tStart = w.at;
      const tombs = r.find(FIND_TOMBSTONES) || [];
      w.u32(tombs.length);
      for (let i = 0; i < tombs.length; i++) {
        const t = tombs[i];
        const [w0, w1, w2] = parseHexId(t.id);
        regTickObj(w0, w1, w2, t);
        w.objIdWords(w0, w1, w2);
        const tp = t.pos;
        w.pos(tp.x, tp.y);
        const c = t.creep || {};
        const [cw0, cw1, cw2] = parseHexId(c.id || "");
        w.objIdWords(cw0, cw1, cw2);
        w.str(skipTombMeta ? "" : (c.name || ""));
        const coid = ownerId(c);
        w.u64(coid);
        const body = (skipForeignTombBodies && coid !== 1) || !Array.isArray(c.body) ? [] : c.body;
        w.u32(body.length);
        for (let j = 0; j < body.length; j++) w.u8(BODY_PART_ID[body[j].type] ?? 5);
        w.optI32(skipTombMeta && coid !== 1 ? undefined : c.ticksToLive);
        w.optStr(skipSaying ? undefined : c.saying);
        if (c.className) {
          w.u8(1);
          w.u8(0);
        } else w.u8(0);
        w.u32(skipTombMeta && coid !== 1 ? 0 : (t.deathTime | 0));
        w.u32(skipDecayTimers ? 0 : (now + (t.ticksToDecay | 0)));
        writeStore(w, t.store, undefined, -1, undefined, true);
      }
      if (rem !== undefined) {
        rem.tombBytes = w.buf.slice(tStart, w.at);
        rem.tombsEmpty = tombs.length === 0;
        rem.tombDirty = false;
      }
    }

    // Ruins
    if (remConsec && peaceful && pcsEmpty && !rem.ruinDirty && rem.ruinBytes !== null && remainsStrideOff) {
      w.raw(rem.ruinBytes);
    } else {
      const rStart = w.at;
      const ruins = r.find(FIND_RUINS) || [];
      w.u32(ruins.length);
      for (let i = 0; i < ruins.length; i++) {
        const rn = ruins[i];
        const [w0, w1, w2] = parseHexId(rn.id);
        regTickObj(w0, w1, w2, rn);
        if (!skipNonStructEffects) pushEffects(w0, w1, w2, rn);
        w.objIdWords(w0, w1, w2);
        const rp = rn.pos;
        w.pos(rp.x, rp.y);
        const st = (!skipRuinStructures && rn.structure) || {};
        const [sw0, sw1, sw2] = parseHexId(st.id || "");
        w.objIdWords(sw0, sw1, sw2);
        w.u8(STRUCTURE_ID[st.structureType] ?? 0);
        const soid = ownerId(st);
        if (soid > 0) {
          w.u8(1);
          w.u64(soid);
        } else w.u8(0);
        w.u32(st.hitsMax | 0);
        w.u32(skipRuinStructures ? 0 : (rn.destroyTime | 0));
        w.u32(skipDecayTimers ? 0 : (now + (rn.ticksToDecay | 0)));
        writeStore(w, rn.store, undefined, -1, undefined, true);
      }
      if (rem !== undefined) {
        rem.ruinBytes = w.buf.slice(rStart, w.at);
        rem.ruinsEmpty = ruins.length === 0;
        rem.ruinDirty = false;
      }
    }

    // Construction sites
    if (
      remConsec && peaceful && !rem.siteDirty && rem.siteBytes !== null &&
      (((now + roomHash) >>> 0) % (emptyRemainsStride * 2)) !== 0
    ) {
      w.raw(rem.siteBytes);
    } else {
      const sStart = w.at;
      const sites = r.find(FIND_CONSTRUCTION_SITES) || [];
      w.u32(sites.length);
      for (let i = 0; i < sites.length; i++) {
        const s = sites[i];
        const [w0, w1, w2] = parseHexId(s.id);
        regTickObj(w0, w1, w2, s);
        w.objIdWords(w0, w1, w2);
        const sp = s.pos;
        w.pos(sp.x, sp.y);
        w.u64(ownerId(s));
        w.u8(STRUCTURE_ID[s.structureType] ?? 0);
        w.u32(s.progress | 0);
        w.u32(s.progressTotal | 0);
        w.optStr(s.name);
      }
      if (rem !== undefined) {
        rem.siteBytes = w.buf.slice(sStart, w.at);
        rem.siteDirty = false;
      }
    }
    if (rem !== undefined) {
      rem.ownCount = own.length;
      rem.ownHash = ownHash;
      rem.prevPeaceful = peaceful;
      rem.seenTick = now;
    }

    // Nukes
    if (skipNukes || (peaceful && remConsec && rem.nukesEmpty && (((now + roomHash) >>> 0) % (emptyRemainsStride * 2)) !== 0)) {
      w.u32(0);
    } else {
      const nukes = r.find(FIND_NUKES) || [];
      if (rem !== undefined) rem.nukesEmpty = nukes.length === 0;
      w.u32(nukes.length);
      for (let i = 0; i < nukes.length; i++) {
        const n = nukes[i];
        const [w0, w1, w2] = parseHexId(n.id);
        w.objIdWords(w0, w1, w2);
        const np = n.pos;
        w.pos(np.x, np.y);
        const [lwx, lwy] = parseRoomName(n.launchRoomName);
        w.roomCoords(lwx, lwy);
        w.u32(now + (n.timeToLand | 0));
      }
    }

    // Effects (flat 4-stride: [w0, w1, w2, list])
    w.u32(effects.length >>> 2);
    for (let i = 0; i < effects.length; i += 4) {
      w.objIdWords(effects[i], effects[i + 1], effects[i + 2]);
      const list = effects[i + 3];
      w.u32(list.length);
      for (let j = 0; j < list.length; j++) {
        const e = list[j];
        w.u16(e.effect | 0);
        w.u8(e.level | 0);
        w.u32(now + (e.ticksRemaining | 0));
      }
    }

    // Events (skip JSON.parse when raw log has no events matching eventMask)
    let events = [];
    if (eventMask !== 0 && r.getEventLog && (!eventRoomFilter || eventRoomFilter(r, own, ctrl, myUsername, ctrlOid, ctrlCtx.resOid))) {
      const rawLog = r.getEventLog(true);
      if (typeof rawLog === "string") {
        if (
          rawLog.length > 2 &&
          (!eventCompactRe ||
            eventCompactRe.test(rawLog) ||
            (!isCompactEventLog(rawLog) && eventSpacedRe.test(rawLog)))
        ) {
          try {
            events = JSON.parse(rawLog);
          } catch {}
        }
      } else if (Array.isArray(rawLog)) events = rawLog;
    }
    const evCountPos = w.at;
    w.u32(0);
    let evWritten = 0;
    for (let i = 0; i < events.length; i++) {
      const e = events[i];
      if ((eventMask & (1 << (e.event | 0))) !== 0 && packEvent(w, e)) evWritten++;
    }
    w.dv.setUint32(evCountPos, evWritten, true);
    if (events.length > 0 && (staticCacheOn || rem !== undefined)) {
      const curSc = staticCacheOn ? roomStructsCache.get(roomKey) : undefined;
      for (let i = 0; i < events.length; i++) {
        const ek = events[i].event | 0;
        if (ek === 1 || ek === 2 || ek === 4) {
          if (curSc !== undefined) curSc.dirty = true;
          if (ek === 2 && rem !== undefined) rem.pileDirty = true;
          if (ek === 2 || rem === undefined) break;
        }
      }
    }

    w.u32(unknownObstacles.length);
    for (let i = 0; i < unknownObstacles.length; i++) {
      const o = unknownObstacles[i];
      w.pos(o.x, o.y);
    }
  }

  function packEvent(w, e) {
    const kind = e.event | 0;
    const d = e.data || {};
    if (kind < 1 || kind > 12) return false;
    const [w0, w1, w2] = parseHexId(e.objectId || "");
    w.objIdWords(w0, w1, w2);
    w.u8(kind);
    if (kind === 1) {
      const [tw0, tw1, tw2] = parseHexId(d.targetId || "");
      w.objIdWords(tw0, tw1, tw2);
      w.u32(d.damage | 0);
      w.u8(d.attackType || 1);
    } else if (kind === 2) {
      // A power creep or unknown seasonal type is no structure: index 0 would read as a spawn.
      const st = STRUCTURE_ID[d.type];
      if (st === undefined) w.u8(0);
      else {
        w.u8(1);
        w.u8(st);
      }
    } else if (kind === 3) {
      // AttackController: no payload
    } else if (kind === 4) {
      const [tw0, tw1, tw2] = parseHexId(d.targetId || "");
      w.objIdWords(tw0, tw1, tw2);
      w.u32(d.amount | 0);
      w.u8(STRUCTURE_ID[d.structureType] ?? 0);
      w.pos(d.x | 0, d.y | 0);
      w.bool(Boolean(d.incomplete));
    } else if (kind === 5) {
      const [tw0, tw1, tw2] = parseHexId(d.targetId || "");
      w.objIdWords(tw0, tw1, tw2);
      w.u32(d.amount | 0);
    } else if (kind === 6) {
      const [tw0, tw1, tw2] = parseHexId(d.targetId || "");
      w.objIdWords(tw0, tw1, tw2);
      w.u32(d.amount | 0);
      w.u8(d.healType || 1);
    } else if (kind === 7) {
      const [tw0, tw1, tw2] = parseHexId(d.targetId || "");
      w.objIdWords(tw0, tw1, tw2);
      w.u32(d.amount | 0);
      w.u32(d.energySpent | 0);
    } else if (kind === 8) w.u32(d.amount | 0);
    else if (kind === 9) {
      w.u32(d.amount | 0);
      w.u32(d.energySpent | 0);
    } else if (kind === 10) {
      const [wx, wy] = parseRoomName(d.room || "W0N0");
      w.roomCoords(wx, wy);
      w.pos(d.x | 0, d.y | 0);
    } else if (kind === 11) {
      w.u16(d.power || 1);
      if (d.targetId) {
        w.u8(1);
        const [tw0, tw1, tw2] = parseHexId(d.targetId);
        w.objIdWords(tw0, tw1, tw2);
      } else w.u8(0);
    } else if (kind === 12) {
      const [tw0, tw1, tw2] = parseHexId(d.targetId || "");
      w.objIdWords(tw0, tw1, tw2);
      w.resource(d.resourceType);
      w.u32(d.amount | 0);
    }
    return true;
  }

  // Each kind in the order official Game.* enumerates it.
  function readOwnOrder() {
    return [
      Object.values(Game.creeps || {}).map((c) => c.id),
      Object.keys(Game.structures || {}),
      Object.keys(Game.constructionSites || {}),
    ];
  }

  function encodeChannel(chId) {
    chanWriter.reset();
    if (chId === 1) {
      // RawMemory: raw UTF-8 bytes
      const raw = RawMemory.get() || "";
      chanWriter.ensure(raw.length * 3);
      chanWriter.at = utf8EncodeInto(raw, chanWriter.buf, 0);
    } else if (chId === 2) {
      const ownOrders = (Game.market && Game.market.orders) || {};
      const ownIds = Object.keys(ownOrders);
      let orders = [];
      if (Game.market && Game.market.getAllOrders) {
        try {
          orders = Game.market.getAllOrders(marketFilter) || [];
        } catch {
          orders =
            typeof marketFilter === "function"
              ? (Game.market.getAllOrders() || []).filter(marketFilter)
              : Game.market.getAllOrders({ type: "buy" }) || [];
        }
      }
      if (ownIds.length > 0) {
        const seen = new Set();
        const merged = [];
        for (let i = 0; i < orders.length; i++) {
          const o = orders[i];
          seen.add(o.id);
          merged.push(o);
        }
        for (let i = 0; i < ownIds.length; i++) {
          const id = ownIds[i];
          if (!seen.has(id)) merged.push(ownOrders[id]);
        }
        orders = merged;
      }
      chanWriter.u32(orders.length);
      for (let i = 0; i < orders.length; i++) {
        const o = orders[i];
        const [w0, w1, w2] = parseHexIdRaw(o.id);
        chanWriter.objIdWords(w0, w1, w2);
        if (ownOrders[o.id]) {
          chanWriter.u8(1);
          chanWriter.u64(1);
        } else chanWriter.u8(0);
        chanWriter.u8(o.type === "sell" ? 1 : 0);
        chanWriter.resource(o.resourceType);
        if (o.roomName) {
          chanWriter.u8(1);
          const [wx, wy] = parseRoomName(o.roomName);
          chanWriter.roomCoords(wx, wy);
        } else chanWriter.u8(0);
        chanWriter.u64(Math.round((o.price || 0) * 1000));
        chanWriter.u32(o.totalAmount | 0);
        chanWriter.u32(o.remainingAmount | 0);
        chanWriter.u32(o.amount | 0);
        chanWriter.bool(o.active !== false);
        chanWriter.u32(o.created | 0);
      }
    } else if (chId === 3) {
      let hist = [];
      if (Game.market && typeof Game.market.getHistory === "function") {
        try {
          hist = Game.market.getHistory() || [];
        } catch {}
      }
      chanWriter.u32(hist.length);
      for (let i = 0; i < hist.length; i++) {
        const h = hist[i];
        chanWriter.resource(h.resourceType);
        chanWriter.str(h.date || "");
        chanWriter.u32(h.transactions | 0);
        chanWriter.u64(h.volume || 0);
        chanWriter.u64(Math.round((h.avgPrice || 0) * 1000));
        chanWriter.u64(Math.round((h.stddevPrice || 0) * 1000));
        chanWriter.u128Zero();
        chanWriter.u128Zero();
      }
    } else if (chId === 4) {
      const inc = (Game.market && Array.isArray(Game.market.incomingTransactions) ? Game.market.incomingTransactions : []);
      const out = (Game.market && Array.isArray(Game.market.outgoingTransactions) ? Game.market.outgoingTransactions : []);
      const seen = new Set();
      const txs = [];
      for (const list of [inc, out]) {
        for (let i = 0; i < list.length; i++) {
          const t = list[i];
          const tid = t.transactionId || `${t.time}_${i}`;
          if (!seen.has(tid)) {
            seen.add(tid);
            txs.push(t);
          }
        }
      }
      chanWriter.u32(txs.length);
      for (let i = 0; i < txs.length; i++) {
        const t = txs[i];
        chanWriter.u32(t.time | 0);
        if (t.sender && t.sender.username) {
          chanWriter.u8(1);
          chanWriter.u64(internUser(t.sender.username));
        } else chanWriter.u8(0);
        if (t.recipient && t.recipient.username) {
          chanWriter.u8(1);
          chanWriter.u64(internUser(t.recipient.username));
        } else chanWriter.u8(0);
        chanWriter.resource(t.resourceType);
        chanWriter.u32(t.amount | 0);
        if (t.from) {
          chanWriter.u8(1);
          const [wx, wy] = parseRoomName(t.from);
          chanWriter.roomCoords(wx, wy);
        } else chanWriter.u8(0);
        if (t.to) {
          chanWriter.u8(1);
          const [wx, wy] = parseRoomName(t.to);
          chanWriter.roomCoords(wx, wy);
        } else chanWriter.u8(0);
        if (t.order && t.order.id) {
          chanWriter.u8(1);
          const [ow0, ow1, ow2] = parseHexIdRaw(t.order.id);
          chanWriter.objIdWords(ow0, ow1, ow2);
          chanWriter.u8(1);
          chanWriter.u8(t.order.type === "sell" ? 1 : 0);
          chanWriter.u8(1);
          chanWriter.u64(Math.round((t.order.price || 0) * 1000));
        } else {
          chanWriter.u8(0);
          chanWriter.u8(0);
          chanWriter.u8(0);
        }
        chanWriter.optStr(t.description);
        const [tw0, tw1, tw2] = parseHexIdRaw(t.transactionId || "");
        chanWriter.objIdWords(tw0, tw1, tw2);
      }
    } else if (chId === 5) {
      const flags = Object.values(Game.flags || {});
      chanWriter.u32(flags.length);
      for (let i = 0; i < flags.length; i++) {
        const fl = flags[i];
        chanWriter.str(fl.name);
        chanWriter.u64(1);
        const [wx, wy] = parseRoomName(fl.pos.roomName);
        chanWriter.roomCoords(wx, wy);
        chanWriter.pos(fl.pos.x, fl.pos.y);
        chanWriter.u8(fl.color || 1);
        chanWriter.u8(fl.secondaryColor || 1);
      }
    } else if (chId === 6) {
      const pcs = Object.values(Game.powerCreeps || {});
      const now = Game.time | 0;
      chanWriter.u32(pcs.length);
      for (let i = 0; i < pcs.length; i++) {
        const pc = pcs[i];
        const [w0, w1, w2] = parseHexId(pc.id || "");
        chanWriter.objIdWords(w0, w1, w2);
        chanWriter.str(pc.name || "");
        chanWriter.u64(1);
        chanWriter.u8(0);
        chanWriter.u8(pc.level | 0);
        chanWriter.u32(pc.hitsMax | 0);
        chanWriter.u32(pc.store && pc.store.getCapacity ? pc.store.getCapacity() | 0 : (pc.level + 1) * 100);
        const pkeys = pc.powers ? Object.keys(pc.powers) : [];
        chanWriter.u32(pkeys.length);
        for (let j = 0; j < pkeys.length; j++) {
          const pid = Number(pkeys[j]), ps = pc.powers[pid];
          chanWriter.u16(pid);
          chanWriter.u8(ps.level | 0);
          chanWriter.u32(ps.cooldown ? now + ps.cooldown : 0);
        }
        chanWriter.optU32(epochMsToTick(pc.spawnCooldownTime));
        chanWriter.optU32(epochMsToTick(pc.deleteTime));
        if (pc.room && pc.room.name) {
          chanWriter.u8(1);
          const [wx, wy] = parseRoomName(pc.room.name);
          chanWriter.roomCoords(wx, wy);
        } else chanWriter.u8(0);
      }
    } else if (chId === 7) {
      const valid = [];
      for (const [rname, info] of roomStatusCache.entries()) {
        if (info && info.status) valid.push([rname, info]);
      }
      chanWriter.u32(valid.length);
      for (let i = 0; i < valid.length; i++) {
        const [rname, info] = valid[i];
        const [wx, wy] = parseRoomName(rname);
        chanWriter.roomCoords(wx, wy);
        const st = info.status === "closed" ? 1 : info.status === "novice" ? 2 : info.status === "respawn" ? 3 : 0;
        chanWriter.u8(st);
        chanWriter.optU32(info.timestamp ? epochMsToTick(info.timestamp) : undefined);
      }
    } else if (chId === 8) {
      chanWriter.u32(idToUser.size + (myUsername ? 1 : 0));
      if (myUsername) {
        chanWriter.u64(1);
        chanWriter.str(myUsername);
      }
      for (const [id, name] of idToUser.entries()) {
        chanWriter.u64(id);
        chanWriter.str(name);
      }
    } else if (chId === 9) {
      const sites = Object.values(Game.constructionSites || {});
      chanWriter.u32(sites.length);
      for (let i = 0; i < sites.length; i++) {
        const s = sites[i];
        const [wx, wy] = parseRoomName(s.pos.roomName);
        chanWriter.roomCoords(wx, wy);
        const [w0, w1, w2] = parseHexId(s.id);
        chanWriter.objIdWords(w0, w1, w2);
        chanWriter.pos(s.pos.x, s.pos.y);
        chanWriter.u64(1);
        chanWriter.u8(STRUCTURE_ID[s.structureType] ?? 0);
        chanWriter.u32(s.progress | 0);
        chanWriter.u32(s.progressTotal | 0);
        chanWriter.optStr(s.name);
      }
    } else if (chId === 10) {
      chanWriter.u8(0); // terminal_network: official uses Game.map.hasTerminalConnection
    } else if (chId === 11) {
      const worldSize = Game.map && Game.map.getWorldSize ? Game.map.getWorldSize() : 0;
      chanWriter.u32(worldSize | 0);
      chanWriter.bool(false);
      const cs = globalThis.CONTROLLER_STRUCTURES;
      const entries = [];
      if (cs && typeof cs === "object") {
        for (const k of Object.keys(cs)) {
          const stId = STRUCTURE_ID[k];
          if (stId === undefined) continue;
          const row = cs[k];
          if (!row) continue;
          const caps = [0, 0, 0, 0, 0, 0, 0, 0, 0];
          for (let l = 0; l < 9; l++) caps[l] = row[l] | 0;
          entries.push([stId, caps]);
        }
      }
      chanWriter.u32(entries.length);
      for (let i = 0; i < entries.length; i++) {
        chanWriter.u8(entries[i][0]);
        for (let l = 0; l < 9; l++) chanWriter.u16(entries[i][1][l]);
      }
    } else if (chId === 12) {
      chanWriter.u32(prevSegs.size);
      for (const [id, val] of prevSegs) {
        chanWriter.u8(id);
        chanWriter.str(String(val));
      }
    } else if (chId === 13) {
      if (ownOrder === null) ownOrder = readOwnOrder();
      chanWriter.u32(ownOrder[0].length + ownOrder[1].length + ownOrder[2].length);
      for (const ids of ownOrder) {
        for (let i = 0; i < ids.length; i++) {
          const [w0, w1, w2] = parseHexId(ids[i]);
          chanWriter.objIdWords(w0, w1, w2);
        }
      }
    } else if (chId === 14) {
      chanWriter.u32(customResourceName.length);
      for (let i = 0; i < customResourceName.length; i++) chanWriter.str(customResourceName[i]);
    } else {
      chanWriter.u32(0);
    }
    return chanWriter.buf.subarray(0, chanWriter.at);
  }

  function execRoomIntent(rd) {
    const rwx = rd.i16(), rwy = rd.i16();
    const tag = rd.u8();
    if (tag === 0) {
      // Creep
      const actor = resolveObjRd(rd);
      const act = rd.u8();
      let res = -5;
      if (act === 0) {
        const dir = rd.u8();
        res = actor ? actor.move(dir) : -5;
      } else if (act === 1) {
        const t = resolveObjRd(rd);
        res = actor && t ? actor.move(t) : -5;
      } else if (act === 2) {
        const t = resolveObjRd(rd);
        res = actor && t ? actor.pull(t) : -5;
      } else if (act === 3) {
        const t = resolveObjRd(rd);
        if (t && t.id) {
          const g = geomById.get(t.id);
          if (g !== undefined) {
            g.dirty = true;
            if (g.isMineral) {
              const sc = roomStructsCache.get(((rwx & 0xffff) << 16) | (rwy & 0xffff));
              if (sc !== undefined) {
                for (let k = 0; k < sc.dFix.length; k++) if (sc.dFix[k].stId === ST_EXTRACTOR) sc.dFix[k].storeDirty = true;
              }
            }
          }
        }
        markPileDirty(rwx, rwy);
        markTileContainerDirty(rwx, rwy, actor);
        res = actor && t ? actor.harvest(t) : -5;
      } else if (act === 4) {
        const t = resolveObjRd(rd);
        markHits(rwx, rwy, true);
        res = actor && t ? actor.attack(t) : -5;
      } else if (act === 5) {
        const t = resolveObjRd(rd);
        markHits(rwx, rwy, true);
        res = actor && t ? actor.rangedAttack(t) : -5;
      } else if (act === 6) {
        markHits(rwx, rwy, true);
        res = actor ? actor.rangedMassAttack() : -5;
      } else if (act === 7) {
        const t = resolveObjRd(rd);
        res = actor && t ? actor.heal(t) : -5;
      } else if (act === 8) {
        const t = resolveObjRd(rd);
        res = actor && t ? actor.rangedHeal(t) : -5;
      } else if (act === 9) {
        const t = resolveObjRd(rd);
        markRoomStructDirty(rwx, rwy);
        const rem = roomRemainsCache.get(((rwx & 0xffff) << 16) | (rwy & 0xffff));
        if (rem !== undefined) rem.siteDirty = true;
        res = actor && t ? actor.build(t) : -5;
      } else if (act === 10) {
        const t = resolveObjRd(rd);
        if (t && t.id) markStaticDirty(rwx, rwy, t.id);
        res = actor && t ? actor.repair(t) : -5;
      } else if (act === 11) {
        const t = resolveObjRd(rd);
        markHits(rwx, rwy, false);
        markPileDirty(rwx, rwy);
        markTileContainerDirty(rwx, rwy, actor);
        res = actor && t ? actor.dismantle(t) : -5;
      } else if (act === 12) {
        const t = resolveObjRd(rd);
        res = actor && t ? actor.upgradeController(t) : -5;
      } else if (act === 13) {
        const t = resolveObjRd(rd);
        res = actor && t ? actor.claimController(t) : -5;
      } else if (act === 14) {
        const t = resolveObjRd(rd);
        res = actor && t ? actor.reserveController(t) : -5;
      } else if (act === 15) {
        const t = resolveObjRd(rd);
        res = actor && t ? actor.attackController(t) : -5;
      } else if (act === 16) {
        const t = resolveObjRd(rd);
        res = actor && t ? actor.generateSafeMode(t) : -5;
      } else if (act === 17) {
        const t = resolveObjRd(rd), text = rd.str();
        res = actor && t ? actor.signController(t, text) : -5;
      } else if (act === 18) {
        const r = rd.resource(), amt = rd.opt(() => rd.u32());
        markPileDirty(rwx, rwy);
        res = actor ? (amt !== undefined ? actor.drop(r, amt) : actor.drop(r)) : -5;
      } else if (act === 19) {
        const t = resolveObjRd(rd);
        res = actor && t ? actor.pickup(t) : -5;
      } else if (act === 20) {
        const t = resolveObjRd(rd), r = rd.resource(), amt = rd.opt(() => rd.u32());
        if (t && t.id) markStaticDirty(rwx, rwy, t.id);
        res = actor && t ? (amt !== undefined ? actor.transfer(t, r, amt) : actor.transfer(t, r)) : -5;
      } else if (act === 21) {
        const t = resolveObjRd(rd), r = rd.resource(), amt = rd.opt(() => rd.u32());
        if (t && t.id) markStaticDirty(rwx, rwy, t.id);
        if (t && !fixedStruct.has(t.id)) {
          const rem = roomRemainsCache.get(((rwx & 0xffff) << 16) | (rwy & 0xffff));
          if (rem !== undefined) { rem.tombDirty = true; rem.ruinDirty = true; }
        }
        res = actor && t ? (amt !== undefined ? actor.withdraw(t, r, amt) : actor.withdraw(t, r)) : -5;
      } else if (act === 22) {
        const msg = rd.str(), pub = rd.bool();
        res = actor ? actor.say(msg, pub) : -5;
      } else if (act === 23) {
        markPileDirty(rwx, rwy);
        res = actor ? actor.suicide() : -5;
      }
      return res | 0;
    }
    if (tag === 1) {
      const actor = resolveObjRd(rd);
      const act = rd.u8();
      if (act === 0) {
        const name = rd.str();
        const blen = rd.u32();
        const body = new Array(blen);
        for (let i = 0; i < blen; i++) body[i] = BODY_PARTS[rd.u8()];
        const dirs = rd.opt(() => {
          const n = rd.u8();
          const arr = new Array(n);
          for (let i = 0; i < n; i++) arr[i] = rd.u8();
          return arr;
        });
        const es = rd.opt(() => {
          const n = rd.u32();
          const arr = new Array(n);
          for (let i = 0; i < n; i++) arr[i] = resolveObjRd(rd);
          return arr;
        });
        const opts = {};
        if (dirs !== undefined) opts.directions = dirs;
        if (es !== undefined) opts.energyStructures = es;
        markExtDirtyAll(rwx, rwy);
        return actor ? actor.spawnCreep(body, name, opts) | 0 : -5;
      }
      if (act === 1) {
        const t = resolveObjRd(rd);
        markExtDirtyAll(rwx, rwy);
        return actor && t ? actor.renewCreep(t) | 0 : -5;
      }
      if (act === 2) {
        const t = resolveObjRd(rd);
        markPileDirty(rwx, rwy);
        markTileContainerDirty(rwx, rwy, t);
        return actor && t ? actor.recycleCreep(t) | 0 : -5;
      }
      if (act === 3) return actor && actor.spawning ? actor.spawning.cancel() | 0 : -5;
      if (act === 4) {
        const n = rd.u8(), arr = new Array(n);
        for (let i = 0; i < n; i++) arr[i] = rd.u8();
        return actor && actor.spawning ? actor.spawning.setDirections(arr) | 0 : -5;
      }
      return -10;
    }
    if (tag === 2) {
      const actor = resolveObjRd(rd), act = rd.u8(), t = resolveObjRd(rd);
      if (!actor || !t) return -5;
      if (act === 0) markRoomStructDirty(rwx, rwy);
      else if (act === 2 && t.id) markStaticDirty(rwx, rwy, t.id);
      return (act === 0 ? actor.attack(t) : act === 1 ? actor.heal(t) : actor.repair(t)) | 0;
    }
    if (tag === 3) {
      const actor = resolveObjRd(rd), act = rd.u8();
      if (act === 0 || act === 1) {
        const l1 = resolveObjRd(rd), l2 = resolveObjRd(rd);
        if (!actor || !l1 || !l2) return -5;
        return (act === 0 ? actor.runReaction(l1, l2) : actor.reverseReaction(l1, l2)) | 0;
      }
      if (act === 2) {
        const t = resolveObjRd(rd), cnt = rd.opt(() => rd.i8());
        if (!actor || !t) return -5;
        if (t.id) { const fc = fixedCreep.get(t.id); if (fc !== undefined) { fc.bodyBytes = null; fc.bodySentTick = -2; } }
        return (cnt !== undefined ? actor.boostCreep(t, cnt) : actor.boostCreep(t)) | 0;
      }
      const t = resolveObjRd(rd);
      markPileDirty(rwx, rwy);
      if (t && t.id) { const fc = fixedCreep.get(t.id); if (fc !== undefined) { fc.bodyBytes = null; fc.bodySentTick = -2; } }
      return actor && t ? actor.unboostCreep(t) | 0 : -5;
    }
    if (tag === 4) {
      const actor = resolveObjRd(rd), act = rd.u8();
      if (!actor) return -5;
      if (act === 0) markRoomStructDirty(rwx, rwy);
      return (act === 0 ? actor.unclaim() : actor.activateSafeMode()) | 0;
    }
    if (tag === 5) {
      const actor = resolveObjRd(rd), t = resolveObjRd(rd), amt = rd.opt(() => rd.u32());
      if (!actor || !t) return -5;
      return (amt !== undefined ? actor.transferEnergy(t, amt) : actor.transferEnergy(t)) | 0;
    }
    if (tag === 6) {
      const actor = resolveObjRd(rd), r = rd.resource(), amt = rd.u32(), dst = rd.roomName(), desc = rd.opt(() => rd.str());
      if (!actor) return -5;
      return (desc !== undefined ? actor.send(r, amt, dst, desc) : actor.send(r, amt, dst)) | 0;
    }
    if (tag === 7) {
      const actor = resolveObjRd(rd), dst = rd.roomName();
      return actor ? actor.observeRoom(dst) | 0 : -5;
    }
    if (tag === 8) {
      const actor = resolveObjRd(rd);
      return actor ? actor.processPower() | 0 : -5;
    }
    if (tag === 9) {
      const actor = resolveObjRd(rd), dst = rd.roomName(), [x, y] = rd.pos();
      return actor ? actor.launchNuke(new RoomPosition(x, y, dst)) | 0 : -5;
    }
    if (tag === 10) {
      const actor = resolveObjRd(rd), r = rd.resource();
      return actor ? actor.produce(r) | 0 : -5;
    }
    if (tag === 11) {
      const actor = resolveObjRd(rd), pub = rd.bool();
      if (actor && actor.id) { const fs = fixedStruct.get(actor.id); if (fs !== undefined) fs.isPublic = -1; markStaticDirty(rwx, rwy, actor.id); }
      return actor ? actor.setPublic(pub) | 0 : -5;
    }
    if (tag === 12) {
      const actor = resolveObjRd(rd), act = rd.u8();
      if (act === 0) { const dir = rd.u8(); return actor ? actor.move(dir) | 0 : -5; }
      if (act === 1) { const t = resolveObjRd(rd); return actor && t ? actor.move(t) | 0 : -5; }
      if (act === 2) {
        const p = rd.u16(), t = rd.opt(() => resolveObjRd(rd));
        return actor ? (t ? actor.usePower(p, t) : actor.usePower(p)) | 0 : -5;
      }
      if (act === 3) { const t = resolveObjRd(rd); return actor && t ? actor.enableRoom(t) | 0 : -5; }
      if (act === 4) { const t = resolveObjRd(rd); return actor && t ? actor.renew(t) | 0 : -5; }
      if (act === 5) { const t = resolveObjRd(rd), r = rd.resource(), a = rd.opt(() => rd.u32()); if (t && t.id) markStaticDirty(rwx, rwy, t.id); return actor && t ? actor.transfer(t, r, a) | 0 : -5; }
      if (act === 6) {
        const t = resolveObjRd(rd), r = rd.resource(), a = rd.opt(() => rd.u32());
        if (t && t.id) markStaticDirty(rwx, rwy, t.id);
        if (t && !fixedStruct.has(t.id)) {
          const rem = roomRemainsCache.get(((rwx & 0xffff) << 16) | (rwy & 0xffff));
          if (rem !== undefined) { rem.tombDirty = true; rem.ruinDirty = true; }
        }
        return actor && t ? actor.withdraw(t, r, a) | 0 : -5;
      }
      if (act === 7) { const t = resolveObjRd(rd); return actor && t ? actor.pickup(t) | 0 : -5; }
      if (act === 8) { const r = rd.resource(), a = rd.opt(() => rd.u32()); markPileDirty(rwx, rwy); return actor ? actor.drop(r, a) | 0 : -5; }
      const msg = rd.str(), pub = rd.bool();
      return actor ? actor.say(msg, pub) | 0 : -5;
    }
    if (tag === 13) {
      const act = rd.u8();
      markRoomStructDirty(rwx, rwy);
      const rem = roomRemainsCache.get(((rwx & 0xffff) << 16) | (rwy & 0xffff));
      if (rem !== undefined) { rem.siteDirty = true; rem.ruinDirty = true; }
      if (act === 0) {
        const [x, y] = rd.pos(), st = STRUCTURES[rd.u8()], name = rd.opt(() => rd.str());
        const room = Game.rooms[formatRoomName(rwx, rwy)];
        if (!room) return -5;
        return (name !== undefined ? room.createConstructionSite(x, y, st, name) : room.createConstructionSite(x, y, st)) | 0;
      }
      const obj = resolveObjRd(rd);
      if (!obj) return -5;
      return (act === 1 ? obj.remove() : obj.destroy()) | 0;
    }
    return -10;
  }

  function execGlobalIntent(rd) {
    const tag = rd.u8();
    if (tag === 0) {
      const act = rd.u8();
      if (act === 0) {
        const type = rd.u8() === 1 ? "sell" : "buy", r = rd.resource(), price = rd.u64() / 1000, totalAmount = rd.u32(), roomName = rd.opt(() => rd.roomName());
        return Game.market.createOrder({ type, resourceType: r, price, totalAmount, roomName }) | 0;
      }
      if (act === 1) { const id = orderIdRd(rd); return Game.market.cancelOrder(id) | 0; }
      if (act === 2) { const id = orderIdRd(rd), p = rd.u64() / 1000; return Game.market.changeOrderPrice(id, p) | 0; }
      if (act === 3) { const id = orderIdRd(rd), a = rd.u32(); return Game.market.extendOrder(id, a) | 0; }
      const id = orderIdRd(rd), amt = rd.u32(), roomName = rd.opt(() => rd.roomName());
      return Game.market.deal(id, amt, roomName) | 0;
    }
    if (tag === 1) {
      const act = rd.u8();
      if (act === 0) { const name = rd.str(); rd.u8(); return PowerCreep.create(name, POWER_CLASS.OPERATOR) | 0; }
      if (act === 1) { const pc = resolvePowerCreepRd(rd), p = rd.u16(); return pc ? pc.upgrade(p) | 0 : -5; }
      if (act === 2) { const name = rd.str(), ps = resolveObjRd(rd); rd.roomName(); const pc = Game.powerCreeps && Game.powerCreeps[name]; return pc && ps ? pc.spawn(ps) | 0 : -5; }
      if (act === 6) { const pc = resolvePowerCreepRd(rd), name = rd.str(); return pc ? pc.rename(name) | 0 : -5; }
      const pc = resolvePowerCreepRd(rd);
      if (!pc) return -5;
      return (act === 3 ? pc.suicide() : act === 4 ? pc.delete() : pc.delete(true)) | 0;
    }
    if (tag === 2) {
      const act = rd.u8();
      if (act === 0) {
        const rn = rd.roomName(), [x, y] = rd.pos(), name = rd.opt(() => rd.str()), c1 = rd.u8(), c2 = rd.u8();
        const r = Game.rooms[rn];
        if (!r) return -5;
        const res = r.createFlag(x, y, name, c1, c2);
        return typeof res === "string" ? 0 : res | 0;
      }
      const name = rd.str(), fl = Game.flags[name];
      if (act === 1) return fl ? fl.remove() | 0 : -5;
      if (act === 2) { const rn = rd.roomName(), [x, y] = rd.pos(); return fl ? fl.setPosition(new RoomPosition(x, y, rn)) | 0 : -5; }
      const c1 = rd.u8(), c2 = rd.u8();
      return fl ? fl.setColor(c1, c2) | 0 : -5;
    }
    return -10;
  }

  let wasm = null;
  let running = false;
  let wasmBuf = null;
  let wasmU8 = null;
  let wasmDv = null;
  function wasmMem() {
    const buf = wasm.memory.buffer;
    if (buf !== wasmBuf) {
      wasmBuf = buf;
      wasmU8 = new Uint8Array(buf);
      wasmDv = new DataView(buf);
    }
    return wasmU8;
  }

  const imports = {
    overtick: {
      get_terrain(wx, wy, outPtr) {
        try {
          const bytes = packRoomTerrainBytes(formatRoomName(wx, wy));
          new Uint8Array(wasm.memory.buffer, outPtr, 625).set(bytes);
          return 1;
        } catch {
          return 0;
        }
      },
      fetch_channel(chId, outPtr, outCap) {
        const bytes = encodeChannel(chId);
        if (bytes.length > outCap) return -bytes.length;
        wasmMem().set(bytes, outPtr);
        return bytes.length;
      },
      flush_batch(inPtr, inLen, outPtr, outCap) {
        const mem = wasmMem();
        const rd = new WireReader(mem, inPtr, inLen);
        const refusals = [];
        let idx = 0;

        const nIntents = rd.u32();
        const nGlobals = rd.u32();
        if (4 + (nIntents + nGlobals) * 5 > outCap) return FLUSH_ERR_REFUSAL_CAP;
        for (let i = 0; i < nIntents; i++) {
          let code = -10;
          try {
            code = execRoomIntent(rd);
          } catch {}
          if (code !== 0) refusals.push(idx, code);
          idx++;
        }
        for (let i = 0; i < nGlobals; i++) {
          let code = -10;
          try {
            code = execGlobalIntent(rd);
          } catch {}
          if (code !== 0) refusals.push(idx, code);
          idx++;
        }
        const rawMem = rd.opt(() => rd.bytes());
        if (rawMem !== undefined) RawMemory.set(utf8Decode(rawMem, 0, rawMem.length));

        const nSegs = rd.u32();
        for (let i = 0; i < nSegs; i++) {
          const id = rd.u8(), data = rd.str();
          RawMemory.segments[id] = data;
        }
        const activeSegs = rd.opt(() => Array.from(rd.bytes()));
        if (activeSegs !== undefined) RawMemory.setActiveSegments(activeSegs);
        const pubSegs = rd.opt(() => Array.from(rd.bytes()));
        if (pubSegs !== undefined && RawMemory.setPublicSegments) RawMemory.setPublicSegments(pubSegs);
        if (rd.u8()) {
          const defPub = rd.u8() ? rd.u8() : null;
          if (RawMemory.setDefaultPublicSegment) RawMemory.setDefaultPublicSegment(defPub);
        }
        const foreignReq = rd.opt(() => [rd.str(), rd.opt(() => rd.u8())]);
        if (foreignReq !== undefined && RawMemory.setActiveForeignSegment)
          RawMemory.setActiveForeignSegment(foreignReq[0] || null, foreignReq[1]);

        const nVis = rd.u32();
        for (let i = 0; i < nVis; i++) {
          const rn = rd.str(), data = rd.str();
          if (console.addVisual) console.addVisual(rn, data);
        }
        const mapVis = rd.opt(() => rd.str());
        if (mapVis !== undefined && console.addVisual) console.addVisual("map", mapVis);

        const nLogs = rd.u32();
        for (let i = 0; i < nLogs; i++) console.log(rd.str());

        const needed = 4 + (refusals.length >> 1) * 5;
        const u8 = wasmMem();
        const dv = wasmDv;
        dv.setUint32(outPtr, refusals.length >> 1, true);
        let at = outPtr + 4;
        for (let i = 0; i < refusals.length; i += 2) {
          dv.setUint32(at, refusals[i], true);
          u8[at + 4] = refusals[i + 1] & 0xff;
          at += 5;
        }
        return needed;
      },
      cpu_used() {
        return Game.cpu.getUsed();
      },
      log(ptr, len) {
        const mem = new Uint8Array(wasm.memory.buffer);
        console.log(utf8Decode(mem, ptr, len));
      },
      has_terminal_connection(fx, fy, tx, ty) {
        if (Game.map && typeof Game.map.hasTerminalConnection === "function") {
          return Game.map.hasTerminalConnection(formatRoomName(fx, fy), formatRoomName(tx, ty)) ? 1 : 0;
        }
        return 1;
      },
      host_ext(tag, ptr, len, outPtr, outCap) {
        if (tag === HOST_EXT_ROOM_STATUS && len >= 4 && outCap >= 6) {
          if (!Game.map || typeof Game.map.getRoomStatus !== "function") return -1;
          const dvIn = new DataView(wasm.memory.buffer, ptr, 4);
          const rname = formatRoomName(dvIn.getInt16(0, true), dvIn.getInt16(2, true));
          let info = roomStatusCache.get(rname);
          if (info === undefined) {
            info = lookupRoomStatus(rname);
            roomStatusCache.set(rname, info);
            if (info && info.status) roomStatusRev++;
          }
          if (!info || !info.status) return -1;
          const out = new Uint8Array(wasm.memory.buffer, outPtr, 6);
          const dvOut = new DataView(wasm.memory.buffer, outPtr, 6);
          out[0] = info.status === "closed" ? 1 : info.status === "novice" ? 2 : info.status === "respawn" ? 3 : 0;
          if (info.timestamp) {
            out[1] = 1;
            dvOut.setUint32(2, epochMsToTick(info.timestamp), true);
            return 6;
          }
          out[1] = 0;
          return 2;
        }
        if (tag === HOST_EXT_KEYFRAME_FLAG && outCap >= 2) {
          const out = new Uint8Array(wasm.memory.buffer, outPtr, 2);
          out[0] = tickIsKeyframe ? 1 : 0;
          out[1] = tickIsColdStart ? 1 : 0;
          return 2;
        }
        if (tag === HOST_EXT_RECORD_EMIT && len >= 9) {
          const rd = new WireReader(new Uint8Array(wasm.memory.buffer), ptr, len);
          keyframeEvery = rd.u32();
          if (rd.u8() !== 0) requestNextKeyframe = true;
          const sinkRoom = rd.str();
          const visualText = rd.str();
          if (console.addVisual && sinkRoom && visualText) console.addVisual(sinkRoom, visualText);
          return 0;
        }
        if (typeof opts.hostExt === "function") return opts.hostExt(wasm, tag, ptr, len, outPtr, outCap);
        return -1;
      },
    },
  };

  function instantiate() {
    const inst = new WebAssembly.Instance(wasmModule, imports);
    wasm = inst.exports;
    wasmBuf = null;
    seenRoomTerrains.clear();
    fixedCreep.clear();
    roomGeomCache.clear();
    geomById.clear();
    roomLabCache.clear();
    roomSpawnCache.clear();
    roomRemainsCache.clear();
    roomEmptyDeposits.clear();
    roomRoadsCache.clear();
    roomStructsCache.clear();
    prevSegs.clear();
    segmentsRev++;
    pcEmptyRev = 1;
    pcWasAny = false;
    coldStartTick = true;
  }
  instantiate();

  return function loop() {
    if (running) instantiate();
    running = true;
    tickByLo.clear();
    if (tickDup.size > 0) tickDup.clear();
    if (++pass % 100 === 0) {
      const keepWin = Math.max(structureScanStride, 1) * 2 + 5;
      for (const [k, v] of fixedStruct) if (pass - v.pass > keepWin) fixedStruct.delete(k);
      for (const [k, v] of fixedCreep) if (v.pass !== pass - 1) fixedCreep.delete(k);
    }

    const now = Game.time | 0;
    const nowMs = Date.now();
    if (lastLoopTick >= 0 && now > lastLoopTick) {
      msPerTick = msPerTick * 0.9 + ((nowMs - lastLoopMs) / (now - lastLoopTick)) * 0.1;
    }
    lastLoopMs = nowMs;
    lastLoopTick = now;
    const forcedKf = globalThis.__otKeyframe === true || requestNextKeyframe;
    if (globalThis.__otKeyframe === true) globalThis.__otKeyframe = false;
    requestNextKeyframe = false;
    tickIsColdStart = coldStartTick;
    tickIsKeyframe =
      coldStartTick || forcedKf || (keyframeEvery > 0 && now % keyframeEvery === 0);
    if (tickIsKeyframe && !coldStartTick) {
      fixedCreep.clear();
      roomRoadsCache.clear();
      roomStructsCache.clear();
      roomRemainsCache.clear();
      roomEmptyDeposits.clear();
      usernamesRev++;
      roomStatusRev++;
      rulesRev++;
      segmentsRev++;
      ownOrderRev++;
      pcEmptyRev = now + 2;
      keyframeRevBump++;
    }
    if (pass % 100 === 0) refreshRoomStatuses();
    const roomNames = Object.keys(Game.rooms).sort();
    const myCreepsByRoom = new Map();
    const myPcsByRoom = new Map();
    if (Game.powerCreeps) {
      for (const k in Game.powerCreeps) {
        const pc = Game.powerCreeps[k];
        if (pc && pc.room) myPcsByRoom.set(pc.room.name, true);
      }
    }
    const allMyCreeps = Game.creeps ? Object.values(Game.creeps) : [];
    for (let i = 0; i < allMyCreeps.length; i++) {
      const c = allMyCreeps[i];
      if (!c) continue;
      const pos = c.pos;
      if (!pos) continue;
      let entry = myCreepsByRoom.get(pos.roomName);
      if (entry === undefined) {
        entry = { creeps: [], xy: [] };
        myCreepsByRoom.set(pos.roomName, entry);
      }
      entry.creeps.push(c);
      entry.xy.push(pos.x, pos.y);
    }
    if (!myUsername) {
      const sp = Object.values(Game.spawns || {})[0];
      const cr = allMyCreeps[0];
      const mine = roomNames.map((k) => Game.rooms[k]).find((r) => r.controller && r.controller.my);
      myUsername =
        (sp && sp.owner && sp.owner.username) ||
        (cr && cr.owner && cr.owner.username) ||
        (mine && mine.controller && mine.controller.owner && mine.controller.owner.username) ||
        "";
    }

    writer.reset();
    writer.u32(WIRE_MAGIC);
    writer.u32(now);
    writer.u64(1); // Me = UserId(1)
    // UserState
    writer.u8(1);
    writer.u64(1);
    writer.str(myUsername);
    const gclLevel = (Game.gcl && Game.gcl.level) || 1;
    const gclBase = gclLevel > 1 ? Math.ceil(Math.pow(gclLevel - 1, 2.4) * 1000000) : 0;
    writer.u64(gclBase + ((Game.gcl && Game.gcl.progress) || 0));
    const gplLevel = (Game.gpl && Game.gpl.level) || 0;
    const gplBase = gplLevel > 0 ? gplLevel * gplLevel * 1000 : 0;
    writer.u64(gplBase + ((Game.gpl && Game.gpl.progress) || 0));
    writer.u64(Game.market ? Math.round((Game.market.credits || 0) * 1000) : 0);
    writer.i64(Math.round((Game.cpu.bucket || 0) * 1000));
    const acctRes = Game.resources || {};
    const acctKeys = Object.keys(acctRes).filter((k) => acctRes[k] > 0 && RESOURCE_ID[k] !== undefined);
    writer.u32(acctKeys.length);
    for (let i = 0; i < acctKeys.length; i++) {
      writer.resource(acctKeys[i]);
      writer.u32(acctRes[acctKeys[i]]);
    }

    // CpuInfo
    writer.u32(Math.round((Game.cpu.limit || 20) * 1000));
    writer.u32(Math.round((Game.cpu.tickLimit || 500) * 1000));
    writer.i64(Math.round((Game.cpu.bucket || 0) * 1000));

    writer.u64(0); // season12_score
    writer.u32(Object.keys(Game.constructionSites || {}).length);

    // Channel revisions: usernamesRev is patched after packRoom() interns any newly seen usernames.
    writer.u64(now + 1); // 1 RawMemory
    const baseMarketRev = marketOrdersStride > 1 ? Math.floor(now / marketOrdersStride) + 1 : now + 1;
    writer.u64(baseMarketRev + keyframeRevBump * 1000000); // 2 MarketOrders
    writer.u64(now + 1); // 3 MarketHistory
    writer.u64(now + 1); // 4 Transactions
    writer.u64(now + 1); // 5 Flags
    let pcHasAny = false;
    if (Game.powerCreeps) { for (const _k in Game.powerCreeps) { pcHasAny = true; break; } }
    if (pcHasAny) pcWasAny = true;
    else if (pcWasAny) { pcWasAny = false; pcEmptyRev = now + 2; }
    writer.u64(pcHasAny ? now + 2 : pcEmptyRev); // 6 PowerCreeps
    writer.u64(roomStatusRev); // 7 RoomStatus
    const usernamesRevPos = writer.at;
    writer.u64(usernamesRev);  // 8 Usernames (patched below)
    writer.u64(now + 1); // 9 MySites
    if (globalThis.CONTROLLER_STRUCTURES !== lastCtrlStructs) {
      lastCtrlStructs = globalThis.CONTROLLER_STRUCTURES;
      rulesRev++;
    }
    const segObj = RawMemory.segments || {};
    const segKeys = Object.keys(segObj);
    let segsChanged = segKeys.length !== prevSegs.size;
    if (!segsChanged) {
      for (let i = 0; i < segKeys.length; i++) {
        const k = segKeys[i];
        const id = Number(k);
        if (!prevSegs.has(id) || prevSegs.get(id) !== segObj[k]) {
          segsChanged = true;
          break;
        }
      }
    }
    if (segsChanged) {
      prevSegs.clear();
      for (let i = 0; i < segKeys.length; i++) {
        const k = segKeys[i];
        prevSegs.set(Number(k), segObj[k]);
      }
      segmentsRev++;
    }
    writer.u64(1 + keyframeRevBump); // 10 TerminalNetwork
    writer.u64(rulesRev);    // 11 Rules
    writer.u64(segmentsRev); // 12 Segments
    // Bumps when any id list differs in content or order, so a cached revision never serves a stale order.
    if (ownOrder === null) ownOrderRev++;
    else {
      const cur = readOwnOrder();
      if (!sameIds(cur[0], ownOrder[0]) || !sameIds(cur[1], ownOrder[1]) || !sameIds(cur[2], ownOrder[2])) ownOrderRev++;
      ownOrder = cur;
    }
    writer.u64(ownOrderRev); // 13 OwnOrder
    const customNamesRevPos = writer.at;
    writer.u64(0);           // 14 CustomResources, set once the rooms have named their resources

    // Loaded segment IDs (payloads fetched lazily via channel 12)
    writer.u32(segKeys.length);
    for (let i = 0; i < segKeys.length; i++) writer.u8(Number(segKeys[i]));

    // Foreign segment
    const fs = RawMemory.foreignSegment;
    if (fs && typeof fs.data === "string") {
      writer.u8(1);
      writer.str(fs.username || "");
      writer.u8(fs.id | 0);
      writer.str(fs.data);
    } else writer.u8(0);

    // Visible rooms
    writer.u32(roomNames.length);
    for (let i = 0; i < roomNames.length; i++) packRoom(writer, Game.rooms[roomNames[i]], now, myCreepsByRoom, myPcsByRoom);
    writer.dv.setUint32(usernamesRevPos, usernamesRev >>> 0, true);
    writer.dv.setUint32(usernamesRevPos + 4, Math.floor(usernamesRev / 4294967296) >>> 0, true);
    // The name table only grows, so its length is a revision that moves with every new name.
    writer.dv.setUint32(customNamesRevPos, customResourceName.length + 1 + keyframeRevBump * 65536, true);

    const len = writer.at;
    const ptr = wasm.overtick_alloc(len);
    wasmMem().set(writer.buf.subarray(0, len), ptr);
    const rc = wasm.overtick_tick(ptr, len);
    if (rc !== 0) console.log(`overtick_tick returned ${rc}`);
    coldStartTick = false;
    running = false;
  };
}

module.exports = { createBridge };
