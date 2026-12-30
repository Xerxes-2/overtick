'use strict';

const driver = require('./real_driver.cjs');
const C = driver.constants;
const path = require('path');
const engineSrc = path.join(path.dirname(require.resolve('@screeps/engine/package.json')), 'src');
const utils = require(path.join(engineSrc, 'utils'));
const terminalNetwork = require(path.join(engineSrc, 'terminal-network'));

// Shared by step.cjs and world_step.cjs.

// Calls the official game API method an exported overtick intent names.
function invokeIntent(Game, globals, roomName, intent) {
  const p = intent.payload || {};
  if (intent.method === 'createConstructionSite') {
    const room = Game.rooms[roomName];
    return room ? room.createConstructionSite(p.x, p.y, p.structureType, p.name) : C.ERR_NOT_FOUND;
  }
  if (intent.method === 'removeConstructionSite') {
    const site = Game.getObjectById(p.id);
    return site ? site.remove() : C.ERR_NOT_FOUND;
  }
  if (intent.method === 'destroyStructure') {
    const st = Game.getObjectById(p.id);
    return st ? st.destroy() : C.ERR_NOT_FOUND;
  }
  const actor = Game.getObjectById(intent.actor);
  if (!actor) {
    return C.ERR_NOT_FOUND;
  }
  switch (intent.method) {
    case 'move':
      return actor.move(p.direction);
    case 'usePower':
      return actor.usePower(p.power, p.id ? Game.getObjectById(p.id) : undefined);
    case 'enableRoom':
      return actor.enableRoom(Game.getObjectById(p.id));
    case 'renew':
      return actor.renew(Game.getObjectById(p.id));
    case 'moveToCreep':
      return actor.move(Game.getObjectById(p.id));
    case 'pull':
      return actor.pull(Game.getObjectById(p.id));
    case 'harvest':
      return actor.harvest(Game.getObjectById(p.id));
    case 'attack':
      return actor.attack(Game.getObjectById(p.id));
    case 'rangedAttack':
      return actor.rangedAttack(Game.getObjectById(p.id));
    case 'rangedMassAttack':
      return actor.rangedMassAttack();
    case 'heal':
      return actor.heal(Game.getObjectById(p.id));
    case 'rangedHeal':
      return actor.rangedHeal(Game.getObjectById(p.id));
    case 'drop':
      return actor.drop(p.resourceType, p.amount);
    case 'pickup':
      return actor.pickup(Game.getObjectById(p.id));
    case 'transfer':
      return actor.transfer(Game.getObjectById(p.id), p.resourceType, p.amount);
    case 'withdraw':
      return actor.withdraw(Game.getObjectById(p.id), p.resourceType, p.amount);
    case 'build':
      return actor.build(Game.getObjectById(p.id));
    case 'repair':
      return actor.repair(Game.getObjectById(p.id));
    case 'dismantle':
      return actor.dismantle(Game.getObjectById(p.id));
    case 'claimController':
      return actor.claimController(Game.getObjectById(p.id));
    case 'upgradeController':
      return actor.upgradeController(Game.getObjectById(p.id));
    case 'reserveController':
      return actor.reserveController(Game.getObjectById(p.id));
    case 'attackController':
      return actor.attackController(Game.getObjectById(p.id));
    case 'generateSafeMode':
      return actor.generateSafeMode(Game.getObjectById(p.id));
    case 'signController':
      return actor.signController(Game.getObjectById(p.id), p.text);
    case 'runReaction':
      return actor.runReaction(Game.getObjectById(p.lab1), Game.getObjectById(p.lab2));
    case 'reverseReaction':
      return actor.reverseReaction(Game.getObjectById(p.lab1), Game.getObjectById(p.lab2));
    case 'boostCreep':
      return actor.boostCreep(Game.getObjectById(p.id), p.bodyPartsCount);
    case 'unboostCreep':
      return actor.unboostCreep(Game.getObjectById(p.id));
    case 'unclaim':
      return actor.unclaim();
    case 'activateSafeMode':
      return actor.activateSafeMode();
    case 'suicide':
      return actor.suicide();
    case 'say':
      return actor.say(p.message, p.isPublic);
    case 'spawnCreep': {
      const opts = {};
      if (Array.isArray(p.directions)) {
        opts.directions = p.directions;
      }
      if (Array.isArray(p.energyStructures)) {
        opts.energyStructures = p.energyStructures.map((id) => Game.getObjectById(id));
      }
      return actor.spawnCreep(p.body, p.name, opts);
    }
    case 'cancelSpawning':
      return actor.spawning ? actor.spawning.cancel() : C.ERR_INVALID_TARGET;
    case 'setDirections':
      return actor.spawning ? actor.spawning.setDirections(p.directions) : C.ERR_INVALID_TARGET;
    case 'renewCreep':
      return actor.renewCreep(Game.getObjectById(p.id));
    case 'recycleCreep':
      return actor.recycleCreep(Game.getObjectById(p.id));
    case 'towerAttack':
      return actor.attack(Game.getObjectById(p.id));
    case 'towerHeal':
      return actor.heal(Game.getObjectById(p.id));
    case 'towerRepair':
      return actor.repair(Game.getObjectById(p.id));
    case 'linkTransfer':
      return actor.transferEnergy(Game.getObjectById(p.id), p.amount);
    case 'processPower':
      return actor.processPower();
    case 'launchNuke':
      return actor.launchNuke(new globals.RoomPosition(p.x, p.y, p.roomName));
    case 'produce':
      return actor.produce(p.resourceType);
    case 'setPublic':
      return actor.setPublic(p.isPublic);
    case 'observeRoom':
      return actor.observeRoom(p.roomName);
    case 'terminalSend':
      return actor.send(p.resourceType, p.amount, p.targetRoomName, p.description);
    default:
      throw new Error(`Unsupported oracle intent method: ${intent.method}`);
  }
}

// An object as the comparison sees it: no engine scratch fields, action log or room.
function cleanObject(obj) {
  const out = {};
  for (const [k, v] of Object.entries(obj)) {
    if (k.startsWith('_') && k !== '_id') continue;
    if (k === 'actionLog' || k === 'room') continue;
    if (k === 'body' && Array.isArray(v)) {
      out.body = v.map(({ type, hits, boost }) => (boost ? { type, hits, boost } : { type, hits }));
    } else {
      out[k] = v;
    }
  }
  return out;
}

// Port of driver runtime/mapgrid.js `_buildGridData`: plain edge tiles per side.
function buildGridData(rooms) {
  const sides = { t: [0, 0, 1, 0], r: [49, 0, 0, 1], b: [0, 49, 1, 0], l: [0, 0, 0, 1] };
  const gridData = {};
  for (const room of rooms) {
    const data = {};
    for (const [side, [sx, sy, dx, dy]] of Object.entries(sides)) {
      let exits = 0;
      for (let i = 0; i < 50; i++) if (room.terrain[(sy + dy * i) * 50 + sx + dx * i] === '0') exits++;
      if (exits > 0) data[side] = exits;
    }
    const [x, y] = utils.roomNameToXY(room.name);
    gridData[`${x},${y}`] = data;
  }
  return gridData;
}

// The driver builds the terminal grid outside the official packages.
function buildTerminalGrid(roomNames, objects) {
  const pos = roomNames.map(terminalNetwork.parseRoomName);
  const xs = pos.map((p) => p.x);
  const ys = pos.map((p) => p.y);
  const x = Math.min(...xs);
  const y = Math.min(...ys);
  const activeRooms = objects
    .filter((o) => o.type === C.STRUCTURE_TERMINAL_NODE && o.active && o.hits > 0)
    .map((o) => o.room);
  return terminalNetwork.buildGrid(activeRooms, {
    x,
    y,
    width: Math.max(...xs) - x + 1,
    height: Math.max(...ys) - y + 1,
  });
}

// Each object's non-null `actionLog` entries, by id.
function actionLogs(objects) {
  const out = {};
  for (const o of Object.values(objects)) {
    if (!o.actionLog) continue;
    const log = Object.fromEntries(Object.entries(o.actionLog).filter(([, v]) => v !== null));
    out[o._id] = { type: o.type, log };
  }
  return out;
}

const packTerminalGrid = (grid) => Buffer.from(terminalNetwork.packActive(grid)).toString('hex');

module.exports = { invokeIntent, cleanObject, buildGridData, buildTerminalGrid, packTerminalGrid, actionLogs };
