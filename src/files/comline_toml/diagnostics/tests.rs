use std::collections::BTreeSet;

use comline_core::schema::idl::annotations;
use comline_core::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
use comline_core::schema::ir::compiler::Compile;
use comline_core::schema::ir::package_wire::apply_package_wire;
use comline_core::wire::WireKind;
use lsp_types::{NumberOrString, Url};

use super::super::codes::*;
use super::super::test_support::rust_package;
use super::*;
use crate::project::components::tests::TestStore;
use crate::project::manifest::DeclaredLanguage;

fn codes(text: &str, context: &Context) -> Vec<(String, String)> {
    diagnostics(text, context)
        .into_iter()
        .map(|d| match d.code {
            Some(NumberOrString::String(c)) => (c, d.message),
            _ => (String::new(), d.message),
        })
        .collect()
}

#[test]
fn a_valid_file_has_no_diagnostics() {
    let text = "[generate]\nout = \"gen\"\nmode = \"lib\"\nvalidate_on_decode = \"collect\"\n\n[[generate.target]]\nlanguage = \"rust\"\nlang_version = \"1.90.0\"\nwire = { \"com.acme.lines@1\" = \"mine::Lines\" }\n";
    assert_eq!(codes(text, &rust_package()), vec![]);
}

#[test]
fn a_syntax_error_has_its_span() {
    let d = diagnostics("[generate\nout = 1", &Context::default());
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].code, Some(NumberOrString::String(SYNTAX.into())));
    assert_eq!(d[0].range.start.line, 0);
}

#[test]
fn validate_on_decode_off_is_a_give_up_with_its_reason() {
    let ok = "[generate]\nvalidate_on_decode = { off = \"checked upstream\" }\n";
    assert_eq!(codes(ok, &Context::default()), vec![]);
    let found = codes(
        "[generate]\nvalidate_on_decode = \"off\"\n",
        &Context::default(),
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, BAD_VALUE);
    assert!(found[0].1.contains("{ off = \"why\" }"), "{found:?}");
    let found = codes(
        "[generate]\nvalidate_on_decode = { of = \"x\" }\n",
        &Context::default(),
    );
    assert_eq!(
        found.iter().filter(|(c, _)| c == UNKNOWN_KEY).count(),
        1,
        "{found:?}"
    );
    let found = codes("[generate]\nvalidate_on_decode = 3\n", &Context::default());
    assert_eq!(found[0].0, WRONG_TYPE, "{found:?}");
}

#[test]
fn every_shape_problem_is_reported_at_once() {
    let text = "colour = 1\n[generate]\nmdoe = \"code\"\nmode = \"libb\"\nout = 3\nvalidate_on_decode = \"frist\"\n\n[[generate.target]]\nlanguage = \"rust\"\ntimeout = 0\ngenerator = \"g.wasm\"\nflaten = true\n";
    let found = codes(text, &Context::default());
    let got: Vec<&str> = found.iter().map(|(c, _)| c.as_str()).collect();
    assert_eq!(
        got.iter().filter(|c| **c == UNKNOWN_KEY).count(),
        3,
        "{found:?}"
    );
    assert_eq!(
        got.iter().filter(|c| **c == BAD_VALUE).count(),
        3,
        "{found:?}"
    );
    assert_eq!(
        got.iter().filter(|c| **c == WRONG_TYPE).count(),
        1,
        "{found:?}"
    );
    assert!(
        found.iter().any(|(_, m)| m.contains("did you mean `mode`")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|(_, m)| m.contains("did you mean `flatten`")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|(_, m)| m.contains("`timeout = 0` - it's in seconds")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|(_, m)| m == "`out` should be a string, not an integer"),
        "{found:?}"
    );
}

#[test]
fn a_typo_carries_its_replacements() {
    let d = diagnostics("[generate]\nmode = \"cod\"\n", &Context::default());
    assert_eq!(
        d[0].data.as_ref().unwrap()["candidates"],
        json!(["\"code\""])
    );
    assert_eq!(
        (d[0].range.start.character, d[0].range.end.character),
        (7, 12)
    );
    let d = diagnostics("[generate]\nlayuot = \"x\"\n", &Context::default());
    assert_eq!(d[0].data.as_ref().unwrap()["candidates"], json!(["layout"]));
    assert_eq!(
        (d[0].range.start.character, d[0].range.end.character),
        (0, 6)
    );
}

#[test]
fn timeout_without_a_generator_is_refused() {
    let found = codes(
        "[[generate.target]]\nlanguage = \"rust\"\ntimeout = 5\n",
        &rust_package(),
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0]
        .1
        .contains("`timeout` limits the `generator` a target names"));
}

#[test]
fn an_installed_generator_is_a_table_not_a_path() {
    let mut context = rust_package();
    context.base_dir = Some(std::env::temp_dir());
    let block = |generator: &str| {
        format!(
            "[[generate.target]]\nlanguage = \"rust\"\nlang_version = \"nightly\"\ntimeout = 5\n\
             generator = {generator}\n"
        )
    };
    for generator in [
        "{ name = \"acme/rust\" }",
        "{ name = \"acme/rust\", version = \"0.2.0\" }",
    ] {
        assert_eq!(codes(&block(generator), &context), vec![]);
    }
    for (generator, code, why) in [
        ("{ version = \"0.2.0\" }", INVALID, "this needs `name`"),
        (
            "{ name = \"acme/rust\", versoin = \"0.2.0\" }",
            UNKNOWN_KEY,
            "unknown key `versoin` in the target's `generator` - did you mean `version`?",
        ),
        ("5", WRONG_TYPE, "should be a string or a table"),
    ] {
        let found = codes(&block(generator), &context);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, code);
        assert!(found[0].1.contains(why), "{found:?}");
    }
}

#[test]
fn a_named_component_is_checked_against_what_is_installed() {
    let store = TestStore::new("comline-toml");
    store.generator("acme/rust", "1.0.0", "rust", "1.90.0");
    store.renderer("acme/pages", "0.1.0");
    let target = |rest: &str| format!("[[generate.target]]\n{rest}\n");
    let one = |text: &str| {
        let mut found = codes(text, &rust_package());
        assert_eq!(found.len(), 1, "{found:?}");
        found.remove(0)
    };

    let raised = "language = \"rust\"\nlang_version = \"1.91.0\"\n";
    let text = target(&format!("{raised}generator = {{ name = \"acme/rust\" }}"));
    assert_eq!(codes(&text, &rust_package()), vec![]);
    // Its own floor, above what config.idp declares, with the language
    // written or taken from it.
    for language in ["language = \"rust\"\n", ""] {
        let text = target(&format!("{language}generator = {{ name = \"acme/rust\" }}"));
        let (code, why) = one(&text);
        assert_eq!(code, LANG_VERSION);
        assert!(why.contains("acme/rust") && why.contains("1.90.0"), "{why}");
    }

    for (component, code, why) in [
        ("name = \"rust\"", BAD_VALUE, "isn't a component's name"),
        ("name = \"acme/go\"", COMPONENT, "`acme/go` isn't installed"),
        ("name = \"acme/pages\"", COMPONENT, "not a generator"),
        (
            "name = \"acme/rust\", version = \"2.0.0\"",
            COMPONENT,
            "installed: 1.0.0",
        ),
    ] {
        let found = one(&target(&format!("{raised}generator = {{ {component} }}")));
        assert_eq!(found.0, code, "{found:?}");
        assert!(found.1.contains(why), "{found:?}");
    }

    let doc = |name: &str| format!("[doc]\nrenderer = {{ name = \"{name}\" }}\n");
    assert_eq!(codes(&doc("acme/pages"), &rust_package()), vec![]);
    assert!(one(&doc("acme/rust")).1.contains("not a documentation renderer"));
}

#[test]
fn a_component_that_is_not_trusted_is_a_warning_where_it_is_used() {
    let context = Context {
        languages: vec![DeclaredLanguage {
            language: "go".into(),
            version: "1.21".into(),
        }],
        wire_entries: vec![],
        ..rust_package()
    };
    let store = TestStore::new("comline-toml-trust");
    store.generator("acme/go", "1.0.0", "go", "1.20");
    store.renderer("acme/pages", "0.1.0");
    let texts = [
        "[[generate.target]]\nlanguage = \"go\"\ngenerator = { name = \"acme/go\" }\n",
        // Nothing names it, and it's the one for its language.
        "[[generate.target]]\nlanguage = \"go\"\n",
        "[doc]\nrenderer = { name = \"acme/pages\" }\n",
    ];
    let untrusted = |text: &str| {
        let mut found = codes(text, &context);
        found.retain(|(code, _)| code == UNTRUSTED);
        found.len()
    };
    for text in texts {
        assert_eq!(untrusted(text), 0, "{text}");
    }
    store.trusted(|t| t.components.clear());
    for text in texts {
        assert_eq!(untrusted(text), 1, "{text}");
    }
}

#[test]
fn an_installed_generator_is_the_default_for_its_language() {
    let context = Context {
        languages: vec![DeclaredLanguage {
            language: "go".into(),
            version: "1.21".into(),
        }],
        wire_entries: vec![],
        ..rust_package()
    };
    let text = "[[generate.target]]\nlanguage = \"go\"\n";
    let found = codes(text, &context);
    assert!(found[0].1.contains("no go generator"), "{found:?}");
    let store = TestStore::new("comline-toml-default");
    store.generator("acme/go", "1.0.0", "go", "1.20");
    assert_eq!(codes(text, &context), vec![]);
    store.generator("other/go", "1.0.0", "go", "1.20");
    let found = codes(text, &context);
    assert!(found[0].1.contains("`acme/go`, `other/go`"), "{found:?}");
}

#[test]
fn default_envelope_says_where_it_went() {
    let found = codes(
        "[generate]\ndefault_envelope = \"comline.call@1\"\n",
        &Context::default(),
    );
    assert_eq!(found[0].0, MOVED_KEY);
    assert!(
        found[0]
            .1
            .starts_with("`default_envelope` moved from comline.toml to config.idp"),
        "{found:?}"
    );
    assert!(
        found[0].1.contains("wire = { envelope = \"comline.call@1\" }")
            || found[0].1.contains("wire = { envelope = \""),
        "{found:?}"
    );
}

#[test]
fn an_undeclared_language_is_an_error_with_its_fix_data() {
    let d = diagnostics(
        "[generate]\nonly = [\"rsut\"]\n\n[[generate.target]]\nlanguage = \"typescript\"\n",
        &rust_package(),
    );
    let undeclared: Vec<&Diagnostic> = d
        .iter()
        .filter(|d| d.code == Some(NumberOrString::String(UNDECLARED_LANGUAGE.into())))
        .collect();
    assert_eq!(undeclared.len(), 2, "{d:?}");
    assert_eq!(
        undeclared[0].data.as_ref().unwrap()["candidates"],
        json!(["\"rust\""])
    );
    assert_eq!(
        undeclared[1].data.as_ref().unwrap()["language"],
        json!("typescript")
    );
    assert!(undeclared[1]
        .message
        .contains("which config.idp does not declare"));
}

#[test]
fn a_version_no_builtin_handles_is_an_error_but_not_for_an_external_generator() {
    let found = codes(
        "[[generate.target]]\nlanguage = \"rust\"\nlang_version = \"1.10\"\n",
        &rust_package(),
    );
    assert_eq!(
        found.iter().filter(|(c, _)| c == LANG_VERSION).count(),
        2,
        "{found:?}"
    );
    let found = codes(
        "[[generate.target]]\nlanguage = \"rust\"\nlang_version = \"nightly\"\n",
        &rust_package(),
    );
    assert!(
        found
            .iter()
            .any(|(c, m)| c == LANG_VERSION && m.contains("isn't a version")),
        "{found:?}"
    );
    let found = codes(
        "[[generate.target]]\nlanguage = \"rust\"\nlang_version = \"nightly\"\ngenerator = \"g.wasm\"\n",
        &rust_package(),
    );
    assert!(!found.iter().any(|(c, _)| c == LANG_VERSION), "{found:?}");
}

#[test]
fn an_undeclared_wire_key_is_a_warning() {
    let d = diagnostics(
        "[generate]\nwire = { \"com.acme.lnes@1\" = \"x\", \"json-rpc\" = \"y\" }\n",
        &rust_package(),
    );
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].severity, Some(DiagnosticSeverity::WARNING));
    assert_eq!(
        d[0].data.as_ref().unwrap()["candidates"],
        json!(["\"com.acme.lines@1\""])
    );
}

#[test]
fn a_used_wire_entry_left_unmapped_is_an_error_per_target() {
    let mut context = rust_package();
    context.wire_entries[0].map.clear();
    context.used = Some(BTreeSet::from(["com.acme.lines@1".to_string()]));
    let found = codes("[generate]\nout = \"g\"\n", &context);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, UNMAPPED_WIRE_ENTRY);
    assert!(found[0]
        .1
        .starts_with("wire entry `com.acme.lines@1` has no rust mapping"));
    let mapped = "[[generate.target]]\nlanguage = \"rust\"\nwire = { \"com.acme.lines@1\" = \"mine::Lines\" }\n";
    assert_eq!(codes(mapped, &context), vec![]);
    // Unknown use (a schema mid-edit): nothing is called unmapped.
    context.used = None;
    assert_eq!(codes("[generate]\n", &context), vec![]);
}

#[test]
fn a_generator_path_must_be_a_file() {
    let dir = std::env::temp_dir().join(format!("comline-toml-gen-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("gens")).unwrap();
    std::fs::write(dir.join("g.wasm"), b"").unwrap();
    let mut context = rust_package();
    context.base_dir = Some(dir.clone());
    let block =
        |g: &str| format!("[[generate.target]]\nlanguage = \"rust\"\ngenerator = \"{g}\"\n");
    assert_eq!(codes(&block("g.wasm"), &context), vec![]);
    let found = codes(&block("missing.wasm"), &context);
    assert!(
        found
            .iter()
            .any(|(c, m)| c == GENERATOR_PATH && m.contains("doesn't exist")),
        "{found:?}"
    );
    let found = codes(&block("gens"), &context);
    assert!(
        found
            .iter()
            .any(|(c, m)| c == GENERATOR_PATH && m.contains("isn't a file")),
        "{found:?}"
    );
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn package_names_a_directory_with_a_config_idp() {
    let dir = std::env::temp_dir().join(format!("comline-toml-pkg-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("client")).unwrap();
    std::fs::create_dir_all(dir.join("api")).unwrap();
    std::fs::write(dir.join("api/config.idp"), "").unwrap();
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    let mut context = rust_package();
    context.base_dir = Some(dir.join("client"));

    assert_eq!(codes("package = \"../api\"\n", &context), vec![]);
    assert_eq!(codes("package = { path = \"../api\" }\n", &context), vec![]);
    let found = codes("package = \"../missing\"\n", &context);
    assert!(
        found
            .iter()
            .any(|(c, m)| c == PACKAGE_PATH && m.contains("doesn't exist")),
        "{found:?}"
    );
    let found = codes("package = { path = \"../empty\" }\n", &context);
    assert!(
        found
            .iter()
            .any(|(c, m)| c == PACKAGE_PATH && m.contains("has no config.idp")),
        "{found:?}"
    );
    std::fs::remove_dir_all(dir).ok();
}

/// `[generate.target.dependency.<name>] config` names a file, relative
/// to comline.toml, configuring a dependency of the package. A package's
/// own `[variants]`, and `[generate.variants]`, aren't keys anymore.
#[test]
fn a_dependency_config_is_a_file_for_a_dependency() {
    let dir = std::env::temp_dir().join(format!("comline-toml-dependency-config-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("app")).unwrap();
    std::fs::write(dir.join("app/shapes-fast.toml"), "").unwrap();
    let mut context = rust_package();
    context.base_dir = Some(dir.join("app"));
    context.dependencies = vec!["shapes".into()];
    let configuring = |dependency: &str, file: &str| -> Vec<String> {
        let text = format!(
            "[[generate.target]]\nlanguage = \"rust\"\ndependencies = \"link\"\n\n\
             [generate.target.dependency.{dependency}]\nconfig = \"{file}\"\n"
        );
        codes(&text, &context)
            .into_iter()
            .filter(|(c, _)| c == DEPENDENCY_CONFIG)
            .map(|(_, m)| m)
            .collect()
    };

    assert_eq!(configuring("shapes", "shapes-fast.toml"), Vec::<String>::new());
    assert_eq!(
        configuring("shapes", "../elsewhere/comline.toml"),
        vec!["`../elsewhere/comline.toml` doesn't exist - a configuration file is relative to comline.toml's \
              directory"]
    );
    assert_eq!(
        configuring("shape", "shapes-fast.toml"),
        vec!["`shape` isn't a dependency of this package, so there's nothing to configure"]
    );

    let removed = codes("[variants]\nfast = \"comline.fast.toml\"\n\n[generate.variants]\nshapes = \"fast\"\n", &context);
    assert!(removed.iter().filter(|(c, _)| c == UNKNOWN_KEY).count() >= 2, "{removed:?}");
    std::fs::remove_dir_all(dir).ok();
}

/// The context of a package declaring rust and typescript, whose one
/// schema is `schema`.
fn package_of(schema: &str) -> Context {
    use crate::project::source::SourceFile;
    let manifest = "congregation p\ncode_generation = {\n    languages = {\n        rust#1.85.0 = {}\n        typescript#5.0 = {}\n    }\n}\n";
    let files = vec![
        SourceFile::local(Url::parse("file:///p/config.idp").unwrap(), manifest.into()),
        SourceFile::local(Url::parse("file:///p/src/app.ids").unwrap(), schema.into()),
    ];
    Context::from_files(&files, None)
}

/// A schema whose one protocol is server-provided on JSON-RPC: lockstep,
/// so on no connection.
const LOCKSTEP: &str = "@envelope = \"jsonrpc\"\nprotocol Chat {\n    function ping();\n}\n";

const ASYNC_UNUSED: &str = "generation::async-unused";

/// The code of each of generation's checks `text` has diagnostics for.
fn codes_of(text: &str, context: &Context) -> Vec<String> {
    diagnostics(text, context)
        .into_iter()
        .filter_map(|d| match d.code {
            Some(NumberOrString::String(code)) if code.starts_with("generation::") => {
                Some(code)
            }
            _ => None,
        })
        .collect()
}

/// The text each diagnostic of generation's check `code` is at.
fn checked_at(text: &str, context: &Context, code: &str) -> Vec<String> {
    diagnostics(text, context)
        .into_iter()
        .filter(|d| d.code == Some(NumberOrString::String(code.to_string())))
        .map(|d| {
            let line = text.lines().nth(d.range.start.line as usize).unwrap();
            line[d.range.start.character as usize..d.range.end.character as usize].to_string()
        })
        .collect()
}

#[test]
fn async_where_no_protocol_is_on_a_connection_is_a_warning_at_the_key() {
    let context = package_of(LOCKSTEP);

    let section = "[generate]\nout = \"gen\"\nasync = true\n";
    let found = diagnostics(section, &context);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0].code,
        Some(NumberOrString::String("generation::async-unused".into()))
    );
    assert_eq!(found[0].severity, Some(DiagnosticSeverity::WARNING));
    assert_eq!(found[0].source.as_deref(), Some("comline"));
    assert_eq!(found[0].range.start.line, 2);
    assert!(
        found[0].message.starts_with(
            "`async = true`, but no protocol runs on a connection, so the output is the same \
             as without it - every protocol here is lockstep: on JSON-RPC"
        ),
        "{}",
        found[0].message
    );
    // Two languages are built with `[generate]`'s key: one diagnostic at it.
    assert_eq!(checked_at(section, &context, ASYNC_UNUSED), ["async"]);

    // A target's own key is where its own is, and over the section's.
    let own =
        "[generate]\nasync = false\n\n[[generate.target]]\nlanguage = \"rust\"\nasync = true\n";
    let found: Vec<_> = diagnostics(own, &context)
        .into_iter()
        .filter(|d| d.code == Some(NumberOrString::String(ASYNC_UNUSED.to_string())))
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].range.start.line, 5);
    let off =
        "[generate]\nasync = true\n\n[[generate.target]]\nlanguage = \"rust\"\nasync = false\n";
    assert_eq!(
        checked_at(off, &context, ASYNC_UNUSED),
        ["async"],
        "typescript still takes the section's `async = true`"
    );
    let off = "[generate]\nasync = true\nonly = [\"rust\"]\n\n[[generate.target]]\nlanguage = \"rust\"\nasync = false\n";
    assert_eq!(
        checked_at(off, &context, ASYNC_UNUSED),
        Vec::<String>::new()
    );
}

#[test]
fn async_where_a_protocol_is_on_a_connection_says_nothing() {
    let context = package_of("protocol Chat {\n    function ping();\n}\n");
    let text = "[generate]\nasync = true\n";
    assert_eq!(codes_of(text, &context), Vec::<String>::new());
    // Nor does a package with nothing it can be judged by.
    assert_eq!(codes_of(text, &rust_package()), Vec::<String>::new());
}

#[test]
fn no_protocol_on_a_connection_is_a_note_at_the_targets_language() {
    let context = package_of(LOCKSTEP);
    let text = "[[generate.target]]\nlanguage = \"rust\"\n";
    let found = diagnostics(text, &context);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0].code,
        Some(NumberOrString::String(
            "generation::no-connection-protocols".into()
        ))
    );
    assert_eq!(found[0].severity, Some(DiagnosticSeverity::INFORMATION));
    assert_eq!(found[0].range.start.line, 1);
    assert_eq!(
        (found[0].range.start.character, found[0].range.end.character),
        (11, 17),
        "at the language's name"
    );
    assert!(
        found[0].message.starts_with(
            "no package `Services` / `serve` / `connect` - every protocol is server-provided \
             on JSON-RPC (its frames don't name the protocol, and none of its protocols is \
             client-provided), and none is on a connection"
        ),
        "{}",
        found[0].message
    );

    // A target only declared in config.idp has no entry to show it at.
    assert_eq!(
        codes_of("[generate]\nout = \"g\"\n", &context),
        Vec::<String>::new()
    );
    // And one on a connection has nothing to note.
    let connected = package_of("protocol Chat {\n    function ping();\n}\n");
    assert_eq!(codes_of(text, &connected), Vec::<String>::new());
}

#[test]
fn a_dependencys_envelope_is_judged_by_its_frozen_facts() {
    use crate::project::source::SourceFile;
    // A dependency declares `com.acme.lines@1`, its profile beside its
    // config.idp: whether it writes JSON is that profile's `payload`,
    // frozen on the declaration, as `comline generation` reads it.
    let used = |payload: Option<&str>| {
        let root = std::env::temp_dir().join(format!(
            "comline-lsp-envelope-facts-{}-{}",
            payload.unwrap_or("none"),
            std::process::id()
        ));
        let dep = root.join("d");
        std::fs::create_dir_all(dep.join("profiles")).unwrap();
        if let Some(payload) = payload {
            std::fs::write(
                dep.join("profiles/lines.json"),
                format!(
                    r#"{{ "name": "com.acme.lines@1", "kind": "envelope", "facts": {{
                            "calls": {{ "value": "by_name", "proven_by": [] }},
                            "directions": {{ "value": "both", "proven_by": [] }},
                            "errors": {{ "value": "by_name", "proven_by": [] }},
                            "payload": {{ "value": "{payload}", "proven_by": [] }},
                            "protocol": {{ "value": "unnamed", "proven_by": [] }}
                        }} }}"#
                ),
            )
            .unwrap();
        }
        let dep_manifest = "congregation d
wire = { declares = {
    \"com.acme.lines@1\" = { kind = \"envelope\" \
            profile = \"profiles/lines.json\" map = { rust = { type = \"acme::Lines\" } } }
} }
";
        let files = vec![
            SourceFile::local(
                Url::from_file_path(root.join("p/config.idp")).unwrap(),
                "congregation p\n".into(),
            ),
            SourceFile::local(
                Url::from_file_path(root.join("p/src/app.ids")).unwrap(),
                "@envelope = \"com.acme.lines@1\"\nprotocol Chat {\n    function ping();\n}\n"
                    .into(),
            ),
            SourceFile::of_dependency(
                Url::from_file_path(dep.join("config.idp")).unwrap(),
                dep_manifest.into(),
                "d",
                vec!["d".into()],
            ),
        ];
        let context = Context::from_files(&files, None);
        let _ = std::fs::remove_dir_all(&root);
        context.used.unwrap()
    };
    // No format named: the package's is `comline.packed@1`, but a JSON payload
    // needs `json@1`'s mapping too.
    let json = used(Some("json"));
    assert!(json.contains("json@1"), "{json:?}");
    assert!(json.contains("com.acme.lines@1"), "{json:?}");
    let opaque = used(Some("opaque"));
    assert!(!opaque.contains("json@1"), "{opaque:?}");
    // A profile the editor can't read states nothing.
    assert!(!used(None).contains("json@1"));
    // The same set `comline generation` resolves through generation.
    let mut schemas = vec![(
        "app".to_string(),
        IncrementalInterpreter::from_declarations(
            crate::parser::parse(
                "@envelope = \"com.acme.lines@1\"\nprotocol Chat {\n    function ping();\n}\n",
            )
            .unwrap()
            .document
            .unwrap()
            .0,
        ),
    )];
    let mut units: Vec<&mut [comline_core::schema::ir::frozen::unit::FrozenUnit]> =
        schemas.iter_mut().map(|(_, u)| u.as_mut_slice()).collect();
    apply_package_wire(&mut units, &[]);
    let mut declared = ConfigUnit::WireDeclaration {
        name: "com.acme.lines@1".into(),
        kind: WireKind::Envelope,
        profile_hash: String::new(),
        map: BTreeMap::new(),
        establishes: Vec::new(),
        has_vectors: false,
        grammar: Some("json".into()),
        calls: None,
        directions: None,
        facts: BTreeMap::new(),
    };
    if let ConfigUnit::WireDeclaration { calls, .. } = &mut declared {
        *calls = Some("by_name".into());
    }
    assert_eq!(
        comline_codegen::wire::used_as_declared(
            &schemas,
            annotations::DEFAULT_FORMAT,
            official::units(),
            &[declared],
        ),
        json
    );
}

#[test]
fn a_package_taking_the_defaults_uses_datagram3_and_comline2() {
    use crate::project::source::SourceFile;
    let used = |config: &str, schema: &str| {
        let files = vec![
            SourceFile::local(
                Url::parse("file:///p/config.idp").unwrap(),
                format!("congregation p\n{config}"),
            ),
            SourceFile::local(
                Url::parse("file:///p/src/app.ids").unwrap(),
                schema.to_string(),
            ),
        ];
        Context::from_files(&files, None).used.unwrap()
    };
    let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<BTreeSet<_>>();
    let plain = "protocol Chat {\n    function ping();\n}\n";
    assert_eq!(
        used("", plain),
        set(&["comline.packed@1", "comline.call@3", "comline.handshake@2"])
    );
    // The old envelope stated keeps the old handshake.
    assert_eq!(
        used("wire = { envelope = \"comline.call@2\" }\n", plain),
        set(&["comline.packed@1", "comline.call@2", "comline.handshake@1"])
    );
    // A protocol off `comline.call@3` keeps `comline.handshake@1` for the package.
    let mixed = "protocol Chat {\n    function ping();\n}\n\
        @envelope = \"jsonrpc\"\nprotocol Rpc {\n    function ping();\n}\n";
    assert_eq!(
        used("", mixed),
        set(&["comline.packed@1", "json@1", "jsonrpc@1", "comline.call@3", "comline.handshake@1"])
    );
    // A stated handshake wins.
    assert_eq!(
        used("wire = { handshake = \"none\" }\n", plain),
        set(&["comline.packed@1", "comline.call@3"])
    );
}
