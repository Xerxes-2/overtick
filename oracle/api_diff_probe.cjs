'use strict';

const fs = require('fs');
const path = require('path');
process.env.DRIVER_MODULE = path.resolve(__dirname, 'real_driver.cjs');

const _ = require('lodash');
const engineRoot = path.dirname(require.resolve('@screeps/engine/package.json'));
const engineSrc = path.join(engineRoot, 'src');
const gameMod = require(path.join(engineSrc, 'game/game'));
const utils = require(path.join(engineSrc, 'utils'));
const { open } = require('./real_driver.cjs')._oracle;
const { buildGridData, buildTerminalGrid } = require('./common.cjs');

function terrainStringToUint8(terrainStr) {
  const arr = new Uint8Array(2500);
  for (let i = 0; i < 2500; i++) arr[i] = terrainStr.charCodeAt(i) - 48;
  return arr;
}

function normalizeUndefinedToNull(val) {
  if (val === undefined) return null;
  if (val === null || typeof val !== 'object') return val;
  if (Array.isArray(val)) return val.map(normalizeUndefinedToNull);
  const out = {};
  for (const k of Object.keys(val)) {
    out[k] = normalizeUndefinedToNull(val[k]);
  }
  return out;
}

function runGetDiff(req) {
  const raw = utils.getDiff(req.prev, req.next);
  return normalizeUndefinedToNull(raw);
}

// driver data.js `_.extend(mapById(others), userObjects)`: the rooms' other objects, then the
// player's own, each in MMO storage (`_id`, creation) order.
function driverRoomObjects(objects, userId) {
  const [own, others] = _.partition(_.sortBy(_.cloneDeep(_.values(objects)), '_id'), (o) => o.user == userId);
  return Object.fromEntries([...others, ...own].map((o) => [o._id, o]));
}

async function runGameApi(req) {
  const roomName = req.roomName;
  const userId = req.userId;
  const allRooms = [{ name: roomName, terrain: req.terrain }, ...(req.extraRooms || [])];
  await open({ rooms: allRooms.map((r) => ({ room: r.name, terrain: r.terrain })), objects: [], users: [] });
  const byRoom = (f) => Object.fromEntries(allRooms.map((r) => [r.name, f(r)]));
  const runtimeData = {
    time: req.time,
    user: req.users[userId],
    users: req.users,
    rooms: byRoom((r) => ({ _id: r.name, status: 'normal' })),
    roomObjects: driverRoomObjects(req.roomObjects, userId),
    roomTerrain: byRoom((r) => r.terrain),
    staticTerrainData: byRoom((r) => terrainStringToUint8(r.terrain)),
    flags: req.flags || [],
    mapGrid: { gridData: buildGridData(allRooms) },
    terminalConnectivity: buildTerminalGrid(allRooms.map((r) => r.name), _.values(req.roomObjects)),
    accessibleRooms: JSON.stringify(allRooms.map((r) => r.name)),
    roomStatusData: { novice: {}, respawn: {} },
    transactions: { incoming: [], outgoing: [] },
    market: { orders: { all: {} }, myOrders: [], history: {} },
    userPowerCreeps: req.userPowerCreeps || {},
    userCodeTimestamp: 1,
    cpu: 100,
    cpuBucket: 10000,
    customObjectPrototypes: [],
  };
  const intentsApi = {
    set() {},
    push() {},
    pushByName() {},
    remove() {},
    cpu: 0,
  };
  const globals = { RoomVisual: function () {} };
  globals.globals = globals;
  const memory = { get() { return '{}'; }, set() {} };
  const silentConsole = { log() {}, warn() {}, error() {} };
  const cache = gameMod.init(
    globals,
    {},
    runtimeData,
    intentsApi,
    memory,
    undefined,
    undefined,
    undefined,
    undefined,
    silentConsole,
    undefined,
  );
  // For the warnings of deprecated methods.
  globals.console = silentConsole;
  // Expose all official globals (`Game`, constants, prototypes, `_`) to the probe function.
  const keys = Object.keys(globals);
  const vals = keys.map((k) => globals[k]);
  const fn = new Function(...keys, `return (${req.probeFn})();`);
  const result = fn(...vals);
  void cache;
  return result;
}

const input = JSON.parse(fs.readFileSync(0, 'utf8'));
Promise.resolve(input.mode === 'get_diff' ? runGetDiff(input) : runGameApi(input)).then(
  (output) => process.stdout.write(JSON.stringify(output), () => process.exit(0)),
  (e) => {
    console.error((e && e.stack) || e);
    process.exit(1);
  },
);
