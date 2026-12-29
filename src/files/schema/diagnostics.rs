//! What's wrong in a schema that parses: `comline-core`'s validation pass, and
//! what its names and `use`s leave unresolved.

use std::collections::{BTreeMap, HashMap};

use crate::core_diagnostics::{
    comline_diagnostic, from_core, lsp_severity, lsp_tags, with_fix, with_notes,
};
use crate::project::generation;
use crate::project::import_check::{self, UnresolvedImport, UnverifiedImport};
use crate::project::names::Names;
use crate::project::stdlib;
use crate::project::wire::{freeze_given_up, package_wire};
use crate::project::Project;
use crate::text::byte_range_to_lsp_range;
use comline_core::edition::{self, Edition};
use comline_core::package::layout;
use comline_core::schema::idl::grammar::Document;
use comline_core::schema::idl::vocabulary;
use comline_core::schema::ir::compiler::import_resolver::ProjectImports;
use comline_core::schema::ir::compiler::settings::enforcement::check_settings_enforcement;
use comline_core::schema::ir::compiler::settings::resolution::check_settings_conflicts;
use comline_core::schema::ir::compiler::settings::severity::resolve_diagnostic_overrides;
use comline_core::schema::ir::frozen::types::TypeRef;
use comline_core::schema::ir::frozen::unit::FrozenUnit;
use comline_core::schema::ir::frozen::unit_items;
use comline_core::schema::ir::validation;
use comline_core::settings::{SettingsDict, SettingsSpans};
use lsp_types::{
    Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity, Location, Range, Url,
};

/// The `code` of an unresolved-import diagnostic (its "did you mean" has a
/// quick fix too).
pub const UNRESOLVED_IMPORT: &str = "import::unresolved";

/// The `code` of a dependency import that can't be checked.
pub const UNVERIFIED_IMPORT: &str = "import::unverified";

/// The `code` of a schema file whose own name can't be used - an IDL
/// keyword, a name a target language's module system has spoken for, or
/// another package's.
pub const RESERVED_SCHEMA_NAME: &str = "schema::reserved-name";

/// The `code` of a name declared twice in one schema - a struct and an
/// error, two errors, two validators. Both the quick fixes in
/// `code_actions` and the span narrowing below answer to it.
pub const DUPLICATE_DECLARATION: &str = "validation::duplicate-declaration";

/// The `code` of a `settings` block declared twice in one schema. Treated
/// exactly like [`DUPLICATE_DECLARATION`] here - same shape of problem, same
/// two-site report.
pub const DUPLICATE_BLOCK: &str = "settings::duplicate-block";

/// The codes of core's two warnings that say an `@unverified` protocol gives
/// something up less than it claims. Core keeps its codes private.
const UNVERIFIED_CLAIMS_NOT_GIVEN_UP: [&str; 2] =
    ["unverified::nothing-given-up", "unverified::not-given-up"];

/// A message with `{...}` in a plain string, where only an f-string
/// interpolates. The quick fix inserts the `f`.
pub const MESSAGE_NOT_INTERPOLATED: &str = "validation::message-not-interpolated";

/// Diagnostics core spans over a whole declaration, which the editor shows
/// at its name instead: a duplicate, an annotation core doesn't know, or one
/// written where it doesn't go, twice or in both its forms, and what's said about a validator as a whole (its targets, its
/// asserts' references, an empty `validate`).
fn narrows_to_name(code: &str) -> bool {
    matches!(
        code,
        DUPLICATE_DECLARATION
            | DUPLICATE_BLOCK
            | "annotations::both-forms"
            | "annotations::misplaced"
            | "annotations::unknown"
            | "annotations::written-twice"
            | "validation::validator-checks-nothing"
            | "validation::validator-missing-target"
            | "validation::validator-accessor-unsupported"
            | "validation::unknown-validator-property"
            | "validation::invalid-validator-reference"
    )
}

/// Where the `HINT` half of a two-site diagnostic sends the reader. The
/// wording used to name the settings entry unconditionally - true of the
/// only two-site diagnostic there was when it was written, and wrong the
/// moment a duplicate declaration became another.
fn hint_pointer(code_id: &str) -> &'static str {
    match code_id {
        DUPLICATE_DECLARATION | DUPLICATE_BLOCK => "see the error at the duplicate",
        "validation::validator-checks-nothing" => "see the warning at its `validate` block",
        _ => "see the error at the settings entry",
    }
}

/// Every use in `source` of a word `edition` deprecates (a warning, struck
/// through) or removes (an error), from `table` - the language's own is
/// [`vocabulary::DEPRECATIONS`]. Each with its fix when the word has a
/// replacement.
pub fn edition_diagnostics(
    source: &str,
    edition: Edition,
    table: &[vocabulary::Deprecation],
) -> Vec<Diagnostic> {
    edition::deprecations(source, edition, table)
        .iter()
        .map(|d| from_core(source, d))
        .collect()
}

/// What validation asks about the names a file imports: core's own answers
/// ([`ProjectImports`]), as a build gets them, and what only an editor has to
/// say.
struct EditorImports<'p, 'a> {
    core: ProjectImports<'p>,
    names: &'p Names<'p, 'a>,
    doc: usize,
    /// Names nothing brought into scope, or of a schema that can't be read
    /// ([`import_check::ImportCheck::stand_ins`]): never judged.
    stand_ins: BTreeMap<String, (usize, usize)>,
}

impl EditorImports<'_, '_> {
    /// Whether the view holds all that the file's markers cover. Where it
    /// doesn't, one only seems to give nothing up, and that isn't claimed.
    fn sees_all_marked(&self) -> bool {
        self.stand_ins.is_empty() && self.names.project().wire_entries_for(self.doc).complete
    }
}

impl validation::ImportLookup for EditorImports<'_, '_> {
    fn reaches(&self, name: &str) -> bool {
        self.core.reaches(name)
    }

    /// Declared by the official package, the package's `config.idp` or a
    /// dependency's, as far as the view has them: core's own
    /// `wire::is_declared`, read from the manifests' text.
    fn wire_declared(&self, kind: comline_core::wire::WireKind, name: &str) -> bool {
        comline_core::wire::official::resolve(kind, name).is_some()
            || self
                .names
                .project()
                .wire_entries
                .iter()
                .any(|(n, k)| n == name && *k == kind)
    }

    /// What `@unverified` is judged against: the wire entries the package's
    /// manifest and its dependencies' declare, and its `wire` defaults
    /// ([`Project::wire_entries_for`]). Without it core judges with the official
    /// wire entries only, and takes a custom handshake to establish both
    /// agreements and a custom format or envelope to have vectors.
    fn wire_entries(&self) -> comline_core::schema::ir::unverified::WireEntries<'_> {
        self.names.project().wire_entries_for(self.doc)
    }

    fn is_stand_in(&self, name: &str) -> bool {
        self.stand_ins.contains_key(name)
    }

    fn kind(&self, name: &str) -> Option<validation::symbols::SymbolType> {
        self.core.kind(name)
    }

    fn validator_targets(&self, name: &str) -> Option<Vec<TypeRef>> {
        self.core.validator_targets(name)
    }

    fn alias_target(&self, name: &str) -> Option<TypeRef> {
        self.core.alias_target(name)
    }

    fn validator_properties(&self, name: &str) -> Option<Vec<FrozenUnit>> {
        self.core.validator_properties(name)
    }

    fn carries_data(&self, name: &str) -> Option<bool> {
        self.core.carries_data(name)
    }

    fn constant(&self, name: &str) -> Option<validation::constants::ResolvedConstant> {
        self.core.constant(name)
    }
}

/// Semantic diagnostics from `comline-core`'s validation pass — undefined type
/// references, duplicate declarations, and the like: the same checks
/// `comline package build` runs, on a document that parsed cleanly.
///
/// `units` are what validation reads. `written` is what the schema's author
/// wrote, for settings enforcement: the package's own wire choices are its
/// choices, not the schema's, so the envelope it freezes in is not in it
/// (core keeps the same two). `beside` is what a build checks beside
/// validation: how the schema is written ([`Names::form_errors`]) and what it
/// gives up ([`Judged::diagnostics`]).
/// `package_settings` are the package-level settings (empty when there's no
/// manifest in view), and `uri` is this document's own, for the same-file
/// `related_information` of a two-site error (see the `secondary`-span
/// handling below).
#[allow(clippy::too_many_arguments)]
fn validation_diagnostics(
    source: &str,
    document: &Document,
    units: &[FrozenUnit],
    written: &[FrozenUnit],
    beside: Vec<comline_core::diagnostics::Diagnostic>,
    package_settings: &SettingsDict,
    uri: &Url,
    imports: &EditorImports,
) -> Vec<Diagnostic> {
    // The `settings` block's own checks - duplicate and conflicting keys,
    // a bad `mode` value, an unrecognised key, a wrongly-typed value. The
    // compile path runs these; this path called plain `from_declarations`,
    // which skips them, so none of them had ever appeared in the editor.
    // They are reported here rather than by switching to
    // `check_and_from_declarations`, whose import and alias checks would
    // duplicate `project::import_check`'s own.
    let settings_errors = check_settings_conflicts(&document.0)
        .err()
        .unwrap_or_default();

    let mut errors = match validation::validate_with(units, imports) {
        Ok(mut warnings) => {
            // "Marked `@unverified` but gives nothing up" and "lists a
            // guarantee it doesn't give up" are claims about all the
            // protocol reaches.
            if !imports.sees_all_marked() {
                warnings.retain(|w| !UNVERIFIED_CLAIMS_NOT_GIVEN_UP.contains(&w.code.id));
            }
            // No real build to fail here, unlike the CLI's compile pass -
            // an "error"-escalated or malformed-level diagnostic just
            // renders as a real LSP error alongside everything else.
            let (warnings, fatal) = resolve_diagnostic_overrides(
                units,
                warnings,
                package_settings,
                &SettingsSpans::default(),
            );
            let mut combined = warnings;
            combined.extend(fatal);
            combined
        }
        Err(errors) => errors,
    };
    errors.extend(beside);
    errors.extend(
        check_settings_enforcement(written, package_settings, &SettingsSpans::default())
            .err()
            .unwrap_or_default(),
    );

    // Where both passes have an opinion on the same written value, keep
    // enforcement's. The two legitimately overlap: the block-level check
    // above sees every value eagerly, while enforcement only sees the keys
    // it actually consults - but reports those against the declaration
    // affected as well as the entry itself, which is the more useful of
    // the two. Same code at the same origin means the same mistake, so
    // only the ones enforcement said nothing about are added.
    let already: Vec<_> = errors.iter().map(|e| (e.code.id, e.span)).collect();
    errors.extend(
        settings_errors
            .into_iter()
            .filter(|e| !already.contains(&(e.code.id, e.span))),
    );

    if errors.is_empty() {
        return vec![];
    }

    // Core spans a declaration whole, having no span for the name itself
    // (`grammar::Identifier` carries none). For a duplicate that means two
    // entire blocks underlined; the editor has the exact name ranges, so it
    // narrows both ends back down to them. Built only when something
    // actually needs it - this runs on every keystroke.
    let table = errors
        .iter()
        .any(|e| narrows_to_name(e.code.id))
        .then(|| crate::project::symbols::build_symbol_table(document, uri, source));
    let names = |span: (usize, usize)| -> (usize, usize) {
        table
            .as_ref()
            .and_then(|t| t.name_span_of_decl(span))
            .unwrap_or(span)
    };

    errors
        .into_iter()
        .flat_map(|error| {
            let narrow = narrows_to_name(error.code.id);
            let error = if narrow {
                let span = error.span.map(&names);
                let secondary = error.secondary.map(|(span, label)| (names(span), label));
                comline_core::diagnostics::Diagnostic {
                    span,
                    secondary,
                    ..error
                }
            } else {
                error
            };
            let range = error
                .span
                .map(|(start, end)| byte_range_to_lsp_range(source, start, end))
                .unwrap_or_default();
            let code = error.code;
            let fix = error.fix.clone();
            let effective_severity = error.effective_severity();

            // `help` carries the actionable half - a "did you mean" for a
            // misspelled settings key, say. The other conversion in this
            // module already appended it; this one dropped it, so the
            // suggestion never reached the editor.
            let mut message = if error.context.is_empty() {
                error.message
            } else {
                format!("{} — {}", error.message, error.context)
            };
            if let Some(help) = &error.help {
                message = format!("{message} — {help}");
            }
            let message = with_notes(message, &error.notes);

            let primary = Diagnostic {
                tags: lsp_tags(code.id),
                ..comline_diagnostic(range, lsp_severity(effective_severity), Some(code.id), message)
            };

            // No secondary span: today's single-diagnostic shape, unchanged.
            let Some((sec_span, sec_label)) = &error.secondary else {
                return vec![with_fix(primary, source, fix.as_ref())];
            };

            // A two-site error (e.g. a malformed settings value): the real
            // error, at its origin, plus a related-information link to
            // where it's used - and a second, `HINT`-severity diagnostic
            // right at that usage site, rendered by the editor as a faint
            // dotted underline (standard LSP client behavior, no extension
            // changes needed) pointing back to the real error. Both share
            // the same code - they describe one problem from two vantage
            // points, so "jump to all diagnostics with this code" should
            // find both.
            let sec_range = byte_range_to_lsp_range(source, sec_span.0, sec_span.1);
            let related = |range, message| {
                Some(vec![DiagnosticRelatedInformation {
                    location: Location {
                        uri: uri.clone(),
                        range,
                    },
                    message,
                }])
            };
            let hint = Diagnostic {
                related_information: related(range, primary.message.clone()),
                ..comline_diagnostic(
                    sec_range,
                    DiagnosticSeverity::HINT,
                    Some(code.id),
                    format!("{sec_label} — {}", hint_pointer(code.id)),
                )
            };
            let primary = Diagnostic {
                related_information: related(sec_range, sec_label.clone()),
                ..primary
            };
            vec![with_fix(primary, source, fix.as_ref()), hint]
        })
        .collect()
}

/// Validation diagnostics for `project.docs[doc]` (a file that parsed
/// cleanly), using what the package's other files reveal: core's own checks,
/// told about the imports it can't see from one file.
///
/// `names` are the project's: asking for every file of a package shares them.
pub fn project_diagnostics_with<'a>(
    project: &Project<'a>,
    names: &Names<'_, 'a>,
    doc: usize,
) -> Vec<Diagnostic> {
    let here = &project.docs[doc];
    let check = import_check::check_with(project, names, doc);

    let mut units = names.units(doc);
    // An import each, for core's validation not to call them unknown.
    units.extend(
        check
            .stand_ins
            .iter()
            .map(|(name, span)| FrozenUnit::Import((name.clone(), None, *span).into())),
    );
    let imports = EditorImports {
        core: names.imports(doc),
        names,
        doc,
        stand_ins: check.stand_ins,
    };
    let judged = judged_units(&units, &imports);
    let mut beside = names.form_errors(doc);
    beside.extend(judged.diagnostics);
    let mut diagnostics = validation_diagnostics(
        here.source,
        &here.document,
        &judged.units,
        &judged.written,
        beside,
        &project.settings,
        here.uri,
        &imports,
    );
    // A dependency's schemas aren't generated by this package.
    if here.dependency.is_none() {
        diagnostics.extend(generation::feature_diagnostics(
            here.source,
            &units,
            &project.languages,
        ));
        diagnostics.extend(generation::connection_diagnostics(project, doc));
        diagnostics.extend(crate::project::connections::diagnostics(project, doc));
    }
    diagnostics.extend(reserved_name_diagnostic(project, doc));
    // What the package's edition deprecates or removes. A dependency's
    // schemas are on their own package's edition, and not this one's to fix.
    if here.dependency.is_none() {
        diagnostics.extend(edition_diagnostics(
            here.source,
            project.edition,
            vocabulary::DEPRECATIONS,
        ));
    }
    // Core's own error for a bare path to one of the package's schemas, with
    // its fix (`package::` written in front), carried to the quick fix.
    diagnostics.extend(check.bare_own.iter().map(|d| from_core(here.source, d)));
    // Core's own errors for a name nothing brought into scope, a qualifier
    // that isn't, and a name defined twice, with their fixes (core#290,
    // core#298).
    diagnostics.extend(check.references.iter().map(|d| from_core(here.source, d)));
    diagnostics.extend(
        check
            .unresolved
            .iter()
            .map(|u| unresolved_import_diagnostic(here.source, u)),
    );
    diagnostics.extend(
        check
            .unverified
            .iter()
            .map(|u| unverified_import_diagnostic(here.source, u)),
    );
    diagnostics
}

/// A schema's units as `comline package build` judges them: the package's wire
/// choices and what is given up frozen in, then the bounds pass.
struct Judged {
    /// What validation reads.
    units: Vec<FrozenUnit>,
    /// What the schema's author wrote, plus the handshake and what's given up:
    /// what settings enforcement reads. Without the package's envelope.
    written: Vec<FrozenUnit>,
    /// Where a value has no maximum and nothing gives up bounded size, what
    /// strict mode refuses, and what core advises of the markers.
    diagnostics: Vec<comline_core::diagnostics::Diagnostic>,
}

/// `units` (the file's own, frozen with no package behind them) the way the
/// package build freezes a schema, in the same order
/// (`package::config::ir::compiler::interpret`):
///
/// 1. what each protocol takes from the package, read before the package's
///    handshake makes it look its own;
/// 2. the package's handshake, then what each marked or package-covered
///    protocol gives up (`unverified::freeze_with`, from the wire entries the
///    package sees), which strict mode wants acknowledged beside the setting
///    where a package setting gives it up;
/// 3. the package's envelope - after the snapshot [`Judged::written`] is;
/// 4. default bounds from the package's settings, then `check_bounded`, which
///    adds bounded size to what a marked protocol gives up, says where an
///    unmarked one reaches a value without a maximum, and where a marker
///    could sit narrower (an error in strict mode).
///
/// With no manifest to say what the package's wire or settings are (none in
/// view, or one that can't be read, or whose `settings` didn't resolve), the
/// file is judged as it was before: by its own units alone.
fn judged_units(units: &[FrozenUnit], imports: &EditorImports) -> Judged {
    use comline_core::schema::ir::compiler::{bounds, strict};

    let alone = || Judged {
        units: units.to_vec(),
        written: units.to_vec(),
        diagnostics: vec![],
    };
    let EditorImports { names, doc, .. } = *imports;
    let project = names.project();
    let here = &project.docs[doc];
    let (Some(own), None, None) = (
        project.config.as_deref(),
        here.dependency,
        project.settings_error.as_ref(),
    ) else {
        return alone();
    };

    let wire_entries = project.wire_entries_for(doc);
    let wire = package_wire(project, own);
    let mut judged = units.to_vec();
    let inherits = freeze_given_up(&mut judged, &wire, &wire_entries, own);
    let strict = bounds::Strict::of(&judged, &project.settings);
    let mut diagnostics = strict::check_package_default(&judged, &strict, &wire_entries, &inherits);
    let mut written = judged.clone();
    // `@connection` isn't frozen, so the permission to write it is judged
    // on units it is put back on.
    crate::project::connections::mark_for_gate(here.source, &mut written);
    wire.freeze_envelope(&mut judged);

    bounds::apply_default_bounds(&mut judged, &project.settings);
    let scope = names.scope(doc);
    let foreign = |name: &str| names.foreign(doc, &scope, name);
    let tails = |name: &str| names.tails(doc, &scope, name);
    // The judgement is `check_bounded`'s; the chains are found beside it, for
    // the notes of its errors and for what the view can't see.
    let own_name = match project.name.as_str() {
        "" => "this package",
        name => name,
    };
    let bounded =
        bounds::check_bounded_chained_in(&mut judged, &foreign, &tails, &strict, own_name);
    diagnostics.extend(bounded.errors);
    diagnostics.extend(bounded.strict);
    diagnostics.extend(strict::check_keyed(&judged, &strict));
    diagnostics.extend(unseen_in_view(&judged, &bounded.chains.protocols, own_name));
    let mut advice = bounded.hints;
    if imports.sees_all_marked() {
        advice.extend(bounded.warnings);
    }
    // As the settings raise or silence it.
    let (advice, raised) = resolve_diagnostic_overrides(
        &judged,
        advice,
        &project.settings,
        &SettingsSpans::default(),
    );
    diagnostics.extend(advice);
    diagnostics.extend(raised);
    Judged {
        units: judged,
        written,
        diagnostics,
    }
}

/// The code of the warning for a protocol whose chains have a part the
/// editor's view can't see: the counterpart of core's `unverified::unseen`,
/// which a build refuses. A build sees every file of the package and its
/// dependencies; the editor sees the files it was given, so for it this is
/// a warning, and `comline package check` says whether it holds.
pub const UNSEEN_IN_VIEW: &str = "unverified::unseen-in-view";

/// A warning for each protocol of `units` with a chain that ends at what the
/// view can't see (`ChainCause::Unseen`), which counts as given up, as it
/// does for a build (core#314). `own` names the package being edited.
fn unseen_in_view(
    units: &[FrozenUnit],
    protocols: &HashMap<String, comline_core::schema::ir::unverified::chain::Chains>,
    own: &str,
) -> Vec<comline_core::diagnostics::Diagnostic> {
    use comline_core::diagnostics::{Diagnostic as CoreDiagnostic, DiagnosticCode};
    use comline_core::schema::ir::unverified::chain::{text, Chain, ChainCause};

    const CODE: DiagnosticCode = DiagnosticCode::warning(UNSEEN_IN_VIEW);

    let mut warnings = vec![];
    for unit in units {
        let FrozenUnit::Protocol(unit_items::Protocol { name, span, .. }) = unit else {
            continue;
        };
        let Some(chains) = protocols.get(name) else {
            continue;
        };
        let unseen: Vec<&Chain> = chains
            .chains
            .iter()
            .filter(|chain| matches!(chain.cause, ChainCause::Unseen { .. }))
            .collect();
        if unseen.is_empty() {
            continue;
        }
        let mut reasons: Vec<String> = vec![];
        let mut guarantees: Vec<&str> = vec![];
        for chain in &unseen {
            if let ChainCause::Unseen { why, .. } = &chain.cause {
                if !reasons.contains(why) {
                    reasons.push(why.clone());
                }
            }
            if !guarantees.contains(&chain.guarantee.name()) {
                guarantees.push(chain.guarantee.name());
            }
        }
        let given_up = guarantees
            .iter()
            .map(|g| format!("`{g}`"))
            .collect::<Vec<_>>()
            .join(", ");
        warnings.push(
            CoreDiagnostic::new(
                CODE,
                format!(
                    "protocol `{name}` gives up {given_up} through a part of its chains that \
                     the editor's view can't see ({}), which a build counts as given up",
                    reasons.join("; ")
                ),
            )
            .with_help(
                "the view can be incomplete: `comline package check` sees the whole chain, \
                 and a build refuses what it can't see",
            )
            .with_notes(text::note(
                name,
                guarantees.first().copied().unwrap_or("bounded_size"),
                &unseen,
                own,
            ))
            .with_span(*span),
        );
    }
    warnings
}

/// A file whose own name core refuses to compile: one no generated module can
/// have, or one that would pass for another package's.
///
/// Core enforces this on the build path, which the language server does not
/// run, so without this the editor would stay silent about a file that
/// cannot build at all - the one disagreement with `comline package build` worth
/// going out of the way to avoid. The whole file is what's wrong, so it's
/// reported at the top rather than at some span inside it.
fn reserved_name_diagnostic(project: &Project, doc: usize) -> Option<Diagnostic> {
    let here = &project.docs[doc];
    // A dependency's own schemas are not this package's to rename, and
    // nothing here is editing them.
    if here.dependency.is_some() {
        return None;
    }
    let first = here.namespace.first()?;
    let message = if let Some((segment, reason)) = layout::reserved_in_namespace(&here.namespace) {
        format!(
            "this schema uses the reserved name '{segment}' - {}",
            reason.help()
        )
    } else {
        let owner = if first == stdlib::NAME {
            "the standard library".to_string()
        } else if project.dependencies.iter().any(|d| d.name == *first) {
            format!("the dependency '{first}'")
        } else {
            return None;
        };
        format!(
            "this schema is named like {owner} - rename the module '{first}': under that name \
             its imports wouldn't be checked, and its protocols wouldn't count as this package's"
        )
    };
    Some(comline_diagnostic(
        Range::default(),
        DiagnosticSeverity::ERROR,
        Some(RESERVED_SCHEMA_NAME),
        message,
    ))
}

/// Worded like core's own error, so the editor and `comline package check` say the
/// same thing.
fn unresolved_import_diagnostic(source: &str, unresolved: &UnresolvedImport) -> Diagnostic {
    let mut message = format!("Unresolved import — {}", unresolved.detail);
    if let Some(suggestion) = &unresolved.suggestion {
        message.push_str(&format!(" - did you mean '{suggestion}'?"));
    }
    import_diagnostic(
        source,
        unresolved.range,
        DiagnosticSeverity::ERROR,
        UNRESOLVED_IMPORT,
        message,
    )
}

fn unverified_import_diagnostic(source: &str, unverified: &UnverifiedImport) -> Diagnostic {
    let message = format!("Not checked: {}", unverified.reason);
    import_diagnostic(
        source,
        unverified.range,
        DiagnosticSeverity::INFORMATION,
        UNVERIFIED_IMPORT,
        message,
    )
}

fn import_diagnostic(
    source: &str,
    range: (usize, usize),
    severity: DiagnosticSeverity,
    code: &str,
    message: String,
) -> Diagnostic {
    comline_diagnostic(
        byte_range_to_lsp_range(source, range.0, range.1),
        severity,
        Some(code),
        message,
    )
}

#[cfg(test)]
mod tests;
