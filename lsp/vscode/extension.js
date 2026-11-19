// Starts the hkl language server for `.hkl` files, and adds build, run and debug
// (see `run.js`).
//
// The syntax highlighting itself needs no code: the grammar in `syntaxes/` colours a
// file the moment it opens. The server then adds what only the compiler knows:
// errors and warnings while typing, the kind of every name, types on hover.

const fs = require('fs');
const os = require('os');
const path = require('path');
const vscode = require('vscode');
const { LanguageClient, TransportKind } = require('vscode-languageclient/node');
const run = require('./run');

const EXE = process.platform === 'win32' ? 'hkl-lsp.exe' : 'hkl-lsp';

/** @type {LanguageClient | undefined} */
let client;

/** Where the server program is: the setting, the extension, a local build, the PATH. */
function findServer(context) {
    const configured = vscode.workspace.getConfiguration('hkl').get('server.path');
    if (configured) {
        return configured;
    }
    const candidates = [path.join(context.extensionPath, 'server', EXE)];
    // When the extension runs from the compiler's source tree, or a folder of that
    // tree is open, a server built there (`build/hkl-lsp.exe`) is used.
    const roots = [path.join(context.extensionPath, '..', '..')];
    for (const folder of vscode.workspace.workspaceFolders ?? []) {
        roots.push(folder.uri.fsPath);
    }
    for (const root of roots) {
        candidates.push(path.join(root, 'build', EXE));
    }
    return candidates.find((candidate) => fs.existsSync(candidate)) ?? EXE;
}

/**
 * Runs a copy of the server instead of the file itself. A running program cannot be
 * overwritten on Windows, and the server is rebuilt whenever the compiler changes:
 * with a copy, the server can be rebuilt while the editor is open, and
 * "hkl: Restart Language Server" picks up the new build.
 */
function copyForRunning(server, context) {
    try {
        if (!path.isAbsolute(server) || !fs.existsSync(server)) {
            return server;
        }
        const dir = path.join(context.globalStorageUri.fsPath, 'running');
        fs.mkdirSync(dir, { recursive: true });
        for (const old of fs.readdirSync(dir)) {
            // Copies still in use by another window cannot be removed; that is fine.
            fs.rm(path.join(dir, old), { force: true }, () => {});
        }
        const stamp = Math.floor(fs.statSync(server).mtimeMs);
        const copy = path.join(dir, `${stamp}-${process.pid}-${EXE}`);
        fs.copyFileSync(server, copy);
        if (process.platform !== 'win32') {
            fs.chmodSync(copy, 0o755);
        }
        return copy;
    } catch (error) {
        console.warn(`hkl: running the server in place: ${error}`);
        return server;
    }
}

async function start(context) {
    const found = findServer(context);
    const command = copyForRunning(found, context);
    client = new LanguageClient(
        'hkl',
        'hkl language server',
        { command, args: [], transport: TransportKind.stdio, options: { cwd: os.tmpdir() } },
        { documentSelector: [{ language: 'hkl' }] },
    );
    try {
        await client.start();
    } catch (error) {
        client = undefined;
        vscode.window.showErrorMessage(
            `hkl: could not start the language server (${found}). Build it with ` +
                '`build/hklc.exe build lsp/server/main.hkl -o build/hkl-lsp.exe` in the hkl source tree, ' +
                'or set "hkl.server.path". Syntax colours still work. ' +
                `(${error})`,
        );
    }
}

async function stop() {
    const running = client;
    client = undefined;
    if (running) {
        await running.stop().catch(() => {});
    }
}

async function activate(context) {
    run.register(context);
    context.subscriptions.push(
        vscode.commands.registerCommand('hkl.restartServer', async () => {
            await stop();
            await start(context);
        }),
        vscode.workspace.onDidChangeConfiguration(async (event) => {
            if (event.affectsConfiguration('hkl.server.path')) {
                await stop();
                await start(context);
            }
        }),
    );
    await start(context);
}

function deactivate() {
    return stop();
}

module.exports = { activate, deactivate };
