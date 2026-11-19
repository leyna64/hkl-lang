//! Starts the real server and talks to it the way an editor does.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

const URI: &str = "file:///test.hkl";

impl Client {
    fn start() -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hkl-lsp"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("the server starts");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut client = Client { child, stdin, stdout, next_id: 1 };
        let reply = client.request("initialize", json!({ "capabilities": {} }));
        assert_eq!(reply["capabilities"]["hoverProvider"], true);
        client.notify("initialized", json!({}));
        client
    }

    fn send(&mut self, message: Value) {
        let body = message.to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn read(&mut self) -> Value {
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert!(self.stdout.read_line(&mut line).unwrap() > 0, "the server closed its output");
            if line.trim().is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix("Content-Length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        self.stdout.read_exact(&mut body).unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// Sends a request and returns its result, skipping notifications that arrive first.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let message = self.read();
            if message["id"] == id {
                assert!(message.get("error").is_none(), "{method} failed: {message}");
                return message["result"].clone();
            }
        }
    }

    /// The next published diagnostics.
    fn diagnostics(&mut self) -> Vec<Value> {
        loop {
            let message = self.read();
            if message["method"] == "textDocument/publishDiagnostics" {
                assert_eq!(message["params"]["uri"], URI);
                return message["params"]["diagnostics"].as_array().unwrap().clone();
            }
        }
    }

    fn open(&mut self, text: &str) -> Vec<Value> {
        self.notify("textDocument/didOpen", json!({ "textDocument": { "uri": URI, "languageId": "hkl", "version": 1, "text": text } }));
        self.diagnostics()
    }

    fn change(&mut self, version: u64, text: &str) {
        self.notify(
            "textDocument/didChange",
            json!({ "textDocument": { "uri": URI, "version": version }, "contentChanges": [{ "text": text }] }),
        );
    }

    fn at(&mut self, method: &str, line: u32, character: u32) -> Value {
        self.request(method, json!({ "textDocument": { "uri": URI }, "position": { "line": line, "character": character } }))
    }

    fn stop(mut self) {
        assert_eq!(self.request("shutdown", Value::Null), Value::Null);
        self.notify("exit", Value::Null);
        assert!(self.child.wait().unwrap().success());
    }
}

const GOOD: &str = "type Vec2 {
    float32 x;
    float32 y;
}

float32 width(ref Vec2 v) {
    return v.x;
}

int main() {
    Vec2 point = new Vec2(1.0, 2.0);
    float32 w = width(ref point);
    println(\"done\");
    return 0;
}

import std::io;
import std::list;
";

#[test]
fn errors_appear_and_disappear_as_the_text_changes() {
    let mut client = Client::start();
    assert_eq!(client.open(GOOD), Vec::<Value>::new());

    // A type error: a `bool` cannot hold a number.
    let broken = GOOD.replace("float32 w = width(ref point);", "bool w = width(ref point);");
    client.change(2, &broken);
    let found = client.diagnostics();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["severity"], 1);
    assert_eq!(found[0]["source"], "hkl");
    assert_eq!(found[0]["range"]["start"]["line"], 11);

    // A syntax error while typing.
    client.change(3, &GOOD.replace("return 0;", "return 0"));
    let found = client.diagnostics();
    assert_eq!(found.len(), 1, "{found:?}");
    let line = found[0]["range"]["start"]["line"].as_u64().unwrap();
    assert!(line == 13 || line == 14, "the missing `;` is reported near `return 0`, not at line {line}");

    client.change(4, GOOD);
    assert_eq!(client.diagnostics(), Vec::<Value>::new());
    client.stop();
}

#[test]
fn several_quick_edits_are_checked_once() {
    let mut client = Client::start();
    client.open(GOOD);
    // Written in one go, so the server finds them all waiting.
    let mut burst = String::new();
    for version in 2..40 {
        let text = if version == 39 { GOOD.replace("return 0;", "return true;") } else { format!("{GOOD}// {version}\n") };
        let body = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": { "textDocument": { "uri": URI, "version": version }, "contentChanges": [{ "text": text }] },
        })
        .to_string();
        burst.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    }
    client.stdin.write_all(burst.as_bytes()).unwrap();
    client.stdin.flush().unwrap();
    // Whatever was published in between, the last word is about the last text.
    let mut last = client.diagnostics();
    let mut rounds = 1;
    while last.is_empty() {
        last = client.diagnostics();
        rounds += 1;
    }
    assert_eq!(last.len(), 1);
    assert!(rounds < 38, "every edit was checked on its own");
    client.stop();
}

#[test]
fn hover_shows_types() {
    let mut client = Client::start();
    client.open(GOOD);
    // `point` in `width(ref point)`.
    let hover = client.at("textDocument/hover", 11, 27);
    let text = hover["contents"]["value"].as_str().unwrap();
    assert!(text.contains("point: Vec2"), "{text}");
    // `width` shows its declaration.
    let hover = client.at("textDocument/hover", 11, 18);
    let text = hover["contents"]["value"].as_str().unwrap();
    assert!(text.contains("float32 width(ref Vec2 v)"), "{text}");
    // A library function shows the declaration in its module.
    let hover = client.at("textDocument/hover", 12, 6);
    let text = hover["contents"]["value"].as_str().unwrap();
    assert!(text.contains("void println(ref str text)"), "{text}");
    // A passing mode explains itself.
    let hover = client.at("textDocument/hover", 11, 23);
    assert!(hover["contents"]["value"].as_str().unwrap().contains("shared read-only reference"));
    // Nothing to say about a blank line.
    assert_eq!(client.at("textDocument/hover", 4, 0), Value::Null);
    client.stop();
}

#[test]
fn definition_outline_completion_and_colours() {
    let mut client = Client::start();
    client.open(GOOD);

    let locations = client.at("textDocument/definition", 11, 18);
    assert_eq!(locations[0]["range"]["start"], json!({ "line": 5, "character": 8 }));
    let locations = client.at("textDocument/definition", 10, 6);
    assert_eq!(locations[0]["range"]["start"], json!({ "line": 0, "character": 5 }));

    let outline = client.request("textDocument/documentSymbol", json!({ "textDocument": { "uri": URI } }));
    let names: Vec<&str> = outline.as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["Vec2", "width", "main"]);
    assert_eq!(outline[0]["children"][1]["name"], "y");

    let labels = |reply: &Value| -> Vec<String> {
        reply["items"].as_array().unwrap().iter().map(|item| item["label"].as_str().unwrap().to_string()).collect()
    };
    let general = labels(&client.at("textDocument/completion", 12, 4));
    for wanted in ["width", "Vec2", "point", "println", "List", "return", "float32"] {
        assert!(general.contains(&wanted.to_string()), "`{wanted}` is missing");
    }
    client.change(2, &GOOD.replace("return 0;", "point.\n    Error::\n    return 0;"));
    let members = labels(&client.at("textDocument/completion", 13, 10));
    assert!(members.contains(&"x".to_string()) && members.contains(&"len".to_string()), "{members:?}");
    assert!(!members.contains(&"width".to_string()));
    let variants = labels(&client.at("textDocument/completion", 14, 11));
    assert!(variants.contains(&"NotFound".to_string()) && !variants.contains(&"x".to_string()), "{variants:?}");

    // The text is broken now, and still coloured.
    let tokens = client.request("textDocument/semanticTokens/full", json!({ "textDocument": { "uri": URI } }));
    let data: Vec<u64> = tokens["data"].as_array().unwrap().iter().map(|n| n.as_u64().unwrap()).collect();
    assert_eq!(data.len() % 5, 0);
    // `type` at 0:0 is a keyword; `Vec2` five columns on is a struct being declared.
    assert_eq!(&data[..10], &[0, 0, 4, 0, 0, 0, 5, 4, 2, 1]);
    // Every name, keyword and number of the sample, including those after the broken lines.
    assert_eq!(data.len() / 5, 38);
    client.stop();
}

#[test]
fn unknown_requests_get_an_error_and_closing_clears_problems() {
    let mut client = Client::start();
    assert_eq!(client.open("int main() { return missing; }\n").len(), 1);
    client.send(json!({ "jsonrpc": "2.0", "id": 99, "method": "textDocument/rename", "params": {} }));
    let reply = loop {
        let message = client.read();
        if message["id"] == 99 {
            break message;
        }
    };
    assert_eq!(reply["error"]["code"], -32601);
    client.notify("textDocument/didClose", json!({ "textDocument": { "uri": URI } }));
    assert_eq!(client.diagnostics(), Vec::<Value>::new());
    client.stop();
}

#[test]
fn the_standard_library_is_known() {
    let mut client = Client::start();
    let text = "import std::text;\n\nint main() {\n    String shown = int_to_text(42);\n    return shapes::area();\n}\nimport std::string;\n";
    // `shapes` is not imported: that is the one problem.
    let found = client.open(text);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["range"]["start"]["line"], 4);

    // A function of `std::text`: its declaration, and where it is from.
    let hover = client.at("textDocument/hover", 3, 22);
    let shown = hover["contents"]["value"].as_str().unwrap();
    assert!(shown.contains("int_to_text(") && shown.contains("from `std/text.hkl`"), "{shown}");
    // The standard library is part of the compiler: there is no file to go to.
    assert_eq!(client.at("textDocument/definition", 3, 22), Value::Null);
    assert_eq!(client.at("textDocument/definition", 0, 10), Value::Null);
    let completion = client.at("textDocument/completion", 4, 11);
    let labels: Vec<&str> = completion["items"].as_array().unwrap().iter().map(|item| item["label"].as_str().unwrap()).collect();
    assert!(labels.contains(&"parse_int") && labels.contains(&"function"), "{labels:?}");
    client.stop();
}

/// A `file:` URI the way an editor writes it.
fn file_uri(path: &std::path::Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/").replace(' ', "%20").replace(':', "%3A");
    if text.starts_with('/') { format!("file://{text}") } else { format!("file:///{text}") }
}

/// A URI reduced to what must agree between two spellings of one file.
fn uri_path(uri: &str) -> String {
    uri.replace("%3A", ":").replace("%20", " ").to_lowercase()
}

impl Client {
    /// Waits until problems were published for every one of `uris`; gives the last of each.
    fn published(&mut self, uris: &[&str]) -> Vec<Vec<Value>> {
        let mut found: std::collections::HashMap<String, Vec<Value>> = std::collections::HashMap::new();
        while !uris.iter().all(|uri| found.contains_key(*uri)) {
            let message = self.read();
            if message["method"] == "textDocument/publishDiagnostics" {
                let params = &message["params"];
                found.insert(params["uri"].as_str().unwrap().to_string(), params["diagnostics"].as_array().unwrap().clone());
            }
        }
        uris.iter().map(|uri| found[*uri].clone()).collect()
    }
}

#[test]
fn a_program_of_several_files() {
    let root = std::env::temp_dir().join(format!("hkl-lsp-protocol-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("util")).unwrap();
    let main = "import util::counter;\n\nint main() {\n    return start() + 1;\n}\n";
    let counter = "// Counting.\npublic int start() {\n    return 0;\n}\n";
    std::fs::write(root.join("main.hkl"), main).unwrap();
    std::fs::write(root.join("util/counter.hkl"), counter).unwrap();
    let main_uri = file_uri(&root.join("main.hkl"));
    let counter_uri = file_uri(&root.join("util/counter.hkl"));
    let open = |uri: &str, text: &str| json!({ "textDocument": { "uri": uri, "languageId": "hkl", "version": 1, "text": text } });
    let at = |line: u32, character: u32| json!({ "textDocument": { "uri": main_uri }, "position": { "line": line, "character": character } });
    let change = |version: u32, text: &str| json!({ "textDocument": { "uri": counter_uri, "version": version }, "contentChanges": [{ "text": text }] });

    let mut client = Client::start();
    // Only the main file is open: the imported one is read from disk.
    client.notify("textDocument/didOpen", open(&main_uri, main));
    assert_eq!(client.published(&[&main_uri]), vec![Vec::<Value>::new()]);

    // `start` is declared in the other file.
    let locations = client.request("textDocument/definition", at(3, 13));
    assert_eq!(locations.as_array().unwrap().len(), 1, "{locations}");
    assert_eq!(uri_path(locations[0]["uri"].as_str().unwrap()), uri_path(&counter_uri));
    assert_eq!(locations[0]["range"]["start"], json!({ "line": 1, "character": 11 }));
    let hover = client.request("textDocument/hover", at(3, 13));
    let text = hover["contents"]["value"].as_str().unwrap();
    assert!(text.contains("start(): int") && text.contains("public int start()"), "{text}");
    // The `import` leads to the file.
    let locations = client.request("textDocument/definition", at(0, 15));
    assert_eq!(uri_path(locations[0]["uri"].as_str().unwrap()), uri_path(&counter_uri));
    assert_eq!(locations[0]["range"]["start"], json!({ "line": 0, "character": 0 }));
    // Imported names are offered.
    let completion = client.request("textDocument/completion", at(3, 11));
    assert!(completion["items"].as_array().unwrap().iter().any(|item| item["label"] == "start"));

    // The other file is opened and changed without saving: the main file follows.
    client.notify("textDocument/didOpen", open(&counter_uri, counter));
    client.published(&[&main_uri, &counter_uri]);
    let renamed = counter.replace("start", "begin");
    client.notify("textDocument/didChange", change(2, &renamed));
    let found = client.published(&[&main_uri, &counter_uri]);
    assert_eq!(found[0].len(), 1, "{found:?}");
    assert_eq!(found[0][0]["range"]["start"], json!({ "line": 3, "character": 11 }));
    assert_eq!(found[1], Vec::<Value>::new());

    // The name is back but no longer `public`. A location in the open file now
    // carries the URI the editor opened it with.
    client.notify("textDocument/didChange", change(3, &counter.replace("public ", "")));
    let found = client.published(&[&main_uri, &counter_uri]);
    assert_eq!(found[0].len(), 1, "{found:?}");
    assert!(found[0][0]["message"].as_str().unwrap().contains("private to its file"), "{found:?}");
    let locations = client.request("textDocument/definition", at(3, 13));
    assert_eq!(locations[0]["uri"], counter_uri.as_str());

    // Closing it without saving brings the file on disk back.
    client.notify("textDocument/didClose", json!({ "textDocument": { "uri": counter_uri } }));
    assert_eq!(client.published(&[&main_uri]), vec![Vec::<Value>::new()]);
    client.stop();
    let _ = std::fs::remove_dir_all(&root);
}
