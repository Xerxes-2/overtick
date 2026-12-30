'use strict';

const path = require('path');
process.env.DRIVER_MODULE = path.resolve(__dirname, 'real_driver.cjs');

const _ = require('lodash');
const driver = require('./real_driver.cjs');
const C = driver.constants;
const { open, insert, find, usersById, runRoom, runGlobal, setTerminalConnectivity } = driver._oracle;

const engineSrc = path.join(path.dirname(require.resolve('@screeps/engine/package.json')), 'src');
const gameMod = require(path.join(engineSrc, 'game/game'));
const utils = require(path.join(engineSrc, 'utils'));
const { invokeIntent, cleanObject, buildTerminalGrid, packTerminalGrid } = require('./common.cjs');

// stdout carries the result; official `deletePowerCreep` logs to the console.
console.log = (...args) => console.error(...args);

// Several rooms ticking through processRoom and then global.js.

function terrainStringToUint8(terrainStr) {
  const arr = new Uint8Array(2500);
  for (let i = 0; i < 2500; i++) {
    arr[i] = terrainStr.charCodeAt(i) - 48;
  }
  return arr;
}

// Mirrors driver runtime/data.js `market` and runtime.js `intents`.
function buildRuntimeForUser(userId, ctx) {
  const { time, rooms, users, objects, orders, grid, powerCreeps, flags } = ctx;
  const all = {};
  for (const order of orders.filter((o) => o.active)) {
    const o = Object.assign({ id: order._id }, order);
    delete o._id;
    all[o.id] = o;
  }
  const runtimeData = {
    time,
    user: users[userId],
    users,
    rooms: _.mapValues(rooms, (t, name) => ({ _id: name, status: 'normal' })),
    roomObjects: _.cloneDeep(_.indexBy(objects, '_id')),
    roomTerrain: rooms,
    staticTerrainData: _.mapValues(rooms, terrainStringToUint8),
    flags: flags.filter((f) => f.user === userId),
    accessibleRooms: JSON.stringify(Object.keys(rooms)),
    roomStatusData: { novice: {}, respawn: {} },
    transactions: { incoming: [], outgoing: [] },
    market: { orders: { all }, myOrders: _.cloneDeep(orders.filter((o) => o.user === userId)), history: {} },
    userPowerCreeps: _.indexBy(powerCreeps.filter((pc) => pc.user === userId), '_id'),
    userCodeTimestamp: 1,
    cpu: 100,
    cpuBucket: 10000,
    customObjectPrototypes: [],
    terminalConnectivity: grid,
  };
  const intents = {
    list: {},
    cpu: 0,
    set(id, name, data) {
      this.list[id] = this.list[id] || {};
      this.list[id][name] = data;
    },
    push(name, data, maxLen) {
      this.list[name] = this.list[name] || [];
      if (maxLen && this.list[name].length >= maxLen) return false;
      this.list[name].push(data);
      return true;
    },
    pushByName(id, name, data, maxLen) {
      this.list[id] = this.list[id] || {};
      this.list[id][name] = this.list[id][name] || [];
      if (maxLen && this.list[id][name].length >= maxLen) return false;
      this.list[id][name].push(data);
      return true;
    },
    remove(id, name) {
      if (this.list[id]) delete this.list[id][name];
    },
  };
  const globals = {
    RoomVisual: function () {},
    PathFinder: { search() { return { path: [], ops: 0, cost: 0, incomplete: false }; } },
  };
  const memory = { get() { return '{}'; }, set() {} };
  const silentConsole = { log() {}, warn() {}, error() {} };
  const cache = gameMod.init(
    globals,
    {},
    runtimeData,
    intents,
    memory,
    silentConsole,
    [],
    1000,
    () => 0,
    undefined,
    (fn) => fn,
    () => ({}),
    () => {},
  );
  return { Game: cache.globals.Game, globals: cache.globals, intents, runtimeData };
}

// A power creep or flag the user does not have is `undefined` to the API, which no script can
// call a method on; overtick must still reject it, as it does an API that throws.
function invokeGlobalIntent(Game, globals, intent) {
  const p = intent.payload || {};
  const pc = Object.values(Game.powerCreeps).find((c) => c.id === p.id);
  const flag = Game.flags[p.name];
  switch (intent.method) {
    case 'createPowerCreep':
      return globals.PowerCreep.create(p.name, p.className);
    case 'upgradePowerCreep':
      return pc ? pc.upgrade(p.power) : 'throw';
    case 'spawnPowerCreep': {
      const named = Game.powerCreeps[p.name];
      return named ? named.spawn(Game.getObjectById(p.powerSpawnId)) : 'throw';
    }
    case 'suicidePowerCreep':
      return pc ? pc.suicide() : 'throw';
    case 'deletePowerCreep':
      return pc ? pc.delete(!!p.cancel) : 'throw';
    case 'renamePowerCreep':
      return pc ? pc.rename(p.newName) : 'throw';
    case 'createFlag': {
      const made = Game.rooms[p.roomName].createFlag(p.x, p.y, p.flagName, p.color, p.secondaryColor);
      return typeof made === 'string' ? C.OK : made;
    }
    case 'removeFlag':
      return flag ? flag.remove() : 'throw';
    case 'setFlagPosition':
      return flag ? flag.setPosition(new globals.RoomPosition(p.x, p.y, p.roomName)) : 'throw';
    case 'setFlagColor':
      return flag ? flag.setColor(p.color, p.secondaryColor) : 'throw';
    case 'createOrder':
      // overtick's total of 0 stands for an official negative one.
      return Game.market.createOrder(p.type, p.resourceType, p.price, p.totalAmount || -1, p.roomName);
    case 'cancelOrder':
      return Game.market.cancelOrder(p.orderId);
    case 'changeOrderPrice':
      return Game.market.changeOrderPrice(p.orderId, p.newPrice);
    case 'extendOrder':
      return Game.market.extendOrder(p.orderId, p.addAmount);
    case 'deal':
      return Game.market.deal(p.orderId, p.amount, p.targetRoomName);
    default:
      throw new Error(`Unsupported global method: ${intent.method}`);
  }
}

function runQueries(ctx, queries) {
  const anyUser = Object.keys(ctx.users)[0];
  const { Game } = buildRuntimeForUser(anyUser, ctx);
  const nodeActive = {};
  for (const o of ctx.objects.filter((i) => i.type === C.STRUCTURE_TERMINAL_NODE)) {
    nodeActive[o._id] = Game.getObjectById(o._id).isActive();
  }
  return {
    connections: (queries.connections || []).map(([a, b]) => Game.map.hasTerminalConnection(a, b)),
    nodeActive,
    packedGrid: packTerminalGrid(ctx.grid),
    ordersFor: (queries.ordersFor || []).map((q) =>
      buildRuntimeForUser(q.user || anyUser, ctx)
        .Game.market.getAllOrders(null, q.roomName)
        .map((o) => o.id)
        .sort(),
    ),
  };
}

async function stepTick(time, rooms, spec) {
  const objects = await find('rooms.objects', {});
  const ctx = {
    time,
    rooms,
    users: await usersById(),
    objects,
    orders: await find('market.orders', {}),
    powerCreeps: await find('users.power_creeps', {}),
    flags: await find('rooms.flags', {}),
    grid: buildTerminalGrid(Object.keys(rooms), objects),
  };
  setTerminalConnectivity(ctx.grid);
  const result = runQueries(ctx, spec.queries || {});

  // Game prototypes write to the intents of the latest runtime built, so each user's intents
  // are all invoked before the next user's runtime exists.
  const calls = [];
  for (const [room, list] of Object.entries(spec.roomIntents || {})) {
    list.forEach((intent, i) => calls.push({ intent, room, i }));
  }
  (spec.globalIntents || []).forEach((intent, i) => calls.push({ intent, i }));
  result.roomCodes = _.mapValues(spec.roomIntents || {}, () => []);
  result.globalCodes = [];
  const runtimes = new Map();
  for (const user of _.uniq(calls.map((c) => c.intent.user))) {
    const rt = buildRuntimeForUser(user, ctx);
    runtimes.set(user, rt);
    for (const { intent, room, i } of calls.filter((c) => c.intent.user === user)) {
      if (!room) {
        result.globalCodes[i] = invokeGlobalIntent(rt.Game, rt.globals, intent);
        continue;
      }
      try {
        result.roomCodes[room][i] = invokeIntent(rt.Game, rt.globals, room, intent);
      } catch (e) {
        // An official API that throws records nothing; the Rust side must report an error code.
        if (!(e instanceof TypeError)) throw e;
        result.roomCodes[room][i] = 'throw';
      }
    }
  }

  // As in step.cjs: a room takes its users in the order of their first accepted intent there.
  const firstOk = (room, user) =>
    _.findIndex(spec.roomIntents[room] || [], (intent, i) => intent.user === user && result.roomCodes[room][i] === 0);
  const roomIntents = {};
  const globalIntents = {};
  for (const [user, rt] of runtimes) {
    const stored = utils.storeIntents(user, rt.intents.list, rt.runtimeData);
    if (stored.global) globalIntents[user] = stored.global;
    delete stored.global;
    for (const [room, objs] of Object.entries(stored)) {
      (roomIntents[room] = roomIntents[room] || []).push([firstOk(room, user), user, objs]);
    }
  }
  // Deals at equal distance run in the order the users' global intents came in.
  for (const user of _.uniq((spec.globalIntents || []).map((intent) => intent.user))) {
    if (globalIntents[user]) await insert('users.intents', [{ user, intents: globalIntents[user] }]);
  }
  for (const room of Object.keys(roomIntents)) {
    const ranked = _.sortBy(roomIntents[room], ([rank]) => (rank < 0 ? Infinity : rank));
    roomIntents[room] = Object.fromEntries(ranked.map(([, user, objs]) => [user, objs]));
  }
  for (const room of Object.keys(rooms)) {
    await runRoom(room, time, roomIntents[room] || {});
  }
  await runGlobal(time);
  return result;
}

// Official placement predicate: a position is valid iff the first random sample accepts it.
function isNodePosition(terrain, objects, x, y) {
  const samples = [(x + 0.5) / 50, (y + 0.5) / 50];
  const random = () => samples.shift() || 0;
  const blockers = driver.terminalNodes.getBlockerPositions(objects);
  const pos = driver.terminalNodes.findNodePosition(terrain, blockers, { random, attempts: 1 });
  return !!pos && pos.x === x && pos.y === y;
}

async function run(input) {
  const rooms = input.rooms || {};
  await open({
    rooms: Object.entries(rooms).map(([room, terrain]) => ({ room, terrain })),
    objects: input.objects || [],
    users: Object.values(input.users || {}),
    collections: {
      'market.orders': input.orders || [],
      'users.power_creeps': input.userPowerCreeps || [],
      'rooms.flags': input.flags || [],
    },
    idStart: 600000,
  });
  let time = input.time;
  const ticks = [];
  for (const spec of input.ticks || []) {
    ticks.push(await stepTick(time, rooms, spec));
    time += 1;
  }

  const objects = (await find('rooms.objects', {})).map((o) => Object.assign(cleanObject(o), { room: o.room }));
  const posChecks = (input.posChecks || []).map((c) =>
    isNodePosition(rooms[c.room], objects.filter((o) => o.room === c.room), c.x, c.y),
  );
  const byId = (a, b) => a._id.localeCompare(b._id);
  return {
    time,
    users: await usersById(),
    objects: objects.sort(byId),
    orders: (await find('market.orders', {})).sort(byId),
    transactions: await find('transactions', {}),
    userPowerCreeps: await find('users.power_creeps', {}),
    flags: await find('rooms.flags', {}),
    nowMs: Date.now(),
    ticks,
    posChecks,
  };
}

let buf = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {
  buf += chunk;
});
process.stdin.on('end', () => {
  run(JSON.parse(buf)).then(
    (result) => process.stdout.write(JSON.stringify(result), () => process.exit(0)),
    (e) => {
      console.error((e && e.stack) || e);
      process.exit(1);
    },
  );
});
