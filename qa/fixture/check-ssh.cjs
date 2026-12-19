'use strict';
// QA only: verify the flat Windows install before starting a peer.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { createRequire } = require('node:module');
const lock = require('./package-lock.json').packages;
const direct = require('./package.json').dependencies;
const modules = path.join(__dirname, 'node_modules');
// createRequire alone does not check whether the calling script exists.
function peerRequire(relative) {
  const file = path.resolve(__dirname, relative);
  const stat = fs.lstatSync(file);
  assert.ok(stat.isFile() && stat.size > 0, `missing or empty peer: ${relative}`);
  assert.equal(fs.realpathSync(file), file, `unexpected peer location: ${relative}`);
  return createRequire(file);
}
const fixture = peerRequire('../../crates/ptsr-ssh/tests/fixture.cjs');
const interactive = peerRequire('ssh_interactive_peer.cjs');
const entries = new Map();
assert.deepEqual(lock[''].dependencies, direct);
for (const [key, pkg] of Object.entries(lock)) {
  if (!key) continue;
  assert.match(key, /^node_modules\/[a-z0-9-]+$/);
  const name = path.basename(key);
  const dir = path.join(modules, name);
  assert.equal(fs.realpathSync(dir), dir, `unexpected package location: ${name}`);
  const manifest = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'));
  assert.equal(manifest.name, name);
  assert.equal(manifest.version, pkg.version, `unexpected version: ${name}`);
  assert.deepEqual(manifest.dependencies || {}, pkg.dependencies || {});
  const main = fs.realpathSync(require.resolve(dir));
  assert.ok(main.startsWith(dir + path.sep), `unexpected entry: ${name}`);
  entries.set(name, main);
}
for (const [name, main] of entries) {
  const from = createRequire(main);
  const deps = lock[`node_modules/${name}`].dependencies || {};
  for (const dep of Object.keys(deps)) {
    assert.equal(from.resolve(dep), entries.get(dep), `unexpected dependency: ${name} -> ${dep}`);
  }
}
for (const [name, variable] of [['ssh2', 'PTSR_QA_SSH2'], ['node-pty', 'PTSR_QA_NODE_PTY']]) {
  const dir = path.join(modules, name);
  assert.equal(direct[name], lock[`node_modules/${name}`].version);
  assert.equal(process.env[variable], dir, `set ${variable} to ${dir}`);
  assert.equal(fixture.resolve(dir), entries.get(name));
  if (name === 'ssh2') assert.equal(interactive.resolve(dir), entries.get(name));
}
for (const main of entries.values()) require(main);
for (const file of Object.keys(require.cache)) {
  if (file === __filename || file === require.resolve('./package.json') || file === require.resolve('./package-lock.json')) continue;
  assert.ok(fs.realpathSync(file).startsWith(modules + path.sep), 'external module loaded');
}
console.log(`SSH fixture: ${entries.size} local packages verified`);
