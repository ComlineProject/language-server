//! What `@unverified` is judged against (ComlineProject/language-server#108):
//! the wire entries the package's manifest and its dependencies' declare, the
//! package's `wire` defaults, and the bounds pass - the way
//! `comline package build` judges it, and no guess where the view can't.

use super::*;
use crate::project::source::SourceFile;
use crate::test_support::project_diagnostics;
use crate::test_support::unverified::{code_of, files, ALLOWS, NO_HANDSHAKE, STRICT};

/// Every message the package's `src/chat.ids` gets, with its code.
fn found(files: &[SourceFile], chat: &Url) -> Vec<(String, String)> {
    let project = Project::new(files);
    let doc = project.index_of(chat).expect("chat.ids parses");
    project_diagnostics(&project, doc)
        .into_iter()
        .map(|d| (code_of(&d).to_string(), d.message))
        .collect()
}

fn chat_uri() -> Url {
    Url::parse("file:///pkg/src/chat.ids").unwrap()
}

/// What `chat.ids`, the only schema of a package, gets.
fn package(manifest: &str, chat: &str) -> Vec<(String, String)> {
    found(&files(manifest, &[("chat", chat)]), &chat_uri())
}

fn says(found: &[(String, String)], code: &str) -> bool {
    found.iter().any(|(c, _)| c == code)
}

fn nothing_given_up(found: &[(String, String)]) -> bool {
    says(found, "unverified::nothing-given-up")
}

/// (a) Unbounded only: a marked protocol that reaches a string with no
/// maximum gives up bounded size - which is why it's marked - and the
/// build's bounds pass is what says so.
#[test]
fn a_protocol_unverified_only_for_bounded_size_gives_something_up() {
    let chat = "@unverified = \"names come from the peer\"\n\
        protocol Chat {\n    function say(text: string);\n}\n";
    let found = package(ALLOWS, chat);
    assert!(!nothing_given_up(&found), "{found:?}");
    assert!(says(&found, "unverified::bounded-size"), "{found:?}");
}

/// (b) The package's own `wire.handshake` default is what a protocol that
/// names none takes, and `none` establishes nothing.
#[test]
fn a_package_default_handshake_none_is_what_the_marker_is_for() {
    let chat = "@unverified = \"the gateway speaks none\"\n\
        protocol Chat {\n    function ping(n: u32) -> u32;\n}\n";
    let found = package(&format!("wire = {{ handshake = \"none\" }}\n{ALLOWS}"), chat);
    assert!(!nothing_given_up(&found), "{found:?}");
    assert!(says(&found, "unverified::schema-agreement"), "{found:?}");
    assert!(says(&found, "unverified::wire-agreement"), "{found:?}");
}

/// (c) What the build rejects is rejected here: the same package default
/// without the marker.
#[test]
fn an_unmarked_protocol_the_package_default_gives_up_for_is_an_error() {
    let chat = "protocol Chat {\n    function ping(n: u32) -> u32;\n}\n";
    let found = package(&format!("wire = {{ handshake = \"none\" }}\n{ALLOWS}"), chat);
    let (_, message) = found
        .iter()
        .find(|(code, _)| code == "unverified::missing-marker")
        .unwrap_or_else(|| panic!("{found:?}"));
    assert!(message.contains("without `@unverified`"), "{message}");
}

/// (c) And a value with no maximum that no marked protocol covers.
#[test]
fn an_unmarked_protocol_reaching_an_unbounded_value_is_an_error() {
    let chat = "protocol Chat {\n    function say(text: string);\n}\n";
    let found = package(ALLOWS, chat);
    let (_, message) = found
        .iter()
        .find(|(code, _)| code == "bounds::unbounded")
        .unwrap_or_else(|| panic!("{found:?}"));
    assert!(message.contains("has no maximum"), "{message}");

    // Bounded, it builds.
    let bounded = "protocol Chat {\n    function say(text: char[max 64]);\n}\n";
    assert!(package(ALLOWS, bounded).is_empty());
}

/// A type another file declares, which holds a value without a maximum,
/// is the same position here: bounded size is given up by whoever reaches
/// it, which is what marks the protocol.
#[test]
fn an_unbounded_type_another_file_declares_is_given_up_by_its_protocol() {
    // Marked: it gives bounded size up, so the marker isn't for nothing.
    let models = "struct Note {\n    text: string\n}\n";
    let marked = "use package::models::Note\n\n@unverified = \"notes are free text\"\n\
        protocol Chat {\n    function post(note: Note);\n}\n";
    let files = files(ALLOWS, &[("models", models), ("chat", marked)]);
    let found = found(&files, &chat_uri());
    assert!(!nothing_given_up(&found), "{found:?}");
    assert!(says(&found, "unverified::bounded-size"), "{found:?}");
    // The editor has the other file, so it sees the whole chain: nothing
    // is unseen.
    assert!(!says(&found, UNSEEN_IN_VIEW), "{found:?}");
}

/// A marker on a type covers what the package's other files do with it, and
/// not what another package's do.
#[test]
fn a_marker_covers_its_type_in_the_other_files_of_its_package() {
    const BLOB: &str = "@unverified(bounded_size = \"the old gateway\")\ntype Blob = u8[]\n";
    let chat =
        |uses: &str| format!("{uses}\nprotocol Chat {{\n    function send(blob: Blob);\n}}\n");
    let own = chat("use package::types::Blob\n");
    let through = "use package::types::Blob\n\nstruct Letter {\n    blob: Blob\n}\n";
    for schemas in [
        [("types", BLOB), ("mid", ""), ("chat", &own)],
        [
            ("types", BLOB),
            ("mid", through),
            ("chat", &own.replace("types::Blob", "mid::Letter as Blob")),
        ],
    ] {
        let found = found(&files(ALLOWS, &schemas), &chat_uri());
        // Given up, and acknowledged where the type is.
        let codes: Vec<&str> = found.iter().map(|(code, _)| code.as_str()).collect();
        assert_eq!(codes, ["unverified::bounded-size"], "{found:?}");
    }

    let depends = "dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n";
    let outer = "use package::types::Blob\n\nstruct Outer {\n    blob: Blob\n}\n";
    let schemas = [
        ("shared/config", ALLOWS),
        ("shared/types", BLOB),
        ("shared/outer", outer),
        ("chat", &chat("use shared::outer::Outer as Blob\n")),
    ];
    let found = found(&files(&format!("{ALLOWS}{depends}"), &schemas), &chat_uri());
    let [(code, message)] = &found[..] else {
        panic!("{found:?}")
    };
    assert_eq!(code, "bounds::unbounded");
    assert!(
        message.contains("The marker in `shared` doesn't count here")
            && message.contains("\n    shared::outer::Outer.blob\n  → shared::types::Blob "),
        "{message}"
    );
}

/// Strict mode (`annotations.unverified.strict`), wherever it is set: the
/// keyed form, on the innermost element that holds the cause.
#[test]
fn strict_mode_wants_a_marker_keyed_and_innermost() {
    const IN_FILE: &str = "settings {\n    annotations.unverified.strict = true\n}\n\n";
    let on_function = "protocol Chat {\n    @unverified(bounded_size = \"x\")\n    \
        function say(text: string);\n}\n";
    let on_argument = |marker: &str| {
        format!("protocol Chat {{\n    function say({marker} text: string);\n}}\n")
    };
    let on_protocol = "@unverified(schema_agreement = \"x\", wire_agreement = \"x\")\n\
        protocol Chat {\n    function ping(n: u32);\n}\n";
    let keyed = on_argument("@unverified(bounded_size = \"x\")");
    let plain = on_argument("@unverified = \"x\"");
    for (manifest, chat, refused) in [
        (STRICT.to_string(), keyed.clone(), None),
        (
            STRICT.to_string(),
            plain.clone(),
            Some("unverified::strict-keyed"),
        ),
        (
            STRICT.to_string(),
            on_function.to_string(),
            Some("unverified::strict-scope"),
        ),
        (
            ALLOWS.to_string(),
            format!("{IN_FILE}{plain}"),
            Some("unverified::strict-keyed"),
        ),
        // What a package setting gives up is acknowledged beside it.
        (
            format!("{STRICT}{NO_HANDSHAKE}"),
            on_protocol.to_string(),
            Some("unverified::strict-scope"),
        ),
        // And without strict mode, all of them build.
        (ALLOWS.to_string(), plain, None),
        (ALLOWS.to_string(), on_function.to_string(), None),
        (
            format!("{ALLOWS}{NO_HANDSHAKE}"),
            on_protocol.to_string(),
            None,
        ),
    ] {
        let files = files(&manifest, &[("chat", &chat)]);
        let project = Project::new(&files);
        let errors: Vec<String> = project_diagnostics(&project, 0)
            .iter()
            .filter(|d| d.severity == Some(DiagnosticSeverity::ERROR))
            .map(|d| code_of(d).to_string())
            .collect();
        assert_eq!(errors, Vec::from_iter(refused), "{manifest}{chat}");
    }
}

/// Core's advice on a marker: one that could sit narrower, and one that
/// gives nothing up, at the level the settings give it.
#[test]
fn advice_on_a_marker_takes_the_level_the_settings_give() {
    let wide = "protocol Chat {\n    @unverified(bounded_size = \"x\")\n    \
        function say(text: string);\n}\n";
    let idle =
        "struct Note {\n    @unverified(bounded_size = \"x\")\n    text: char[max 9]\n}\n";
    const NARROWER: &str = "unverified::narrower-placement";
    const NOTHING: &str = "unverified::nothing-given-up";
    for (chat, code, own) in [
        (wide, NARROWER, DiagnosticSeverity::HINT),
        (idle, NOTHING, DiagnosticSeverity::WARNING),
    ] {
        for (level, shown) in [
            (None, Some(own)),
            (Some("error"), Some(DiagnosticSeverity::ERROR)),
            (Some("allow"), None),
        ] {
            let levels = level.map_or(String::new(), |level| {
                format!(" diagnostics = {{ \"{code}\" = {{ level = \"{level}\" }} }}")
            });
            let settings = ALLOWS.replace(" }\n", &format!("{levels} }}\n"));
            let files = files(&settings, &[("chat", chat)]);
            let project = Project::new(&files);
            let severity = project_diagnostics(&project, 0)
                .iter()
                .find(|d| code_of(d) == code)
                .and_then(|d| d.severity);
            assert_eq!(severity, shown, "{settings}{chat}");
        }
    }

    // Of a type the view can't tell, it isn't said.
    let unknown = idle.replace("char[max 9]", "Text");
    assert!(!nothing_given_up(&package(ALLOWS, &unknown)));
    let broken = format!("use package::types::Text\n\n{unknown}");
    let schemas = [
        ("types", "type Text = string\nstruct {"),
        ("chat", broken.as_str()),
    ];
    assert!(!nothing_given_up(&found(
        &files(ALLOWS, &schemas),
        &chat_uri()
    )));
}

/// A temporary package directory, removed when it goes.
struct Dir(std::path::PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "comline-lsp-judgement-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Dir(dir)
    }

    fn write(&self, path: &str, text: &str) -> Url {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        Url::from_file_path(path).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An envelope's profile: states every fact an envelope does.
const LINES_PROFILE: &str = r#"{
  "name": "com.acme.lines@1",
  "kind": "envelope",
  "facts": {
    "calls": { "value": "by_name", "proven_by": ["lines/request"] },
    "directions": { "value": "both", "proven_by": ["lines/request"] },
    "errors": { "value": "by_name", "proven_by": ["lines/error"] },
    "payload": { "value": "opaque", "proven_by": ["lines/request-binary"] },
    "protocol": { "value": "unnamed", "proven_by": ["lines/request"] }
  }
}"#;

/// Vectors with every case the profile names. Core reads which there are, and
/// runs none, so the bytes mean nothing.
const LINES_VECTORS: &str = r#"{
  "feature": "lines",
  "cases": [
    { "id": "lines/request", "op": "request", "input": { "envelope": "com.acme.lines@1" }, "bytes": "00" },
    { "id": "lines/request-binary", "op": "request", "input": { "envelope": "com.acme.lines@1" }, "bytes": "00" },
    { "id": "lines/error", "op": "response", "input": { "envelope": "com.acme.lines@1" }, "bytes": "00" }
  ]
}"#;

/// The manifest of `lines`.
const LINES_MANIFEST: &str = "congregation lines\nspecification_version = 1\n\
    wire = { declares = {\n    \"com.acme.lines@1\" = { kind = \"envelope\" profile = \"profiles/lines.json\" }\n} }\n";

/// `lines`, a package that declares an envelope, as a dependency of `app`,
/// which makes it the package's own wire.
fn app_over_lines(dir: &Dir, vectors: bool, lines_in_view: bool) -> Vec<(String, String)> {
    let lines_manifest = dir.write("lines/config.idp", LINES_MANIFEST);
    dir.write("lines/profiles/lines.json", LINES_PROFILE);
    if vectors {
        dir.write("lines/profiles/lines.vectors.json", LINES_VECTORS);
    }
    let manifest = dir.write(
        "app/config.idp",
        &format!(
            "congregation app\nspecification_version = 1\n{ALLOWS}\
             wire = {{ envelope = \"com.acme.lines@1\" }}\n\
             dependencies = {{\n    lines = {{\n        path = \"../lines\"\n    }}\n}}\n"
        ),
    );
    let chat = dir.write(
        "app/src/chat.ids",
        "@unverified = \"the lines envelope is young\"\n\
         protocol Chat {\n    function ping(n: u32) -> u32;\n}\n",
    );
    let mut files = vec![
        SourceFile::local(
            manifest.clone(),
            std::fs::read_to_string(manifest.to_file_path().unwrap()).unwrap(),
        ),
        SourceFile::local(
            chat.clone(),
            std::fs::read_to_string(chat.to_file_path().unwrap()).unwrap(),
        ),
    ];
    if lines_in_view {
        files.push(SourceFile::of_dependency(
            lines_manifest.clone(),
            std::fs::read_to_string(lines_manifest.to_file_path().unwrap()).unwrap(),
            "lines",
            vec!["lines".to_string()],
        ));
    }
    found(&files, &chat)
}

/// (d) The wire entries come from the dependency's manifest: its envelope,
/// declared with no vectors, is what a marked protocol gives up
/// conformance for - not an assumption that a custom envelope has some.
#[test]
fn a_dependencys_envelope_without_vectors_is_given_up() {
    let found = app_over_lines(&Dir::new("no-vectors"), false, true);
    assert!(!nothing_given_up(&found), "{found:?}");
    let (_, message) = found
        .iter()
        .find(|(code, _)| code == "unverified::wire-conformance")
        .unwrap_or_else(|| panic!("{found:?}"));
    assert!(
        message.contains("envelope `com.acme.lines@1` ships no conformance vectors"),
        "{message}"
    );
}

/// (d) And with vectors beside its profile, it gives nothing up: the marker
/// really is for nothing, which the view is whole enough to say.
#[test]
fn a_dependencys_envelope_with_vectors_gives_nothing_up() {
    let found = app_over_lines(&Dir::new("vectors"), true, true);
    assert!(nothing_given_up(&found), "{found:?}");
    assert!(
        !says(&found, "unverified::wire-conformance"),
        "{found:?}"
    );
}

/// Vectors that couldn't prove the profile are said in the `config.idp` that
/// declares the envelope, as the build refuses them.
#[test]
fn vectors_that_cant_prove_their_profile_are_said_in_the_manifest() {
    let dir = Dir::new("bad-vectors");
    let manifest = dir.write("config.idp", LINES_MANIFEST).to_file_path().unwrap();
    dir.write("profiles/lines.json", LINES_PROFILE);
    let error = |vectors: &str| {
        dir.write("profiles/lines.vectors.json", vectors);
        crate::project::manifest::manifest_error(LINES_MANIFEST, Some(&manifest))
    };

    assert_eq!(error(LINES_VECTORS), None);
    for (vectors, why) in [
        ("{}", "it isn't a vectors file"),
        (r#"{ "feature": "lines", "cases": [] }"#, "it has no cases"),
        (
            &LINES_VECTORS.replace("lines/error", "lines/other"),
            "it has no case `lines/error`",
        ),
    ] {
        let message = error(vectors).unwrap_or_else(|| panic!("{vectors}")).message;
        assert!(message.contains(why), "{message}");
    }
}

/// (e) A dependency's manifest the view doesn't have is an envelope it can't
/// see: the protocol only seems to give nothing up, and the view says no
/// such thing.
#[test]
fn an_incomplete_view_makes_no_claim_that_nothing_is_given_up() {
    let found = app_over_lines(&Dir::new("missing"), true, false);
    assert!(!nothing_given_up(&found), "{found:?}");
}

/// (e) Likewise a manifest that isn't in view at all.
#[test]
fn no_manifest_is_an_incomplete_view_too() {
    let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let chat = "@unverified = \"for nothing\"\n\
        protocol Chat {\n    function ping(n: u32) -> u32;\n}\n";
    let files = [SourceFile::local(uri.clone(), chat.to_string())];
    assert!(!nothing_given_up(&found(&files, &uri)));
}

/// A manifest in view, declaring nothing the view lacks, is whole: a
/// marker that gives nothing up is still told so.
#[test]
fn a_whole_view_still_says_a_marker_is_for_nothing() {
    let chat = "@unverified = \"for nothing\"\n\
        protocol Chat {\n    function ping(n: u32) -> u32;\n}\n";
    assert!(nothing_given_up(&package(ALLOWS, chat)));
}
