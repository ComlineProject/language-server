//! Code actions in a `comline.toml`.

use lsp_types::{
    CodeAction, CodeActionDisabled, CodeActionKind, CodeActionOrCommand, CodeActionParams,
    TextEdit, Url,
};
use serde_json::Value as Json;

use super::codes::FIX_DECLARE_LANGUAGE;
use super::shape::analyse;
use crate::edits::file_edit;
use crate::project::generation;
use crate::text::{
    byte_range_to_lsp_range, code_only, matching_brace, position_to_offset, word_occurrences,
};

/// Code actions for `comline.toml`: the quick fixes the diagnostics carry
/// (`data`), and "Check generator" on a `generator` entry.
///
/// `manifest` is the package's `config.idp` (its URL and text), for the fix
/// declaring a language there.
pub fn code_actions(
    text: &str,
    uri: &Url,
    params: &CodeActionParams,
    manifest: Option<(&Url, &str)>,
) -> Vec<CodeActionOrCommand> {
    let mut actions = Vec::new();
    for diagnostic in &params.context.diagnostics {
        let Some(data) = &diagnostic.data else {
            continue;
        };
        let candidates: Vec<&str> = data
            .get("candidates")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(Json::as_str)
            .collect();
        for (i, candidate) in candidates.iter().enumerate() {
            actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Change to {candidate}"),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![diagnostic.clone()]),
                edit: Some(file_edit(
                    uri,
                    vec![TextEdit {
                        range: diagnostic.range,
                        new_text: candidate.to_string(),
                    }],
                )),
                is_preferred: Some(i == 0),
                ..Default::default()
            }));
        }
        if data.get("fix").and_then(Json::as_str) == Some(FIX_DECLARE_LANGUAGE) {
            let language = data
                .get("language")
                .and_then(Json::as_str)
                .unwrap_or_default();
            if let (Some((manifest_uri, manifest_text)), Some(version)) =
                (manifest, generation::floor(language))
            {
                let language = language.to_lowercase();
                let new_text = declare_language(manifest_text, &language, version);
                actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                    title: format!("Declare `{language}#{version}` in config.idp"),
                    kind: Some(CodeActionKind::QUICKFIX),
                    diagnostics: Some(vec![diagnostic.clone()]),
                    edit: Some(file_edit(
                        manifest_uri,
                        vec![TextEdit {
                            range: byte_range_to_lsp_range(manifest_text, 0, manifest_text.len()),
                            new_text,
                        }],
                    )),
                    ..Default::default()
                }));
            }
        }
    }

    // "Check generator": on request only, and only ever sandboxed.
    if let Some(offset) = position_to_offset(text, params.range.start) {
        let analysis = analyse(text);
        if let Some(entry) = analysis
            .entry_at(offset)
            .filter(|e| e.path.last().is_some_and(|k| k == "generator"))
        {
            // An installed component was checked when it was added.
            if let Some(written) = &entry.text {
                actions.push(CodeActionOrCommand::CodeAction(check_generator(written)));
            }
        }
    }
    actions
}

/// "Check generator" on `generator = "<written>"`: would run its `Describe`,
/// sandboxed as `comline generation` runs a `.wasm`. The language server
/// doesn't embed that sandbox (wasmtime), and never runs a native
/// generator, so the action is offered disabled, saying why.
pub fn check_generator(written: &str) -> CodeAction {
    let reason = if written.ends_with(".wasm") {
        "not available in the editor yet: the language server doesn't embed the wasm sandbox. Run \
         `comline generation`, which describes it sandboxed"
            .to_string()
    } else {
        "only a `.wasm` generator can be checked, sandboxed - the editor never runs a native generator".to_string()
    };
    CodeAction {
        title: "Check generator".to_string(),
        kind: Some(CodeActionKind::EMPTY),
        disabled: Some(CodeActionDisabled { reason }),
        ..Default::default()
    }
}

/// Where the braces of `key = { ... }` are in `code` (a manifest's
/// [`code_only`]), between `from` and `until`.
fn block_of(code: &str, key: &str, from: usize, until: usize) -> Option<(usize, usize)> {
    let open = word_occurrences(&code[from..until], key)
        .into_iter()
        .find_map(|i| {
            let after = &code[from + i + key.len()..until];
            let value = after.trim_start().strip_prefix('=')?.trim_start();
            value.starts_with('{').then(|| until - value.len())
        })?;
    Some((open, matching_brace(code, open)?))
}

/// `manifest` with `language#version = {}` added to
/// `code_generation.languages`, creating either block when missing.
pub fn declare_language(manifest: &str, language: &str, version: &str) -> String {
    let entry = format!("{language}#{version} = {{}}");
    let code = code_only(manifest);
    let Some((cg_open, cg_close)) = block_of(&code, "code_generation", 0, code.len()) else {
        let separator = if manifest.ends_with('\n') || manifest.is_empty() {
            ""
        } else {
            "\n"
        };
        return format!("{manifest}{separator}\ncode_generation = {{\n    languages = {{\n        {entry}\n    }}\n}}\n");
    };
    match block_of(&code, "languages", cg_open, cg_close) {
        Some((_, close)) => {
            let line_start = manifest[..close].rfind('\n').map_or(0, |n| n + 1);
            let indent: String = manifest[line_start..close]
                .chars()
                .take_while(|c| c.is_whitespace())
                .collect();
            if manifest[line_start..close].trim().is_empty() {
                format!(
                    "{}{indent}    {entry}\n{}",
                    &manifest[..line_start],
                    &manifest[line_start..]
                )
            } else {
                format!(
                    "{}\n{indent}    {entry}\n{indent}{}",
                    manifest[..close].trim_end(),
                    &manifest[close..]
                )
            }
        }
        None => format!(
            "{}\n    languages = {{\n        {entry}\n    }}{}",
            &manifest[..=cg_open],
            &manifest[cg_open + 1..]
        ),
    }
}

#[cfg(test)]
mod tests {
    use lsp_types::{
        CodeActionContext, PartialResultParams, Position, Range, TextDocumentIdentifier,
        WorkDoneProgressParams,
    };

    use super::super::diagnostics;
    use super::super::test_support::rust_package;
    use super::*;

    fn params(range: Range, diagnostics: Vec<lsp_types::Diagnostic>) -> CodeActionParams {
        CodeActionParams {
            text_document: TextDocumentIdentifier {
                uri: Url::parse("file:///p/comline.toml").unwrap(),
            },
            range,
            context: CodeActionContext {
                diagnostics,
                only: None,
                trigger_kind: None,
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        }
    }

    fn titles(actions: &[CodeActionOrCommand]) -> Vec<String> {
        actions
            .iter()
            .map(|a| match a {
                CodeActionOrCommand::CodeAction(a) => a.title.clone(),
                CodeActionOrCommand::Command(c) => c.title.clone(),
            })
            .collect()
    }

    #[test]
    fn a_typo_is_fixed_to_the_closest_key_or_value() {
        let uri = Url::parse("file:///p/comline.toml").unwrap();
        let text = "[generate]\nmdoe = \"lbi\"\n";
        let d = diagnostics(text, &rust_package());
        let actions = code_actions(text, &uri, &params(d[0].range, d.clone()), None);
        assert_eq!(titles(&actions), ["Change to mode"]);
        let CodeActionOrCommand::CodeAction(a) = &actions[0] else {
            panic!()
        };
        let edits = &a.edit.as_ref().unwrap().changes.as_ref().unwrap()[&uri];
        assert_eq!(edits[0].range, d[0].range);
        let text = "[generate]\nmode = \"lbi\"\n";
        let d = diagnostics(text, &rust_package());
        assert_eq!(
            titles(&code_actions(
                text,
                &uri,
                &params(d[0].range, d.clone()),
                None
            )),
            ["Change to \"lib\""]
        );
        let text = "[[generate.target]]\nlanguage = \"rsut\"\n";
        let d = diagnostics(text, &rust_package());
        let manifest_uri = Url::parse("file:///p/config.idp").unwrap();
        let actions = code_actions(
            text,
            &uri,
            &params(d[0].range, d.clone()),
            Some((&manifest_uri, "congregation p\n")),
        );
        assert_eq!(titles(&actions)[0], "Change to \"rust\"");
    }

    #[test]
    fn an_undeclared_language_is_declared_in_config_idp() {
        let uri = Url::parse("file:///p/comline.toml").unwrap();
        let manifest_uri = Url::parse("file:///p/config.idp").unwrap();
        let manifest = "congregation p\n\ncode_generation = {\n    languages = {\n        rust#1.85.0 = {}\n    }\n}\n";
        let text = "[[generate.target]]\nlanguage = \"typescript\"\n";
        let d = diagnostics(text, &rust_package());
        let actions = code_actions(
            text,
            &uri,
            &params(d[0].range, d.clone()),
            Some((&manifest_uri, manifest)),
        );
        let floor = generation::floor("typescript").unwrap();
        assert_eq!(
            titles(&actions),
            [format!("Declare `typescript#{floor}` in config.idp")]
        );
        let CodeActionOrCommand::CodeAction(a) = &actions[0] else {
            panic!()
        };
        let new_text =
            &a.edit.as_ref().unwrap().changes.as_ref().unwrap()[&manifest_uri][0].new_text;
        assert_eq!(
            new_text,
            &format!(
                "congregation p\n\ncode_generation = {{\n    languages = {{\n        rust#1.85.0 = {{}}\n        typescript#{floor} = {{}}\n    }}\n}}\n"
            )
        );
    }

    #[test]
    fn declaring_a_language_creates_the_blocks_it_needs() {
        assert_eq!(
            declare_language("congregation p\n", "rust", "1.85.0"),
            "congregation p\n\ncode_generation = {\n    languages = {\n        rust#1.85.0 = {}\n    }\n}\n"
        );
        assert_eq!(
            declare_language("congregation p\ncode_generation = {\n}\n", "rust", "1.85.0"),
            "congregation p\ncode_generation = {\n    languages = {\n        rust#1.85.0 = {}\n    }\n}\n"
        );
        assert_eq!(
            declare_language("congregation p\ncode_generation = { languages = { rust#1.85.0 = {} } }\n", "typescript", "5.0"),
            "congregation p\ncode_generation = { languages = { rust#1.85.0 = {}\n    typescript#5.0 = {}\n} }\n"
        );
        // Nothing in a comment is a block, or the end of one.
        assert_eq!(
            declare_language("// code_generation = { }\ncode_generation = {\n    languages = {\n        rust#1.85.0 = {} // }\n    }\n}\n", "typescript", "5.0"),
            "// code_generation = { }\ncode_generation = {\n    languages = {\n        rust#1.85.0 = {} // }\n        typescript#5.0 = {}\n    }\n}\n"
        );
    }

    #[test]
    fn check_generator_is_offered_disabled_and_never_runs_anything() {
        let uri = Url::parse("file:///p/comline.toml").unwrap();
        let text = "[[generate.target]]\nlanguage = \"rust\"\ngenerator = \"gen.wasm\"\n";
        let at = Range::new(Position::new(2, 14), Position::new(2, 14));
        let actions = code_actions(text, &uri, &params(at, vec![]), None);
        let [CodeActionOrCommand::CodeAction(a)] = actions.as_slice() else {
            panic!("{actions:?}")
        };
        assert_eq!(a.title, "Check generator");
        assert!(a.edit.is_none() && a.command.is_none());
        assert!(a.disabled.as_ref().unwrap().reason.contains("wasm sandbox"));
        let native = check_generator("./gen");
        assert!(native
            .disabled
            .unwrap()
            .reason
            .contains("never runs a native generator"));
        let at = Range::new(Position::new(1, 2), Position::new(1, 2));
        assert!(code_actions(text, &uri, &params(at, vec![]), None).is_empty());
        let installed = "[[generate.target]]\ngenerator = { name = \"acme/go\" }\n";
        assert!(code_actions(installed, &uri, &params(at, vec![]), None).is_empty());
    }
}
