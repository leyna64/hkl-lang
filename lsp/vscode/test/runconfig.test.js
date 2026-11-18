// Tests for the parts of build/run/debug that need no editor.

const assert = require('assert');
const path = require('path');
const { compilerCandidates, outputFor, buildArgs, nativeDebugConfig } = require('../runconfig');

const exeSuffix = process.platform === 'win32' ? '.exe' : '';
const file = path.join('work', 'app', 'main.hkl');

// The program goes into `build` next to the file; each kind of build has its own name.
assert.strictEqual(outputFor(file, 'plain'), path.join('work', 'app', 'build', `main${exeSuffix}`));
assert.strictEqual(outputFor(file, 'debug'), path.join('work', 'app', 'build', `main-debug${exeSuffix}`));
assert.strictEqual(outputFor(file, 'release'), path.join('work', 'app', 'build', `main-release${exeSuffix}`));

assert.deepStrictEqual(buildArgs(file, 'out', 'plain'), ['build', file, '-o', 'out']);
assert.deepStrictEqual(buildArgs(file, 'out', 'debug'), ['build', file, '-o', 'out', '--debug']);
assert.deepStrictEqual(buildArgs(file, 'out', 'release'), ['build', file, '-o', 'out', '--release']);

// The compiler that comes with the extension is preferred over a local build.
const candidates = compilerCandidates(path.join('ext'), [path.join('folder')]);
assert.ok(candidates[0].startsWith(path.join('ext', 'server')));
assert.ok(candidates.some((c) => c.startsWith(path.join('folder', 'target', 'release'))));
assert.ok(candidates.some((c) => c.startsWith(path.join('folder', 'target', 'debug'))));

// The debugger that takes over depends on the platform and on what is installed.
const launch = { name: 'Run', exe: 'main.exe', args: ['a'], cwd: 'dir', stopAtEntry: false };
assert.strictEqual(nativeDebugConfig({ cpptools: true, codelldb: true }, launch, 'win32').type, 'cppvsdbg');
assert.strictEqual(nativeDebugConfig({ cpptools: false, codelldb: true }, launch, 'win32').type, 'lldb');
assert.strictEqual(nativeDebugConfig({ cpptools: true, codelldb: true }, launch, 'linux').type, 'lldb');
const gdb = nativeDebugConfig({ cpptools: true, codelldb: false }, launch, 'linux');
assert.deepStrictEqual([gdb.type, gdb.MIMode, gdb.program, gdb.args, gdb.cwd], ['cppdbg', 'gdb', 'main.exe', ['a'], 'dir']);
assert.strictEqual(nativeDebugConfig({ cpptools: true, codelldb: false }, launch, 'darwin').MIMode, 'lldb');
assert.strictEqual(nativeDebugConfig({ cpptools: false, codelldb: false }, launch, 'win32'), undefined);

console.log('runconfig tests passed');
