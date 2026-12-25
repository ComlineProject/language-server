// The `comline-lsp` binary as its client sees it, over stdio: what it says about
// itself, and what only shows with the whole server running - which files it
// checks together, and when it checks them again.

#![cfg(feature = "server")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use comline_language_server::version::{server_version, CORE_REV};
use lsp_types::{PublishDiagnosticsParams, Url};
use serde_json::{json, Value};

const BIN: &str = env!("CARGO_BIN_EXE_comline-lsp");

/// How long the server gets for anything asked of it. Only a failure takes it.
const PATIENCE: Duration = Duration::from_secs(20);

/// A running server and the workspace folder it was started in, both gone with
/// it.
struct Client {
    server: Child,
    input: ChildStdin,
    output: Receiver<Value>,
    asked: i64,
    /// Each file's last diagnostics: their messages.
    diagnostics: HashMap<Url, Vec<String>>,
    root: PathBuf,
}

impl Client {
    /// Starts the server on a workspace of `files`, in a directory only the
    /// test called `name` uses.
    fn start(name: &str, files: &[(&str, &str)]) -> Self {
        let root = std::env::temp_dir().join(format!("comline-lsp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        let mut server = Command::new(BIN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(server.stdout.take().unwrap());
        // On a thread of its own, so that waiting for a message can end.
        let (sender, output) = channel();
        std::thread::spawn(move || {
            while let Some(message) = read_message(&mut stdout) {
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        Self {
            input: server.stdin.take().unwrap(),
            server,
            output,
            asked: 0,
            diagnostics: HashMap::new(),
            root,
        }
    }

    /// [`Client::start`], then the handshake.
    fn open(name: &str, files: &[(&str, &str)]) -> Self {
        let mut client = Self::start(name, files);
        client.initialize();
        client.notify("initialized", json!({}));
        for (path, text) in files {
            client.did_open(path, text);
        }
        client
    }

    fn initialize(&mut self) -> Value {
        let root = Url::from_directory_path(&self.root).unwrap();
        self.ask(
            "initialize",
            json!({"processId": null, "rootUri": root, "capabilities": {}}),
        )
    }

    fn uri(&self, path: &str) -> Url {
        Url::from_file_path(self.root.join(path)).unwrap()
    }

    fn did_open(&mut self, path: &str, text: &str) {
        let uri = self.uri(path);
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": "comline", "version": 1, "text": text}}),
        );
    }

    /// The file changed to each of `texts`, in one notification.
    fn did_change(&mut self, path: &str, version: i32, texts: &[&str]) {
        let changes: Vec<Value> = texts.iter().map(|text| json!({"text": text})).collect();
        let uri = self.uri(path);
        self.notify(
            "textDocument/didChange",
            json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": changes}),
        );
    }

    fn send(&mut self, message: Value) {
        let body = message.to_string();
        write!(self.input, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        self.input.flush().unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    /// The result of `method`.
    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.asked += 1;
        let id = self.asked;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + PATIENCE;
        loop {
            let message = self
                .receive(deadline)
                .unwrap_or_else(|| panic!("no answer to `{method}`"));
            if message["id"] == id {
                return message["result"].clone();
            }
        }
    }

    /// The next message, if there's one before `deadline`.
    fn receive(&mut self, deadline: Instant) -> Option<Value> {
        let left = deadline.saturating_duration_since(Instant::now());
        let message = self.output.recv_timeout(left).ok()?;
        if message["method"] == "textDocument/publishDiagnostics" {
            let shown: PublishDiagnosticsParams =
                serde_json::from_value(message["params"].clone()).unwrap();
            let messages = shown.diagnostics.into_iter().map(|d| d.message);
            self.diagnostics.insert(shown.uri, messages.collect());
        }
        Some(message)
    }

    /// Waits until a file's diagnostics are these messages, each given by its
    /// start and in any order. The server handles messages side by side and
    /// reads the workspace meanwhile, so there can be others first.
    fn expect_diagnostics(&mut self, path: &str, expected: &[&str]) {
        let uri = self.uri(path);
        let deadline = Instant::now() + PATIENCE;
        loop {
            let shown = self.diagnostics.get(&uri);
            if shown.is_some_and(|shown| {
                shown.len() == expected.len()
                    && expected
                        .iter()
                        .all(|start| shown.iter().any(|message| message.starts_with(start)))
            }) {
                return;
            }
            let shown = shown.cloned();
            if self.receive(deadline).is_none() {
                panic!("{path} shows {shown:#?}, not {expected:#?}");
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The next `Content-Length`-framed message on `stdout`, until it's closed.
fn read_message(stdout: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if stdout.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length: ") {
            length = value.parse().ok();
        }
    }
    let mut body = vec![0; length?];
    stdout.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

// ---- What the server says about itself: `--version`, and `serverInfo` in the
// `initialize` result. Both carry the `comline-core` commit the build links.

#[test]
fn version_flag_prints_server_and_core_rev() {
    let output = Command::new(BIN).arg("--version").output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("comline-lsp {}\n", server_version())
    );
    assert!(server_version().contains(&format!("core {CORE_REV}")));
}

#[test]
fn initialize_reports_server_info_with_core_rev() {
    let mut client = Client::start("initialize", &[]);
    let info = client.initialize()["serverInfo"].clone();
    assert_eq!(info["name"], "Comline Language Server");
    assert_eq!(info["version"], server_version().as_str());
}

// ---- What only shows with the whole server running

#[test]
fn the_last_of_several_changes_is_the_text() {
    let mut client = Client::open("changes", &[("app/src/a.ids", "struct Z {}\n")]);
    client.did_change(
        "app/src/a.ids",
        2,
        &["struct A { b: B }\n", "struct A { c: C }\n"],
    );
    client.expect_diagnostics("app/src/a.ids", &["'C' is not in scope"]);
}
