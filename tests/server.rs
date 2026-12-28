// The `comline-lsp` binary as its client sees it, over stdio: what it says about
// itself, and what only shows with the whole server running - which files it
// checks together, and when it checks them again.

#![cfg(feature = "server")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use comline_codegen::protocol::Description;
use comline_components::trust::{own_repository, Trusted};
use comline_components::{Installed, Manifest, New, Store};
use comline_language_server::version::{server_version, CORE_REV};
use lsp_types::{PublishDiagnosticsParams, Url};
use serde_json::{json, Value};

const BIN: &str = env!("CARGO_BIN_EXE_comline-lsp");

/// How long the server gets for anything asked of it. Only a failure takes it.
const PATIENCE: Duration = Duration::from_secs(20);

/// What Comline's released generator for `language` says of itself.
fn released(language: &str) -> Manifest {
    let file = format!(
        "{}/tests/fixtures/components/comline-gen-{language}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
}

/// Installs a generator that says this, in the store of the server at `root`.
fn install(root: &Path, name: &str, description: Description) -> Installed {
    // Nothing runs it, so an empty module does, different for each.
    let mut wasm = b"\0asm\x01\0\0\0\0".to_vec();
    wasm.push(name.len() as u8 + 1);
    wasm.push(name.len() as u8);
    wasm.extend(name.as_bytes());
    Store::at(root.join("components"))
        .install(New {
            repository: own_repository(&name.parse().unwrap()),
            name: name.parse().unwrap(),
            wasm: &wasm,
            description,
            symbols: None,
            source: None,
        })
        .unwrap()
}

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

        for language in ["rust", "typescript"] {
            let name = format!("comline/{language}");
            install(&root, &name, released(language).description);
        }

        let mut server = Command::new(BIN)
            // Not what whoever runs the tests has installed.
            .env("COMLINE_COMPONENTS", root.join("components"))
            .env("COMLINE_TRUST", root.join("trust.json"))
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

    /// Asks `method` at `line`:`character` of a file.
    fn ask_at(&mut self, method: &str, path: &str, line: u32, character: u32) -> Value {
        let uri = self.uri(path);
        self.ask(
            method,
            json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}}),
        )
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

// ---- `config.idp` is checked with its package

/// A protocol on the connection set `main`.
const MAIN: &str = "@connection = main\nprotocol P {\n    function f();\n}\n";

fn app(rest: &str) -> String {
    format!("congregation app\nspecification_version = 1\n{rest}")
}

#[test]
fn a_manifest_shows_what_only_its_package_can_say() {
    // Its view of the package was always empty, so neither was found: a set no
    // protocol is in, and a language version nothing generates.
    let config = app(
        "connections = { ghost = { wire = { format = \"comline.packed@1\" } } }\n\
         code_generation = { languages = { rust#0.1.0 = {} } }\n",
    );
    let mut client = Client::open(
        "manifest",
        &[("app/config.idp", &config), ("app/src/api.ids", MAIN)],
    );
    client.expect_diagnostics(
        "app/config.idp",
        &[
            "`connections` has an entry for `ghost`",
            "`rust#0.1.0` is older than the rust generator handles",
        ],
    );
}

#[test]
fn a_dependencys_settings_block_is_judged_with_the_dependency() {
    // The set is there for a diagnostic to wait for: any about the settings
    // would come with it.
    let config = app("dependencies = { shared = { path = \"../shared\" } }\n\
         settings = shared::settings::Strict\n\
         connections = { ghost = { wire = { format = \"comline.packed@1\" } } }\n");
    let mut client = Client::open(
        "settings",
        &[
            ("app/config.idp", &config),
            ("app/src/api.ids", MAIN),
            (
                "shared/config.idp",
                "congregation shared\nspecification_version = 1\n",
            ),
            (
                "shared/src/a.ids",
                "settings Strict {\n    max_depth = 4\n}\n",
            ),
        ],
    );
    client.expect_diagnostics(
        "app/config.idp",
        &["`connections` has an entry for `ghost`"],
    );

    let missing = config.replace("Strict", "Nope");
    client.did_change("app/config.idp", 2, &[&missing]);
    client.expect_diagnostics(
        "app/config.idp",
        &["settings = shared::settings::Nope: package `shared` has no settings block named `Nope`"],
    );
}

#[test]
fn a_manifest_is_checked_again_when_a_schema_changes() {
    let config =
        app("connections = {\n    main = { wire = { format = \"comline.packed@1\" } }\n}\n");
    let mut client = Client::open(
        "recheck",
        &[("app/config.idp", &config), ("app/src/api.ids", MAIN)],
    );
    client.expect_diagnostics("app/config.idp", &[]);

    let renamed = MAIN.replace("main", "other");
    client.did_change("app/src/api.ids", 2, &[&renamed]);
    client.expect_diagnostics("app/config.idp", &["`connections` has an entry for `main`"]);

    client.did_change("app/src/api.ids", 3, &[MAIN]);
    client.expect_diagnostics("app/config.idp", &[]);
}

#[test]
fn connections_complete_and_hover_with_the_sets_of_the_package() {
    // Under a folder named `src`, which isn't this package's.
    let config =
        app("connections = {\n    main = { wire = { format = \"comline.packed@1\" } }\n    \n}\n");
    let schema = format!("{MAIN}\n@connection = admin\nprotocol Q {{\n    function g();\n}}\n");
    let mut client = Client::open(
        "connections",
        &[
            ("src/app/config.idp", &config),
            ("src/app/src/api.ids", &schema),
        ],
    );
    let items = client.ask_at("textDocument/completion", "src/app/config.idp", 4, 4);
    let labels: Vec<&str> = items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["label"].as_str())
        .collect();
    assert_eq!(labels, ["admin"], "the set without an entry: {items}");

    let hover = client.ask_at("textDocument/hover", "src/app/config.idp", 3, 5);
    assert!(hover.to_string().contains("**members:** `P`"), "{hover}");
}

#[test]
fn a_file_that_does_not_parse_shows_only_where() {
    // Nothing else is said about it: not that `B` is declared nowhere, nor that
    // the manifest has no edition.
    let mut client = Client::open(
        "malformed",
        &[
            (
                "app/config.idp",
                "congregation app\nspecification_version =\n",
            ),
            ("app/src/a.ids", "struct A {\n    b B\n}\n"),
        ],
    );
    client.expect_diagnostics("app/config.idp", &["missing required token"]);
    client.expect_diagnostics("app/src/a.ids", &["unexpected token `B`"]);
}

// ---- When files are read and checked again

#[test]
fn an_unsaved_manifest_says_what_the_dependencies_are() {
    // Reading the workspace went by the saved one: here without the
    // dependency.
    let schema = "struct B {\n    a: shared::a::A\n}\n";
    let mut client = Client::start(
        "unsaved",
        &[
            ("app/config.idp", &app("")),
            ("app/src/b.ids", schema),
            (
                "shared/config.idp",
                "congregation shared\nspecification_version = 1\n",
            ),
            ("shared/src/a.ids", "struct A {\n    x: u32\n}\n"),
        ],
    );
    client.initialize();
    client.notify("initialized", json!({}));
    let config = app("dependencies = { shared = { path = \"../shared\" } }\n");
    client.did_open("app/config.idp", &config);
    client.did_open("app/src/b.ids", schema);
    client.expect_diagnostics("app/src/b.ids", &[]);

    // It's read again when its folders change, and the files checked after. All
    // it had to say before has to be read first.
    while client
        .receive(Instant::now() + Duration::from_millis(300))
        .is_some()
    {}
    client.diagnostics.clear();
    client.notify(
        "workspace/didChangeWorkspaceFolders",
        json!({"event": {"added": [], "removed": []}}),
    );
    client.expect_diagnostics("app/src/b.ids", &[]);
}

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

// ---- A `comline.toml` and the package it generates

#[test]
fn a_language_is_declared_in_the_package_that_is_generated() {
    let toml = "package = \"../app\"\n\n[[generate.target]]\nlanguage = \"typescript\"\n";
    let mut client = Client::open(
        "generated",
        &[
            (
                "app/config.idp",
                &app("code_generation = { languages = { rust#1.85.0 = {} } }\n"),
            ),
            ("app/src/a.ids", "struct A {\n    x: u32\n}\n"),
            ("gen/comline.toml", toml),
        ],
    );
    let uri = client.uri("gen/comline.toml");
    let range = json!({"start": {"line": 3, "character": 11}, "end": {"line": 3, "character": 23}});
    let diagnostic = json!({"range": range, "message": "", "data": {"fix": "declare-language", "language": "typescript"}});
    let actions = client.ask(
        "textDocument/codeAction",
        json!({"textDocument": {"uri": uri}, "range": range, "context": {"diagnostics": [diagnostic]}}),
    );
    let edited = client.uri("app/config.idp");
    let changes = &actions[0]["edit"]["changes"][edited.as_str()];
    assert!(
        changes[0]["newText"].to_string().contains("typescript#"),
        "{actions}"
    );
}

#[test]
fn a_variant_is_a_comline_toml_of_its_own() {
    let target = |rest: &str| format!("[[generate.target]]\nlanguage = \"rust\"\n{rest}");
    let mut client = Client::open(
        "variant",
        &[
            (
                "app/config.idp",
                &app("code_generation = { languages = { rust#1.85.0 = {} } }\n"),
            ),
            ("app/src/a.ids", "struct A {\n    x: u32\n}\n"),
            ("app/comline.toml", &target("")),
            ("app/comline.fast.toml", &target("mod = \"lib\"\n")),
            ("gen/comline.away.toml", &format!("package = \"../nowhere\"\n\n{}", target(""))),
        ],
    );
    client.expect_diagnostics("app/comline.toml", &[]);
    client.expect_diagnostics("app/comline.fast.toml", &["unknown key `mod`"]);
    client.expect_diagnostics("gen/comline.away.toml", &["`package = \"../nowhere\"` doesn't exist"]);

    let hover = client.ask_at("textDocument/hover", "app/comline.fast.toml", 1, 2);
    let hover = hover["contents"]["value"].as_str().unwrap();
    assert!(hover.contains("config.idp declares `rust#1.85.0`"), "{hover}");

    client.did_change("app/comline.fast.toml", 2, &[&target("mode = \"lib\"\n")]);
    client.expect_diagnostics("app/comline.fast.toml", &[]);
}

// ---- What `comline component` installed

#[test]
fn an_installed_generator_counts_while_the_server_runs() {
    let config = app("code_generation = { languages = { go#1.21 = {} } }\n");
    let named = "[generate]\nwire = { \"comline.packed@1\" = \"packed.Format\" }\n\n\
                 [[generate.target]]\nlanguage = \"go\"\ngenerator = { name = \"acme/go\" }\n";
    let mut client = Client::open(
        "components",
        &[("app/config.idp", &config), ("app/comline.toml", named)],
    );
    client.expect_diagnostics("app/config.idp", &["there's no go generator installed"]);
    client.expect_diagnostics("app/comline.toml", &["`acme/go` isn't installed"]);

    // What the Rust generator says of itself, as one for Go.
    let mut description = released("rust").description;
    let go = &mut description.languages[0];
    go.id = "go".into();
    go.versions.floor = "1.20".into();
    go.versions.verified_up_to = "1.21".into();
    let go = install(&client.root, "acme/go", description);

    // A change to the package checks every open file again.
    client.did_change("app/config.idp", 2, &[&format!("{config}\n")]);
    client.expect_diagnostics("app/config.idp", &[]);
    client.expect_diagnostics("app/comline.toml", &["`acme/go` 0.1.0 isn't trusted on this machine yet"]);

    // As that command records it.
    let mut trusted = Trusted::default();
    trusted.components.insert((&go.manifest).into());
    trusted.write(&client.root.join("trust.json")).unwrap();
    client.did_change("app/config.idp", 3, &[&config]);
    client.expect_diagnostics("app/comline.toml", &[]);
}

/// Comline's own aren't built in either. Without one the package isn't wrong, and
/// the diagnostic says what to run.
#[test]
fn comlines_own_generator_is_installed_too() {
    let config = app("code_generation = { languages = { rust#1.70.0 = {} } }\n");
    let mut client = Client::start("uninstalled", &[("app/config.idp", &config)]);
    let store = client.root.join("components");
    std::fs::remove_dir_all(&store).unwrap();
    client.initialize();
    client.notify("initialized", json!({}));
    client.did_open("app/config.idp", &config);
    client.expect_diagnostics(
        "app/config.idp",
        &["the Rust generator isn't installed - install it with `comline component add comline/rust`"],
    );

    install(&client.root, "comline/rust", released("rust").description);
    client.did_change("app/config.idp", 2, &[&format!("{config}\n")]);
    client.expect_diagnostics("app/config.idp", &["`rust#1.70.0` is older than the rust generator handles"]);
}

#[test]
fn a_formatter_config_is_read_by_the_formatter() {
    let config = "extends = \"shared.idf\"\nindent = tab\n";
    let mut client = Client::open(
        "format-config",
        &[
            ("app/config.idp", &app("")),
            ("app/src/api.ids", "struct A {\n    x: bool\n}\n"),
            ("app/format.idf", config),
        ],
    );
    // Not as a schema, and what it extends isn't there.
    client.expect_diagnostics(
        "app/format.idf",
        &["can't read `shared.idf`", "`indent` has no preset `tab`"],
    );
    client.expect_diagnostics("app/src/api.ids", &[]);

    // It is now, and the editor says so.
    std::fs::write(client.root.join("app/shared.idf"), "max_width = 80\n").unwrap();
    let shared = client.uri("app/shared.idf");
    client.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": shared, "type": 1}]}),
    );
    client.expect_diagnostics("app/format.idf", &["`indent` has no preset `tab`"]);

    let hover = client.ask_at("textDocument/hover", "app/format.idf", 1, 2);
    let hover = hover["contents"]["value"].as_str().unwrap();
    assert!(hover.starts_with("**`indent`**"), "{hover}");
    let values = client.ask_at("textDocument/completion", "app/format.idf", 1, 9);
    let values: Vec<&str> = values
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["label"].as_str().unwrap())
        .collect();
    assert_eq!(values, ["spaces", "tabs"]);

    // Nothing a schema has.
    let uri = client.uri("app/format.idf");
    for (method, params) in [
        ("documentSymbol", json!({})),
        ("semanticTokens/full", json!({})),
        ("formatting", json!({"options": {"tabSize": 4, "insertSpaces": true}})),
        (
            "codeAction",
            json!({
                "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 12}},
                "context": {"diagnostics": []},
            }),
        ),
    ] {
        let mut params = params;
        params["textDocument"] = json!({"uri": uri});
        let answer = client.ask(&format!("textDocument/{method}"), params);
        assert_eq!(answer, Value::Null, "{method}");
    }
}

#[test]
fn a_file_of_no_known_kind_gets_nothing() {
    let schema = "struct A {\n    x: bool\n}\n";
    let mut client = Client::open(
        "unknown-file",
        &[
            ("app/config.idp", &app("")),
            ("app/src/notes.txt", "struct A {\n    x: Missing\n"),
            ("app/src/api.ids", schema),
        ],
    );
    client.expect_diagnostics("app/src/api.ids", &[]);

    // Not even what a schema would show for the same text.
    for method in ["hover", "completion", "definition"] {
        let answer = client.ask_at(&format!("textDocument/{method}"), "app/src/notes.txt", 0, 8);
        assert_eq!(answer, Value::Null, "{method}");
    }
    let uri = client.uri("app/src/notes.txt");
    for method in ["documentSymbol", "semanticTokens/full"] {
        let params = json!({"textDocument": {"uri": uri}});
        let answer = client.ask(&format!("textDocument/{method}"), params);
        assert_eq!(answer, Value::Null, "{method}");
    }
    assert_eq!(client.diagnostics.get(&uri), None);
}
