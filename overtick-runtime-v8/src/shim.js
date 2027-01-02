// `host` holds the Rust callbacks. Bots never see it: `host.tick_start` would hide their CPU use.
(function (host, codeTimestamp) {
'use strict';

const _JSON_parse = JSON.parse;
const { isPrototypeOf } = Object.prototype;
const { set: _set, defineProperty: _defineProperty, getOwnPropertyDescriptor: _getOwnPropertyDescriptor } = Reflect;
// A copy, because a bot may change its own.
const lodash = { ...globalThis._ };
// Rust gets the ones made here: a bot's own could be of any size, and counted only once.
const { Float64Array, Uint8Array } = globalThis;

// Official Screeps/Node alias: bots store isolate caches on `global.*`
globalThis.global = globalThis;

// Node 26's V8 (14.6) predates `Math.sumPrecise`: a bot that runs here must run on the official server.
delete Math.sumPrecise;

// Bots run no threads, and V8 does not count shared buffers.
delete globalThis.SharedArrayBuffer;

// V8 does not count WASM memories either, so each one is reported to the host.
{
  const { Memory: NativeMemory, Instance: NativeInstance, Module } = WebAssembly;
  const { construct, apply } = Reflect;
  const getExports = Object.getOwnPropertyDescriptor(NativeInstance.prototype, 'exports').get;

  function Memory(descriptor) {
    if (!new.target) throw new TypeError("WebAssembly.Memory must be invoked with 'new'");
    const memory = construct(NativeMemory, [descriptor], new.target);
    host.track_memory(memory);
    return memory;
  }

  function Instance(module, imports) {
    if (!new.target) throw new TypeError("WebAssembly.Instance must be invoked with 'new'");
    const counted = host.begin_instance(module);
    const instance = construct(NativeInstance, [module, imports], new.target);
    if (counted) host.end_instance(apply(getExports, instance, []));
    return instance;
  }

  for (const [name, wrapper, native] of [
    ['Memory', Memory, NativeMemory],
    ['Instance', Instance, NativeInstance],
  ]) {
    wrapper.prototype = native.prototype;
    native.prototype.constructor = wrapper;
    WebAssembly[name] = wrapper;
  }

  // The native one settles from a task the host never runs.
  WebAssembly.compile = async (source) => new Module(source);
  WebAssembly.instantiate = async (source, imports) => {
    if (source instanceof Module) return new Instance(source, imports);
    const module = new Module(source);
    return { module, instance: new Instance(module, imports) };
  };
}

const RESOURCES_SET = new Set(globalThis.RESOURCES_ALL);
const BODYPARTS_SET = new Set(globalThis.BODYPARTS_ALL);
const CONSTRUCTIBLE_SET = new Set(Object.keys(globalThis.CONSTRUCTION_COST));
// A bot may overwrite the globals, or what is in them.
const {
  TOP, TOP_RIGHT, RIGHT, BOTTOM_RIGHT, BOTTOM, BOTTOM_LEFT, LEFT, TOP_LEFT, TERRAIN_MASK_WALL, TERRAIN_MASK_SWAMP,
  FIND_EXIT_TOP, FIND_EXIT_RIGHT, FIND_EXIT_BOTTOM, FIND_EXIT_LEFT, FIND_EXIT,
  CARRY_CAPACITY, CREEP_LIFE_TIME, DEPOSIT_EXHAUST_MULTIPLY, DEPOSIT_EXHAUST_POW, FLAGS_LIMIT, GCL_MULTIPLY, GCL_POW,
  LAB_MINERAL_CAPACITY, MAX_CREEP_SIZE, POWER_CREEP_MAX_LEVEL, POWER_LEVEL_MULTIPLY, POWER_LEVEL_POW,
} = globalThis;
const [BODYPART_COST, COLORS_ALL, CONTROLLER_LEVELS, CONTROLLER_STRUCTURES] = lodash.cloneDeep([
  globalThis.BODYPART_COST, globalThis.COLORS_ALL, globalThis.CONTROLLER_LEVELS, globalThis.CONTROLLER_STRUCTURES,
]);
const MEMORY_SEGMENT_COUNT = 100;
const MEMORY_SEGMENTS_PER_TICK = 10;
const POWER_CREEP_CARRY = 100;

function segmentId(id) {
  const num = Number(id);
  if (!Number.isInteger(num) || num < 0 || num >= MEMORY_SEGMENT_COUNT) throw new Error(`Invalid segment id: ${id}`);
  return num;
}

// Official Screeps prototype class hierarchy (enables `instanceof` & `Creep.prototype.xxx` extensions)
/** The object of this tick, which a subclass gets as a copy of its own type. */
function constructedFrom(found, target) {
  if (found instanceof target) return found;
  const own = Object.getOwnPropertyDescriptors(found);
  // Officially the values are on the prototype of the game class, where a subclass overrides them.
  for (let type = target.prototype; !isPrototypeOf.call(type, found); type = Object.getPrototypeOf(type)) {
    for (const key of Object.getOwnPropertyNames(type)) delete own[key];
  }
  return Object.create(target.prototype, own);
}
class Room {
  constructor(name) {
    const found = globalThis.Game && globalThis.Game.rooms[name];
    if (!found) throw new Error('Could not find a room with name ' + name);
    return constructedFrom(found, new.target);
  }
}
class RoomObject {
  constructor(x, y, roomName, effects) {
    // Official game object classes load the object by id.
    if (arguments.length === 1 && x !== undefined && new.target !== RoomObject) {
      const { Game } = globalThis;
      // A power creep may not be in the world.
      const found = Game
        && (Game.getObjectById(x) || Object.values(Game.powerCreeps).find((creep) => creep.id === x));
      if (!found) throw new Error('Could not find an object with ID ' + x);
      return constructedFrom(found, new.target);
    }
    if (x !== undefined) {
      this.room = globalThis.Game && globalThis.Game.rooms ? globalThis.Game.rooms[roomName] : undefined;
      this.pos = new RoomPosition(x, y, roomName);
      if (effects) {
        const now = globalThis.Game ? globalThis.Game.time : 0;
        this.effects = effects
          .map((i) => ({
            power: i.power,
            effect: i.effect,
            level: i.level,
            ticksRemaining: i.endTime - now,
          }))
          .filter((i) => i.ticksRemaining > 0);
      }
    }
  }
}
class Creep extends RoomObject {}
class PowerCreep extends RoomObject {}
class Flag extends RoomObject {
  constructor(name, color, secondaryColor, roomName, x, y) {
    super(Number(x), Number(y), roomName);
    this.name = name;
    this.color = Number(color);
    this.secondaryColor = Number(secondaryColor || color);
  }
}
class Source extends RoomObject {}
class Mineral extends RoomObject {}
class Deposit extends RoomObject {}
class Resource extends RoomObject {}
class Tombstone extends RoomObject {}
class Ruin extends RoomObject {}
class ConstructionSite extends RoomObject {}
class Nuke extends RoomObject {}
class Structure extends RoomObject {}
class OwnedStructure extends Structure {}
class StructureSpawn extends OwnedStructure {}
class StructureExtension extends OwnedStructure {}
class StructureLink extends OwnedStructure {}
class StructureStorage extends OwnedStructure {}
class StructureTower extends OwnedStructure {}
class StructureObserver extends OwnedStructure {}
class StructurePowerSpawn extends OwnedStructure {}
class StructureExtractor extends OwnedStructure {}
class StructureLab extends OwnedStructure {}
class StructureTerminal extends OwnedStructure {}
class StructureNuker extends OwnedStructure {}
class StructureFactory extends OwnedStructure {}
class StructureController extends OwnedStructure {}
class StructureRampart extends OwnedStructure {}
class StructureInvaderCore extends OwnedStructure {}
class StructureKeeperLair extends OwnedStructure {}
class StructurePowerBank extends OwnedStructure {}
class StructureRoad extends Structure {}
class StructureWall extends Structure {}
class StructureContainer extends Structure {}
class StructurePortal extends Structure {}
class StructureTerminalNode extends Structure {}

// Symbols, because `defineProperty` is slow and a plain field would show in `Object.keys`.
const STORE_OBJECT = Symbol('object');
const POS_X = Symbol('x');
const POS_Y = Symbol('y');
const POS_ROOM = Symbol('roomName');

function sumValues(o) {
  let sum = 0;
  for (const k in o) sum += o[k];
  return sum;
}

function storeCapacityFor(object, res) {
  return (object.storeCapacityResource && object.storeCapacityResource[res])
    || Math.max(0, (object.storeCapacity || 0) - sumValues(object.storeCapacityResource));
}

// engine game/store.js, over the `store`/`storeCapacity`/`storeCapacityResource` of an official object.
class Store {
  constructor(object) {
    Object.assign(this, object.store);
    this[STORE_OBJECT] = object;
  }
  // Official methods are read-only properties of each store, and work without it.
  get getCapacity() {
    const object = this[STORE_OBJECT];
    return (res) => {
      if (!res) return object.storeCapacityResource ? null : object.storeCapacity || null;
      return storeCapacityFor(object, res) || null;
    };
  }
  set getCapacity(_) {}
  get getUsedCapacity() {
    const object = this[STORE_OBJECT];
    return (res) => {
      const isRefused = !!object.storeCapacityResource && storeCapacityFor(object, res) === 0;
      if (!res) return isRefused ? null : sumValues(object.store);
      return object.store[res] || (isRefused ? null : 0);
    };
  }
  set getUsedCapacity(_) {}
  get getFreeCapacity() {
    const object = this[STORE_OBJECT];
    return (res) => {
      if (storeCapacityFor(object, res) === 0) return null;
      if (!object.storeCapacity) return this.getCapacity(res) - this.getUsedCapacity(res);
      const capacity = this.getCapacity(res);
      if (!capacity) return null;
      if (object.storeCapacityResource) return capacity - this.getUsedCapacity(res);
      return capacity - sumValues(object.store);
    };
  }
  set getFreeCapacity(_) {}
}
const STORE_HANDLER = {
  get(store, prop) {
    const value = store[prop];
    if (value !== undefined) return value;
    return RESOURCES_SET.has(prop) ? 0 : undefined;
  },
};

Object.assign(globalThis, {
  Room, RoomObject, Creep, PowerCreep, Flag, Source, Mineral, Deposit, Resource,
  Tombstone, Ruin, ConstructionSite, Nuke, Structure, OwnedStructure, Store,
  StructureSpawn, StructureExtension, StructureLink, StructureStorage, StructureTower,
  StructureObserver, StructurePowerSpawn, StructureExtractor, StructureLab, StructureTerminal,
  StructureNuker, StructureFactory, StructureController, StructureRampart, StructureInvaderCore,
  StructureKeeperLair, StructurePowerBank, StructureRoad, StructureWall, StructureContainer,
  StructurePortal, StructureTerminalNode,
  Spawn: StructureSpawn,
  Energy: Resource,
});

const STRUCTURE_PROTOTYPES = {
  spawn: StructureSpawn.prototype,
  extension: StructureExtension.prototype,
  link: StructureLink.prototype,
  storage: StructureStorage.prototype,
  tower: StructureTower.prototype,
  observer: StructureObserver.prototype,
  powerSpawn: StructurePowerSpawn.prototype,
  extractor: StructureExtractor.prototype,
  lab: StructureLab.prototype,
  terminal: StructureTerminal.prototype,
  nuker: StructureNuker.prototype,
  factory: StructureFactory.prototype,
  controller: StructureController.prototype,
  rampart: StructureRampart.prototype,
  invaderCore: StructureInvaderCore.prototype,
  keeperLair: StructureKeeperLair.prototype,
  powerBank: StructurePowerBank.prototype,
  road: StructureRoad.prototype,
  constructedWall: StructureWall.prototype,
  container: StructureContainer.prototype,
  portal: StructurePortal.prototype,
  terminalNode: StructureTerminalNode.prototype,
};

const DIR_TO_ENUM = {
  1: 'Top',
  2: 'TopRight',
  3: 'Right',
  4: 'BottomRight',
  5: 'Bottom',
  6: 'BottomLeft',
  7: 'Left',
  8: 'TopLeft',
};
const ENUM_TO_DIR = Object.fromEntries(Object.entries(DIR_TO_ENUM).map(([k, v]) => [v, Number(k)]));
let __usernames = Object.create(null);
function usernameOf(uid) {
  if (uid == null) return undefined;
  const key = String(uid);
  if (__usernames[key]) return __usernames[key];
  if (uid === 2) return 'Invader';
  if (uid === 3) return 'Source Keeper';
  return key;
}

// Targets named by the intent being built; checked once the result is known.
let pendingTargets = [];

function submitIntent(roomName, intentObj) {
  const targets = pendingTargets;
  pendingTargets = [];
  const code = host.submit_intent(roomName, JSON.stringify(intentObj));
  if (code === ERR_INVALID_TARGET) targets.forEach(assertTargetObject);
  return code;
}

function isObject(v) {
  return v !== null && (typeof v === 'object' || typeof v === 'function');
}

// engine game.js `register.assertTargetObject`.
function assertTargetObject(obj) {
  if (obj && lodash.isPlainObject(obj) && typeof obj.id === 'string' && obj.id.length === 24) {
    throw new Error("It seems you're trying to use a serialized game object stored in Memory which is not allowed. Please use `Game.getObjectById` to retrieve a live object reference instead.");
  }
}

// engine utils.js `fetchXYArguments`: positions must be live `RoomPosition`s.
function fetchXYArguments(first, second) {
  let x;
  let y;
  let roomName;
  if (typeof second !== 'number') {
    if (!isObject(first)) return [undefined, undefined, undefined];
    if (first instanceof RoomPosition) {
      x = first.x;
      y = first.y;
      roomName = first.roomName;
    }
    if (first.pos && first.pos instanceof RoomPosition) {
      x = first.pos.x;
      y = first.pos.y;
      roomName = first.pos.roomName;
    }
  } else {
    x = first;
    y = second;
  }
  if (Number.isNaN(x)) x = undefined;
  if (Number.isNaN(y)) y = undefined;
  return [x, y, roomName];
}

function encodePos(x, y) {
  const xi = Math.trunc(x);
  const yi = Math.trunc(y);
  if (!Number.isFinite(xi) || !Number.isFinite(yi) || xi < 0 || xi > 49 || yi < 0 || yi > 49) {
    return null;
  }
  return yi * 50 + xi;
}

function getOfficialDirection(dx, dy) {
  const adx = Math.abs(dx);
  const ady = Math.abs(dy);
  if (adx > ady * 2) return dx > 0 ? RIGHT : LEFT;
  if (ady > adx * 2) return dy > 0 ? BOTTOM : TOP;
  if (dx > 0 && dy > 0) return BOTTOM_RIGHT;
  if (dx > 0 && dy < 0) return TOP_RIGHT;
  if (dx < 0 && dy > 0) return BOTTOM_LEFT;
  if (dx < 0 && dy < 0) return TOP_LEFT;
  return undefined;
}

// engine `memory` accessors: a missing or falsy entry is replaced with `{}`.
function definePrototypeMemory(proto, bucket, label, enforceOwner) {
  const memoryBucket = () => {
    const mem = globalThis.Memory;
    if (mem[bucket] === undefined || mem[bucket] === 'undefined') mem[bucket] = {};
    return isObject(mem[bucket]) ? mem[bucket] : undefined;
  };
  Object.defineProperty(proto, 'memory', {
    enumerable: false,
    get() {
      if (enforceOwner && !this.my) return undefined;
      const b = memoryBucket();
      if (!b) return undefined;
      b[this.name] = b[this.name] || {};
      return b[this.name];
    },
    set(val) {
      if (enforceOwner && !this.my) throw new Error(`Could not set other player's ${label} memory`);
      const b = memoryBucket();
      if (!b) throw new Error(`Could not set ${label} memory`);
      b[this.name] = val;
    },
  });
}

function hydrateEffects(rawEffects, id) {
  const list = rawEffects && rawEffects[id];
  if (!Array.isArray(list)) return undefined;
  const now = globalThis.Game.time;
  return list
    .filter((e) => e.end_time > now)
    .map((e) => ({
      power: e.id < 1000 ? e.id : undefined,
      effect: e.id,
      level: e.level,
      ticksRemaining: e.end_time - now,
    }));
}

function toJSONGameObject() {
  const result = {};
  for (const k in this) {
    if (k[0] === '_' || k === 'toJSON' || k === 'toString' || typeof this[k] === 'function') {
      continue;
    }
    result[k] = this[k];
  }
  return result;
}
RoomObject.prototype.toJSON = toJSONGameObject;

function toUintOpt(v) {
  if (v === undefined || v === null) return null;
  const n = Number(v);
  if (!Number.isFinite(n) || n < 0) return -1;
  return Math.floor(n);
}

let __defaultCostMatrixCache = Object.create(null);

const INDESTRUCTIBLE_OBSTACLES = new Set([
  'controller', 'nuker', 'factory', 'invaderCore', 'portal',
]);
const WALKABLE_STRUCTS = new Set(['road', 'container', 'rampart']);

function buildDefaultCostMatrix(roomName, opts) {
  const ignoreRoads = !!(opts && opts.ignoreRoads);
  const ignoreDestructible = !!(opts && opts.ignoreDestructibleStructures);
  const ignoreCreeps = !!(opts && opts.ignoreCreeps);
  const cacheKey = `${roomName}:${ignoreRoads ? 1 : 0}:${ignoreDestructible ? 1 : 0}:${ignoreCreeps ? 1 : 0}`;
  const cached = __defaultCostMatrixCache[cacheKey];
  if (cached) return cached.clone();
  const cm = new CostMatrix();
  const room = globalThis.Game && globalThis.Game.rooms && globalThis.Game.rooms[roomName];
  if (!room) return cm;
  const mySafeMode = !!(room.controller && room.controller.my && room.controller.safeMode);
  for (const s of room.find(FIND_SOURCES)) cm.set(s.pos.x, s.pos.y, 255);
  for (const m of room.find(FIND_MINERALS)) cm.set(m.pos.x, m.pos.y, 255);
  for (const d of room.find(FIND_DEPOSITS)) cm.set(d.pos.x, d.pos.y, 255);
  for (const s of room.find(FIND_STRUCTURES)) {
    if (s.structureType === STRUCTURE_ROAD) {
      if (!ignoreRoads && cm.get(s.pos.x, s.pos.y) === 0) cm.set(s.pos.x, s.pos.y, 1);
    } else if (s.structureType === STRUCTURE_RAMPART) {
      if (!ignoreDestructible && !s.my && !s.isPublic) cm.set(s.pos.x, s.pos.y, 255);
    } else if (s.structureType === STRUCTURE_PORTAL) {
      cm.set(s.pos.x, s.pos.y, 255);
    } else if (
      s.structureType !== STRUCTURE_CONTAINER
      && s.structureType !== STRUCTURE_KEEPER_LAIR
      && s.structureType !== STRUCTURE_EXTRACTOR
      && s.structureType !== STRUCTURE_TERMINAL_NODE
    ) {
      if (!ignoreDestructible || INDESTRUCTIBLE_OBSTACLES.has(s.structureType)) {
        cm.set(s.pos.x, s.pos.y, 255);
      }
    }
  }
  if (!ignoreDestructible) {
    for (const si of room.find(FIND_MY_CONSTRUCTION_SITES)) {
      if (!WALKABLE_STRUCTS.has(si.structureType) && si.structureType !== STRUCTURE_EXTRACTOR) {
        cm.set(si.pos.x, si.pos.y, 255);
      }
    }
  }
  if (!ignoreCreeps) {
    for (const c of room.find(FIND_CREEPS)) {
      if (!mySafeMode || c.my) cm.set(c.pos.x, c.pos.y, 255);
    }
    for (const pc of room.find(FIND_POWER_CREEPS)) {
      if (!mySafeMode || pc.my) cm.set(pc.pos.x, pc.pos.y, 255);
    }
  }
  __defaultCostMatrixCache[cacheKey] = cm;
  return cm.clone();
}

// engine rooms.js `RoomPosition`: only NaN and out-of-range values throw; the rest go through ToInt32.
function validateCoord(v, label) {
  if (v < 0 || v > 49 || v !== v) throw new Error(label);
  return v | 0;
}

// The packed position spans W127..E128 and N127..S128.
const __validRoomNames = new Set();
function validateRoomName(rn, label) {
  if (__validRoomNames.has(rn)) return rn;
  const s = String(rn);
  const m = /^([WE])(\d+)([NS])(\d+)$/.exec(s);
  const inWorld = m && Number(m[2]) <= (m[1] === 'W' ? 127 : 128) && Number(m[4]) <= (m[3] === 'N' ? 127 : 128);
  if (s !== 'sim' && !inWorld) throw new Error(label);
  __validRoomNames.add(s);
  return s;
}

class RoomPosition {
  constructor(x, y, roomName) {
    const rn = validateRoomName(roomName, 'Invalid arguments in RoomPosition constructor');
    this[POS_X] = validateCoord(x, 'Invalid arguments in RoomPosition constructor');
    this[POS_Y] = validateCoord(y, 'Invalid arguments in RoomPosition constructor');
    this[POS_ROOM] = rn;
  }
  toJSON() {
    return Object.assign({ x: this[POS_X], y: this[POS_Y], roomName: this[POS_ROOM] }, this);
  }
  toString() {
    return `[room ${this.roomName} pos ${this.x},${this.y}]`;
  }
  getRangeTo(first, second) {
    const [x, y, roomName] = fetchXYArguments(first, second);
    if (roomName && roomName !== this.roomName) return Infinity;
    return Math.max(Math.abs(this.x - x), Math.abs(this.y - y));
  }
  inRangeTo(first, second, third) {
    let x = first;
    let y = second;
    let range = third;
    let roomName = this.roomName;
    if (third === undefined) {
      const pos = first.pos ? first.pos : first;
      x = pos.x;
      y = pos.y;
      roomName = pos.roomName;
      range = second;
    }
    return Math.abs(x - this.x) <= range && Math.abs(y - this.y) <= range && roomName === this.roomName;
  }
  isNearTo(first, second) {
    const [x, y, roomName] = fetchXYArguments(first, second);
    return Math.abs(x - this.x) <= 1 && Math.abs(y - this.y) <= 1 && (!roomName || roomName === this.roomName);
  }
  isEqualTo(first, second) {
    // Official reads `first.__packedPos` before anything else.
    if (first === undefined || first === null) throw new TypeError(`Cannot read properties of ${first}`);
    if (first instanceof RoomPosition) {
      return first.x === this.x && first.y === this.y && first.roomName === this.roomName;
    }
    const [x, y, roomName] = fetchXYArguments(first, second);
    return x == this.x && y == this.y && (!roomName || roomName === this.roomName);
  }
  getDirectionTo(first, second) {
    const [x, y, roomName] = fetchXYArguments(first, second);
    if (!roomName || roomName === this.roomName) {
      return getOfficialDirection(x - this.x, y - this.y);
    }
    const a = parseRoomXY(this.roomName);
    const b = parseRoomXY(roomName);
    if (!a || !b) return undefined;
    return getOfficialDirection(b[0] * 50 + x - (a[0] * 50 + this.x), b[1] * 50 + y - (a[1] * 50 + this.y));
  }
  _requireRoom() {
    const room = globalThis.Game && globalThis.Game.rooms && globalThis.Game.rooms[this.roomName];
    if (!room) throw new Error(`Could not access room ${this.roomName}`);
    return room;
  }
  findClosestByRange(objects, opts) {
    const room = this._requireRoom();
    const list = Array.isArray(objects)
      ? (opts && opts.filter ? lodash.filter(objects, opts.filter) : objects)
      : room.find(objects, opts);
    let best = null;
    let bestD = Infinity;
    for (const o of list) {
      const d = this.getRangeTo(o);
      if (d < bestD) {
        bestD = d;
        best = o;
      }
    }
    return best;
  }
  findClosestByPath(objects, opts) {
    const room = this._requireRoom();
    if (objects === undefined || objects === null) return null;
    const list = Array.isArray(objects)
      ? (opts && opts.filter ? lodash.filter(objects, opts.filter) : objects)
      : room.find(objects, opts);
    if (!list.length) return null;
    const onSquare = list.find((o) => this.isEqualTo(o));
    if (onSquare) return onSquare;
    const goals = list.map((o) => ({ pos: o.pos || o, range: 1 }));
    const searchOpts = {
      plainCost: opts && opts.ignoreRoads ? 1 : 2,
      swampCost: opts && opts.ignoreRoads ? 5 : 10,
      maxOps: opts && opts.maxOps !== undefined ? opts.maxOps : 2000,
      maxRooms: 1,
      roomCallback: (rn) => {
        let cm = buildDefaultCostMatrix(rn, opts);
        if (opts && typeof opts.costCallback === 'function') {
          const ret = opts.costCallback(rn, cm);
          if (ret instanceof CostMatrix) cm = ret;
        }
        return cm;
      },
    };
    const res = globalThis.PathFinder.search(this, goals, searchOpts);
    const endPos = res.path.length ? res.path[res.path.length - 1] : this;
    let result = null;
    for (const obj of list) {
      if (endPos.isNearTo(obj)) result = obj;
    }
    return result;
  }
  findInRange(objects, range, opts) {
    const room = this._requireRoom();
    const list = Array.isArray(objects)
      ? (opts && opts.filter ? lodash.filter(objects, opts.filter) : objects)
      : room.find(objects, opts);
    return list.filter((o) => this.inRangeTo(o, range));
  }
  findPathTo(first, second, third) {
    const [x, y, roomName] = fetchXYArguments(first, second);
    let opts = isObject(second) ? lodash.clone(second) : third;
    opts = opts || {};
    const room = this._requireRoom();
    return room.findPath(this, new RoomPosition(x, y, roomName || this.roomName), opts);
  }
  look() {
    return this._requireRoom().lookAt(this);
  }
  lookFor(type) {
    if (type === LOOK_TERRAIN) {
      const v = new RoomTerrain(this.roomName).get(this.x, this.y);
      return [v === 1 ? 'wall' : v === 2 ? 'swamp' : 'plain'];
    }
    return this._requireRoom().lookForAt(type, this);
  }
  createConstructionSite(structureType, name) {
    return this._requireRoom().createConstructionSite(this.x, this.y, structureType, name);
  }
  createFlag(name, color, secondaryColor) {
    return this._requireRoom().createFlag(this, name, color, secondaryColor);
  }
}
Object.defineProperties(RoomPosition.prototype, {
  x: {
    get() { return this[POS_X]; },
    set(v) { this[POS_X] = validateCoord(v, 'Invalid coordinate'); },
    enumerable: true,
  },
  y: {
    get() { return this[POS_Y]; },
    set(v) { this[POS_Y] = validateCoord(v, 'Invalid coordinate'); },
    enumerable: true,
  },
  roomName: {
    get() { return this[POS_ROOM]; },
    set(v) { this[POS_ROOM] = validateRoomName(v, 'Invalid roomName'); },
    enumerable: true,
  },
  // engine rooms.js packing; screeps-game-api builds positions as `Object.create` + this setter.
  __packedPos: {
    get() {
      const [rx, ry] = this[POS_ROOM] === 'sim' ? [-128, -128] : roomNameToXY(this[POS_ROOM]);
      return (rx + 128) << 24 | (ry + 128) << 16 | this[POS_X] << 8 | this[POS_Y];
    },
    set(v) {
      const room = v >>> 16;
      this[POS_X] = v >> 8 & 0xff;
      this[POS_Y] = v & 0xff;
      this[POS_ROOM] = room === 0 ? 'sim' : roomNameFromXY((v >>> 24) - 128, (room & 0xff) - 128);
    },
    configurable: true,
  },
});
globalThis.RoomPosition = RoomPosition;

function makeStore(raw, isLab) {
  const held = {};
  if (raw && Array.isArray(raw.held)) {
    for (const [res, amt] of raw.held) {
      if (amt > 0) held[res] = amt;
    }
  }
  const capMode = (raw && raw.capacity) || { General: 0 };
  const object = { store: held };
  if (typeof capMode.General === 'number') {
    object.storeCapacity = capMode.General;
  } else {
    const perRes = capMode.PerResource || (capMode.Hybrid && capMode.Hybrid.per_resource) || [];
    object.storeCapacityResource = Object.fromEntries(perRes);
    if (capMode.Hybrid) object.storeCapacity = capMode.Hybrid.total;
  }
  // A lab holding a mineral caps that mineral instead of its total (processor/intents/labs).
  const mineral = isLab ? Object.keys(held).find((k) => k !== RESOURCE_ENERGY) : undefined;
  if (mineral) {
    object.storeCapacityResource[mineral] = LAB_MINERAL_CAPACITY;
    delete object.storeCapacity;
  }
  return new Proxy(new Store(object), STORE_HANDLER);
}

function posFromPacked(packed, roomName) {
  return new RoomPosition(packed % 50, Math.floor(packed / 50), roomName);
}

class CostMatrix {
  constructor() {
    this._bits = new Uint8Array(2500);
  }
  set(x, y, cost) {
    // `Math.min` and `Math.max` take four times as long here.
    this._bits[(x | 0) * 50 + (y | 0)] = cost > 255 ? 255 : cost > 0 ? cost : 0;
  }
  get(x, y) {
    return this._bits[(x | 0) * 50 + (y | 0)];
  }
  clone() {
    const next = new CostMatrix();
    next._bits = new Uint8Array(this._bits);
    return next;
  }
  serialize() {
    return Array.from(new Uint32Array(this._bits.buffer));
  }
  static deserialize(data) {
    const cm = new CostMatrix();
    cm._bits = new Uint8Array(new Uint32Array(data).buffer);
    return cm;
  }
}

const __pathRooms = new Map();
// Driver path-finder.js `toWorldPosition`: the native world spans W127..E127.
function pathFinderRoom(name) {
  const m = /^([WE])([0-9]+)([NS])([0-9]+)$/.exec(name);
  if (!m || Number(m[2]) > 127 || Number(m[4]) > 127) throw new Error('Invalid room name');
  const corner = [(m[1] === 'W' ? -m[2] - 1 : +m[2]) * 50, (m[3] === 'N' ? -m[4] - 1 : +m[4]) * 50];
  __pathRooms.set(m[0], corner);
  return corner;
}

function pushWorldPos(out, rp) {
  const x = rp.x | 0;
  const y = rp.y | 0;
  if (!(x >= 0 && x < 50 && y >= 0 && y < 50)) throw new Error('Invalid room position');
  const { roomName } = rp;
  const corner = __pathRooms.get(roomName) || pathFinderRoom(roomName);
  out.push(corner[0] + x, corner[1] + y);
}

globalThis.PathFinder = {
  CostMatrix,
  use() {},
  search(origin, goals, opts) {
    if (!goals || (Array.isArray(goals) && goals.length === 0)) {
      return { path: [], ops: 0 };
    }
    const o = opts || {};
    const req = [];
    // Rust coerces the options as the driver does.
    req.push(+o.plainCost, +o.swampCost, o.flee ? 1 : 0, +o.maxOps, +o.maxRooms, +o.maxCost, o.heuristicWeight ? Math.max(1, o.heuristicWeight) : 0);
    for (const g of Array.isArray(goals) ? goals : [goals]) {
      const bare = g.x !== undefined && g.y !== undefined && g.roomName !== undefined;
      pushWorldPos(req, bare ? g : g.pos);
      req.push(bare ? 0 : +g.range);
    }
    pushWorldPos(req, origin);
    const cb = o.roomCallback;
    const res = host.pathfind(new Float64Array(req), typeof cb !== 'function' ? undefined : (x, y) => {
      const ret = cb(roomNameFromXY(x, y));
      return ret && ret._bits;
    });
    const path = [];
    let room;
    let rx;
    let ry;
    for (let i = 3; i < res.length; i += 2) {
      const x = Math.floor(res[i] / 50);
      const y = Math.floor(res[i + 1] / 50);
      if (x !== rx || y !== ry) room = roomNameFromXY(rx = x, ry = y);
      path.push(new RoomPosition(res[i] - x * 50, res[i + 1] - y * 50, room));
    }
    return { path, ops: res[0], cost: res[1], incomplete: res[2] === 1 };
  },
};

function actorMoveByPath(actor, path) {
  if (typeof path === 'string') path = Room.deserializePath(path);
  else if (!Array.isArray(path)) return ERR_INVALID_ARGS;
  if (!path.length) return ERR_NOT_FOUND;
  if (path[0] instanceof RoomPosition) {
    const idx = path.findIndex((p) => p.isEqualTo(actor.pos));
    const next = idx >= 0 ? path[idx + 1] : path[0];
    if (!next) return ERR_NOT_FOUND;
    if (idx < 0 && !actor.pos.isNearTo(next)) return ERR_NOT_FOUND;
    return actor.move(actor.pos.getDirectionTo(next));
  }
  const step = path.find(
    (s) =>
      (!s.roomName || s.roomName === actor.pos.roomName)
      && s.x - s.dx === actor.pos.x
      && s.y - s.dy === actor.pos.y,
  );
  if (!step) return ERR_NOT_FOUND;
  return actor.move(step.direction);
}

// engine creeps.js `moveTo`: path search through `findPathTo`, reused from `memory._move`.
function actorMoveTo(actor, firstArg, secondArg, thirdArg) {
  let visualized = false;
  if (!actor.my) return ERR_NOT_OWNER;
  if (actor.spawning) return ERR_BUSY;
  const opts = (isObject(firstArg) ? lodash.clone(secondArg) : thirdArg) || {};
  if (actor.fatigue > 0 && !opts.visualizePathStyle) return ERR_TIRED;
  if (actor instanceof Creep && actor.getActiveBodyparts(MOVE) === 0) return ERR_NO_BODYPART;
  const [x, y, rn] = fetchXYArguments(firstArg, secondArg);
  const roomName = rn || actor.pos.roomName;
  if (x === undefined || y === undefined) {
    assertTargetObject(firstArg);
    return ERR_INVALID_TARGET;
  }
  const targetPos = new RoomPosition(x, y, roomName);
  if (opts.reusePath === undefined) opts.reusePath = 5;
  if (opts.serializeMemory === undefined) opts.serializeMemory = true;
  if (opts.visualizePathStyle) {
    lodash.defaults(opts.visualizePathStyle, { fill: 'transparent', stroke: '#fff', lineStyle: 'dashed', strokeWidth: 0.15, opacity: 0.1 });
  }
  if (x == actor.pos.x && y == actor.pos.y && roomName == actor.pos.roomName) return OK;

  const mem = opts.reusePath && isObject(actor.memory) ? actor.memory : null;
  if (mem && mem._move) {
    const mv = mem._move;
    if (globalThis.Game.time > mv.time + parseInt(opts.reusePath, 10) || mv.room != actor.pos.roomName) {
      delete mem._move;
    } else if (mv.dest.room == roomName && mv.dest.x == x && mv.dest.y == y) {
      const path = typeof mv.path === 'string' ? Room.deserializePath(mv.path) : mv.path;
      const idx = lodash.findIndex(path, { x: actor.pos.x, y: actor.pos.y });
      if (idx !== -1) {
        path.splice(0, idx + 1);
        mv.path = opts.serializeMemory ? Room.serializePath(path) : path;
      }
      if (path.length === 0) return actor.pos.isNearTo(targetPos) ? OK : ERR_NO_PATH;
      if (opts.visualizePathStyle) {
        actor.room.visual.poly(path, opts.visualizePathStyle);
        visualized = true;
      }
      if (actor.moveByPath(path) === OK) return OK;
    }
  }
  if (opts.noPathFinding) return ERR_NOT_FOUND;

  const path = actor.pos.findPathTo(targetPos, opts);
  if (mem) {
    mem._move = {
      dest: { x, y, room: roomName },
      time: globalThis.Game.time,
      path: opts.serializeMemory ? Room.serializePath(path) : lodash.clone(path),
      room: actor.pos.roomName,
    };
  }
  if (path.length === 0) return ERR_NO_PATH;
  if (opts.visualizePathStyle && !visualized) actor.room.visual.poly(path, opts.visualizePathStyle);
  return actor.move(path[0].direction);
}

// A missing target resolves to an id no object has, so the Rust validator
// reports ERR_INVALID_TARGET at its official position after earlier checks.
const MISSING_TARGET_ID = '0';
function targetId(t) {
  pendingTargets.push(t);
  return t instanceof RoomObject && t.id ? String(t.id) : MISSING_TARGET_ID;
}

// Official queues a negative drop as it is and returns OK; its processor then drops nothing.
function submitDrop(roomName, intentOf, resource, amount) {
  if (amount !== undefined && amount !== null && Number(amount) < 0) {
    const all = JSON.stringify(intentOf({ Drop: { resource, amount: null } }));
    const code = host.check_intent(roomName, all);
    if (code === OK) host.charge_intent();
    return code;
  }
  return submitIntent(roomName, intentOf({ Drop: { resource, amount: toUintOpt(amount) } }));
}

function creepAct(creep, action) {
  return submitIntent(creep.room.name, { Creep: { actor: creep.id, action } });
}

function checkCreepActor(c) {
  if (!c.my) return ERR_NOT_OWNER;
  if (c.spawning) return ERR_BUSY;
  return OK;
}

definePrototypeMemory(Creep.prototype, 'creeps', 'creep', true);
Object.assign(Creep.prototype, {
  getActiveBodyparts(type) {
    let n = 0;
    for (let i = 0; i < this.body.length; i++) {
      if (this.body[i].type === type && this.body[i].hits > 0) n++;
    }
    return n;
  },
  notifyWhenAttacked(enabled) {
    const pre = checkCreepActor(this);
    if (pre !== OK) return pre;
    if (typeof enabled !== 'boolean') return ERR_INVALID_ARGS;
    return OK;
  },
  cancelOrder(methodName) {
    return this.room ? host.cancel_order(this.room.name, this.id, String(methodName)) : ERR_NOT_FOUND;
  },
  toString() { return `[creep ${this.name}]`; },
  move(target) {
    const pre = checkCreepActor(this);
    if (pre !== OK) return pre;
    if (target instanceof Creep) return creepAct(this, { MoveToCreep: target.id });
    const d = DIR_TO_ENUM[+target];
    if (d) return creepAct(this, { Move: d });
    // No intent can carry a bad direction; official checks fatigue and MOVE first.
    if (this.fatigue > 0) return ERR_TIRED;
    if (!this.getActiveBodyparts(MOVE)) return ERR_NO_BODYPART;
    return ERR_INVALID_ARGS;
  },
  moveTo(first, second, third) { return actorMoveTo(this, first, second, third); },
  moveByPath(path) { return actorMoveByPath(this, path); },
  pull(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { Pull: targetId(t) }); },
  harvest(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { Harvest: targetId(t) }); },
  attack(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { Attack: targetId(t) }); },
  rangedAttack(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { RangedAttack: targetId(t) }); },
  rangedMassAttack() { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, 'RangedMassAttack'); },
  heal(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { Heal: targetId(t) }); },
  rangedHeal(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { RangedHeal: targetId(t) }); },
  build(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { Build: targetId(t) }); },
  repair(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { Repair: targetId(t) }); },
  dismantle(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { Dismantle: targetId(t) }); },
  claimController(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { ClaimController: targetId(t) }); },
  upgradeController(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { UpgradeController: targetId(t) }); },
  reserveController(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { ReserveController: targetId(t) }); },
  attackController(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { AttackController: targetId(t) }); },
  generateSafeMode(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { GenerateSafeMode: targetId(t) }); },
  signController(t, text) {
    if (this.spawning) return ERR_BUSY;
    return creepAct(this, { SignController: { target: targetId(t), text: String(text) } });
  },
  drop(resource, amount) {
    const p = checkCreepActor(this);
    if (p !== OK) return p;
    return submitDrop(this.room.name, (action) => ({ Creep: { actor: this.id, action } }), resource, amount);
  },
  pickup(t) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { Pickup: targetId(t) }); },
  transfer(t, resource, amount) {
    const p = checkCreepActor(this);
    if (p !== OK) return p;
    if (amount < 0 || !RESOURCES_SET.has(resource)) return ERR_INVALID_ARGS;
    if (t instanceof StructureController && resource === RESOURCE_ENERGY) {
      return this.upgradeController(t);
    }
    return creepAct(this, { Transfer: { target: targetId(t), resource, amount: toUintOpt(amount) } });
  },
  withdraw(t, resource, amount) {
    const p = checkCreepActor(this);
    if (p !== OK) return p;
    return creepAct(this, { Withdraw: { target: targetId(t), resource, amount: toUintOpt(amount) } });
  },
  say(msg, isPublic) { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, { Say: { message: String(msg), is_public: !!isPublic } }); },
  suicide() { const p = checkCreepActor(this); return p !== OK ? p : creepAct(this, 'Suicide'); },
});

Object.assign(Structure.prototype, {
  isActive() {
    if (!this.owner) return true;
    const table = CONTROLLER_STRUCTURES[this.structureType];
    if (!table) return true;
    const ctrl = this.room && this.room.controller;
    if (!ctrl || ctrl.level < 1 || !ctrl.owner || ctrl.owner.username !== this.owner.username) {
      return false;
    }
    let allowed = table[ctrl.level] || 0;
    if (allowed === 0) return false;
    if (table[8] === 1) return allowed !== 0;
    const myDist = Math.max(Math.abs(this.pos.x - ctrl.pos.x), Math.abs(this.pos.y - ctrl.pos.y));
    const structs = (this.room._data && this.room._data.structures) || [];
    let foundSelf = false;
    for (const s of structs) {
      if (s.structureType === this.structureType && s.owner && s.owner.username === this.owner.username) {
        const d = Math.max(Math.abs(s.pos.x - ctrl.pos.x), Math.abs(s.pos.y - ctrl.pos.y));
        if (d < myDist) {
          if (--allowed === 0) return false;
        } else if (!foundSelf && d === myDist) {
          if (s === this) foundSelf = true;
          else if (--allowed === 0) return false;
        }
      }
    }
    return true;
  },
  notifyWhenAttacked(enabled) {
    if (!this.room) return ERR_INVALID_TARGET;
    const ctrl = this.room.controller;
    if (this.my === false || (ctrl && ctrl.owner && !ctrl.my)) return ERR_NOT_OWNER;
    if (typeof enabled !== 'boolean') return ERR_INVALID_ARGS;
    return OK;
  },
  destroy() { return submitIntent(this.room.name, { Room: { DestroyStructure: this.id } }); },
  toString() { return `[structure (${this.structureType}) #${this.id}]`; },
});

function Spawning(spawn, rawSpawning, now) {
  this.name = rawSpawning.name;
  this.needTime = rawSpawning.need_time;
  this.remainingTime = rawSpawning.spawn_time - now;
  this.directions = rawSpawning.directions && rawSpawning.directions.length
    ? rawSpawning.directions.map((d) => ENUM_TO_DIR[d] || d)
    : undefined;
  Object.defineProperty(this, 'spawn', { value: spawn, enumerable: false, configurable: true });
}
Spawning.prototype.cancel = function () {
  return submitIntent(this.spawn.room.name, { Spawn: { actor: this.spawn.id, action: 'CancelSpawning' } });
};
Spawning.prototype.setDirections = function (directions) {
  if (!this.spawn.my) return ERR_NOT_OWNER;
  if (!Array.isArray(directions) || !directions.length) return ERR_INVALID_ARGS;
  const dirs = [];
  const seen = new Set();
  for (const d of directions) {
    const mapped = DIR_TO_ENUM[+d];
    if (!mapped) return ERR_INVALID_ARGS;
    if (!seen.has(mapped)) {
      seen.add(mapped);
      dirs.push(mapped);
    }
  }
  return submitIntent(this.spawn.room.name, { Spawn: { actor: this.spawn.id, action: { SetDirections: dirs } } });
};
StructureSpawn.Spawning = Spawning;

definePrototypeMemory(StructureSpawn.prototype, 'spawns', 'spawn', true);
Object.assign(StructureSpawn.prototype, {
  toString() { return `[spawn ${this.name}]`; },
  spawnCreep(body, name, opts) {
    if (!name || (opts !== undefined && !isObject(opts))) return ERR_INVALID_ARGS;
    name = name.toString();
    if (name.length > 100) return ERR_INVALID_ARGS;
    if (globalThis.Game.creeps[name]) {
      return ERR_NAME_EXISTS;
    }
    let dirs = null;
    if (opts && opts.directions !== undefined) {
      if (!Array.isArray(opts.directions) || !opts.directions.length) return ERR_INVALID_ARGS;
      dirs = [];
      const seenDirs = new Set();
      for (const d of opts.directions) {
        const m = DIR_TO_ENUM[+d];
        if (!m) return ERR_INVALID_ARGS;
        if (!seenDirs.has(m)) {
          seenDirs.add(m);
          dirs.push(m);
        }
      }
    }
    if (!this.my) return ERR_NOT_OWNER;
    if (this.spawning) return ERR_BUSY;
    if (this._off) return ERR_RCL_NOT_ENOUGH;
    if (!Array.isArray(body) || !body.length || body.length > MAX_CREEP_SIZE) {
      return ERR_INVALID_ARGS;
    }
    const mapped = [];
    for (const p of body) {
      if (!BODYPARTS_SET.has(p)) return ERR_INVALID_ARGS;
      mapped.push(p);
    }
    let structs = null;
    if (opts && opts.energyStructures !== undefined) {
      if (!Array.isArray(opts.energyStructures)) return ERR_INVALID_ARGS;
      structs = opts.energyStructures.map((e) => (e && e.id ? e.id : e)).filter((id) => typeof id === 'string');
    }
    if (opts && opts.dryRun) {
      const cost = mapped.reduce((a, p) => a + (BODYPART_COST[p] || 0), 0);
      let avail = this.room.energyAvailable;
      if (opts.energyStructures !== undefined) {
        avail = 0;
        const seen = new Set();
        for (const e of opts.energyStructures) {
          if (
            e && e.id && !seen.has(e.id) && !e._off
            && (e.structureType === STRUCTURE_SPAWN || e.structureType === STRUCTURE_EXTENSION)
            && e.store
          ) {
            seen.add(e.id);
            avail += e.store[RESOURCE_ENERGY] || 0;
          }
        }
      }
      return avail >= cost ? OK : ERR_NOT_ENOUGH_ENERGY;
    }
    const code = submitIntent(this.room.name, {
      Spawn: {
        actor: this.id,
        action: {
          SpawnCreep: { name, body: mapped, directions: dirs, energy_structures: structs },
        },
      },
    });
    if (code === OK) {
      const mem = globalThis.Memory;
      if (mem && typeof mem === 'object') {
        if (mem.creeps === undefined) mem.creeps = {};
        if (mem.creeps && typeof mem.creeps === 'object') {
          mem.creeps[name] = (opts && opts.memory) || mem.creeps[name] || {};
        }
      }
      const placeholder = Object.create(Creep.prototype);
      Object.assign(placeholder, {
        name,
        spawning: true,
        my: true,
        owner: this.owner,
        pos: this.pos,
        room: this.room,
        body: mapped.map((type) => ({ type, hits: 100 })),
        ticksToLive: CREEP_LIFE_TIME,
        hits: mapped.length * 100,
        hitsMax: mapped.length * 100,
        fatigue: 0,
        // On the spawn tick only carryCapacity reflects the body (game/structures.js).
        store: makeStore(null, false),
        carry: { energy: 0 },
        carryCapacity: mapped.filter((p) => p === CARRY).length * CARRY_CAPACITY,
        saying: undefined,
      });
      globalThis.Game.creeps[name] = placeholder;
    }
    return code;
  },
  canCreateCreep(body, name) {
    if (!this.my) return ERR_NOT_OWNER;
    if (this.spawning) return ERR_BUSY;
    if (!Array.isArray(body) || !body.length || body.length > MAX_CREEP_SIZE) return ERR_INVALID_ARGS;
    let cost = 0;
    for (const p of body) {
      if (!BODYPARTS_SET.has(p)) return ERR_INVALID_ARGS;
      cost += BODYPART_COST[p] || 0;
    }
    if (this.room.energyAvailable < cost) return ERR_NOT_ENOUGH_ENERGY;
    if (this._off) return ERR_RCL_NOT_ENOUGH;
    if (name) {
      const s = String(name);
      if (globalThis.Game.creeps[s]) return ERR_NAME_EXISTS;
      if (s.length > 100) return ERR_INVALID_ARGS;
    }
    return OK;
  },
  createCreep(body, name, memory) {
    if (name && typeof name === 'object' && memory === undefined) {
      memory = name;
      name = undefined;
    }
    const can = this.canCreateCreep(body, name);
    if (can !== OK) return can;
    if (!name) {
      const base = `${this.name}_${globalThis.Game.time}_`;
      let seq = 1;
      while (globalThis.Game.creeps[base + seq]) seq++;
      name = base + seq;
    }
    const code = this.spawnCreep(body, name, memory !== undefined ? { memory } : undefined);
    return code === OK ? name : code;
  },
  renewCreep(t) {
    return submitIntent(this.room.name, { Spawn: { actor: this.id, action: { RenewCreep: targetId(t) } } });
  },
  recycleCreep(t) {
    if (!this.my) return ERR_NOT_OWNER;
    return submitIntent(this.room.name, { Spawn: { actor: this.id, action: { RecycleCreep: targetId(t) } } });
  },
});

Object.assign(StructureController.prototype, {
  unclaim() { return submitIntent(this.room.name, { Controller: { actor: this.id, action: 'Unclaim' } }); },
  activateSafeMode() { return submitIntent(this.room.name, { Controller: { actor: this.id, action: 'ActivateSafeMode' } }); },
});
Object.assign(StructureTower.prototype, {
  attack(t) { if (!this.my) return ERR_NOT_OWNER; return submitIntent(this.room.name, { Tower: { actor: this.id, action: { Attack: targetId(t) } } }); },
  heal(t) { if (!this.my) return ERR_NOT_OWNER; return submitIntent(this.room.name, { Tower: { actor: this.id, action: { Heal: targetId(t) } } }); },
  repair(t) { if (!this.my) return ERR_NOT_OWNER; return submitIntent(this.room.name, { Tower: { actor: this.id, action: { Repair: targetId(t) } } }); },
});
Object.assign(StructureLink.prototype, {
  transferEnergy(t, amount) {
    if (amount < 0) return ERR_INVALID_ARGS;
    return submitIntent(this.room.name, { LinkTransfer: { actor: this.id, target: targetId(t), amount: toUintOpt(amount) } });
  },
});
Object.assign(StructureRampart.prototype, {
  setPublic(isPublic) { if (!this.my) return ERR_NOT_OWNER; return submitIntent(this.room.name, { SetPublic: { actor: this.id, is_public: !!isPublic } }); },
});
Object.assign(StructureTerminal.prototype, {
  send(resource, amount, targetRoom, description) {
    if (!this.my) return ERR_NOT_OWNER;
    // Official checks RCL before the room and resource arguments the intent must parse.
    if (!this.isActive()) return ERR_RCL_NOT_ENOUGH;
    // A truthy non-string description becomes an over-long one so Rust rejects it
    // with ERR_INVALID_ARGS after the energy checks, as official does.
    const desc = !description ? null : typeof description === 'string' ? description : 'x'.repeat(101);
    return submitIntent(this.room.name, {
      TerminalSend: {
        actor: this.id,
        resource,
        // Officially any amount but a positive one passes as 0 does here, and sends nothing.
        amount: Number(amount) > 0 ? toUintOpt(amount) : 0,
        target_room: String(targetRoom),
        description: desc,
      },
    });
  },
});
Object.assign(StructureObserver.prototype, {
  observeRoom(targetRoom) { if (!this.my) return ERR_NOT_OWNER; return submitIntent(this.room.name, { ObserveRoom: { actor: this.id, target_room: String(targetRoom) } }); },
});
Object.assign(StructurePowerSpawn.prototype, {
  processPower() { if (!this.my) return ERR_NOT_OWNER; return submitIntent(this.room.name, { ProcessPower: { actor: this.id } }); },
});
Object.assign(StructureNuker.prototype, {
  launchNuke(pos) {
    if (!this.my) return ERR_NOT_OWNER;
    if (!(pos instanceof RoomPosition)) return ERR_INVALID_ARGS;
    const encoded = encodePos(pos.x, pos.y);
    if (encoded === null) return ERR_INVALID_ARGS;
    return submitIntent(this.room.name, { LaunchNuke: { actor: this.id, target_room: pos.roomName, target_pos: encoded } });
  },
});
Object.assign(StructureLab.prototype, {
  runReaction(l1, l2) {
    if (!this.my) return ERR_NOT_OWNER;
    return submitIntent(this.room.name, { Lab: { actor: this.id, action: { RunReaction: { lab1: targetId(l1), lab2: targetId(l2) } } } });
  },
  reverseReaction(l1, l2) {
    if (!this.my) return ERR_NOT_OWNER;
    return submitIntent(this.room.name, { Lab: { actor: this.id, action: { ReverseReaction: { lab1: targetId(l1), lab2: targetId(l2) } } } });
  },
  boostCreep(creep, bodyPartsCount) {
    if (!this.my) return ERR_NOT_OWNER;
    // Past ±MAX_CREEP_SIZE every count acts alike, so the clamp to `i8` keeps official results.
    const n = Number(bodyPartsCount);
    const cnt = bodyPartsCount === undefined || bodyPartsCount === null || Number.isNaN(n)
      ? null : Math.trunc(Math.max(-128, Math.min(127, n)));
    return submitIntent(this.room.name, { Lab: { actor: this.id, action: { BoostCreep: { target: targetId(creep), body_parts_count: cnt } } } });
  },
  unboostCreep(creep) {
    return submitIntent(this.room.name, { Lab: { actor: this.id, action: { UnboostCreep: targetId(creep) } } });
  },
});
Object.assign(StructureFactory.prototype, {
  produce(resource) {
    if (!this.my) return ERR_NOT_OWNER;
    // Unknown names map to a resource with no recipe so ERR_TIRED still wins (official order).
    const res = RESOURCES_SET.has(resource) ? resource : { Custom: 0xffff };
    return submitIntent(this.room.name, { FactoryProduce: { actor: this.id, resource: res } });
  },
});
Object.assign(StructureTerminalNode.prototype, {
  isActive() { return !!this._nodeActive; },
});
Object.assign(ConstructionSite.prototype, {
  remove() {
    const rn = this.room ? this.room.name : this.pos.roomName;
    return submitIntent(rn, { Room: { RemoveConstructionSite: this.id } });
  },
  toString() { return `[construction site (${this.structureType}) #${this.id}]`; },
});
Object.assign(Source.prototype, { toString() { return `[source #${this.id}]`; } });
Object.assign(Mineral.prototype, { toString() { return `[mineral (${this.mineralType}) #${this.id}]`; } });
Object.assign(Deposit.prototype, { toString() { return `[deposit (${this.depositType}) #${this.id}]`; } });
Object.assign(Resource.prototype, { toString() { return `[resource (${this.resourceType}) #${this.id}]`; } });
Object.assign(Tombstone.prototype, { toString() { return `[tombstone #${this.id}]`; } });
Object.assign(Ruin.prototype, { toString() { return `[ruin (${this.structure && this.structure.structureType}) #${this.id}]`; } });
Object.assign(Nuke.prototype, { toString() { return `[nuke #${this.id}]`; } });
Object.defineProperty(Store.prototype, 'toString', {
  value() { return '[store]'; },
  writable: true,
  configurable: true,
  enumerable: false,
});
definePrototypeMemory(Flag.prototype, 'flags', 'flag', false);
Object.assign(Flag.prototype, {
  toString() { return `[flag ${this.name}]`; },
  remove() { return submitGlobalIntent({ Flag: { Remove: { name: this.name } } }); },
  // Official pushes removeFlag + createFlag, so both methods bill two intents.
  setPosition(first, second) {
    const [x, y, roomName] = fetchXYArguments(first, second);
    if (x === undefined || y === undefined) return ERR_INVALID_TARGET;
    const encoded = encodePos(x, y);
    if (encoded === null && Number.isFinite(x) && Number.isFinite(y)) {
      // Official removes the flag, then the create fails its range check: the flag is gone.
      const code = this.remove();
      if (code === OK) host.charge_intent();
      return code;
    }
    if (encoded === null) return ERR_INVALID_TARGET;
    const code = submitGlobalIntent({ Flag: { SetPosition: { name: this.name, room: roomName || this.pos.roomName, pos: encoded } } });
    if (code === OK) host.charge_intent();
    return code;
  },
  setColor(c, sc) {
    if (!COLORS_ALL.includes(c)) return ERR_INVALID_ARGS;
    const secondary = sc || c;
    if (!COLORS_ALL.includes(secondary)) return ERR_INVALID_ARGS;
    const code = submitGlobalIntent({ Flag: { SetColor: { name: this.name, color: COLOR_TO_ENUM[c], secondary_color: COLOR_TO_ENUM[secondary] } } });
    if (code === OK) host.charge_intent();
    return code;
  },
});

const STORE_STRUCTURE_TYPES = new Set([
  'container', 'extension', 'lab', 'link', 'powerSpawn', 'storage', 'terminal', 'tower', 'spawn', 'nuker', 'factory',
]);

function wrapCreep(raw, room, myUserId, rawEffects) {
  const c = Object.create(Creep.prototype);
  const store = makeStore(raw.store, false);
  const body = (raw.body || []).map((p) => {
    const part = { type: p.kind, hits: p.hits };
    if (p.boost != null) part.boost = p.boost;
    return part;
  });
  const eff = hydrateEffects(rawEffects, raw.id);
  Object.assign(c, {
    id: raw.id,
    name: raw.name,
    my: raw.owner === myUserId,
    owner: { username: usernameOf(raw.owner) },
    pos: posFromPacked(raw.pos, room.name),
    room,
    body,
    hits: raw.hits,
    hitsMax: raw.hits_max,
    fatigue: raw.fatigue,
    spawning: raw.spawning,
    store,
    carry: store,
    carryCapacity: store.getCapacity() || 0,
    saying: raw.say && (raw.say.is_public || raw.owner === myUserId) ? raw.say.message : undefined,
    ticksToLive: raw.age_time != null ? raw.age_time - globalThis.Game.time : undefined,
  });
  if (eff) c.effects = eff;
  return c;
}

// The names that are not the official one in upper case.
const STRUCTURE_TYPE_NAMES = {
  InvaderCore: 'invaderCore',
  KeeperLair: 'keeperLair',
  PowerBank: 'powerBank',
  PowerSpawn: 'powerSpawn',
  TerminalNode: 'terminalNode',
};

function structureTypeFromData(data) {
  const name = typeof data === 'string' ? data : Object.keys(data)[0];
  return STRUCTURE_TYPE_NAMES[name] || name.toLowerCase();
}

// Roads, walls and ramparts.
function wrapShort([type, id, pos, hits, hitsMax, decayTime, owner, isPublic], room, myUserId, rawEffects) {
  const s = Object.assign(Object.create(STRUCTURE_PROTOTYPES[type]), {
    id,
    structureType: type,
    my: owner == null ? undefined : owner === myUserId,
    owner: owner == null ? undefined : { username: usernameOf(owner) },
    pos: posFromPacked(pos, room.name),
    room,
    hits,
    hitsMax,
  });
  const eff = hydrateEffects(rawEffects, id);
  if (eff) s.effects = eff;
  if (type === 'rampart') s.isPublic = isPublic;
  const left = decayTime - globalThis.Game.time;
  if (type !== 'constructedWall') s.ticksToDecay = left;
  else if (decayTime != null) s.ticksToLive = Math.max(0, left);
  return s;
}

function wrapStructure(raw, room, myUserId, rawEffects, powerEnabled) {
  const stype = structureTypeFromData(raw.data);
  const s = Object.create(STRUCTURE_PROTOTYPES[stype] || Structure.prototype);
  const hasStore = STORE_STRUCTURE_TYPES.has(stype);
  const store = hasStore || stype === 'powerBank' ? makeStore(raw.store, stype === 'lab') : undefined;
  const now = globalThis.Game.time;
  const hitless = raw.hits === 0 && raw.hits_max === 0;
  const eff = hydrateEffects(rawEffects, raw.id);
  Object.assign(s, {
    id: raw.id,
    structureType: stype,
    my: raw.owner == null ? undefined : raw.owner === myUserId,
    owner: raw.owner != null ? { username: usernameOf(raw.owner) } : undefined,
    pos: posFromPacked(raw.pos, room.name),
    room,
    hits: hitless ? undefined : raw.hits,
    hitsMax: hitless ? undefined : raw.hits_max,
  });
  if (eff) s.effects = eff;
  if (hasStore) s.store = store;
  if (raw.off) Object.defineProperty(s, '_off', { value: true, enumerable: false, configurable: true });
  if (raw.data && raw.data.Spawn) {
    s.name = raw.data.Spawn.name;
    s.energy = store[RESOURCE_ENERGY] || 0;
    s.energyCapacity = store.getCapacity(RESOURCE_ENERGY) || 0;
    s.spawning = raw.data.Spawn.spawning ? new Spawning(s, raw.data.Spawn.spawning, now) : null;
  } else if (raw.data && raw.data.Controller) {
    const c = raw.data.Controller;
    s.level = c.level;
    s.progress = c.level > 0 ? c.progress : undefined;
    s.progressTotal = CONTROLLER_LEVELS[c.level];
    s.ticksToDowngrade = c.downgrade_time ? c.downgrade_time - now : undefined;
    s.safeMode = c.safe_mode != null && c.safe_mode > now ? c.safe_mode - now : undefined;
    s.safeModeAvailable = c.safe_mode_available;
    s.safeModeCooldown = c.safe_mode_cooldown != null && c.safe_mode_cooldown > now ? c.safe_mode_cooldown - now : undefined;
    s.upgradeBlocked = c.upgrade_blocked != null && c.upgrade_blocked > now ? c.upgrade_blocked - now : undefined;
    s.reservation = c.reservation
      ? { username: usernameOf(c.reservation.user), ticksToEnd: c.reservation.end_time - now }
      : undefined;
    s.sign = c.sign
      ? {
          username: usernameOf(c.sign.user),
          text: c.sign.text,
          time: c.sign.time,
          datetime: new Date(c.sign.datetime_ms),
        }
      : undefined;
    s.isPowerEnabled = !!powerEnabled;
  } else if (stype === 'tower') {
    s.energy = store[RESOURCE_ENERGY] || 0;
    s.energyCapacity = store.getCapacity(RESOURCE_ENERGY) || 0;
  } else if (raw.data && raw.data.Link) {
    s.energy = store[RESOURCE_ENERGY] || 0;
    s.energyCapacity = store.getCapacity(RESOURCE_ENERGY) || 0;
    s.cooldown = raw.data.Link.cooldown;
  } else if (raw.data && raw.data.Container) {
    s.ticksToDecay = raw.data.Container.next_decay_time - now;
    s.storeCapacity = store.getCapacity() || 0;
  } else if (stype === 'storage') {
    s.storeCapacity = store.getCapacity() || 0;
  } else if (raw.data && raw.data.Terminal) {
    s.cooldown = Math.max(0, raw.data.Terminal.cooldown_time - now);
    s.storeCapacity = store.getCapacity() || 0;
  } else if (stype === 'powerSpawn') {
    s.energy = store[RESOURCE_ENERGY] || 0;
    s.energyCapacity = store.getCapacity(RESOURCE_ENERGY) || 0;
    s.power = store[RESOURCE_POWER] || 0;
    s.powerCapacity = store.getCapacity(RESOURCE_POWER) || 0;
  } else if (raw.data && raw.data.Nuker) {
    s.cooldown = Math.max(0, raw.data.Nuker.cooldown_time - now);
    s.energy = store[RESOURCE_ENERGY] || 0;
    s.energyCapacity = store.getCapacity(RESOURCE_ENERGY) || 0;
    s.ghodium = store[RESOURCE_GHODIUM] || 0;
    s.ghodiumCapacity = store.getCapacity(RESOURCE_GHODIUM) || 0;
  } else if (raw.data && raw.data.Lab) {
    const heldMineral = (raw.store && Array.isArray(raw.store.held) ? raw.store.held : []).find(
      ([r, a]) => r !== RESOURCE_ENERGY && a > 0,
    );
    s.cooldown = Math.max(0, raw.data.Lab.cooldown_time - now);
    s.mineralType = heldMineral ? heldMineral[0] : undefined;
    s.mineralAmount = heldMineral ? heldMineral[1] : 0;
    s.mineralCapacity = LAB_MINERAL_CAPACITY;
    s.energy = store[RESOURCE_ENERGY] || 0;
    s.energyCapacity = store.getCapacity(RESOURCE_ENERGY) || 0;
  } else if (raw.data && raw.data.Factory) {
    s.level = raw.data.Factory.level > 0 ? raw.data.Factory.level : undefined;
    s.cooldown = Math.max(0, raw.data.Factory.cooldown_time - now);
    s.storeCapacity = store.getCapacity() || 0;
  } else if (raw.data && raw.data.Extractor) {
    s.cooldown = raw.data.Extractor.cooldown || 0;
  } else if (raw.data && raw.data.PowerBank) {
    s.my = false;
    s.owner = { username: 'Power Bank' };
    s.power = store[RESOURCE_POWER] || 0;
    s.ticksToDecay = raw.data.PowerBank.decay_time - now;
  } else if (raw.data && raw.data.Portal) {
    s.destination = posFromPacked(raw.data.Portal.destination_pos, raw.data.Portal.destination_room);
    s.ticksToDecay = raw.data.Portal.decay_time != null ? raw.data.Portal.decay_time - now : undefined;
  } else if (raw.data && raw.data.KeeperLair) {
    s.my = false;
    s.owner = { username: 'Source Keeper' };
    s.ticksToSpawn = raw.data.KeeperLair.next_spawn_time != null ? Math.max(0, raw.data.KeeperLair.next_spawn_time - now) : undefined;
  } else if (raw.data && raw.data.InvaderCore) {
    s.level = raw.data.InvaderCore.level;
    s.ticksToDeploy = raw.data.InvaderCore.deploy_time != null ? Math.max(0, raw.data.InvaderCore.deploy_time - now) : undefined;
    s.spawning = raw.data.InvaderCore.spawning
      ? new StructureSpawn.Spawning(s, raw.data.InvaderCore.spawning, now)
      : null;
  } else if (raw.data && raw.data.TerminalNode) {
    Object.defineProperty(s, '_nodeActive', { value: !!raw.data.TerminalNode.active, enumerable: false, configurable: true });
  } else if (stype === 'extension') {
    s.energy = store[RESOURCE_ENERGY] || 0;
    s.energyCapacity = store.getCapacity(RESOURCE_ENERGY) || 0;
  }
  return s;
}

const ATTACK_TYPE_MAP = {
  Melee: 1, Ranged: 2, RangedMass: 3, Dismantle: 4, HitBack: 5, Nuke: 6,
};
const HEAL_TYPE_MAP = { Melee: 1, Ranged: 2 };

function hydrateEventLog(rawEvents) {
  if (!Array.isArray(rawEvents) || !rawEvents.length) return [];
  const out = [];
  for (const ev of rawEvents) {
    const oid = ev.object_id;
    const k = ev.kind;
    if (k === 'AttackController') {
      out.push({ event: EVENT_ATTACK_CONTROLLER, objectId: oid, data: {} });
    } else if (k && k.Attack) {
      out.push({
        event: EVENT_ATTACK,
        objectId: oid,
        data: {
          targetId: k.Attack.target_id,
          damage: k.Attack.damage,
          attackType: ATTACK_TYPE_MAP[k.Attack.attack_type] || 1,
        },
      });
    } else if (k && k.ObjectDestroyed) {
      const ot = k.ObjectDestroyed.object_type;
      const typeStr = ot === 'Creep' ? 'creep' : (ot && ot.Structure) || 'structure';
      out.push({ event: EVENT_OBJECT_DESTROYED, objectId: oid, data: { type: typeStr } });
    } else if (k && k.Build) {
      const b = k.Build;
      const xy = typeof b.pos === 'number' ? { x: b.pos % 50, y: Math.floor(b.pos / 50) } : { x: 0, y: 0 };
      out.push({
        event: EVENT_BUILD,
        objectId: oid,
        data: {
          targetId: b.target_id,
          amount: b.amount,
          structureType: b.structure_type,
          x: xy.x,
          y: xy.y,
          incomplete: !!b.incomplete,
        },
      });
    } else if (k && k.Harvest) {
      out.push({
        event: EVENT_HARVEST,
        objectId: oid,
        data: { targetId: k.Harvest.target_id, amount: k.Harvest.amount },
      });
    } else if (k && k.Heal) {
      out.push({
        event: EVENT_HEAL,
        objectId: oid,
        data: {
          targetId: k.Heal.target_id,
          amount: k.Heal.amount,
          healType: HEAL_TYPE_MAP[k.Heal.heal_type] || 1,
        },
      });
    } else if (k && k.Repair) {
      out.push({
        event: EVENT_REPAIR,
        objectId: oid,
        data: {
          targetId: k.Repair.target_id,
          amount: k.Repair.amount,
          energySpent: k.Repair.energy_spent,
        },
      });
    } else if (k && k.ReserveController) {
      out.push({
        event: EVENT_RESERVE_CONTROLLER,
        objectId: oid,
        data: { amount: k.ReserveController.amount },
      });
    } else if (k && k.UpgradeController) {
      out.push({
        event: EVENT_UPGRADE_CONTROLLER,
        objectId: oid,
        data: {
          amount: k.UpgradeController.amount,
          energySpent: k.UpgradeController.energy_spent,
        },
      });
    } else if (k && k.Exit) {
      const xy = typeof k.Exit.pos === 'number' ? { x: k.Exit.pos % 50, y: Math.floor(k.Exit.pos / 50) } : { x: 0, y: 0 };
      out.push({
        event: EVENT_EXIT,
        objectId: oid,
        data: { room: k.Exit.room, x: xy.x, y: xy.y },
      });
    } else if (k && k.Power) {
      out.push({
        event: EVENT_POWER,
        objectId: oid,
        data: { power: ENUM_TO_POWER[k.Power.power] || k.Power.power, targetId: k.Power.target_id || undefined },
      });
    } else if (k && k.Transfer) {
      out.push({
        event: EVENT_TRANSFER,
        objectId: oid,
        data: {
          targetId: k.Transfer.target_id,
          resourceType: k.Transfer.resource_type,
          amount: k.Transfer.amount,
        },
      });
    }
  }
  return out;
}

// driver data.js hands game.js a room's other objects before the player's own.
function othersFirst(list, isMine) {
  return list.filter((o) => !isMine(o)).concat(list.filter(isMine));
}

function hydrateRoom(roomName, raw, myUserId, objById) {
  const room = Object.create(Room.prototype);
  const now = globalThis.Game.time;
  const rawEffects = raw.effects || {};
  Object.assign(room, {
    name: roomName,
    controller: undefined,
    storage: undefined,
    terminal: undefined,
    energyAvailable: 0,
    energyCapacityAvailable: 0,
  });
  const sources = (raw.sources || []).map((src) => {
    const o = Object.assign(Object.create(Source.prototype), {
      id: src.id,
      pos: posFromPacked(src.pos, roomName),
      room,
      energy: src.energy,
      energyCapacity: src.energy_capacity,
      ticksToRegeneration: src.next_regeneration_time != null ? Math.max(0, src.next_regeneration_time - now) : undefined,
    });
    const eff = hydrateEffects(rawEffects, src.id);
    if (eff) o.effects = eff;
    objById[o.id] = o;
    return o;
  });
  const structures = (raw.structures || []).map((st) => {
    const o = Array.isArray(st)
      ? wrapShort(st, room, myUserId, rawEffects)
      : wrapStructure(st, room, myUserId, rawEffects, raw.power_enabled);
    objById[o.id] = o;
    if (o.structureType === 'controller') room.controller = o;
    if (o.structureType === 'storage') room.storage = o;
    if (o.structureType === 'terminal') room.terminal = o;
    if (o.my && !st.off && (o.structureType === 'spawn' || o.structureType === 'extension')) {
      room.energyAvailable += o.store.getUsedCapacity(RESOURCE_ENERGY) || 0;
      room.energyCapacityAvailable += o.store.getCapacity(RESOURCE_ENERGY) || 0;
    }
    return o;
  });
  const creeps = (raw.creeps || []).map((cr) => {
    const o = wrapCreep(cr, room, myUserId, rawEffects);
    objById[o.id] = o;
    return o;
  });
  const sites = (raw.sites || []).map((si) => {
    const o = Object.assign(Object.create(ConstructionSite.prototype), {
      id: si.id,
      pos: posFromPacked(si.pos, roomName),
      room,
      my: si.owner === myUserId,
      owner: { username: usernameOf(si.owner) },
      structureType: si.structure_type,
      progress: si.progress,
      progressTotal: si.progress_total,
      name: si.name || undefined,
    });
    objById[o.id] = o;
    return o;
  });
  const resources = (raw.resources || []).map((r) => {
    const o = Object.assign(Object.create(Resource.prototype), {
      id: r.id,
      pos: posFromPacked(r.pos, roomName),
      room,
      resourceType: r.resource_type,
      amount: r.amount,
      energy: r.resource_type === RESOURCE_ENERGY ? r.amount : undefined,
    });
    objById[o.id] = o;
    return o;
  });
  const tombstones = (raw.tombstones || []).map((t) => {
    const tPos = posFromPacked(t.pos, roomName);
    let deadCreep;
    if (t.power_creep) {
      const pc = t.power_creep;
      const pcCap = (pc.level + 1) * POWER_CREEP_CARRY;
      const pcStore = makeStore({ held: [], capacity: { General: pcCap } }, false);
      deadCreep = Object.assign(Object.create(PowerCreep.prototype), {
        id: t.creep_id,
        name: t.creep_name,
        className: pc.class,
        my: t.creep_owner === myUserId,
        owner: { username: usernameOf(t.creep_owner) },
        pos: tPos,
        room,
        level: pc.level,
        hits: 0,
        hitsMax: (pc.level + 1) * 1000,
        ticksToLive: t.creep_ticks_to_live ?? undefined,
        saying: t.creep_saying || undefined,
        powers: hydratePowerMap(pc.powers),
        store: pcStore,
        carry: pcStore,
        carryCapacity: pcCap,
      });
    } else {
      const body = (t.creep_body || []).map((kind) => ({ type: kind, hits: 0 }));
      const cap = body.filter((p) => p.type === CARRY).length * CARRY_CAPACITY;
      const deadStore = makeStore({ held: [], capacity: { General: cap } }, false);
      deadCreep = Object.assign(Object.create(Creep.prototype), {
        id: t.creep_id,
        name: t.creep_name,
        my: t.creep_owner === myUserId,
        owner: { username: usernameOf(t.creep_owner) },
        pos: tPos,
        room,
        spawning: false,
        fatigue: 0,
        hits: 0,
        hitsMax: body.length * 100,
        ticksToLive: t.creep_ticks_to_live ?? undefined,
        saying: t.creep_saying || undefined,
        body,
        store: deadStore,
        carry: deadStore,
        carryCapacity: cap,
      });
    }
    const o = Object.assign(Object.create(Tombstone.prototype), {
      id: t.id,
      pos: tPos,
      room,
      deathTime: t.death_time,
      ticksToDecay: t.decay_time - now,
      creep: deadCreep,
      store: makeStore(t.store, false),
    });
    objById[o.id] = o;
    return o;
  });
  const ruins = (raw.ruins || []).map((r) => {
    const rPos = posFromPacked(r.pos, roomName);
    const deadStruct = Object.assign(
      Object.create(STRUCTURE_PROTOTYPES[r.structure_type] || Structure.prototype),
      {
        id: r.structure_id,
        structureType: r.structure_type,
        my: r.structure_owner == null ? undefined : r.structure_owner === myUserId,
        owner: r.structure_owner != null ? { username: usernameOf(r.structure_owner) } : undefined,
        hits: 0,
        hitsMax: r.structure_hits_max || 0,
        pos: rPos,
        room,
      },
    );
    const o = Object.assign(Object.create(Ruin.prototype), {
      id: r.id,
      pos: rPos,
      room,
      destroyTime: r.destroy_time,
      ticksToDecay: r.decay_time - now,
      structure: deadStruct,
      store: makeStore(r.store, false),
    });
    objById[o.id] = o;
    return o;
  });
  const minerals = (raw.minerals || []).map((m) => {
    const o = Object.assign(Object.create(Mineral.prototype), {
      id: m.id,
      pos: posFromPacked(m.pos, roomName),
      room,
      mineralType: m.mineral_type,
      mineralAmount: m.amount,
      density: m.density,
      ticksToRegeneration: m.next_regeneration_time != null ? Math.max(0, m.next_regeneration_time - now) : undefined,
    });
    const eff = hydrateEffects(rawEffects, m.id);
    if (eff) o.effects = eff;
    objById[o.id] = o;
    return o;
  });
  const deposits = (raw.deposits || []).map((d) => {
    const o = Object.assign(Object.create(Deposit.prototype), {
      id: d.id,
      pos: posFromPacked(d.pos, roomName),
      room,
      depositType: d.deposit_type,
      cooldown: Math.max(0, d.cooldown_time - now),
      lastCooldown: Math.ceil(DEPOSIT_EXHAUST_MULTIPLY * Math.pow(d.harvested || 0, DEPOSIT_EXHAUST_POW)),
      ticksToDecay: d.decay_time - now,
    });
    objById[o.id] = o;
    return o;
  });
  const nukes = (raw.nukes || []).map((n) => {
    const o = Object.assign(Object.create(Nuke.prototype), {
      id: n.id,
      pos: posFromPacked(n.pos, roomName),
      room,
      launchRoomName: n.launch_room,
      timeToLand: Math.max(0, n.land_time - now),
    });
    objById[o.id] = o;
    return o;
  });
  const powerCreeps = (raw.power_creeps || []).map((pc) => {
    const o = wrapRoomPowerCreep(pc, room, myUserId, rawEffects);
    objById[o.id] = o;
    return o;
  });
  room.visual = new RoomVisual(roomName);
  Object.defineProperty(room, '_data', {
    enumerable: false,
    configurable: true,
    value: {
      sources,
      structures: othersFirst(structures, (o) => o.my),
      creeps: othersFirst(creeps, (o) => o.my),
      powerCreeps: othersFirst(powerCreeps, (o) => o.my),
      sites: othersFirst(sites, (o) => o.my),
      resources,
      tombstones: othersFirst(tombstones, (o) => o.creep.my),
      ruins: othersFirst(ruins, (o) => o.structure.my),
      minerals,
      deposits,
      nukes,
      flags: [],
      lookGrids: Object.create(null),
      exits: {},
      events: hydrateEventLog(raw.events),
    },
  });
  return room;
}

function exitPositions(roomName, type) {
  const terrain = terrainOf(roomName);
  const list = [];
  const pushIfOpen = (x, y) => {
    if (!(terrain[y * 50 + x] & TERRAIN_MASK_WALL)) list.push(new RoomPosition(x, y, roomName));
  };
  if (type === FIND_EXIT_TOP || type === FIND_EXIT) for (let x = 0; x < 50; x++) pushIfOpen(x, 0);
  if (type === FIND_EXIT_BOTTOM || type === FIND_EXIT) for (let x = 0; x < 50; x++) pushIfOpen(x, 49);
  if (type === FIND_EXIT_RIGHT || type === FIND_EXIT) for (let y = 0; y < 50; y++) pushIfOpen(49, y);
  if (type === FIND_EXIT_LEFT || type === FIND_EXIT) for (let y = 0; y < 50; y++) pushIfOpen(0, y);
  return list;
}

// engine rooms.js look registers; a plain object so `type in` matches official.
const LOOK_LISTS = {
  creep: 'creeps',
  energy: 'resources',
  resource: 'resources',
  source: 'sources',
  mineral: 'minerals',
  deposit: 'deposits',
  structure: 'structures',
  flag: 'flags',
  constructionSite: 'sites',
  tombstone: 'tombstones',
  ruin: 'ruins',
  nuke: 'nukes',
  powerCreep: 'powerCreeps',
};
const LOOK_ORDER = [
  'creep', 'energy', 'resource', 'source', 'mineral', 'deposit', 'structure', 'flag',
  'constructionSite', 'terrain', 'nuke', 'tombstone', 'ruin', 'powerCreep',
];

function lookList(room, type) {
  return room._data[LOOK_LISTS[type]] || [];
}

function lookGrid(room, type) {
  const cache = room._data.lookGrids;
  if (!(type in cache)) {
    const grid = [];
    for (const o of lookList(room, type)) {
      const i = o.pos.x * 50 + o.pos.y;
      (grid[i] || (grid[i] = [])).push(o);
    }
    cache[type] = grid;
  }
  return cache[type];
}

// engine rooms.js `_lookSpatialRegister`, including its unchecked terrain index.
function lookSpatialAt(room, type, x, y, outArray, withCoords) {
  if (type === 'terrain') {
    const code = terrainOf(room.name)[y * 50 + x];
    const terrain = code & TERRAIN_MASK_WALL ? 'wall' : code & TERRAIN_MASK_SWAMP ? 'swamp' : 'plain';
    if (!outArray) return [terrain];
    const item = { type: 'terrain', terrain };
    if (withCoords) Object.assign(item, { x, y });
    outArray.push(item);
    return undefined;
  }
  if (x < 0 || y < 0 || x > 49 || y > 49) throw new Error('look coords are out of bounds');
  const found = lookGrid(room, type)[x * 50 + y];
  if (!found) return [];
  if (!outArray) return found.slice();
  for (const o of found) {
    const item = { type, [type]: o };
    if (withCoords) Object.assign(item, { x, y });
    outArray.push(item);
  }
  return undefined;
}

// engine rooms.js `_lookAreaMixedRegister`: few objects are scanned directly, else tile by tile.
function lookAreaMixed(room, type, top, left, bottom, right, withType, asArray, result) {
  const objects = type in LOOK_LISTS ? lookList(room, type) : undefined;
  if (type != 'terrain' && objects.length < (bottom - top + 1) * (right - left + 1)) {
    for (const obj of objects) {
      const { x, y, roomName } = obj.pos;
      if (roomName !== room.name || y < top || y > bottom || x < left || x > right) continue;
      if (asArray) {
        result.push(withType ? { x, y, type, [type]: obj } : { x, y, [type]: obj });
      } else if (withType) {
        result[y][x].push({ type, [type]: obj });
      } else {
        (result[y][x] = result[y][x] || []).push(obj);
      }
    }
    return;
  }
  for (let y = top; y <= bottom; y++) {
    for (let x = left; x <= right; x++) {
      if (asArray) lookSpatialAt(room, type, x, y, result, true);
      else if (result[y][x]) lookSpatialAt(room, type, x, y, result[y][x]);
      else result[y][x] = lookSpatialAt(room, type, x, y);
    }
  }
}

definePrototypeMemory(Room.prototype, 'rooms', 'room', false);
Object.assign(Room.prototype, {
  toString() { return `[room ${this.name}]`; },
  toJSON() {
    const result = {};
    for (const k in this) {
      if (
        k[0] === '_'
        || k === 'toJSON'
        || k === 'toString'
        || k === 'controller'
        || k === 'storage'
        || k === 'terminal'
        || typeof this[k] === 'function'
      ) {
        continue;
      }
      result[k] = this[k];
    }
    return result;
  },
  getEventLog(asRaw) {
    const ev = (this._data && this._data.events) || [];
    return asRaw ? JSON.stringify(ev) : ev.slice();
  },
  getTerrain() { return globalThis.Game.map.getRoomTerrain(this.name); },
  getPositionAt(x, y) {
    // Negated as official, so a coordinate no comparison holds for (undefined) gets through.
    if (x < 0 || x > 49 || y < 0 || y > 49) return null;
    return new RoomPosition(x, y, this.name);
  },
  findExitTo(room) {
    return globalThis.Game.map.findExit(this.name, room);
  },
  find(type, opts) {
    const d = this._data || {};
    const roomName = this.name;
    // Officially a key of an object, so a string does too.
    if (typeof type === 'string') type = Number(type);
    let list = [];
    if (type === FIND_EXIT_TOP || type === FIND_EXIT_RIGHT || type === FIND_EXIT_BOTTOM || type === FIND_EXIT_LEFT || type === FIND_EXIT) {
      const exits = d.exits || {};
      exits[type] = exits[type] || exitPositions(roomName, type);
      list = exits[type].slice();
    } else if (type === FIND_SOURCES) list = (d.sources || []).slice();
    else if (type === FIND_SOURCES_ACTIVE) list = (d.sources || []).filter((s) => s.energy > 0);
    else if (type === FIND_CREEPS) list = (d.creeps || []).filter((c) => !c.spawning);
    else if (type === FIND_MY_CREEPS) list = (d.creeps || []).filter((c) => c.my && !c.spawning);
    else if (type === FIND_HOSTILE_CREEPS) list = (d.creeps || []).filter((c) => !c.my && !c.spawning);
    else if (type === FIND_POWER_CREEPS) list = (d.powerCreeps || []).slice();
    else if (type === FIND_MY_POWER_CREEPS) list = (d.powerCreeps || []).filter((c) => c.my);
    else if (type === FIND_HOSTILE_POWER_CREEPS) list = (d.powerCreeps || []).filter((c) => !c.my);
    else if (type === FIND_STRUCTURES) list = (d.structures || []).slice();
    else if (type === FIND_MY_STRUCTURES) list = (d.structures || []).filter((s) => s.my);
    else if (type === FIND_HOSTILE_STRUCTURES) list = (d.structures || []).filter((s) => s.my === false && s.owner);
    else if (type === FIND_MY_SPAWNS) list = (d.structures || []).filter((s) => s.my && s.structureType === 'spawn');
    else if (type === FIND_HOSTILE_SPAWNS) list = (d.structures || []).filter((s) => s.my === false && s.structureType === 'spawn');
    else if (type === FIND_CONSTRUCTION_SITES) list = (d.sites || []).slice();
    else if (type === FIND_MY_CONSTRUCTION_SITES) list = (d.sites || []).filter((s) => s.my);
    else if (type === FIND_HOSTILE_CONSTRUCTION_SITES) list = (d.sites || []).filter((s) => !s.my);
    else if (type === FIND_DROPPED_RESOURCES) list = (d.resources || []).slice();
    else if (type === FIND_TOMBSTONES) list = (d.tombstones || []).slice();
    else if (type === FIND_RUINS) list = (d.ruins || []).slice();
    else if (type === FIND_MINERALS) list = (d.minerals || []).slice();
    else if (type === FIND_DEPOSITS) list = (d.deposits || []).slice();
    else if (type === FIND_NUKES) list = (d.nukes || []).slice();
    else if (type === FIND_FLAGS) list = (d.flags || []).slice();
    if (opts && opts.filter) return lodash.filter(list, opts.filter);
    return list;
  },
  lookAt(first, second) {
    const [x, y] = fetchXYArguments(first, second);
    const result = [];
    for (const type of LOOK_ORDER) lookSpatialAt(this, type, x, y, result);
    return result;
  },
  lookForAt(type, first, second) {
    const [x, y] = fetchXYArguments(first, second);
    if (type != 'terrain' && !(type in LOOK_LISTS)) return ERR_INVALID_ARGS;
    return lookSpatialAt(this, type, x, y);
  },
  lookAtArea(top, left, bottom, right, asArray) {
    const result = asArray ? [] : {};
    if (!asArray) {
      for (let y = top; y <= bottom; y++) {
        result[y] = {};
        for (let x = left; x <= right; x++) result[y][x] = [];
      }
    }
    for (const type of LOOK_ORDER) lookAreaMixed(this, type, top, left, bottom, right, true, asArray, result);
    return result;
  },
  lookForAtArea(type, top, left, bottom, right, asArray) {
    const result = asArray ? [] : {};
    if (!asArray) {
      for (let y = top; y <= bottom; y++) result[y] = {};
    }
    lookAreaMixed(this, type, top, left, bottom, right, false, asArray, result);
    return result;
  },
  findPath(fromPos, toPos, opts) {
    opts = opts || {};
    if (fromPos.roomName != this.name || fromPos.isEqualTo(toPos)) return opts.serialize ? '' : [];
    if (opts.maxOps === undefined && (opts.maxRooms === undefined || opts.maxRooms > 1) && fromPos.roomName != toPos.roomName) {
      opts.maxOps = 20000;
    }
    const searchOpts = {
      roomCallback: (rn) => {
        let cm = buildDefaultCostMatrix(rn, opts);
        if (typeof opts.costCallback === 'function') {
          const ret = opts.costCallback(rn, cm);
          if (ret instanceof CostMatrix) cm = ret;
        }
        return cm;
      },
      maxOps: opts.maxOps,
      maxRooms: opts.maxRooms,
    };
    if (!opts.ignoreRoads) {
      searchOpts.plainCost = 2;
      searchOpts.swampCost = 10;
    }
    if (opts.plainCost) searchOpts.plainCost = opts.plainCost;
    if (opts.swampCost) searchOpts.swampCost = opts.swampCost;
    const ret = globalThis.PathFinder.search(fromPos, { range: Math.max(1, opts.range || 0), pos: toPos }, searchOpts);
    const last = ret.path[ret.path.length - 1];
    if (!opts.range && (last ? last.isNearTo(toPos) && !last.isEqualTo(toPos) : fromPos.isNearTo(toPos))) {
      ret.path.push(toPos);
    }
    let curX = fromPos.x;
    let curY = fromPos.y;
    const out = [];
    for (const pos of ret.path) {
      if (pos.roomName != this.name) break;
      out.push({ x: pos.x, y: pos.y, dx: pos.x - curX, dy: pos.y - curY, direction: getOfficialDirection(pos.x - curX, pos.y - curY) });
      curX = pos.x;
      curY = pos.y;
    }
    return opts.serialize ? Room.serializePath(out) : out;
  },
  createFlag(first, second, name, color, secondaryColor) {
    const [x, y] = fetchXYArguments(first, second);
    if (x === undefined || y === undefined || x < 0 || x > 49 || y < 0 || y > 49) return ERR_INVALID_ARGS;
    if (isObject(first)) {
      secondaryColor = color;
      color = name;
      name = second;
    }
    const c = color || COLOR_WHITE;
    const sc = secondaryColor || c;
    if (!COLORS_ALL.includes(c) || !COLORS_ALL.includes(sc)) {
      // Bad colors have no intent; official reports the flag cap first.
      return lodash.size(globalThis.Game.flags) >= FLAGS_LIMIT ? ERR_FULL : ERR_INVALID_ARGS;
    }
    let flagName = name ? String(name) : '';
    if (!flagName) {
      let n = 1;
      while (globalThis.Game.flags[`Flag${n}`]) n++;
      flagName = `Flag${n}`;
    }
    const flag = { name: flagName, room: this.name, pos: encodePos(x, y), color: COLOR_TO_ENUM[c], secondary_color: COLOR_TO_ENUM[sc] };
    const code = submitGlobalIntent({ Flag: { Create: flag } });
    if (code !== OK) return code;
    globalThis.Game.flags[flagName] = wrapFlag(flag, globalThis.Game.rooms);
    return flagName;
  },
  createConstructionSite(first, second, structureType, name) {
    const [x, y] = fetchXYArguments(first, second);
    if (x === undefined || y === undefined || x < 0 || x > 49 || y < 0 || y > 49) return ERR_INVALID_ARGS;
    // Official shuffle: with a position, the type is read from the third argument when given.
    if (typeof second === 'string' && structureType === undefined) structureType = second;
    if (!CONSTRUCTIBLE_SET.has(structureType)) return ERR_INVALID_ARGS;
    return submitIntent(this.name, {
      Room: {
        CreateConstructionSite: {
          pos: encodePos(x, y),
          structure_type: structureType,
          name: structureType === STRUCTURE_SPAWN && typeof name === 'string' ? name : null,
        },
      },
    });
  },
});

Room.serializePath = function (path) {
  if (!Array.isArray(path)) throw new Error('path is not an array');
  if (!path.length) return '';
  if (path[0].x < 0 || path[0].y < 0) throw new Error('path coordinates cannot be negative');
  let out = String(path[0].x).padStart(2, '0') + String(path[0].y).padStart(2, '0');
  for (const step of path) out += String(step.direction);
  return out;
};
Room.deserializePath = function (str) {
  if (typeof str !== 'string') throw new Error('`path` is not a string');
  if (!str.length) return [];
  const DX = [0, 0, 1, 1, 1, 0, -1, -1, -1];
  const DY = [0, -1, -1, 0, 1, 1, 1, 0, -1];
  let x = parseInt(str.slice(0, 2), 10);
  let y = parseInt(str.slice(2, 4), 10);
  if (Number.isNaN(x) || Number.isNaN(y)) {
    throw new Error('`path` is not a valid serialized path string');
  }
  const out = [];
  for (let i = 4; i < str.length; i++) {
    const dir = parseInt(str[i], 10);
    if (!Number.isInteger(dir) || dir < 1 || dir > 8) {
      throw new Error('`path` is not a valid serialized path string');
    }
    const dx = DX[dir];
    const dy = DY[dir];
    if (i > 4) {
      x += dx;
      y += dy;
    }
    out.push({ x, y, dx, dy, direction: dir });
  }
  return out;
};


globalThis.InterShardMemory = {
  getLocal() { return host.get_intershard_memory(); },
  setLocal(v) {
    if (v === null || v === undefined) {
      host.set_intershard_memory(null);
      return;
    }
    if (typeof v !== 'string') throw new Error('InterShardMemory value is not a string');
    const code = host.set_intershard_memory(v);
    if (code !== 0) throw new RangeError('InterShardMemory exceeds 100 KB limit');
  },
  getRemote() { return null; },
};
globalThis.RawMemory = {
  _parsed: undefined,
  segments: {},
  foreignSegment: undefined,
  get() {
    return host.get_raw_memory();
  },
  set(value) {
    if (!lodash.isString(value)) throw new Error('Raw memory value is not a string');
    if (host.set_raw_memory(value, false) !== 0) {
      throw new Error('Raw memory length exceeded 2 MB limit');
    }
    delete this._parsed;
  },
  setActiveSegments(ids) {
    if (!Array.isArray(ids) || ids.length > MEMORY_SEGMENTS_PER_TICK) throw new Error('At most 10 active segments allowed');
    host.set_active_segments(JSON.stringify(ids.map(segmentId)));
  },
  setPublicSegments(ids) {
    if (!Array.isArray(ids) || ids.length > MEMORY_SEGMENT_COUNT) throw new Error('At most 100 public segments allowed');
    host.set_public_segments(JSON.stringify(ids.map(segmentId)));
  },
  setDefaultPublicSegment(id) {
    if (id === null || id === undefined) {
      host.set_default_public_segment(null);
      return;
    }
    host.set_default_public_segment(segmentId(id));
  },
  get interShardSegment() { return globalThis.InterShardMemory.getLocal(); },
  set interShardSegment(v) { globalThis.InterShardMemory.setLocal(v); },
  setActiveForeignSegment(username, id) {
    if (username === null || username === undefined) {
      host.set_active_foreign_segment(null, null);
    } else if (id === undefined || id === null) {
      host.set_active_foreign_segment(String(username), null);
    } else {
      host.set_active_foreign_segment(String(username), segmentId(id));
    }
  },
};

// engine/game/console.js: truthy values with `toString` use it, the rest go through JSON.
function formatConsoleArg(a) {
  if (a && a.toString) return a.toString();
  if (typeof a === 'undefined') return 'undefined';
  return JSON.stringify(a);
}

globalThis.console = {
  log(...args) { host.log(args.map(formatConsoleArg).join(' ')); },
  logUnsafe(...args) { host.log_html(args.map(formatConsoleArg).join(' ')); },
  warn(...args) { host.log(args.map(formatConsoleArg).join(' ')); },
  error(...args) { host.log(args.map(formatConsoleArg).join(' ')); },
  // How code that bypasses `RoomVisual` draws, `bridge.js` among it.
  addVisual(roomName, data) { addVisual(roomName, data); },
};

const __modules = Object.create(null);
const __binaryModules = Object.create(null);
const __moduleCache = Object.create(null);
const __loadingModules = new Set();
__moduleCache['lodash'] = globalThis._;

function registerModule(name, source) {
  __modules[name] = source;
  delete __binaryModules[name];
  delete __moduleCache[name];
}

function registerBinaryModule(name, bytes) {
  __binaryModules[name] = bytes;
  delete __modules[name];
  delete __moduleCache[name];
}

globalThis.require = function (name) {
  const clean = __modules[name] !== undefined || __binaryModules[name] !== undefined
    ? name
    : name.replace(/^\.\//, '').replace(/\.js$/, '');
  if (__binaryModules[clean]) return __binaryModules[clean];
  if (clean in __moduleCache) return __moduleCache[clean];
  if (__loadingModules.has(clean)) {
    throw new Error(`Circular dependency detected while requiring module "${clean}"`);
  }
  const src = __modules[clean];
  if (typeof src !== 'string') throw new Error(`Unknown module: ${name}`);
  const mod = { exports: {}, timestamp: codeTimestamp };
  __loadingModules.add(clean);
  try {
    const fn = host.compile(clean, src);
    fn(globalThis.require, mod, mod.exports);
    __moduleCache[clean] = mod.exports;
  } finally {
    __loadingModules.delete(clean);
  }
  return mod.exports;
};
globalThis.require.cache = __moduleCache;
globalThis.require.timestamp = codeTimestamp;

const COLOR_TO_ENUM = {
  1: 'Red', 2: 'Purple', 3: 'Blue', 4: 'Cyan', 5: 'Green',
  6: 'Yellow', 7: 'Orange', 8: 'Brown', 9: 'Grey', 10: 'White',
};
const ENUM_TO_COLOR = Object.fromEntries(Object.entries(COLOR_TO_ENUM).map(([k, v]) => [v, Number(k)]));

globalThis.POWER_CLASS = { OPERATOR: 'operator' };

const POWER_TO_ENUM = {
  1: 'GenerateOps', 2: 'OperateSpawn', 3: 'OperateTower', 4: 'OperateStorage',
  5: 'OperateLab', 6: 'OperateExtension', 7: 'OperateObserver', 8: 'OperateTerminal',
  9: 'DisruptSpawn', 10: 'DisruptTower', 11: 'DisruptSource', 12: 'Shield',
  13: 'RegenSource', 14: 'RegenMineral', 15: 'DisruptTerminal', 16: 'OperatePower',
  17: 'Fortify', 18: 'OperateController', 19: 'OperateFactory',
};
const ENUM_TO_POWER = Object.fromEntries(Object.entries(POWER_TO_ENUM).map(([k, v]) => [v, Number(k)]));

// A tick may open a room, so these last for one.
let __terrains = new Map();
function findTerrain(roomName) {
  const known = __terrains.get(roomName);
  if (known) return known;
  const raw = new Uint8Array(2500);
  // Rust would also take a name with zeros in front.
  const at = parseRoomXY(roomName);
  if (!at || roomNameFromXY(...at) !== roomName || !host.get_room_terrain(roomName, raw)) return undefined;
  __terrains.set(roomName, raw);
  return raw;
}
function terrainOf(roomName) {
  const terrain = findTerrain(roomName);
  if (!terrain) throw new Error(`Could not access room ${roomName}`);
  return terrain;
}

const setBytes = Uint8Array.prototype.set;
class RoomTerrain {
  // Official methods are the terrain's own, and work without it.
  constructor(roomName) {
    const raw = terrainOf(String(roomName));
    this.get = (x, y) => {
      if (!(x >= 0 && x <= 49 && y >= 0 && y <= 49)) return 0;
      const v = raw[y * 50 + x];
      return (v & 1) || (v & 2) || 0;
    };
    this.getRawBuffer = (dest) => {
      if (!dest) return new Uint8Array(raw);
      setBytes.call(dest, raw);
      return dest;
    };
  }
}
globalThis.RoomTerrain = RoomTerrain;
Room.Terrain = RoomTerrain;

// The room '' is drawn in every room, and 'map' is the world map.
let __visuals = Object.create(null);
const ROOM_VISUAL_MAX_LENGTH = host.visual_max_length(false);
const MAP_VISUAL_MAX_LENGTH = host.visual_max_length(true);

function addVisual(roomName, data) {
  if (!data) return;
  const k = roomName || '';
  const limit = k === 'map' ? MAP_VISUAL_MAX_LENGTH : ROOM_VISUAL_MAX_LENGTH;
  const text = typeof data === 'string' ? data : `${JSON.stringify(data)}\n`;
  const drawn = __visuals[k] || '';
  if (drawn.length + text.length > limit) {
    throw new Error(
      k === 'map'
        ? `MapVisual size has exceeded ${limit / 1024} KB limit`
        : `RoomVisual size in room ${k} has exceeded ${limit / 1024} KB limit`,
    );
  }
  __visuals[k] = drawn + text;
}

class RoomVisual {
  constructor(roomName) {
    this.roomName = roomName === undefined ? undefined : String(roomName);
  }
  _push(obj) { addVisual(this.roomName, obj); return this; }
  circle(x, y, style) {
    if (x && typeof x === 'object') return this._push({ t: 'c', x: x.x, y: x.y, s: y });
    return this._push({ t: 'c', x, y, s: style });
  }
  line(x1, y1, x2, y2, style) {
    if (x1 && typeof x1 === 'object' && y1 && typeof y1 === 'object') {
      return this._push({ t: 'l', x1: x1.x, y1: x1.y, x2: y1.x, y2: y1.y, s: x2 });
    }
    return this._push({ t: 'l', x1, y1, x2, y2, s: style });
  }
  rect(x, y, w, h, style) {
    if (x && typeof x === 'object') return this._push({ t: 'r', x: x.x, y: x.y, w: y, h: w, s: h });
    return this._push({ t: 'r', x, y, w, h, s: style });
  }
  poly(points, style) {
    if (!Array.isArray(points) || !points.length) return this;
    const pts = points.map((p) => (Array.isArray(p) ? p : [p.x, p.y]));
    return this._push({ t: 'p', points: pts, s: style });
  }
  text(text, x, y, style) {
    if (x && typeof x === 'object') return this._push({ t: 't', text: String(text), x: x.x, y: x.y, s: y });
    return this._push({ t: 't', text: String(text), x, y, s: style });
  }
  clear() { __visuals[this.roomName || ''] = ''; return this; }
  export() { return __visuals[this.roomName || '']; }
  import(data) { addVisual(this.roomName, `${data}`); return this; }
  getSize() { return (__visuals[this.roomName || ''] || '').length; }
}
globalThis.RoomVisual = RoomVisual;

const MapVisual = {
  _push(obj) { addVisual('map', obj); return this; },
  circle(pos, style) {
    if (!(pos instanceof RoomPosition)) throw new Error('Invalid pos, RoomPosition expected');
    return this._push({ t: 'c', x: pos.x, y: pos.y, n: pos.roomName, s: style || {} });
  },
  line(pos1, pos2, style) {
    if (!(pos1 instanceof RoomPosition)) throw new Error('Invalid pos1, RoomPosition expected');
    if (!(pos2 instanceof RoomPosition)) throw new Error('Invalid pos2, RoomPosition expected');
    return this._push({
      t: 'l',
      x1: pos1.x, y1: pos1.y, n1: pos1.roomName,
      x2: pos2.x, y2: pos2.y, n2: pos2.roomName,
      s: style || {},
    });
  },
  rect(pos, w, h, style) {
    if (!(pos instanceof RoomPosition)) throw new Error('Invalid pos, RoomPosition expected');
    return this._push({ t: 'r', x: pos.x, y: pos.y, n: pos.roomName, w, h, s: style || {} });
  },
  poly(points, style) {
    if (Array.isArray(points) && points.length) {
      const pts = points.map((i) => {
        const p = i.pos || i;
        return { x: p.x, y: p.y, n: p.roomName };
      });
      this._push({ t: 'p', points: pts, s: style || {} });
    }
    return this;
  },
  text(text, pos, style) {
    if (!(pos instanceof RoomPosition)) throw new Error('Invalid pos, RoomPosition expected');
    return this._push({ t: 't', text: String(text), x: pos.x, y: pos.y, n: pos.roomName, s: style || {} });
  },
  clear() { __visuals.map = ''; return this; },
  export() { return __visuals.map; },
  import(data) { addVisual('map', `${data}`); return this; },
  getSize() { return (__visuals.map || '').length; },
};

function parseRoomXY(roomName) {
  const m = /^([WE])(\d+)([NS])(\d+)$/.exec(String(roomName));
  if (!m) return null;
  const x = m[1] === 'W' ? -Number(m[2]) - 1 : Number(m[2]);
  const y = m[3] === 'N' ? -Number(m[4]) - 1 : Number(m[4]);
  return [x, y];
}

function hydratePowerMap(rawPowers) {
  const out = {};
  for (const [k, st] of Object.entries(rawPowers || {})) {
    const id = ENUM_TO_POWER[k] || Number(k);
    out[id] = { level: st.level, cooldown: Math.max(0, (st.cooldown_time || 0) - globalThis.Game.time) };
  }
  return out;
}

definePrototypeMemory(PowerCreep.prototype, 'powerCreeps', 'creep', true);
Object.assign(PowerCreep.prototype, {
  toString() { return `[powerCreep ${this.name}]`; },
  notifyWhenAttacked(enabled) {
    if (!this.my) return ERR_NOT_OWNER;
    if (!this.room) return ERR_BUSY;
    if (typeof enabled !== 'boolean') return ERR_INVALID_ARGS;
    return OK;
  },
  cancelOrder(methodName) {
    if (!this.my) return ERR_NOT_OWNER;
    if (!this.room) return ERR_BUSY;
    return host.cancel_order(this.room.name, this.id, String(methodName));
  },
  move(target) {
    if (!this.room) return ERR_BUSY;
    if (!this.my) return ERR_NOT_OWNER;
    if (target instanceof Creep) {
      return submitIntent(this.room.name, { PowerCreep: { actor: this.id, action: { MoveToCreep: target.id } } });
    }
    const d = DIR_TO_ENUM[+target];
    return d ? submitIntent(this.room.name, { PowerCreep: { actor: this.id, action: { Move: d } } }) : ERR_INVALID_ARGS;
  },
  moveTo(first, second, third) {
    if (!this.room) return ERR_BUSY;
    if (!this.my) return ERR_NOT_OWNER;
    return actorMoveTo(this, first, second, third);
  },
  moveByPath(path) {
    if (!this.room) return ERR_BUSY;
    if (!this.my) return ERR_NOT_OWNER;
    return actorMoveByPath(this, path);
  },
  enableRoom(ctrl) {
    if (!this.my) return ERR_NOT_OWNER;
    if (!this.room) return ERR_BUSY;
    return submitIntent(this.room.name, { PowerCreep: { actor: this.id, action: { EnableRoom: targetId(ctrl) } } });
  },
  renew(target) {
    if (!this.my) return ERR_NOT_OWNER;
    if (!this.room) return ERR_BUSY;
    return submitIntent(this.room.name, { PowerCreep: { actor: this.id, action: { Renew: targetId(target) } } });
  },
  usePower(power, target) {
    if (!this.my) return ERR_NOT_OWNER;
    if (!this.room) return ERR_BUSY;
    const pEnum = POWER_TO_ENUM[power];
    if (!pEnum) {
      // An unknown power has no intent; official rejects a disabled/safe-moded room first.
      const c = this.room.controller;
      if (c && (!c.isPowerEnabled || (!c.my && c.safeMode))) return ERR_INVALID_ARGS;
      return ERR_NO_BODYPART;
    }
    return submitIntent(this.room.name, {
      PowerCreep: { actor: this.id, action: { UsePower: { power: pEnum, target: target && target.id ? target.id : null } } },
    });
  },
  transfer(t, resource, amount) {
    if (!this.room) return ERR_BUSY;
    if (!this.my) return ERR_NOT_OWNER;
    return submitIntent(this.room.name, { PowerCreep: { actor: this.id, action: { Transfer: { target: targetId(t), resource, amount: toUintOpt(amount) } } } });
  },
  withdraw(t, resource, amount) {
    if (!this.room) return ERR_BUSY;
    if (!this.my) return ERR_NOT_OWNER;
    return submitIntent(this.room.name, { PowerCreep: { actor: this.id, action: { Withdraw: { target: targetId(t), resource, amount: toUintOpt(amount) } } } });
  },
  pickup(t) {
    if (!this.room) return ERR_BUSY;
    if (!this.my) return ERR_NOT_OWNER;
    return submitIntent(this.room.name, { PowerCreep: { actor: this.id, action: { Pickup: targetId(t) } } });
  },
  drop(resource, amount) {
    if (!this.room) return ERR_BUSY;
    if (!this.my) return ERR_NOT_OWNER;
    return submitDrop(this.room.name, (action) => ({ PowerCreep: { actor: this.id, action } }), resource, amount);
  },
  say(msg, isPublic) {
    if (!this.room) return ERR_BUSY;
    if (!this.my) return ERR_NOT_OWNER;
    return submitIntent(this.room.name, { PowerCreep: { actor: this.id, action: { Say: { message: String(msg), is_public: !!isPublic } } } });
  },
  upgrade(power) {
    if (!this.my) return ERR_NOT_OWNER;
    const pEnum = POWER_TO_ENUM[power];
    if (!pEnum) {
      // An unknown power has no intent; official reports levels and FULL first.
      if (freePowerLevels() <= 0) return ERR_NOT_ENOUGH_RESOURCES;
      if (this.level >= POWER_CREEP_MAX_LEVEL) return ERR_FULL;
      return ERR_INVALID_ARGS;
    }
    return submitGlobalIntent({ PowerCreep: { Upgrade: { id: this.id, power: pEnum } } });
  },
  spawn(powerSpawn) {
    if (this.room) return ERR_BUSY;
    if (!(powerSpawn instanceof StructurePowerSpawn)) return ERR_INVALID_TARGET;
    if (!this.my) return ERR_NOT_OWNER;
    const code = submitGlobalIntent({
      PowerCreep: { Spawn: { name: this.name, power_spawn_id: powerSpawn.id, room: powerSpawn.pos.roomName } },
    });
    if (code === OK) {
      const mem = globalThis.Memory;
      if (mem && typeof mem === 'object') {
        if (mem.powerCreeps === undefined) mem.powerCreeps = {};
        if (mem.powerCreeps && typeof mem.powerCreeps === 'object' && !mem.powerCreeps[this.name]) {
          mem.powerCreeps[this.name] = {};
        }
      }
    }
    return code;
  },
  suicide() {
    if (!this.my) return ERR_NOT_OWNER;
    return submitGlobalIntent({ PowerCreep: { Suicide: this.id } });
  },
  delete(cancel) {
    if (!this.my) return ERR_NOT_OWNER;
    return submitGlobalIntent({ PowerCreep: cancel ? { CancelDelete: { id: this.id } } : { Delete: { id: this.id } } });
  },
  rename(name) {
    if (this.room) return ERR_BUSY;
    if (!this.my) return ERR_NOT_OWNER;
    if (typeof name !== 'string' || !name) return ERR_INVALID_ARGS;
    return submitGlobalIntent({ PowerCreep: { Rename: { id: this.id, name } } });
  },
});

function wrapRoomPowerCreep(raw, room, myUserId, rawEffects) {
  const store = makeStore(raw.store, false);
  const eff = hydrateEffects(rawEffects, raw.id);
  const pc = Object.assign(Object.create(PowerCreep.prototype), {
    id: raw.id,
    name: raw.name,
    className: raw.class,
    my: raw.owner === myUserId,
    owner: { username: usernameOf(raw.owner) },
    pos: posFromPacked(raw.pos, room.name),
    room,
    shard: 'shard0',
    level: raw.level,
    hits: raw.hits,
    hitsMax: raw.hits_max,
    ticksToLive: Math.max(0, raw.age_time - globalThis.Game.time),
    store,
    carry: store,
    carryCapacity: store.getCapacity() || 0,
    saying: raw.say && (raw.say.is_public || raw.owner === myUserId) ? raw.say.message : undefined,
    powers: hydratePowerMap(raw.powers),
  });
  if (eff) pc.effects = eff;
  return pc;
}

function freePowerLevels() {
  const accounts = Object.values(globalThis.Game.powerCreeps);
  return globalThis.Game.gpl.level - accounts.length - accounts.reduce((sum, pc) => sum + (pc.level || 0), 0);
}

PowerCreep.create = function (name, className) {
  if (typeof name !== 'string' || !name || name.length > 100) return ERR_INVALID_ARGS;
  if (className !== POWER_CLASS.OPERATOR) {
    // An unknown class has no intent; official checks levels and names first.
    if (freePowerLevels() <= 0) return ERR_NOT_ENOUGH_RESOURCES;
    if (globalThis.Game.powerCreeps[name]) return ERR_NAME_EXISTS;
    return ERR_INVALID_ARGS;
  }
  return submitGlobalIntent({
    PowerCreep: { Create: { name, class: className } },
  });
};

function wrapFlag(raw, rooms) {
  const color = ENUM_TO_COLOR[raw.color] || COLOR_WHITE;
  const secondaryColor = ENUM_TO_COLOR[raw.secondary_color] || color;
  const pos = posFromPacked(raw.pos, raw.room);
  return Object.assign(Object.create(Flag.prototype), {
    room: rooms[raw.room],
    pos,
    name: raw.name,
    color,
    secondaryColor,
  });
}

// engine utils.js room coordinate helpers (loose `parseInt` parsing, as official).
function roomNameToXY(name) {
  let xx = parseInt(name.substr(1), 10);
  const verticalPos = xx >= 100 ? 4 : xx >= 10 ? 3 : 2;
  let yy = parseInt(name.substr(verticalPos + 1), 10);
  const horizontalDir = name.charAt(0);
  const verticalDir = name.charAt(verticalPos);
  if (horizontalDir === 'W' || horizontalDir === 'w') xx = -xx - 1;
  if (verticalDir === 'N' || verticalDir === 'n') yy = -yy - 1;
  return [xx, yy];
}

function roomNameFromXY(x, y) {
  return (x < 0 ? `W${-x - 1}` : `E${x}`) + (y < 0 ? `N${-y - 1}` : `S${y}`);
}

// engine path-utils.js `Heap`: its `<=`/`>=` tie rules decide between equal-cost routes.
class RouteHeap {
  constructor(size) {
    this.priorities = new Float64Array(size + 1);
    this.heap = new Uint16Array(size + 1);
    this.size = 0;
  }
  pop() {
    const { heap, priorities } = this;
    heap[1] = heap[this.size];
    this.size -= 1;
    let vv = 1;
    for (;;) {
      const uu = vv;
      if ((uu << 1) + 1 <= this.size) {
        if (priorities[heap[uu]] >= priorities[heap[uu << 1]]) vv = uu << 1;
        if (priorities[heap[vv]] >= priorities[heap[(uu << 1) + 1]]) vv = (uu << 1) + 1;
      } else if (uu << 1 <= this.size) {
        if (priorities[heap[uu]] >= priorities[heap[uu << 1]]) vv = uu << 1;
      }
      if (uu === vv) return;
      [heap[uu], heap[vv]] = [heap[vv], heap[uu]];
    }
  }
  push(index, priority) {
    this.priorities[index] = priority;
    this.size += 1;
    this.heap[this.size] = index;
    this.bubbleUp(this.size);
  }
  update(index, priority) {
    for (let ii = this.size; ii > 0; --ii) {
      if (this.heap[ii] === index) {
        this.priorities[index] = priority;
        this.bubbleUp(ii);
        return;
      }
    }
  }
  bubbleUp(start) {
    const { heap, priorities } = this;
    let ii = start;
    while (ii !== 1 && priorities[heap[ii]] <= priorities[heap[ii >>> 1]]) {
      [heap[ii], heap[ii >>> 1]] = [heap[ii >>> 1], heap[ii]];
      ii >>>= 1;
    }
  }
}

const ROUTE_GRID = 30;
const ROUTE_OPEN = 1;
const ROUTE_CLOSED = 2;
let __routeScratch;

// engine map.js `findRoute`: A* over a 60x60 room window anchored at the origin.
function findRoomRoute(fromRoom, toRoom, opts) {
  if (isObject(fromRoom)) fromRoom = fromRoom.name;
  if (isObject(toRoom)) toRoom = toRoom.name;
  if (fromRoom == toRoom) return [];
  if (!/(W|E)\d+(N|S)\d+$/.test(fromRoom) || !/(W|E)\d+(N|S)\d+$/.test(toRoom)) return ERR_NO_PATH;
  const [fromX, fromY] = roomNameToXY(fromRoom);
  const [toX, toY] = roomNameToXY(toRoom);
  if (fromX == toX && fromY == toY) return [];
  const originX = fromX + ROUTE_GRID;
  const originY = fromY + ROUTE_GRID;
  const side = ROUTE_GRID * 2;
  const xyToIndex = (xx, yy) => {
    const ox = originX - xx;
    const oy = originY - yy;
    return ox < 0 || ox >= side || oy < 0 || oy >= side ? undefined : ox * side + oy;
  };
  const indexToXY = (index) => [originX - Math.floor(index / side), originY - (index % side)];
  const heuristic = (xx, yy) => Math.abs(xx - toX) + Math.abs(yy - toY);
  // Taken, as a `routeCallback` may look for a route of its own.
  const scratch = __routeScratch || {
    heap: new RouteHeap(side * side),
    state: new Uint8Array(side * side),
    parents: new Uint16Array(side * side),
  };
  __routeScratch = undefined;
  const { heap, state, parents } = scratch;
  heap.size = 0;
  state.fill(0);
  const routeCallback = (opts && opts.routeCallback) || (() => 1);
  const fromIndex = xyToIndex(fromX, fromY);
  heap.push(fromIndex, heuristic(fromX, fromY));
  while (heap.size) {
    let index = heap.heap[1];
    const fcost = heap.priorities[index];
    heap.pop();
    state[index] = ROUTE_CLOSED;
    const [xx, yy] = indexToXY(index);
    const hcost = heuristic(xx, yy);
    const gcost = fcost - hcost;
    if (hcost === 0) {
      const route = [];
      while (index !== fromIndex) {
        const [cx, cy] = indexToXY(index);
        index = parents[index];
        const [nx, ny] = indexToXY(index);
        const exit = nx < cx ? FIND_EXIT_RIGHT : nx > cx ? FIND_EXIT_LEFT : ny < cy ? FIND_EXIT_BOTTOM : FIND_EXIT_TOP;
        route.push({ exit, room: roomNameFromXY(cx, cy) });
      }
      __routeScratch = scratch;
      return route.reverse();
    }
    const fromRoomName = roomNameFromXY(xx, yy);
    const exits = globalThis.Game.map.describeExits(fromRoomName);
    for (const dir in exits) {
      const roomName = exits[dir];
      const [nx, ny] = roomNameToXY(roomName);
      const neighborIndex = xyToIndex(nx, ny);
      if (neighborIndex === undefined || state[neighborIndex] === ROUTE_CLOSED) continue;
      const cost = Number(routeCallback(roomName, fromRoomName)) || 1;
      if (cost === Infinity) continue;
      const ncost = gcost + heuristic(nx, ny) + cost;
      if (state[neighborIndex] === ROUTE_OPEN) {
        if (heap.priorities[neighborIndex] > ncost) {
          heap.update(neighborIndex, ncost);
          parents[neighborIndex] = index;
        }
      } else {
        heap.push(neighborIndex, ncost);
        state[neighborIndex] = ROUTE_OPEN;
        parents[neighborIndex] = index;
      }
    }
  }
  __routeScratch = scratch;
  return ERR_NO_PATH;
}

function submitGlobalIntent(intent) {
  return host.submit_global_intent(JSON.stringify(intent));
}

function hydrateMarket(snap) {
  const rawOrders = snap.orders || [];
  const rawHistory = snap.market_history || [];
  const cloneOrder = (o, includeTotal) => {
    const out = {
      id: o.id,
      created: o.created,
      active: o.active,
      type: o.order_type,
      resourceType: o.resource_type,
      roomName: o.room_name || undefined,
      amount: o.amount,
      remainingAmount: o.remaining_amount,
      price: o.price_milli / 1000,
    };
    if (includeTotal) out.totalAmount = o.total_amount;
    return out;
  };
  const myOrders = {};
  for (const o of rawOrders) {
    if (o.user === snap.user) myOrders[o.id] = cloneOrder(o, true);
  }
  const txs = (snap.transactions || []).map((t) => ({
    transactionId: t.id,
    time: t.time,
    sender: t.sender != null ? { username: usernameOf(t.sender) } : undefined,
    recipient: t.recipient != null ? { username: usernameOf(t.recipient) } : undefined,
    resourceType: t.resource_type,
    amount: t.amount,
    from: t.from || undefined,
    to: t.to || undefined,
    description: t.description || undefined,
    order: t.order_id
      ? {
          id: t.order_id,
          type: t.order_type || undefined,
          price: t.order_price_milli != null ? t.order_price_milli / 1000 : undefined,
        }
      : undefined,
  }));
  const myUsername = usernameOf(snap.user);
  const incomingTransactions = txs.filter((t) => t.recipient && t.recipient.username === myUsername);
  const outgoingTransactions = txs.filter((t) => t.sender && t.sender.username === myUsername);
  return {
    credits: snap.user_state ? (snap.user_state.credits_milli || 0) / 1000 : 0,
    orders: myOrders,
    incomingTransactions,
    outgoingTransactions,
    calcTransactionCost(amount, roomName1, roomName2) {
      const dist = globalThis.Game.map.getRoomLinearDistance(roomName1, roomName2, false);
      if (!Number.isFinite(dist)) return Infinity;
      return Math.ceil(amount * (1 - Math.exp(-dist / 30)));
    },
    getHistory(resourceType) {
      return rawHistory
        .filter((h) => !resourceType || h.resource_type === resourceType)
        .map((h) => ({
          resourceType: h.resource_type,
          date: h.date,
          transactions: h.transactions,
          volume: h.volume,
          avgPrice: (h.avg_price_milli || 0) / 1000,
          stddevPrice: (h.stddev_price_milli || 0) / 1000,
        }));
    },
    getAllOrders(filter, roomName) {
      let active = rawOrders.filter((o) => o.active).map((o) => cloneOrder(o, o.user === snap.user));
      if (filter) {
        active = lodash.filter(active, filter);
      }
      if (roomName !== undefined && roomName !== null) {
        active = active.filter((o) => !o.roomName || host.has_terminal_connection(String(roomName), o.roomName));
      }
      return active;
    },
    getOrderById(id) {
      const found = rawOrders.find((o) => o.id === id && (o.user === snap.user || o.active));
      return found ? cloneOrder(found, found.user === snap.user) : null;
    },
    createOrder(params, resourceType, price, totalAmount, roomName) {
      const p =
        params && typeof params === 'object'
          ? params
          : { type: params, resourceType, price, totalAmount, roomName };
      const priceMilli = Math.round(Number(p.price) * 1000);
      const total = Math.trunc(Number(p.totalAmount));
      if (!Number.isFinite(priceMilli) || priceMilli <= 0 || !Number.isFinite(total) || total === 0) {
        return ERR_INVALID_ARGS;
      }
      return submitGlobalIntent({
        Market: {
          CreateOrder: {
            order_type: p.type,
            resource_type: p.resourceType,
            price_milli: priceMilli,
            // Officially a negative total passes the API, then the processor ignores it.
            total_amount: Math.max(total, 0),
            room_name: p.roomName ? String(p.roomName) : null,
          },
        },
      });
    },
    cancelOrder(orderId) {
      return submitGlobalIntent({ Market: { CancelOrder: String(orderId) } });
    },
    changeOrderPrice(orderId, newPrice) {
      const priceMilli = Math.round(Number(newPrice) * 1000);
      if (!Number.isFinite(priceMilli) || priceMilli <= 0) return ERR_INVALID_ARGS;
      return submitGlobalIntent({
        Market: { ChangeOrderPrice: { order_id: String(orderId), new_price_milli: priceMilli } },
      });
    },
    extendOrder(orderId, addAmount) {
      const add = Math.trunc(Number(addAmount));
      if (!Number.isFinite(add) || add <= 0) return ERR_INVALID_ARGS;
      return submitGlobalIntent({
        Market: { ExtendOrder: { order_id: String(orderId), add_amount: add } },
      });
    },
    deal(orderId, amount, targetRoomName) {
      const amt = Math.trunc(Number(amount));
      if (!Number.isFinite(amt) || amt <= 0) return ERR_INVALID_ARGS;
      return submitGlobalIntent({
        Market: {
          Deal: {
            order_id: String(orderId),
            amount: amt,
            target_room: targetRoomName ? String(targetRoomName) : null,
          },
        },
      });
    },
  };
}

let __loadedSegments = Object.create(null);

// This tick's, once it is read: `RawMemory.set` only drops `_parsed`.
let __memory = null;

// Official game.js turns the getter into a value at the first read. That makes V8 throw away all
// optimized code that reads `Memory`, on every tick.
function __readMemory() {
  if (__memory) return __memory.parsed;
  let parsed;
  try {
    parsed = JSON.parse(host.get_raw_memory() || '{}');
    if (parsed && typeof parsed === 'object') Object.setPrototypeOf(parsed, null);
  } catch (_) {
    parsed = null;
  }
  globalThis.RawMemory._parsed = parsed;
  __memory = { parsed };
  return parsed;
}

// A bot may have put its own in place.
function __restoreMemory() {
  const { get, set, enumerable, configurable } = _getOwnPropertyDescriptor(globalThis, 'Memory') || {};
  if (get === __readMemory && !set && enumerable && configurable) return true;
  return _defineProperty(globalThis, 'Memory', { configurable: true, enumerable: true, get: __readMemory, set: undefined });
}

function runTick(snapshotJson, consoleJson) {
  __defaultCostMatrixCache = Object.create(null);
  __terrains = new Map();
  globalThis.RawMemory.segments = _JSON_parse(host.get_segments());
  __loadedSegments = Object.assign(Object.create(null), globalThis.RawMemory.segments);
  const rawForeign = host.get_foreign_segment();
  globalThis.RawMemory.foreignSegment = rawForeign ? JSON.parse(rawForeign) : undefined;
  delete globalThis.RawMemory._parsed;
  __memory = null;
  if (!__restoreMemory()) throw new TypeError('Cannot redefine property: Memory');

  const snap = _JSON_parse(snapshotJson);
  __usernames = snap.usernames || Object.create(null);
  const objById = Object.create(null);
  const rooms = {};
  const creeps = {};
  const spawns = {};
  const structures = {};
  const constructionSites = {};
  const flags = {};
  const powerCreeps = {};
  __visuals = Object.create(null);

  let notifyCount = 0;
  const cpuInfo = JSON.parse(host.cpu_info());
  const gclTotal = snap.user_state ? snap.user_state.gcl || 0 : 0;
  const gclLevel = Math.floor(Math.pow(gclTotal / GCL_MULTIPLY, 1 / GCL_POW)) + 1;
  const gclBase = gclLevel <= 1 ? 0 : Math.pow(gclLevel - 1, GCL_POW) * GCL_MULTIPLY;
  const gclNext = Math.pow(gclLevel, GCL_POW) * GCL_MULTIPLY;
  const gplTotal = snap.user_state ? snap.user_state.power || 0 : 0;
  const gplLevel = gplTotal > 0 ? Math.floor(Math.pow(gplTotal / POWER_LEVEL_MULTIPLY, 1 / POWER_LEVEL_POW)) : 0;
  const gplBase = Math.pow(gplLevel, POWER_LEVEL_POW) * POWER_LEVEL_MULTIPLY;
  const gplNext = Math.pow(gplLevel + 1, POWER_LEVEL_POW) * POWER_LEVEL_MULTIPLY;
  globalThis.Game = {
    time: snap.time,
    shard: { name: 'shard0', type: 'normal', ptr: false },
    cpuLimit: cpuInfo.tickLimit,
    cpu: {
      limit: cpuInfo.limit,
      tickLimit: cpuInfo.tickLimit,
      bucket: Math.floor(cpuInfo.bucket),
      shardLimits: { shard0: cpuInfo.limit },
      unlocked: false,
      unlockedTime: undefined,
      getUsed: () => host.cpu_used(),
      getHeapStatistics: () => JSON.parse(host.heap_stats()),
      halt: () => host.cpu_halt(),
      unlock: () => ERR_NOT_ENOUGH_RESOURCES,
      setShardLimits(limits) {
        if (!limits || typeof limits !== 'object' || Array.isArray(limits)) return ERR_INVALID_ARGS;
        let sum = 0;
        for (const [shard, val] of Object.entries(limits)) {
          if (shard !== 'shard0') return ERR_INVALID_ARGS;
          if (typeof val !== 'number' || !Number.isFinite(val) || val < 0) return ERR_INVALID_ARGS;
          sum += val;
        }
        if (sum > cpuInfo.limit) return ERR_INVALID_ARGS;
        return OK;
      },
      generatePixel: () => ERR_NOT_ENOUGH_RESOURCES,
    },
    gcl: {
      level: gclLevel,
      progress: gclTotal - gclBase,
      progressTotal: gclNext - gclBase,
    },
    gpl: {
      level: gplLevel,
      progress: gplTotal - gplBase,
      progressTotal: gplNext - gplBase,
    },
    resources: Object.assign({}, (snap.user_state && snap.user_state.resources) || {}),
    rooms,
    creeps,
    powerCreeps,
    spawns,
    structures,
    constructionSites,
    flags,
    notify() {
      if (notifyCount >= 20) return ERR_FULL;
      notifyCount++;
      host.charge_intent();
      return OK;
    },
    map: {
      hasTerminalConnection: (r1, r2) => host.has_terminal_connection(String(r1), String(r2)),
      getRoomTerrain: (roomName) => new RoomTerrain(roomName),
      getTerrainAt(x, y, roomName) {
        const p = typeof x === 'object' && x !== null ? (x.pos || x) : { x, y, roomName };
        if (typeof p.x !== 'number' || typeof p.y !== 'number' || p.x < 0 || p.x > 49 || p.y < 0 || p.y > 49) {
          return undefined;
        }
        const terrain = findTerrain(String(p.roomName));
        if (!terrain) return undefined;
        const v = terrain[p.y * 50 + p.x];
        return v & TERRAIN_MASK_WALL ? 'wall' : v & TERRAIN_MASK_SWAMP ? 'swamp' : 'plain';
      },
      isRoomAvailable(roomName) {
        const st = globalThis.Game.map.getRoomStatus(roomName);
        return !!st && st.status !== 'closed';
      },
      describeExits: (roomName) => {
        const rn = String(roomName);
        const open = host.describe_exits(rn);
        if (open === null) return null;
        const [x, y] = roomNameToXY(rn);
        if (Number.isNaN(y)) return null;
        const exits = {};
        if (open & 1) exits[TOP] = roomNameFromXY(x, y - 1);
        if (open & 2) exits[RIGHT] = roomNameFromXY(x + 1, y);
        if (open & 4) exits[BOTTOM] = roomNameFromXY(x, y + 1);
        if (open & 8) exits[LEFT] = roomNameFromXY(x - 1, y);
        return exits;
      },
      findRoute: (fromRoom, toRoom, opts) => findRoomRoute(fromRoom, toRoom, opts),
      findExit(fromRoom, toRoom, opts) {
        const route = findRoomRoute(fromRoom, toRoom, opts);
        if (!Array.isArray(route)) return route;
        return route.length ? route[0].exit : ERR_INVALID_ARGS;
      },
      getRoomLinearDistance: (r1, r2, continuous) => {
        const [x1, y1] = roomNameToXY(r1);
        const [x2, y2] = roomNameToXY(r2);
        let dx = Math.abs(x2 - x1);
        let dy = Math.abs(y2 - y1);
        if (continuous) {
          const ws = host.world_size();
          dx = Math.min(ws - dx, dx);
          dy = Math.min(ws - dy, dy);
        }
        return Math.max(dx, dy);
      },
      getRoomStatus: (roomName) => {
        const rn = String(roomName);
        if (!parseRoomXY(rn)) return undefined;
        const info = snap.room_status && snap.room_status[rn];
        if (info) {
          return { status: info.status, timestamp: info.end_time != null ? info.end_time : null };
        }
        return host.room_exists(rn)
          ? { status: 'normal', timestamp: null }
          : { status: 'closed', timestamp: null };
      },
      getWorldSize: () => host.world_size(),
      visual: MapVisual,
    },
    season12: { score: snap.season12_score || 0 },
    market: hydrateMarket(snap),
    getObjectById: (id) => objById[id] || null,
  };

  for (const [roomName, rawRoom] of Object.entries(snap.rooms || {})) {
    rooms[roomName] = hydrateRoom(roomName, rawRoom, snap.user, objById);
  }
  for (const [roomName, si] of snap.my_construction_sites || []) {
    if (!objById[si.id]) {
      const o = Object.assign(Object.create(ConstructionSite.prototype), {
        id: si.id,
        pos: posFromPacked(si.pos, roomName),
        room: rooms[roomName],
        my: true,
        owner: { username: usernameOf(si.owner) },
        structureType: si.structure_type,
        progress: si.progress,
        progressTotal: si.progress_total,
        name: si.name || undefined,
      });
      objById[o.id] = o;
    }
  }
  for (const id of snap.own_order || []) {
    const o = objById[id];
    if (o instanceof ConstructionSite) {
      constructionSites[id] = o;
    } else if (o instanceof Creep) {
      if (!(o.name in creeps)) creeps[o.name] = o;
    } else if (o) {
      structures[id] = o;
      if (o.structureType === 'spawn') spawns[o.name] = o;
    }
  }
  for (const f of snap.flags || []) {
    flags[f.name] = wrapFlag(f, rooms);
    if (rooms[f.room]) rooms[f.room]._data.flags.push(flags[f.name]);
  }
  for (const acc of snap.power_creeps || []) {
    const spawned = objById[acc.id];
    if (spawned) {
      powerCreeps[acc.name] = spawned;
    } else {
      const store = makeStore({ held: [], capacity: { General: acc.store_capacity || 0 } }, false);
      const unspawned = Object.assign(Object.create(PowerCreep.prototype), {
        id: acc.id,
        name: acc.name,
        className: acc.class,
        my: true,
        owner: { username: usernameOf(snap.user) },
        level: acc.level,
        hitsMax: acc.hits_max,
        store,
        carry: store,
        carryCapacity: acc.store_capacity || 0,
        powers: hydratePowerMap(acc.powers),
        spawnCooldownTime: acc.spawn_cooldown_time != null && acc.spawn_cooldown_time > snap.time
          ? acc.spawn_cooldown_time
          : undefined,
        deleteTime: acc.delete_time != null ? acc.delete_time : undefined,
        room: undefined,
        pos: undefined,
      });
      powerCreeps[acc.name] = unspawned;
    }
  }

  host.tick_start();
  // Terminating a tick skips the `finally` that unmarks a loading module.
  __loadingModules.clear();
  // Official: while `main` has no loop, or throws, every module loads anew each tick.
  if (!__moduleCache.main || typeof __moduleCache.main.loop !== 'function') {
    for (const k of Object.keys(__moduleCache)) {
      if (k !== 'lodash') delete __moduleCache[k];
    }
  }
  const mainMod = globalThis.require('main');
  if (mainMod && typeof mainMod.loop === 'function') mainMod.loop();
  // Official game.run evaluates console commands only after a clean loop.
  const consoleCmds = consoleJson ? JSON.parse(consoleJson) : [];
  for (const expr of consoleCmds) {
    try {
      host.console_result('' + (0, eval)(expr));
    } catch (e) {
      host.console_error(e && e.stack ? String(e.stack) : String(e && e.message ? e.message : e));
      break;
    }
  }
}

// Runs after the loop even if it threw or timed out (runtime.js:246-269);
// a throw here discards the whole tick.
function finishTick() {
  const { map, ...rooms } = __visuals;
  const drawn = Object.entries(rooms).filter(([, text]) => text);
  if (drawn.length > 0) host.save_visuals(JSON.stringify(Object.fromEntries(drawn)));
  if (map) host.save_map_visual(map);
  if (globalThis.RawMemory._parsed) {
    host.set_raw_memory(JSON.stringify(globalThis.RawMemory._parsed), true);
  }
  const { segments } = globalThis.RawMemory;
  const ids = Object.keys(segments);
  if (ids.length > MEMORY_SEGMENTS_PER_TICK) throw 'Cannot save more than 10 memory segments on the same tick';
  for (const id of ids) {
    // Loading a segment that was never written creates it.
    if (segments[id] && segments[id] === __loadedSegments[id]) continue;
    const error = host.save_segment(id, segments[id]);
    if (error) throw error;
  }
  // V8 collects the garbage between ticks, and would copy all that these still hold.
  _set(globalThis, 'Game', undefined);
  _set(globalThis.RawMemory, '_parsed', undefined);
  __memory = { parsed: undefined };
  __restoreMemory();
}

return { registerModule, registerBinaryModule, runTick, finishTick };
})
