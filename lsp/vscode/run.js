// Building, running and debugging from the editor, with the usual commands:
//
//   Ctrl+Shift+B   build the file that is open
//   Ctrl+F5        build and run it in a terminal
//   F5             build it for a debugger and step through the hkl source
//
// The compiler does the work. For F5 it builds with `--debug`, which marks every
// statement with its hkl line, and the program is then handed to a debugger for native
// code (the C/C++ extension, or CodeLLDB): breakpoints set in a `.hkl` file stop there.

const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');
const vscode = require('vscode');
const { COMPILER, compilerCandidates, outputFor, buildArgs, nativeDebugConfig } = require('./runconfig');

/** @type {vscode.OutputChannel | undefined} */
let channel;

function output() {
    channel ??= vscode.window.createOutputChannel('hkl');
    return channel;
}

/** Where the compiler is: the setting, the extension, a local build, the PATH. */
function findCompiler(context) {
    const configured = vscode.workspace.getConfiguration('hkl').get('compiler.path');
    if (configured) {
        return configured;
    }
    const folders = (vscode.workspace.workspaceFolders ?? []).map((folder) => folder.uri.fsPath);
    return compilerCandidates(context.extensionPath, folders).find((candidate) => fs.existsSync(candidate)) ?? COMPILER;
}

/** The `.hkl` file in the active editor, if there is one. */
function activeFile() {
    const document = vscode.window.activeTextEditor?.document;
    return document && document.languageId === 'hkl' && document.uri.scheme === 'file' ? document.uri.fsPath : undefined;
}

function needFile() {
    const file = activeFile();
    if (!file) {
        vscode.window.showInformationMessage('hkl: open a saved .hkl file to build or run it.');
    }
    return file;
}

/**
 * Builds `file`. The compiler's messages go to the "hkl" output, which is shown when
 * the build fails. Gives the path of the program, or `undefined`.
 */
async function build(context, file, kind) {
    // The compiler reads the files from disk.
    await vscode.workspace.saveAll(false);
    const exe = outputFor(file, kind);
    const compiler = findCompiler(context);
    const out = output();
    out.clear();
    out.appendLine(`> ${compiler} ${buildArgs(file, exe, kind).join(' ')}`);
    try {
        fs.mkdirSync(path.dirname(exe), { recursive: true });
    } catch (error) {
        vscode.window.showErrorMessage(`hkl: cannot create ${path.dirname(exe)}: ${error}`);
        return undefined;
    }
    const code = await vscode.window.withProgress(
        { location: vscode.ProgressLocation.Window, title: `hkl: building ${path.basename(file)}` },
        () =>
            new Promise((resolve) => {
                const child = spawn(compiler, buildArgs(file, exe, kind), { cwd: path.dirname(file) });
                child.stdout.on('data', (data) => out.append(data.toString()));
                child.stderr.on('data', (data) => out.append(data.toString()));
                child.on('error', (error) => {
                    out.appendLine(
                        `cannot run the compiler (${compiler}): ${error.message}\n` +
                            'Build it with `cargo build --release` in the hkl source tree, or set "hkl.compiler.path".',
                    );
                    resolve(-1);
                });
                child.on('close', (status) => resolve(status ?? -1));
            }),
    );
    if (code !== 0) {
        out.show(true);
        vscode.window.showErrorMessage(`hkl: ${path.basename(file)} did not build. The messages are in the "hkl" output.`);
        return undefined;
    }
    out.appendLine(`built ${exe}`);
    return exe;
}

/**
 * Runs a program in a terminal of its own. The terminal stays open when the program
 * ends, so its output and exit code can be read.
 */
function runInTerminal(exe, args, cwd) {
    const emitter = new vscode.EventEmitter();
    /** @type {import('child_process').ChildProcess | undefined} */
    let child;
    let ended = false;
    const write = (text) => emitter.fire(text.replace(/\r?\n/g, '\r\n'));
    const pty = {
        onDidWrite: emitter.event,
        open() {
            child = spawn(exe, args, { cwd });
            child.stdout.on('data', (data) => write(data.toString()));
            child.stderr.on('data', (data) => write(data.toString()));
            child.on('error', (error) => {
                ended = true;
                write(`\ncannot run ${exe}: ${error.message}\n`);
            });
            child.on('close', (code, signal) => {
                ended = true;
                write(`\n[${path.basename(exe)} ended with ${signal ? `signal ${signal}` : `exit code ${code}`}. Press a key to close.]\n`);
            });
        },
        close() {
            child?.kill();
        },
        handleInput(data) {
            if (ended) {
                terminal.dispose();
            } else if (data === '\x03') {
                // Ctrl+C
                child?.kill();
            } else {
                // What is typed goes to the program, a line at a time as far as it can tell.
                const text = data.replace(/\r/g, '\n');
                write(text);
                child?.stdin.write(text);
            }
        },
    };
    const terminal = vscode.window.createTerminal({ name: `hkl: ${path.basename(exe)}`, pty });
    terminal.show();
}

function installedDebuggers() {
    return {
        cpptools: vscode.extensions.getExtension('ms-vscode.cpptools') !== undefined,
        codelldb: vscode.extensions.getExtension('vadimcn.vscode-lldb') !== undefined,
    };
}

/** Turns "run this hkl file" into something VS Code can start. */
function debugProvider(context) {
    return {
        resolveDebugConfiguration(_folder, config) {
            // F5 without a launch.json: run the file that is open.
            if (!config.type && !config.request && !config.name) {
                if (!needFile()) {
                    return undefined;
                }
                config.type = 'hkl';
                config.request = 'launch';
                config.name = 'Run hkl file';
            }
            config.program ??= '${file}';
            return config;
        },

        async resolveDebugConfigurationWithSubstitutedVariables(_folder, config) {
            const file = config.program;
            if (!file || !fs.existsSync(file)) {
                vscode.window.showErrorMessage(`hkl: cannot find the program to run: ${file}`);
                return undefined;
            }
            const stepping = !config.noDebug;
            const kind = config.release ? 'release' : stepping ? 'debug' : 'plain';
            const exe = await build(context, file, kind);
            if (!exe) {
                return undefined;
            }
            const args = config.args ?? [];
            const cwd = config.cwd ?? path.dirname(file);
            if (!stepping) {
                runInTerminal(exe, args, cwd);
                return undefined;
            }
            const native = nativeDebugConfig(installedDebuggers(), {
                name: config.name,
                exe,
                args,
                cwd,
                stopAtEntry: config.stopAtEntry ?? false,
            });
            if (!native) {
                vscode.window.showWarningMessage(
                    'hkl: stepping through a program needs a debugger for native code: install the C/C++ extension ' +
                        '(ms-vscode.cpptools) or CodeLLDB (vadimcn.vscode-lldb). The program runs without one for now.',
                );
                runInTerminal(exe, args, cwd);
                return undefined;
            }
            return native;
        },
    };
}

/** The tasks for the file that is open: what Ctrl+Shift+B and "Run Task" offer. */
function taskProvider(context) {
    const make = (definition) => {
        const file = definition.file ?? activeFile();
        if (!file) {
            return undefined;
        }
        const kind = definition.release ? 'release' : 'plain';
        const compiler = findCompiler(context);
        const name = path.basename(file);
        const cwd = path.dirname(file);
        let args;
        let label;
        if (definition.command === 'build') {
            const exe = outputFor(file, kind);
            fs.mkdirSync(path.dirname(exe), { recursive: true });
            args = buildArgs(file, exe, kind);
            label = `build ${name}`;
        } else {
            args = [definition.command, file];
            if (definition.command === 'run' && definition.release) {
                args.push('--release');
            }
            label = `${definition.command} ${name}`;
        }
        const scope = vscode.workspace.getWorkspaceFolder(vscode.Uri.file(file)) ?? vscode.TaskScope.Workspace;
        const task = new vscode.Task(definition, scope, label, 'hkl', new vscode.ProcessExecution(compiler, args, { cwd }), []);
        if (definition.command === 'build') {
            task.group = vscode.TaskGroup.Build;
        }
        task.presentationOptions = { clear: true, showReuseMessage: false };
        return task;
    };
    return {
        provideTasks() {
            return ['build', 'run', 'check'].map((command) => make({ type: 'hkl', command })).filter((task) => task !== undefined);
        },
        resolveTask(task) {
            return ['build', 'run', 'check'].includes(task.definition.command) ? make(task.definition) : undefined;
        },
    };
}

function register(context) {
    const launch = (noDebug) => async () => {
        const file = needFile();
        if (file) {
            const folder = vscode.workspace.getWorkspaceFolder(vscode.Uri.file(file));
            const name = `${noDebug ? 'Run' : 'Debug'} ${path.basename(file)}`;
            await vscode.debug.startDebugging(folder, { type: 'hkl', request: 'launch', name, program: file }, { noDebug });
        }
    };
    context.subscriptions.push(
        vscode.debug.registerDebugConfigurationProvider('hkl', debugProvider(context)),
        vscode.tasks.registerTaskProvider('hkl', taskProvider(context)),
        vscode.commands.registerCommand('hkl.runFile', launch(true)),
        vscode.commands.registerCommand('hkl.debugFile', launch(false)),
        vscode.commands.registerCommand('hkl.buildFile', async () => {
            const file = needFile();
            const exe = file && (await build(context, file, 'plain'));
            if (exe) {
                vscode.window.setStatusBarMessage(`hkl: built ${exe}`, 5000);
            }
        }),
        { dispose: () => channel?.dispose() },
    );
}

module.exports = { register };
