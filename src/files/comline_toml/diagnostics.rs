//! What's wrong in a `comline.toml`: its shape, then what the package says.

use std::collections::BTreeMap;

use comline_codegen::checks;
use comline_codegen::config::{self, ComlineToml};
use comline_codegen::protocol::{only_language, select, WireMapping};
use comline_codegen::Unresolved;
use comline_components::Kind;
use comline_core::package::config::ir::frozen::FrozenUnit as ConfigUnit;
use comline_core::wire::official;
use lsp_types::{Diagnostic, DiagnosticSeverity};
use serde_json::json;

use super::codes::{
    DEPENDENCY_CONFIG, FIX_DECLARE_LANGUAGE, FIX_REPLACE, GENERATOR_PATH, INVALID, LANG_VERSION,
    PACKAGE_PATH, UNDECLARED_LANGUAGE, UNDECLARED_WIRE_ENTRY, UNMAPPED_WIRE_ENTRY,
};
use super::context::Context;
use super::schema::is_wire_key;
use super::shape::{analyse, package_entry, range, Analysis, Problem};
use super::suggest::quoted_closest;
use crate::core_diagnostics::{comline_diagnostic, lsp_severity};
use crate::project::components::{self, Missing};
use crate::project::{generation, manifest};
use crate::text::byte_range_to_lsp_range;

/// Every diagnostic for `text`, a `comline.toml`, in `context`.
pub fn diagnostics(text: &str, context: &Context) -> Vec<Diagnostic> {
    let mut analysis = analyse(text);
    if analysis.parsed {
        let shape_problems = analysis.problems.len();
        let read = ComlineToml::parse(text);
        semantic(&mut analysis, context, read.as_ref().ok());
        // The walk covers the schema; serde is the CLI's own reader, so
        // anything it still refuses is reported too.
        if shape_problems == 0 {
            if let Err(e) = read {
                let span = e.span().map_or((0, 0), range);
                analysis.problems.push(Problem::error(span, INVALID, e.message().trim().to_string()));
            }
        }
    }
    analysis
        .problems
        .into_iter()
        .map(|p| Diagnostic {
            data: p.data,
            ..comline_diagnostic(
                byte_range_to_lsp_range(text, p.span.0, p.span.1),
                p.severity,
                Some(p.code),
                p.message,
            )
        })
        .collect()
}

fn semantic(analysis: &mut Analysis, context: &Context, read: Option<&ComlineToml>) {
    let mut problems = Vec::new();

    // `package`: a directory with a `config.idp`, from this file's. Only
    // looked at; the rest of the file is checked against it.
    if let (Some(entry), Some(dir)) = (package_entry(analysis), &context.base_dir) {
        let written = entry.text.clone().unwrap_or_default();
        let path = dir.join(&written);
        let message = if !path.is_dir() {
            Some(format!(
                "`package = \"{written}\"` doesn't exist - it's relative to {}'s directory ({})",
                config::FILE_NAME,
                path.display()
            ))
        } else if !comline_core::package::config::is_package_path(&path) {
            Some(format!(
                "`package = \"{written}\"` has no config.idp, so it isn't a Comline package ({})",
                path.display()
            ))
        } else {
            None
        };
        if let Some(message) = message {
            problems.push(Problem::error(
                entry.value.unwrap_or(entry.key),
                PACKAGE_PATH,
                message,
            ));
        }
    }
    dependency_config_problems(analysis, context, &mut problems);

    let declared_names: Vec<&str> = context
        .languages
        .iter()
        .map(|d| d.language.as_str())
        .collect();
    let check_declared = context.has_manifest && !context.languages.is_empty();

    let undeclared = |language: &str, span: (usize, usize), message: String| Problem {
        data: Some(json!({
            "fix": FIX_DECLARE_LANGUAGE,
            "language": language,
            "candidates": quoted_closest(language, &declared_names),
        })),
        ..Problem::error(span, UNDECLARED_LANGUAGE, message)
    };

    // `[generate] only`.
    for entry in analysis
        .entries
        .iter()
        .filter(|e| e.path == ["generate", "only"] && e.text.is_some())
    {
        let language = entry.text.as_deref().unwrap_or_default();
        if check_declared && context.declares(language).is_none() {
            problems.push(undeclared(
                language,
                entry.key,
                format!("`[generate] only` names `{language}`, which config.idp does not declare"),
            ));
        }
    }

    // Each `[[generate.target]]`.
    for (index, block) in analysis.blocks.iter().enumerate() {
        let language = analysis.target_value(index, "language");
        let generator = analysis.target_value(index, "generator");
        let lang_version = analysis.target_value(index, "lang_version");
        let language_text = language.and_then(|e| e.text.clone()).unwrap_or_default();

        if language_text.is_empty() && generator.is_none() {
            problems.push(Problem::error(
                block.header,
                INVALID,
                "a `[[generate.target]]` sets no `language`".to_string(),
            ));
        }
        if let (Some(entry), true) = (language, !language_text.is_empty()) {
            if check_declared && context.declares(&language_text).is_none() {
                problems.push(undeclared(
                    &language_text,
                    entry.value.unwrap_or(entry.key),
                    format!(
                        "`[[generate.target]]` names `{language_text}`, which config.idp does not declare - add \
                         `{language_text}#<version> = {{}}` to `code_generation.languages`, or drop the block"
                    ),
                ));
            }
        }

        // The version, unless the generator is a file: that says what it
        // handles itself, and is never run to ask. An installed one said so
        // when it was installed.
        let installed = match analysis.target_component(index) {
            Some(Ok((component, at))) => {
                problems.extend(Problem::untrusted(at, &component));
                Some(component)
            }
            Some(Err(problem)) => {
                problems.push(problem);
                None
            }
            None => None,
        };
        let mut language_text = language_text;
        if let (Some(component), true) = (&installed, language_text.is_empty()) {
            let manifest = &component.manifest;
            match only_language(manifest.name.as_str(), &manifest.description) {
                Ok(one) => language_text = one,
                Err(e) => problems.push(Problem::error(block.header, INVALID, e)),
            }
        }
        if let (None, Some(entry)) = (generator, language) {
            let default = components::default_generator(&language_text);
            let at = entry.value.unwrap_or(entry.key);
            problems.extend(default.and_then(|c| Problem::untrusted(at, &c)));
        }
        if (generator.is_none() || installed.is_some()) && !language_text.is_empty() {
            let declared = context.declares(&language_text);
            let raised = lang_version.and_then(|e| e.text.clone());
            let at = lang_version
                .or(language)
                .map(|e| e.value.unwrap_or(e.key))
                .unwrap_or(block.header);
            if let (Some(raised), Some(declared)) = (&raised, declared) {
                use comline_codegen::versions::LangVersion;
                if let (Some(r), Some(d)) = (
                    LangVersion::parse(raised),
                    LangVersion::parse(&declared.version),
                ) {
                    if r < d {
                        problems.push(Problem::error(
                            at,
                            LANG_VERSION,
                            format!(
                                "target `{language_text}` sets `lang_version = \"{raised}\"`, below config.idp's \
                                 `{language_text}#{}` - {} can raise a target's version, never lower it: the \
                                 package is only proven from `{}` on",
                                declared.version,
                                config::FILE_NAME,
                                declared.version
                            ),
                        ));
                    }
                }
            }
            let version = raised.or_else(|| declared.map(|d| d.version.clone()));
            if let Some(version) = version {
                let mut severity = DiagnosticSeverity::ERROR;
                let refused = match &installed {
                    Some(component) => {
                        let manifest = &component.manifest;
                        select(
                            manifest.name.as_str(),
                            &manifest.description,
                            &language_text,
                            &version,
                        )
                        .err()
                    }
                    None => match generation::resolve(&language_text, &version) {
                        Ok(_) => None,
                        Err(Unresolved::UnknownLanguage { language }) => {
                            Some(match components::generators().missing(&language) {
                                Missing::NotInstalled(why) => {
                                    severity = DiagnosticSeverity::WARNING;
                                    why
                                }
                                Missing::None(why) => why,
                            })
                        }
                        Err(e) => Some(e.to_string()),
                    },
                };
                if let Some(refused) = refused {
                    problems.push(Problem {
                        severity,
                        ..Problem::error(at, LANG_VERSION, refused)
                    });
                }
            }
        }

        // `timeout` limits the `generator` named.
        if let Some(timeout) = analysis.target_value(index, "timeout") {
            if generator.is_none() {
                problems.push(Problem::error(
                    timeout.key,
                    INVALID,
                    format!(
                        "target `{language_text}`: `timeout` limits the `generator` a target names, and this one \
                         names none"
                    ),
                ));
            }
        }

        // The `generator` path; only looked at, never run. An installed
        // component is a table, with no path to look at.
        let path = generator.and_then(|e| Some((e, e.text.as_deref()?)));
        if let (Some((entry, written)), Some(dir)) = (path, &context.base_dir) {
            let path = dir.join(written);
            let message = match std::fs::metadata(&path) {
                Ok(m) if m.is_file() => None,
                Ok(_) => Some(format!("`generator = \"{written}\"` isn't a file ({})", path.display())),
                Err(_) => Some(format!(
                    "`generator = \"{written}\"` doesn't exist - it's relative to {}'s directory ({})",
                    config::FILE_NAME,
                    path.display()
                )),
            };
            if let Some(message) = message {
                problems.push(Problem::error(
                    entry.value.unwrap_or(entry.key),
                    GENERATOR_PATH,
                    message,
                ));
            }
        }
    }

    // `[doc] renderer`, when it names an installed one.
    match analysis.component(Kind::Renderer, None, &["doc", "renderer"]) {
        Some(Ok((component, at))) => problems.extend(Problem::untrusted(at, &component)),
        Some(Err(problem)) => problems.push(problem),
        None => {}
    }

    // `wire` keys: declared somewhere in view.
    let known: Vec<String> = context
        .all_wire_entries()
        .into_iter()
        .map(|e| e.name)
        .collect();
    let known_refs: Vec<&str> = known.iter().map(String::as_str).collect();
    for entry in analysis.entries.iter().filter(|e| is_wire_key(&e.path)) {
        let name = entry.path.last().map(String::as_str).unwrap_or_default();
        if context.wire_entry(name).is_none() {
            let candidates = quoted_closest(name, &known_refs);
            problems.push(Problem {
                severity: DiagnosticSeverity::WARNING,
                data: Some(json!({ "fix": FIX_REPLACE, "candidates": candidates })),
                ..Problem::error(
                    entry.key,
                    UNDECLARED_WIRE_ENTRY,
                    format!(
                        "no package in view declares the wire entry `{name}` - not this package's config.idp, its \
                         dependencies', nor the official ones"
                    ),
                )
            });
        }
    }

    // A used wire entry with no mapping, target by target, as `comline
    // generate` resolves it.
    if let (true, Some(used)) = (context.has_manifest, &context.used) {
        let declared_units: Vec<ConfigUnit> = context
            .wire_entries
            .iter()
            .map(|e| manifest::bare_wire_entry(e.name.clone(), e.kind, e.map.clone()))
            .collect();
        let overrides = |target: Option<usize>| {
            analysis
                .entries
                .iter()
                .filter(|e| is_wire_key(&e.path) && (e.target.is_none() || e.target == target))
                .map(|e| {
                    let name = e.path.last().cloned().unwrap_or_default();
                    let mapping = WireMapping {
                        type_path: e.text.clone().unwrap_or_default(),
                        ..Default::default()
                    };
                    (comline_codegen::wire::canonical(&name), mapping)
                })
                .collect::<BTreeMap<_, _>>()
        };
        let only: Vec<String> = analysis
            .entries
            .iter()
            .filter(|e| e.path == ["generate", "only"])
            .filter_map(|e| e.text.clone())
            .collect();
        // (language, block) for every target `comline generation` would build.
        let mut targets: Vec<(String, Option<usize>)> = Vec::new();
        let block_language = |i: usize| {
            analysis
                .target_value(i, "language")
                .and_then(|e| e.text.clone())
                .unwrap_or_default()
        };
        if context.languages.is_empty() {
            targets.extend((0..analysis.blocks.len()).map(|i| (block_language(i), Some(i))));
        } else {
            for d in &context.languages {
                if !only.is_empty() && !only.iter().any(|l| l.eq_ignore_ascii_case(&d.language)) {
                    continue;
                }
                let blocks: Vec<usize> = (0..analysis.blocks.len())
                    .filter(|i| block_language(*i).eq_ignore_ascii_case(&d.language))
                    .collect();
                if blocks.is_empty() {
                    targets.push((d.language.clone(), None));
                } else {
                    targets.extend(blocks.into_iter().map(|i| (d.language.clone(), Some(i))));
                }
            }
        }
        for (language, block) in targets.iter().filter(|(l, _)| !l.is_empty()) {
            let (language, block) = (language.clone(), *block);
            let result = comline_codegen::wire::resolve(
                &language,
                official::units(),
                &declared_units,
                &overrides(block),
                used,
            );
            if let Err(e) = result {
                let at = block
                    .map(|i| analysis.blocks[i].header)
                    .or(analysis.generate_header)
                    .unwrap_or((0, 0));
                for line in e.to_string().lines() {
                    let name = line.split('`').nth(1).unwrap_or_default().to_string();
                    let suggested = context
                        .wire_entry(&name)
                        .and_then(|enc| enc.map.get(&language).cloned());
                    problems.push(Problem {
                        data: Some(
                            json!({ "wire_entry": name, "language": language, "suggested": suggested.map(|s| s.ty) }),
                        ),
                        ..Problem::error(at, UNMAPPED_WIRE_ENTRY, line.to_string())
                    });
                }
            }
        }
        if let Some(read) = read {
            problems.extend(generation_problems(analysis, context, read, &targets));
        }
    }

    analysis.problems.extend(problems);
}

/// `[generate.target.dependency.<name>]` that sets `config`: `<name>` a
/// dependency of the package, and the file there, relative to this one.
fn dependency_config_problems(analysis: &Analysis, context: &Context, problems: &mut Vec<Problem>) {
    for entry in &analysis.entries {
        let (Some(written), Some(span)) = (entry.text.as_deref(), entry.value) else {
            continue;
        };
        let [generate, target, table, dependency, key] = entry.path.as_slice() else {
            continue;
        };
        if generate != "generate" || target != "target" || table != "dependency" || key != "config" {
            continue;
        }
        // At `config`: the table's name is in its header, which has no entry.
        if context.has_manifest && !context.dependencies.contains(dependency) {
            problems.push(Problem::error(
                entry.key,
                DEPENDENCY_CONFIG,
                format!("`{dependency}` isn't a dependency of this package, so there's nothing to configure"),
            ));
            continue;
        }
        if let Some(dir) = &context.base_dir {
            if !dir.join(written).is_file() {
                problems.push(Problem::error(
                    span,
                    DEPENDENCY_CONFIG,
                    format!(
                        "`{written}` doesn't exist - a configuration file is relative to {}'s directory",
                        config::FILE_NAME
                    ),
                ));
            }
        }
    }
}

/// What `comline generation` says before it generates each of `targets`
/// ((language, block), as it would build them) that depends on the target,
/// from `comline_codegen::checks::generation` over the package's schemas:
///
/// - that `async = true` does nothing ([`checks::ASYNC_UNUSED`]), at the
///   `async` key that set it, the target's own or `[generate]`'s;
/// - that no protocol is on a connection
///   ([`checks::NO_CONNECTION_PROTOCOLS`]), at the target's `language`. A
///   target that is only declared in config.idp has no entry to put it at,
///   and goes without.
///
/// The rest of what that call says is shown elsewhere: what a generator
/// ignores at each use in the schemas, and the package's connection at the
/// protocol that breaks it, so neither is taken from here. A key several
/// targets share (`[generate] async`) is shown once.
fn generation_problems(
    analysis: &Analysis,
    context: &Context,
    read: &ComlineToml,
    targets: &[(String, Option<usize>)],
) -> Vec<Problem> {
    let Some(schemas) = &context.schemas else {
        return vec![];
    };
    let envelopes = comline_codegen::targets::declared_wire(&context.declared);
    let section_async = analysis
        .entries
        .iter()
        .find(|e| e.path == ["generate", "async"]);
    let mut problems: Vec<Problem> = Vec::new();

    for (language, block) in targets.iter().filter(|(l, _)| !l.is_empty()) {
        let own = block.and_then(|i| read.generate.targets.get(i));
        let async_api = own
            .and_then(|t| t.async_api)
            .or(read.generate.async_api)
            .unwrap_or(false);
        let async_entry = block
            .and_then(|i| analysis.target_value(i, "async"))
            .or(section_async);
        let language_entry = block.and_then(|i| analysis.target_value(i, "language"));

        // The page on connections of the generator used where none is named:
        // one that's a file is never run to ask.
        let version = block
            .and_then(|i| analysis.target_value(i, "lang_version"))
            .and_then(|e| e.text.clone())
            .or_else(|| context.declares(language).map(|d| d.version.clone()));
        let external = block.is_some_and(|i| analysis.target_value(i, "generator").is_some());
        let connections_doc = match (&version, external) {
            (Some(version), false) => generation::connections_doc(language, version),
            _ => None,
        };

        // Neither check reads the target or the generator's support, so the
        // request is the package's and `async`, and no `resolved`.
        let request = generation::request(
            schemas.clone(),
            context.dependencies.clone(),
            &context.wire_format,
            envelopes.clone(),
            async_api,
        );
        for diagnostic in checks::generation(&request, None, connections_doc) {
            let at = if diagnostic.code == checks::ASYNC_UNUSED {
                async_entry.map(|e| e.key)
            } else if diagnostic.code == checks::NO_CONNECTION_PROTOCOLS {
                language_entry.map(|e| e.value.unwrap_or(e.key))
            } else {
                None
            };
            let Some(span) = at else { continue };
            let seen = problems.iter().any(|p| {
                p.span == span && p.code == diagnostic.code.id && p.message == diagnostic.message
            });
            if !seen {
                problems.push(Problem {
                    span,
                    code: diagnostic.code.id,
                    severity: lsp_severity(diagnostic.code.severity),
                    message: diagnostic.message,
                    data: None,
                });
            }
        }
    }
    problems
}

#[cfg(test)]
mod tests;
