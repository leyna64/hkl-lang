# hkl language server

Editor support for hkl: errors and warnings while you type, syntax highlighting, types
on hover, go-to-definition, an outline and completion.

It is a side project next to the compiler and changes nothing in it. The server is
written in hkl, like the compiler, and is a package that depends on the compiler's
source (`lsp/server/hkl.toml`: `hklc = "../../src"`). It runs the compiler's real lexer,
parser, name resolution, type checker and borrow checker, so the editor reports exactly
what `hklc check` reports. There is no second implementation of the language to keep
in step.

```
lsp/
  server/         the language server (hkl, speaks LSP over stdin/stdout)
  server/tests/   its tests: real sessions with the built server
  server_legacy/  the earlier server written in Rust, kept for reference; it links the
                  frozen Rust compiler in src_legacy/ and is not built any more
  vscode/         the VS Code extension: grammar, language settings, and the client
  build.ps1       builds and tests the server, and packages the extension
```

## Install

```powershell
.\lsp\build.ps1 -Install
```

This builds the compiler with `bootstrap.ps1` if `build\hklc.exe` is not there yet,
builds the server with it into `build\hkl-lsp.exe`, runs the server's tests, packs the
server and the compiler into `lsp\vscode\hkl-vscode.vsix` together with the extension,
and installs that into VS Code. Open a `.hkl` file afterwards (reload windows that were
already open). Without `-Install` the script stops after building the `.vsix`.

Needs `clang` (as for the compiler), `node`/`npm` and, for `-Install`, `code` on the PATH.

**After the compiler changes, run the script again.** The server contains the compiler
it was built with; rebuilding is how the editor learns new syntax and rules. The
extension runs a copy of the server program, so rebuilding works while VS Code is open;
"hkl: Restart Language Server" in the command palette then switches to the new build.

To work on the server without reinstalling: build it with
`build\hklc.exe build lsp\server\main.hkl -o build\hkl-lsp.exe` (from the root of the
repository) and restart the server from the command palette. With the repository open
as a folder, the extension finds `build\hkl-lsp.exe` by itself when it brings no server
of its own; `hkl.server.path` can name any other.

## What it does

| Feature | How |
|---|---|
| Errors and warnings as you type | The compiler's parser, name resolution, type checker and borrow checker, on every change. What the code generator cannot build yet appears as a warning. |
| Programs of several files | Imports are followed like the compiler does: modules of the package (`import geometry::shapes;`), of its dependencies in `hkl.toml` (`import mathlib::stats;`) and of the standard library (`import std::text;`), with the three levels of visibility (`private`, the package, `public`) and names written with their module (`shapes::area`). A file that is open in the editor is read from the editor, saved or not, so an edit in one file shows at once in the files that import it. |
| Syntax highlighting | A TextMate grammar colours the file at once; the server then refines it with semantic tokens: it knows a `type` from an `enum` from an interface, a generic parameter, a parameter from a local, a method from a field, a library function. |
| Hover | The type of the expression under the cursor, the declaration of the name (also for the standard library: `println`, `List`, ...), and a line about a keyword such as `borrow`. |
| Go to definition | Types, enum variants, functions, methods, fields, parameters and generic parameters of the file and of the modules it imports. On an `import`, the file it names. The standard library has no file to go to: it is inside the compiler; hover shows its declarations. |
| Outline | Types with fields, enums with variants, interfaces, `extend` blocks with methods, functions, module-level variables. |
| Completion | Declarations of the file, the modules it imports and the language's built-in ones, keywords, names used in the file; after `Type::` its variants and methods; after `.` fields and methods. |

## Build, run and debug

The extension also carries the compiler (`hklc`), so the usual commands work on the
`.hkl` file that is open, with no `launch.json` or `tasks.json`:

| Key | What happens |
|---|---|
| Ctrl+Shift+B | Offers the tasks `hkl: build`, `hkl: run` and `hkl: check` for the open file. `build` can be made the default build task. |
| Ctrl+F5 (Run Without Debugging) | Builds the file and runs the program in a terminal, which stays open at the end and shows the exit code. |
| F5 (Start Debugging) | Builds with `hklc build --debug` and starts the program under a debugger. Breakpoints set in `.hkl` files stop there, and stepping follows the hkl source. |

The same is behind the run button in the editor title and the commands `hkl: Build
File`, `hkl: Run File` and `hkl: Debug File`.

- Programs are built into a `build` folder next to the main file: `main.exe`,
  `main-debug.exe`. Nothing else is left there: the LLVM IR the compiler generates
  on the way is removed after the build. The compiled units go into the compiler's
  cache, shared by all programs (`hklc cache` says where; see "The compiler" in
  `SPEC.md`). Files are saved before a build.
- If the build fails, the compiler's messages are shown in the "hkl" output.
- F5 hands the built program to a debugger for native code, because hkl compiles
  to native code through LLVM: the C/C++ extension (`ms-vscode.cpptools`) or CodeLLDB
  (`vadimcn.vscode-lldb`). Without either the program just runs, and a message says so.
- `hklc build --debug` turns optimisation off and adds debug information: the line of
  every statement, and every variable under its hkl name with its type. A reference
  shows as a pointer, a `str` as a pointer and a length, an enum as its tag. `heap`
  variables are not shown. Functions of the standard library have no file on disk to
  step into.
- A `launch.json` entry of type `hkl` can set `program` (default `${file}`), `args`,
  `cwd`, `release` and `stopAtEntry`. A `tasks.json` entry of type `hkl` takes
  `command` (`build`, `run`, `check`), `file` and `release`.
- `hkl.compiler.path` names another compiler. Left empty, the one in the extension is
  used, then one built in the source tree (`build/hklc.exe`, by `bootstrap.ps1`), then
  `hklc` on the PATH. `clang` must be on the PATH, as for `hklc build`.

Limits, so nothing surprises:

- The server reports the first syntax error only, so a file with a syntax error shows that
  one error; type errors return once it parses. Highlighting, definitions and
  completion keep working meanwhile, because they are computed from tokens and do not
  need the file to parse.
- Go-to-definition does not resolve local variables, and for a method or field it
  offers every declaration of that name: the receiver's type is not consulted.
- Completion after `.` offers all fields and methods of the file, its imports and the
  built-in declarations, for the same reason. It also offers names another file keeps private; the
  checker then says so.
- Every open file is checked as if it were the main file of a program. Its package is
  the nearest directory above it with an `hkl.toml`, as in the compiler. Without any
  `hkl.toml` the compiler takes the directory of the main file; the server, which may
  be looking at a module deeper in the tree (`geometry/solids.hkl` importing
  `counter`), takes the nearest directory above the file in which all its imports exist.
- `hkl.toml` is read from disk: save it for a new dependency to count.
- An error inside an imported file is shown at the `import` that brings the file in,
  with the file and line in the message. Open that file to see it in place.
- A file that is not open is read from disk when something is checked. A change made
  to it outside the editor shows with the next edit of an open file.

## How it is built

`server/` is a package of hkl modules, each a port of the file of the same name in
`server_legacy/src/`:

- `analysis.hkl` is the only file that calls the compiler's parser, resolver, type
  checker, borrow checker and code generator. If their API changes, this is the place
  to adapt. It puts a program together the way `load` in the compiler's driver does
  (the document, the built-in declarations, the modules it imports, then linking), with
  the one difference that open files come from the editor. The Rust server ran each
  check on its own thread with a time limit and caught panics; hkl can do neither, so
  here the check simply runs, and a compiler bug that stops the compiler stops the
  server too (the editor then offers to restart it).
- `scan.hkl` uses only the lexer. It follows the nesting of `{ }` to find declarations
  and classifies every token for highlighting. After a token the lexer rejects, it
  starts again on the next line.
- `text.hkl` converts the compiler's byte offsets to the editor's UTF-16 positions.
- `json.hkl` reads and writes JSON (the Rust server had `serde_json`), `wire.hkl` the
  `Content-Length` framing of the messages, `uri.hkl` `file:` URIs.
- `main.hkl` is the protocol: the handlers and the main loop. The server is
  synchronous: after each message it checks every document that was edited and
  publishes its problems, then reads the next message. (The Rust server read messages
  on a thread of its own and checked edits only once no more were waiting, so a burst
  of edits was checked once; reading the input without waiting is not possible in hkl
  yet.) Requests are always answered from the check of the newest text.

## Tests

```powershell
build\hklc.exe run lsp\server\tests\protocol.hkl    # real sessions with build\hkl-lsp.exe
cd lsp\vscode; npm test                             # the grammar, tokenized with VS Code's engine
```

`lsp\server\tests\protocol.hkl` writes what an editor would send to a file, runs the
server with its input and output redirected, and checks the answers: problems
appearing and going as the text changes, hover, go-to-definition, the outline,
completion, semantic tokens, the standard library, a program of several files open
and changed without saving, unknown requests, the message framing, `file:` URIs and the
token legend. It takes another server as its first argument and a part of a test name
as its second.

## Other editors

The server is editor-neutral. Any LSP client can start `hkl-lsp` (no arguments, stdio)
for `.hkl` files. Neovim, for instance:

```lua
vim.filetype.add({ extension = { hkl = 'hkl' } })
vim.api.nvim_create_autocmd('FileType', {
  pattern = 'hkl',
  callback = function()
    vim.lsp.start({ name = 'hkl-lsp', cmd = { 'hkl-lsp' } })
  end,
})
```

Semantic tokens colour keywords, names and numbers there too; strings and comments
need the editor's own syntax file.
