// Diagnostic generation — parse errors, `comline-core`'s validation pass,
// and what a file's names and `use`s leave unresolved

use std::collections::{BTreeMap, HashMap};

use crate::analysis::generation;
use crate::analysis::import_check::{self, UnresolvedImport, UnverifiedImport};
use crate::analysis::names::Names;
use crate::analysis::project::Project;
use crate::analysis::source;
use crate::analysis::stdlib;
use crate::util::{byte_range_to_lsp_range, comline_diagnostic};
use comline_core::diagnostics::{Fix, Severity};
use comline_core::edition::{self, Edition};
use comline_core::package::config::ir::frozen::{self as config, FrozenUnit as ConfigUnit};
use comline_core::package::layout;
use comline_core::schema::idl::grammar::Document;
use comline_core::schema::idl::vocabulary;
use comline_core::schema::ir::compiler::import_resolver::ProjectImports;
use comline_core::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
use comline_core::schema::ir::compiler::settings::enforcement::{
    check_package_annotation, check_settings_enforcement,
};
use comline_core::schema::ir::compiler::settings::resolution::check_settings_conflicts;
use comline_core::schema::ir::compiler::settings::severity::resolve_diagnostic_overrides;
use comline_core::schema::ir::compiler::Compile;
use comline_core::schema::ir::frozen::types::TypeRef;
use comline_core::schema::ir::frozen::unit::FrozenUnit;
use comline_core::schema::ir::frozen::unit_items;
use comline_core::schema::ir::package_wire::PackageWire;
use comline_core::schema::ir::unverified::{self, WireEntries};
use comline_core::schema::ir::validation;
use comline_core::settings::{SettingsDict, SettingsSpans};
use lsp_types::{
    Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity, DiagnosticTag, Location,
    Range, TextEdit, Url,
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
/// `handlers::code_actions` and the span narrowing below answer to it.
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
/// at its name instead: a duplicate, an annotation written twice or in both its
/// forms, and what's said about a validator as a whole (its targets, its
/// asserts' references, an empty `validate`).
fn narrows_to_name(code: &str) -> bool {
    matches!(
        code,
        DUPLICATE_DECLARATION
            | DUPLICATE_BLOCK
            | "annotations::both-forms"
            | "annotations::written-twice"
            | "validation::validator-checks-nothing"
            | "validation::validator-missing-target"
            | "validation::validator-accessor-unsupported"
            | "validation::unknown-validator-property"
            | "validation::invalid-validator-reference"
    )
}

/// `comline_core::diagnostics::Severity` -> the matching LSP tier - direct
/// 1:1, no surprises (the two enums were designed to line up exactly).
pub(crate) fn lsp_severity(severity: Severity) -> DiagnosticSeverity {
    match severity {
        Severity::Error => DiagnosticSeverity::ERROR,
        Severity::Warning => DiagnosticSeverity::WARNING,
        Severity::Info => DiagnosticSeverity::INFORMATION,
        Severity::Hint => DiagnosticSeverity::HINT,
    }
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

/// The LSP tags a diagnostic's own code implies, if any - `DEPRECATED`
/// makes VS Code strike through the affected range, the standard editor
/// presentation for "this still works, but don't use it" (same as
/// rust-analyzer on a deprecated-item reference). Every other code keeps
/// `tags: None`.
fn lsp_tags(code_id: &str) -> Option<Vec<DiagnosticTag>> {
    match code_id {
        "validation::deprecated-type-usage" => Some(vec![DiagnosticTag::DEPRECATED]),
        // A keyword or primitive type an edition deprecates (core#102).
        id if id.starts_with("deprecation::") => Some(vec![DiagnosticTag::DEPRECATED]),
        _ => None,
    }
}

/// The key under an LSP diagnostic's `data` that a core [`Fix`] travels
/// in, already turned into LSP edits of the diagnostic's own document.
/// `handlers::code_actions::fix_actions` offers it back as a quick fix, so
/// any core diagnostic that carries a fix gets one in the editor without
/// either side knowing which diagnostic it is.
pub const FIX_DATA: &str = "fix";

/// `diagnostic` with `fix` carried in its `data` (see [`FIX_DATA`]), the
/// fix's byte spans in `source` turned into LSP ranges. Whatever `data`
/// already holds is kept.
pub fn with_fix(mut diagnostic: Diagnostic, source: &str, fix: Option<&Fix>) -> Diagnostic {
    let Some(fix) = fix else {
        return diagnostic;
    };
    let edits: Vec<TextEdit> = fix
        .edits
        .iter()
        .map(|((start, end), text)| TextEdit {
            range: byte_range_to_lsp_range(source, *start, *end),
            new_text: text.clone(),
        })
        .collect();
    let value = serde_json::json!({ "title": fix.title, "edits": edits });
    match &mut diagnostic.data {
        Some(serde_json::Value::Object(map)) => {
            map.insert(FIX_DATA.to_string(), value);
        }
        _ => diagnostic.data = Some(serde_json::json!({ FIX_DATA: value })),
    }
    diagnostic
}

/// A core diagnostic as the editor shows it: its own severity (with any
/// project override), code, message and help, its span, the tags its code
/// implies, and its fix.
pub fn from_core(source: &str, diagnostic: &comline_core::diagnostics::Diagnostic) -> Diagnostic {
    let range = diagnostic
        .span
        .map(|(start, end)| byte_range_to_lsp_range(source, start, end))
        .unwrap_or_default();
    let message = match &diagnostic.help {
        // Some messages of core's already say it.
        Some(help) if !diagnostic.message.contains(help) => {
            format!("{} — {help}", diagnostic.message)
        }
        _ => diagnostic.message.clone(),
    };
    let message = with_notes(message, &diagnostic.notes);
    let lsp = Diagnostic {
        tags: lsp_tags(diagnostic.code.id),
        ..comline_diagnostic(
            range,
            lsp_severity(diagnostic.effective_severity()),
            Some(diagnostic.code.id),
            message,
        )
    };
    with_fix(lsp, source, diagnostic.fix.as_ref())
}

/// `message`, then core's `notes` (the chains behind a given-up guarantee,
/// core#314) one to a line: a note has no place of its own to point at, so it
/// is not related information, which needs a location, but text appended to
/// the message, as `comline build` prints it after the help.
fn with_notes(message: String, notes: &[String]) -> String {
    if notes.is_empty() {
        return message;
    }
    format!("{message}\n{}", notes.join("\n"))
}

/// What `config.idp` says about its edition (core#102): nothing when it
/// names one this core knows, else the error - no `specification_version`,
/// or an unknown one - with its fix. Empty while the manifest doesn't
/// parse; its parse errors say that.
pub fn edition_config_diagnostics(manifest: &str) -> Vec<Diagnostic> {
    let Some(congregation) = crate::parser::parse_congregation(manifest) else {
        return vec![];
    };
    match edition::check_config(manifest, &congregation) {
        Ok(_) => vec![],
        Err(diagnostic) => vec![from_core(manifest, &diagnostic)],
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
/// `comline build` runs, on a document that parsed cleanly.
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
    // duplicate `analysis::import_check`'s own.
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
        .then(|| crate::analysis::symbols::build_symbol_table(document, uri, source));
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
        diagnostics.extend(crate::analysis::connections::diagnostics(project, doc));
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

/// A schema's units as `comline build` judges them: the package's wire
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
    crate::analysis::connections::mark_for_gate(here.source, &mut written);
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

/// Freezes the package's handshake into `units`, a schema of the package, and
/// then what each protocol gives up. What each takes from the package comes
/// back: it is read first, since a frozen handshake looks like its own.
fn freeze_given_up(
    units: &mut [FrozenUnit],
    wire: &PackageWire,
    wire_entries: &WireEntries,
    own: &[ConfigUnit],
) -> Vec<unverified::Inherits> {
    let inherits = unverified::inherits(units);
    wire.freeze_handshake(units);
    unverified::freeze_with(units, wire_entries, config::unverified(own), &inherits);
    inherits
}

/// What a build says of the `unverified` of the package's `config.idp`
/// (`manifest`), its reasons for what its own settings give up. Each at the
/// entry.
pub fn package_unverified_diagnostics(names: &Names, manifest: &str) -> Vec<Diagnostic> {
    use comline_core::schema::ir::compiler::strict;
    use validation::validator;

    let project = names.project();
    let (Some(own), None) = (project.config.as_deref(), &project.settings_error) else {
        return vec![];
    };
    let Some(reasons) = config::unverified(own) else {
        return vec![];
    };
    let spans = SettingsSpans::default();

    let mut found = check_package_annotation(
        unverified::KEY,
        &project.settings,
        &spans,
        "config.idp's `unverified` is held to the same gate as `@unverified`",
    )
    .err()
    .unwrap_or_default();
    found.extend(validator::check_package_unverified(reasons));
    if found.is_empty() {
        // What the protocols give up only because the package's settings do.
        let wire = package_wire(project, own);
        let mut covered = vec![];
        for doc in (0..project.docs.len()).filter(|&d| project.docs[d].dependency.is_none()) {
            let mut units = names.units(doc);
            freeze_given_up(&mut units, &wire, &project.wire_entries_for(doc), own);
            covered.extend(unverified::package_covered_by(&units));
        }
        if strict::package_strict(&project.settings) {
            covered.sort();
            covered.dedup();
            found.extend(strict::check_package_keyed(reasons, &covered));
        }
        // That no protocol does is a claim about all of them.
        if project.wire_entries_complete {
            let unused = validator::check_package_unverified_used(reasons, &covered);
            let (unused, raised) =
                resolve_diagnostic_overrides(&[], unused, &project.settings, &spans);
            found.extend(unused);
            found.extend(raised);
        }
    }
    let at = source::key_span(manifest, "unverified");
    found
        .into_iter()
        .map(|error| from_core(manifest, &error.with_span(at)))
        .collect()
}

/// The code of the warning for a protocol whose chains have a part the
/// editor's view can't see: the counterpart of core's `unverified::unseen`,
/// which a build refuses. A build sees every file of the package and its
/// dependencies; the editor sees the files it was given, so for it this is
/// a warning, and `comline check` says whether it holds.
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
                "the view can be incomplete: `comline check` sees the whole chain, \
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

/// The package's envelope and handshake for the protocols that don't write
/// their own (core's [`PackageWire`]): its `config.idp`'s, else its default.
/// Where the manifest states no handshake, the default is one for the whole
/// package, and so decided by every protocol its own schemas write.
///
/// [`PackageWire`]: comline_core::schema::ir::package_wire::PackageWire
pub(crate) fn package_wire(project: &Project, own: &[ConfigUnit]) -> PackageWire {
    if config::stated_handshake(own).is_some() {
        return PackageWire::of(own, std::iter::empty());
    }
    let written: Vec<Vec<FrozenUnit>> = project
        .docs
        .iter()
        .filter(|d| d.dependency.is_none())
        .flat_map(|d| IncrementalInterpreter::from_declarations(d.document.0.clone()))
        .filter_map(|unit| match unit {
            FrozenUnit::Protocol(unit_items::Protocol { parameters, .. }) => Some(parameters),
            _ => None,
        })
        .collect();
    PackageWire::of(own, written.iter().map(Vec::as_slice))
}

/// A file whose own name core refuses to compile: one no generated module can
/// have, or one that would pass for another package's.
///
/// Core enforces this on the build path, which the language server does not
/// run, so without this the editor would stay silent about a file that
/// cannot build at all - the one disagreement with `comline build` worth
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

/// Worded like core's own error, so the editor and `comline check` say the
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

/// Generate LSP diagnostics from parse errors. Each top-level
/// `ParseError` becomes its own `Diagnostic` (an editor wants one squiggly
/// per distinct problem, unlike `comline-core`'s own
/// [`comline_core::diagnostics::from_parse_errors`], which collapses a
/// whole `Vec<ParseError>` into the single most-informative one for a
/// one-shot CLI message) - so each entry is wrapped in a one-element slice
/// and handed to that same shared "most informative leaf" search, rather
/// than this crate keeping its own second copy of it.
///
/// An unclosed `{`/`[` is checked for first, once for the whole document
/// rather than per entry - it's a whole-document property, not a
/// per-`ParseError` one, and once found it *replaces* every other
/// diagnostic: a dangling bracket makes the parser's own recovery produce
/// unreliable (often whole-file-spanning) noise for everything after it,
/// the same way `rustc` treats an unclosed delimiter as the dominant error.
///
/// A `->` with no type after it is named next. The parser's own entry for
/// it is a bare error node over the `->` (or the whole file, when the `->`
/// ends a block), so each such entry is dropped in favour of the named
/// diagnostic rather than shown alongside it.
pub fn generate_diagnostics(
    source: &str,
    errors: &[rust_sitter::errors::ParseError],
) -> Vec<Diagnostic> {
    if errors.is_empty() {
        return Vec::new();
    }
    if let Some(diagnostic) = comline_core::diagnostics::find_unclosed_bracket(source) {
        return vec![parse_diagnostic(source, &diagnostic, None)];
    }

    let missing_returns = comline_core::diagnostics::find_missing_return_types(source);
    let covers_a_missing_return = |error: &rust_sitter::errors::ParseError| {
        missing_returns
            .iter()
            .filter_map(|d| d.span)
            .any(|(start, end)| error.start <= start && end <= error.end)
    };

    errors
        .iter()
        .filter(|error| !covers_a_missing_return(error))
        .map(|error| {
            let diagnostic =
                comline_core::diagnostics::from_parse_errors(std::slice::from_ref(error));
            parse_diagnostic(source, &diagnostic, Some((error.start, error.end)))
        })
        .chain(
            missing_returns
                .iter()
                .map(|d| parse_diagnostic(source, d, None)),
        )
        .collect()
}

/// Turn a `comline_core::diagnostics::Diagnostic` into an LSP one. `fallback`
/// is the raw `ParseError`'s own range - used only when `diagnostic` has no
/// span of its own (the one case left with nothing to point at: an empty
/// `FailedNode`, see core's diagnostics module).
fn parse_diagnostic(
    source: &str,
    diagnostic: &comline_core::diagnostics::Diagnostic,
    fallback: Option<(usize, usize)>,
) -> Diagnostic {
    let range = diagnostic
        .span
        .or(fallback)
        .map(|(start, end)| byte_range_to_lsp_range(source, start, end))
        .unwrap_or_default();

    // `from_core`'s message and fix; a parse error is always an error, and
    // carries no code or tags.
    Diagnostic {
        range,
        severity: Some(DiagnosticSeverity::ERROR),
        code: None,
        tags: None,
        ..from_core(source, diagnostic)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;
    use crate::test_support::{diagnostics_in, project_diagnostics};
    use lsp_types::NumberOrString;

    #[test]
    fn test_generate_diagnostics_for_errors() {
        let source = r#"
struct User {
    name string
}
"#;
        let result = parser::parse(source).unwrap();
        assert!(!result.errors.is_empty());

        let diagnostics = generate_diagnostics(source, &result.errors);
        assert!(!diagnostics.is_empty());
        assert_eq!(diagnostics[0].severity, Some(DiagnosticSeverity::ERROR));
    }

    #[test]
    fn test_no_diagnostics_for_valid_code() {
        let source = r#"
struct User {
    name: string
}
"#;
        let result = parser::parse(source).unwrap();
        assert!(result.errors.is_empty());

        let diagnostics = generate_diagnostics(source, &result.errors);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn validation_flags_an_undefined_type_reference() {
        let d = diagnostics_in("struct Order {\n    buyer: Customer\n}\n");
        assert!(
            d.iter()
                .any(|x| x.message.to_lowercase().contains("customer")),
            "expected an undefined-type diagnostic mentioning `Customer`, got {d:?}"
        );
    }

    #[test]
    fn validation_flags_a_duplicate_declaration() {
        let d =
            diagnostics_in("struct User {\n    a: string\n}\nstruct User {\n    b: string\n}\n");
        assert!(
            d.iter()
                .any(|x| x.message.to_lowercase().contains("duplicate")),
            "expected a duplicate-definition diagnostic, got {d:?}"
        );
    }

    /// The text a diagnostic's range covers.
    fn covered<'s>(source: &'s str, d: &Diagnostic) -> &'s str {
        let offset = |p: lsp_types::Position| {
            source
                .lines()
                .take(p.line as usize)
                .map(|l| l.len() + 1)
                .sum::<usize>()
                + p.character as usize
        };
        &source[offset(d.range.start)..offset(d.range.end)]
    }

    #[test]
    fn a_validator_that_checks_nothing_warns_at_its_name() {
        let source = "validator Positive for u8 {\n    floor: u8 = 0\n}\n";
        let d = diagnostics_in(source);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].severity, Some(DiagnosticSeverity::WARNING));
        assert!(
            d[0].message
                .starts_with("validator 'Positive' checks nothing"),
            "{d:?}"
        );
        assert_eq!(covered(source, &d[0]), "Positive");
    }

    #[test]
    fn an_empty_validate_block_warns_at_the_block() {
        let source = "validator Positive for u8 {\n    validate {\n    }\n}\n";
        let d = diagnostics_in(source);
        let warning = d
            .iter()
            .find(|x| x.severity == Some(DiagnosticSeverity::WARNING))
            .expect("the warning");
        assert!(warning.message.contains("no `assert`"), "{d:?}");
        assert!(covered(source, warning).starts_with("validate {"), "{d:?}");
        let hint = d
            .iter()
            .find(|x| x.severity == Some(DiagnosticSeverity::HINT))
            .expect("the hint");
        assert_eq!(covered(source, hint), "Positive");
        assert!(hint.message.contains("`validate` block"), "{d:?}");
    }

    #[test]
    fn a_placeholder_in_a_plain_message_warns_at_the_message() {
        let source = "validator NonEmpty for string {\n    validate {\n        assert(value.length > 0, \"{value.name} is empty\")\n    }\n}\n";
        let d = diagnostics_in(source);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(
            d[0].code,
            Some(NumberOrString::String(MESSAGE_NOT_INTERPOLATED.into()))
        );
        assert_eq!(covered(source, &d[0]), "\"{value.name} is empty\"");
        assert!(diagnostics_in(&source.replace(", \"{", ", f\"{")).is_empty());
    }

    #[test]
    fn an_unused_validator_property_warns_at_the_property() {
        let source = "validator Bounds for u32 {\n    min: u32 = 0\n    max: u32 = 9\n    validate {\n        assert(value >= params.min, \"low\")\n    }\n}\n";
        let d = diagnostics_in(source);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(covered(source, &d[0]), "max: u32 = 9");
    }

    #[test]
    fn a_bad_reference_in_validate_is_shown_at_the_validators_name() {
        // It had no span, so the editor put it at the top of the file.
        let source = "struct S {\n    a: u8\n}\n\nvalidator Short for string {\n    validate {\n        assert(value.length <= params.mx, \"long\")\n    }\n}\n";
        let d = diagnostics_in(source);
        let e = d
            .iter()
            .find(|x| x.message.contains("params.mx"))
            .expect("the error");
        assert_eq!(covered(source, e), "Short");
    }

    #[test]
    fn a_well_formed_schema_has_no_diagnostics() {
        let d = diagnostics_in("struct Item {\n    id: u64\n}\n\nstruct Cart {\n    items: Item[]\n}\n");
        assert!(d.is_empty(), "expected no diagnostics, got {d:?}");
    }

    // Message-wording cases below, from least to most nested. The actual
    // leaf-search logic (nested `FailedNode`s, empty-`FailedNode` fallback,
    // first-in-document-order tie-break) is `comline_core::diagnostics`'s
    // own responsibility now and has its own test suite there - these just
    // confirm `generate_diagnostics` wires its wording and range through
    // correctly, not re-derive that recursion's correctness here too.

    #[test]
    fn missing_required_token_names_it() {
        let source = "struct User {\n    name string\n}\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(diagnostics[0].message, "missing required token `:`");
    }

    #[test]
    fn nested_unexpected_token_names_it() {
        // `???` isn't a valid type, so this becomes a `FailedNode` wrapping
        // a single nested `UnexpectedToken("???")`.
        let source = "struct User {\n    name: ???\n}\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(diagnostics[0].message, "unexpected token `???`");
    }

    #[test]
    fn nested_unexpected_token_picks_the_first_in_document_order() {
        // Two sibling problems in one malformed block: a bad field type
        // (`int` with no leading `:`) followed by stray garbage (`$$$`).
        // Pins down that first-in-document-order (not "most severe" or
        // "last") is the intended, and actual, behavior. `int` is also one
        // of `comline-core`'s known mistakes, so its suggestion rides
        // along too - a real, not synthetic, case of it firing.
        let source = "struct User {\n    name int\n    $$$\n}\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(
            diagnostics[0].message,
            "unexpected token `int` — use sized integer types like `u32`, `s32`, `u64`, etc."
        );
    }

    #[test]
    fn an_unclosed_struct_body_names_the_brace_not_a_generic_message() {
        // Input that cuts off mid-construct with an unclosed `{` used to
        // fall all the way back to a bare "unrecognized or incomplete
        // syntax", spanning the entry's own (often whole-file) range -
        // `find_unclosed_bracket` now catches this directly and names the
        // actual problem instead.
        let source = "struct User {\n    name: string\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(
            diagnostics[0].message,
            "unclosed `{` — add a matching `}` to close this block"
        );
    }

    #[test]
    fn an_arrow_with_no_type_names_the_missing_return_type() {
        // `-> ! E;` gives the parser nothing to name - just an empty error
        // node over the `->`. The editor gets one diagnostic, on the `->`,
        // saying what is missing instead of "unrecognized or incomplete".
        let source = "protocol P {\n    function greet(a: u8) -> ! E;\n}\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(
            diagnostics[0]
                .message
                .starts_with("missing return type after `->`"),
            "{}",
            diagnostics[0].message
        );
        assert_eq!(diagnostics[0].range.start, lsp_types::Position::new(1, 26));
        assert_eq!(diagnostics[0].range.end, lsp_types::Position::new(1, 28));
    }

    #[test]
    fn an_arrow_ending_a_block_replaces_the_whole_file_error() {
        // With the `->` right before the `}`, the parser's error spans the
        // whole file - that one is the same mistake, so it goes too.
        let source = "protocol P {\n    function greet(a: u8) ->\n}\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(diagnostics[0]
            .message
            .starts_with("missing return type after `->`"));
    }

    #[test]
    fn a_known_mistake_surfaces_its_suggestion_in_the_message() {
        // `int` parses fine as an ordinary (if unknown) `Type::Named`
        // identifier - it's never actually the text of a real
        // `UnexpectedToken`, so this constructs one directly, same as
        // `comline-core`'s own equivalent test. What this confirms is that
        // `comline_core::diagnostics`'s suggestion for it reaches the
        // editor, appended to the message - before this convergence the LSP
        // had no suggestion logic at all.
        use rust_sitter::errors::{ParseError, ParseErrorReason};

        let error = ParseError {
            reason: ParseErrorReason::UnexpectedToken("int".to_string()),
            start: 0,
            end: 3,
        };
        let diagnostics = generate_diagnostics("int", std::slice::from_ref(&error));
        assert_eq!(
            diagnostics[0].message,
            "unexpected token `int` — use sized integer types like `u32`, `s32`, `u64`, etc."
        );
    }

    #[test]
    fn idp_parse_errors_flow_through_generate_diagnostics() {
        // generate_diagnostics takes a plain `&[ParseError]`, not an
        // `.ids`-specific type — confirms it's genuinely reusable for
        // `.idp`'s parse errors, not just incidentally compatible.
        let source = "congregation test\nspecification_version =\n";
        let errors = parser::parse_idp(source).unwrap_err();

        let diagnostics = generate_diagnostics(source, &errors);
        assert!(!diagnostics.is_empty());
        assert_eq!(diagnostics[0].severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(diagnostics[0].source, Some("comline".to_string()));
    }

    fn messages(source: &str) -> Vec<String> {
        diagnostics_in(source).into_iter().map(|d| d.message).collect()
    }

    #[test]
    fn an_unrecognised_settings_key_is_reported_in_the_editor() {
        // The editor ran none of the `settings` block's own checks, so a
        // typo here produced no diagnostic at all - the key just silently
        // did nothing.
        let found = messages(
            "struct Message {\n    body: string\n}\n\n\
             settings {\n    annotations.envelope.alowed = true\n}\n",
        );
        assert!(
            found
                .iter()
                .any(|m| m.contains("annotations.envelope.allowed")),
            "expected a suggestion: {found:?}"
        );
    }

    #[test]
    fn a_conflicting_settings_key_is_reported_in_the_editor() {
        // `settings::conflict` had never surfaced in the editor either.
        let found = messages(
            "struct Message {\n    body: string\n}\n\n\
             settings {\n    validators.allowed = true\n    validators.allowed = false\n}\n",
        );
        assert!(!found.is_empty(), "a conflicting key should be reported");
    }

    #[test]
    fn an_open_namespace_settings_key_is_still_not_reported() {
        // The flip side: `settings` stays open outside the groups core
        // owns, so an unrecognised *top-level* key must stay quiet.
        let found = messages(
            "struct Message {\n    body: string\n}\n\n\
             settings {\n    forbid_indexing = true\n}\n",
        );
        assert!(
            found.is_empty(),
            "an open-namespace key must not be flagged: {found:?}"
        );
    }

    #[test]
    fn malformed_settings_value_produces_an_error_at_origin_and_a_hint_at_usage() {
        // Same reproduction as `comline-core`'s own end-to-end test for
        // this (`core::schema::ir::compiler::settings::enforcement::
        // malformed_settings_value_from_real_parsed_source_points_at_its_
        // true_origin`), but through the real LSP diagnostic-building path
        // - confirms `uri`/`related_information`/the `HINT` diagnostic
        // actually reach the editor, not just that `comline-core`'s
        // `Diagnostic.secondary` field is populated correctly.
        let source = "validator StringBounds for string {\n    min_chars: u32\n    max_chars: u32\n}\n\nstruct Message {\n    @validators = [StringBounds(min_chars=3, max_chars=10)]\n    message: string\n}\n\nsettings {\n    validators.allowed = Tru\n}\n";
        let d = diagnostics_in(source);

        let errors: Vec<_> = d
            .iter()
            .filter(|x| x.severity == Some(DiagnosticSeverity::ERROR))
            .collect();
        let hints: Vec<_> = d
            .iter()
            .filter(|x| x.severity == Some(DiagnosticSeverity::HINT))
            .collect();
        assert_eq!(errors.len(), 1, "{d:?}");
        assert_eq!(hints.len(), 1, "{d:?}");

        let error = errors[0];
        assert!(error.message.contains("must be a boolean"), "{error:?}");
        assert!(
            error.related_information.is_some(),
            "error should link to the usage site: {error:?}"
        );
        assert_eq!(
            error.code,
            Some(NumberOrString::String(
                "settings::malformed-value".to_string()
            )),
            "{error:?}"
        );

        let hint = hints[0];
        assert!(
            hint.related_information.is_some(),
            "hint should link back to the real error: {hint:?}"
        );
        assert_eq!(
            hint.code, error.code,
            "the hint should share the error's own code: {hint:?}"
        );

        // The settings block is textually after the struct, so its origin
        // span's line must be later than the usage site's - the mix-up
        // this whole change fixes would otherwise put the error where the
        // hint is and vice versa.
        assert!(
            error.range.start.line > hint.range.start.line,
            "the error should land on the settings entry, after the usage site in this source: {d:?}"
        );
    }

    #[test]
    fn forbidden_by_false_is_still_exactly_one_error_diagnostic_with_no_hint() {
        // The sibling case: a correctly-written `= false` forbidding this
        // usage must stay exactly as it was before this change - one error,
        // at the usage site, no secondary `HINT` diagnostic.
        let source = "validator StringBounds for string {\n    min_chars: u32\n    max_chars: u32\n    validate {\n        assert(value.length >= params.min_chars and value.length <= params.max_chars, \"x\")\n    }\n}\n\nstruct Message {\n    @validators = [StringBounds(min_chars=3, max_chars=10)]\n    message: string\n}\n\nsettings {\n    validators.allowed = false\n}\n";
        let d = diagnostics_in(source);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(
            d[0].code,
            Some(NumberOrString::String("settings::forbidden".to_string())),
            "{:?}",
            d[0]
        );
    }

    /// The three throws diagnostics core#93 added. This module forwards core's
    /// diagnostics generically rather than naming each one, so nothing here
    /// had to change for them to reach the editor — which is exactly why it is
    /// worth pinning: a future change to that forwarding would silently drop
    /// them, with no other test noticing.
    #[test]
    fn a_bad_throws_clause_reaches_the_editor() {
        for (source, code, needle) in [
            (
                "protocol P {\n    function get(u64) -> string ! Nope;\n}\n",
                "reference::not-in-scope",
                "'Nope' is not in scope",
            ),
            (
                "struct Thing {\n    id: u64\n}\nprotocol P {\n    function get(u64) -> string ! Thing;\n}\n",
                "validation::throw-not-an-error",
                "'Thing' is a struct",
            ),
            (
                "error Denied {\n    message = \"no\"\n}\nprotocol P {\n    function get(u64) -> string ! Denied, Denied;\n}\n",
                "validation::duplicate-throw",
                "more than once",
            ),
        ] {
            let d = diagnostics_in(source);
            let [found] = &d[..] else {
                panic!("expected {code}, once, got {d:?}");
            };
            assert_eq!(found.code, Some(NumberOrString::String(code.to_string())));
            assert_eq!(found.severity, Some(DiagnosticSeverity::ERROR), "{found:?}");
            assert!(found.message.contains(needle), "{found:?}");
            // The help core attaches is the actionable half; this module's
            // other conversion once dropped it, so check it survives.
            assert!(found.message.contains(" — "), "no context/help: {found:?}");
            // Spanned at the function, not the whole file.
            assert!(found.range.end.line > 0 || found.range.end.character > 0, "{found:?}");
        }
    }

    /// What a build refuses before it validates a schema, each once: a name
    /// that isn't in scope is said of the name, not of what it is in as well,
    /// and a duplicate with both its places.
    #[test]
    fn how_a_schema_is_written_is_checked_as_a_build_does() {
        for (source, code) in [
            (
                "struct S {\n    x: char[max 0]\n}\n",
                "bounds::size-not-positive",
            ),
            ("struct S {\n    x: u8[0]\n}\n", "bounds::size-not-positive"),
            (
                "struct S {\n    x: char[max 99999999999]\n}\n",
                "bounds::size-too-large",
            ),
            (
                "const N: s32 = 4\n\nstruct S {\n    x: char[max N]\n}\n",
                "bounds::size-not-a-constant",
            ),
            (
                "type T = char[max 9]\n\nstruct S {\n    x: T[max 4]\n}\n",
                "bounds::alias-suffix",
            ),
            ("type A = B\ntype B = A\n", "alias::cycle"),
            (
                "@deprecated\n@deprecated = \"why\"\nstruct S {\n    x: u32\n}\n",
                "annotations::written-twice",
            ),
            (
                "@max_depth = 3(n = 4)\nstruct S {\n    x: u32\n}\n",
                "annotations::both-forms",
            ),
            (
                "struct S {\n    x: char[max Nope]\n}\n",
                "reference::not-in-scope",
            ),
            ("type A = Nope\n", "reference::not-in-scope"),
            (
                "type A = u32\ntype A = u64\n",
                "validation::duplicate-declaration",
            ),
        ] {
            let mut errors = diagnostics_in(source);
            errors.retain(|d| d.severity == Some(DiagnosticSeverity::ERROR));
            let codes: Vec<_> = errors.iter().map(|d| d.code.clone()).collect();
            let expected = NumberOrString::String(code.to_string());
            assert_eq!(codes, vec![Some(expected)], "{source}{errors:?}");
        }
    }

    /// `! A, B` is valid now, so it must not be reported as anything.
    #[test]
    fn several_declared_throws_are_clean() {
        let source = "error NotFound {\n    message = \"gone\"\n}\n\
                      error Denied {\n    message = \"no\"\n}\n\
                      protocol P {\n    function get(u64) -> string ! Denied, NotFound;\n}\n";
        assert!(diagnostics_in(source).is_empty(), "{:?}", diagnostics_in(source));
    }

    #[test]
    fn deprecated_struct_usage_is_a_warning_with_a_deprecated_tag() {
        // The first diagnostic in this codebase that isn't `Severity::Error`
        // - confirms `lsp_severity`'s non-Error branches and the
        // `DiagnosticTag::DEPRECATED` strikethrough actually reach the LSP
        // diagnostic, not just that `comline-core`'s own `Severity::Warning`
        // is correct in isolation.
        let source = "@deprecated = \"use NewAuthor instead\"\nstruct Author {\n    name: string\n}\n\nstruct Post {\n    author: Author\n}\n";
        let d = diagnostics_in(source);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(
            d[0].severity,
            Some(DiagnosticSeverity::WARNING),
            "{:?}",
            d[0]
        );
        assert_eq!(
            d[0].code,
            Some(NumberOrString::String(
                "validation::deprecated-type-usage".to_string()
            )),
            "{:?}",
            d[0]
        );
        assert_eq!(
            d[0].tags,
            Some(vec![DiagnosticTag::DEPRECATED]),
            "{:?}",
            d[0]
        );
        assert!(d[0].message.contains("use NewAuthor instead"), "{:?}", d[0]);
    }

    #[test]
    fn settings_allow_suppresses_the_deprecation_warning_entirely() {
        let source = "@deprecated\nstruct Author {\n    name: string\n}\n\nstruct Post {\n    author: Author\n}\n\nsettings {\n    diagnostics.\"validation::deprecated-type-usage\".level = \"allow\"\n}\n";
        let d = diagnostics_in(source);
        assert!(d.is_empty(), "{d:?}");
    }

    #[test]
    fn settings_error_escalates_the_deprecation_warning_to_a_real_lsp_error() {
        let source = "@deprecated\nstruct Author {\n    name: string\n}\n\nstruct Post {\n    author: Author\n}\n\nsettings {\n    diagnostics.\"validation::deprecated-type-usage\".level = \"error\"\n}\n";
        let d = diagnostics_in(source);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].severity, Some(DiagnosticSeverity::ERROR), "{:?}", d[0]);
        assert_eq!(
            d[0].code,
            Some(NumberOrString::String(
                "validation::deprecated-type-usage".to_string()
            )),
            "{:?}",
            d[0]
        );
    }

    fn project_messages(files: &[(&str, &str)]) -> Vec<(String, Option<NumberOrString>, u32, u32)> {
        let files: Vec<(Url, String)> = files
            .iter()
            .map(|(u, s)| (Url::parse(u).unwrap(), s.to_string()))
            .collect();
        let project = Project::new(files.iter());
        project_diagnostics(&project, 0)
            .into_iter()
            .map(|d| {
                (
                    d.message,
                    d.code,
                    d.range.start.line,
                    d.range.start.character,
                )
            })
            .collect()
    }

    /// An unknown validator is underlined where it's named, not across the
    /// whole alias it's on.
    #[test]
    fn an_unknown_validator_is_underlined_at_its_name() {
        let messages = project_messages(&[(
            "file:///pkg/src/api.ids",
            "@validators = [Pos]\ntype FixedNum = string\n",
        )]);
        assert_eq!(messages.len(), 1, "{messages:?}");
        let (message, _, line, character) = &messages[0];
        assert!(message.starts_with("'Pos' is not in scope"), "{message}");
        assert_eq!((*line, *character), (0, 15));
    }

    /// An imported validator's arguments are checked in the editor, against
    /// the declaration its `use` brings in - as `comline build` does.
    #[test]
    fn an_imported_validators_arguments_are_checked() {
        let rules = (
            "file:///pkg/src/rules.ids",
            "validator AtLeast for u32 {\n    min: u32\n    validate {\n        \
                      assert(value >= params.min, f\"{value.name}\")\n    }\n}\n",
        );
        let messages = |call: &str| -> Vec<String> {
            let api = format!(
                "use package::rules::AtLeast\n\nstruct S {{\n    @validators = [{call}]\n    n: u32\n}}\n"
            );
            project_messages(&[("file:///pkg/src/api.ids", &api), rules])
                .into_iter()
                .map(|m| m.0)
                .collect()
        };
        let only = |call: &str, expected: &str| {
            let got = messages(call);
            assert!(
                got.len() == 1 && got[0].starts_with(expected),
                "{call}: {got:?}"
            );
        };
        only("AtLeast", "validator 'AtLeast' is missing argument 'min'");
        only(
            "AtLeast(mni = 1)",
            "validator 'AtLeast' has no argument 'mni' - did you mean 'min'?",
        );
        assert!(messages("AtLeast(min = 1)").is_empty());
    }

    const TYPES: (&str, &str) = (
        "file:///pkg/src/types.ids",
        "struct Message {\n    text: string\n}\n",
    );

    /// A validator and an alias from another file: the editor checks the
    /// field against the validator's `for` the way `comline build` does,
    /// resolving the alias first - core alone would skip both as imported.
    #[test]
    fn an_imported_validator_is_checked_against_the_field_type() {
        const RULES: (&str, &str) = (
            "file:///pkg/src/rules.ids",
            "type Count = u32\ntype Name = string\n\n\
             validator NonEmpty for string {\n    validate {\n        assert(value.length > 0, f\"{value.name} is empty\")\n    }\n}\n",
        );
        let bad = project_messages(&[
            ("file:///pkg/src/api.ids", "use package::rules::{Count, NonEmpty}\n\nstruct S {\n    @validators = [NonEmpty()]\n    n: Count\n}\n"),
            RULES,
        ]);
        assert_eq!(bad.len(), 1, "{bad:?}");
        assert_eq!(
            bad[0].0,
            "validator 'NonEmpty' applies to `string`, not `Count` (`u32`) — Struct 'S', field 'n'"
        );
        assert_eq!(
            bad[0].1,
            Some(NumberOrString::String(
                "validation::validator-target-mismatch".to_string()
            ))
        );

        let ok = project_messages(&[
            ("file:///pkg/src/api.ids", "use package::rules::{Name, NonEmpty}\n\nstruct S {\n    @validators = [NonEmpty()]\n    n: Name\n}\n"),
            RULES,
        ]);
        assert!(ok.is_empty(), "{ok:?}");
    }

    const DATALESS: &str = "validation::array-of-dataless-type";

    fn dataless(messages: &[(String, Option<NumberOrString>, u32, u32)]) -> Vec<&str> {
        messages
            .iter()
            .filter(|m| m.1 == Some(NumberOrString::String(DATALESS.to_string())))
            .map(|m| m.0.as_str())
            .collect()
    }

    /// An array of a type with no data is refused in the file declaring it.
    #[test]
    fn an_array_of_a_local_dataless_type_is_an_error() {
        let source = "struct Empty {}\n\nstruct Batch {\n    items: Empty[]\n}\n";
        let d = diagnostics_in(source);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(
            d[0].code,
            Some(NumberOrString::String(DATALESS.to_string()))
        );
        assert!(
            d[0].message
                .starts_with("an array of `Empty` carries only its length"),
            "{d:?}"
        );
        assert!(diagnostics_in(&source.replace("{}", "{\n    n: u8\n}")).is_empty());
    }

    /// The same for a type another file declares: the editor asks that file,
    /// following its own `use`s on, as `comline build` does - core alone
    /// would take the imported name to carry data.
    #[test]
    fn an_array_of_an_imported_dataless_type_is_an_error() {
        const API: (&str, &str) = (
            "file:///pkg/src/api.ids",
            "use package::shapes::Empty\n\nstruct Batch {\n    items: Empty[]\n}\n",
        );
        let messages = |shapes: &str, more: &str| {
            project_messages(&[
                API,
                ("file:///pkg/src/shapes.ids", shapes),
                ("file:///pkg/src/more.ids", more),
            ])
        };

        let bad = messages("struct Empty {}\n", "");
        assert_eq!(bad.len(), 1, "{bad:?}");
        assert_eq!(
            dataless(&bad),
            ["an array of `Empty` carries only its length: `Empty` has no data, so each element \
              would take no bytes — Struct 'Batch', field 'items' — give `Empty` a field, or use a \
              count (`u32`) instead"]
        );
        assert_eq!((bad[0].2, bad[0].3), (3, 4), "at the field");

        // Through an alias and on into a third file.
        let through = messages(
            "use package::more::Nothing\n\ntype Empty = Nothing[2]\n",
            "struct Nothing {\n    unit: ()\n}\n",
        );
        assert_eq!(dataless(&through).len(), 1, "{through:?}");

        // Data anywhere along the way: an optional field, a field of the
        // third file's type, a dynamic array.
        assert!(messages("struct Empty {\n    note?: ()\n}\n", "").is_empty());
        assert!(messages(
            "use package::more::Nothing\n\nstruct Empty {\n    n: Nothing\n}\n",
            "struct Nothing {\n    n: u8\n}\n"
        )
        .is_empty());
        assert!(messages("type Empty = ()[]\n", "").is_empty());
    }

    /// A data-less type the file never imports is a missing `use` and
    /// nothing more: the editor doesn't look in a file the schema doesn't
    /// import, even where that file would say "no data".
    #[test]
    fn an_unimported_dataless_type_is_only_a_missing_use() {
        let messages = project_messages(&[
            (
                "file:///pkg/src/api.ids",
                "struct Batch {\n    items: Empty[]\n}\n",
            ),
            ("file:///pkg/src/shapes.ids", "struct Empty {}\n"),
        ]);
        assert!(dataless(&messages).is_empty(), "{messages:?}");
        assert!(
            messages
                .iter()
                .any(|m| m.1 == Some(NumberOrString::String("reference::not-in-scope".to_string()))),
            "{messages:?}"
        );

        // Nor does an imported type's own unimported name reach further.
        let messages = project_messages(&[
            (
                "file:///pkg/src/api.ids",
                "use package::shapes::Empty\n\nstruct Batch {\n    items: Empty[]\n}\n",
            ),
            (
                "file:///pkg/src/shapes.ids",
                "struct Empty {\n    n: Nothing\n}\n",
            ),
            ("file:///pkg/src/more.ids", "struct Nothing {}\n"),
        ]);
        assert!(dataless(&messages).is_empty(), "{messages:?}");
    }

    const BOUNDS: (&str, &str) = (
        "file:///pkg/src/rules.ids",
        "validator Bounds for string {\n    validate {\n        assert(value.length > 0, f\"{value.name} is empty\")\n    }\n}\n\
         type Name = string\n",
    );

    /// A validator declared in another file but never imported is a missing
    /// `use` - and only that. Finding it project-wide anyway once also checked
    /// its `for` against the alias, an error about a declaration not in scope.
    #[test]
    fn a_validator_the_file_never_imports_is_unknown_and_nothing_more() {
        let messages: Vec<String> = project_messages(&[
            (
                "file:///pkg/src/api.ids",
                "@validators = [Bounds()]\ntype FixedNum = u8[2]\n",
            ),
            BOUNDS,
        ])
        .into_iter()
        .map(|m| m.0)
        .collect();
        assert_eq!(
            messages,
            [
                "'Bounds' is not in scope — 'Bounds' is declared in `package::rules`: \
                 add `use package::rules::Bounds`, or write `package::rules::Bounds`"
            ]
        );

        // Imported, it's found - and then its target is what's wrong.
        let messages: Vec<String> = project_messages(&[
            (
                "file:///pkg/src/api.ids",
                "use package::rules::Bounds\n\n@validators = [Bounds()]\ntype FixedNum = u8[2]\n",
            ),
            BOUNDS,
        ])
        .into_iter()
        .map(|m| m.0)
        .collect();
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert!(
            messages[0].starts_with("validator 'Bounds' applies to `string`, not `u8[2]`"),
            "{messages:?}"
        );
    }

    /// The editor's own case: std's `StringBounds` is in the project (std's
    /// files always are), but a file that doesn't `use` it doesn't have it.
    #[test]
    fn std_validators_are_only_in_scope_through_a_use() {
        let in_package = |text: &str| {
            let mut files = vec![crate::analysis::source::SourceFile::local(
                Url::parse("file:///pkg/src/none.ids").unwrap(),
                text.to_string(),
            )];
            files.extend(crate::analysis::stdlib::files(
                &crate::analysis::stdlib::root(),
            ));
            let project = Project::new(files.iter());
            project_diagnostics(&project, 0)
                .into_iter()
                .map(|d| d.message)
                .collect::<Vec<_>>()
        };

        let unimported = in_package("@validators = [StringBounds()]\ntype FixedNum = u8[2]\n");
        assert_eq!(
            unimported,
            [
                "'StringBounds' is not in scope — 'StringBounds' is declared in `std::validators`: \
                 add `use std::validators::StringBounds`, or write `std::validators::StringBounds`"
            ]
        );

        let imported = in_package(
            "use std::validators::StringBounds\n\n@validators = [StringBounds()]\ntype FixedNum = u8[2]\n",
        );
        assert_eq!(imported.len(), 1, "{imported:?}");
        assert!(
            imported[0].starts_with("validator 'StringBounds' applies to `string`, not `u8[2]`"),
            "{imported:?}"
        );
    }

    /// An alias from another file, never imported, isn't resolved to judge a
    /// validator on it - the unknown type is the one error.
    #[test]
    fn an_alias_the_file_never_imports_is_not_resolved() {
        let messages: Vec<String> = project_messages(&[
            (
                "file:///pkg/src/api.ids",
                "validator Positive for u32 {\n    validate {\n        assert(value > 0, f\"{value.name}\")\n    }\n}\n\
                 struct S {\n    @validators = [Positive()]\n    n: Name\n}\n",
            ),
            BOUNDS,
        ])
        .into_iter()
        .map(|m| m.0)
        .collect();
        assert!(
            messages.iter().all(|m| !m.contains("applies to")),
            "{messages:?}"
        );
    }

    #[test]
    fn use_forms_core_cannot_expand_alone_are_not_unknown_types() {
        // Each of these was reported as "Unknown type 'Message'" on its own.
        for source in [
            "use package::types::*\n\nstruct S {\n    m: Message\n}\n",
            "use package::types::{Message, Other}\n\nstruct S {\n    m: Message\n}\n",
            "use package::types\n\nstruct S {\n    m: types::Message\n}\n",
        ] {
            assert_eq!(messages(source), Vec::<String>::new(), "{source}");
        }
    }

    /// `use parent::*` used to be a raw parser error (core#65).
    #[test]
    fn a_bare_prefix_glob_or_list_is_not_a_syntax_error() {
        for header in [
            "use parent::*",
            "use self::*",
            "use package::{Message}",
            "use parent::{Message, Other}",
        ] {
            let source = format!("{header}\n\nstruct S {{\n    id: u64\n}}\n");
            assert_eq!(messages(&source), Vec::<String>::new(), "{header}");
        }
    }

    #[test]
    fn a_type_used_with_no_import_at_all_is_still_unknown_on_its_own() {
        assert_eq!(messages("struct S {\n    m: Message\n}\n").len(), 1);
    }

    #[test]
    fn import_codes_use_the_namespaced_convention() {
        // Explicit value assertions (not just "the constant is referenced
        // correctly" via the tests below) so an accidental revert to the
        // old bare-string codes is actually caught.
        assert_eq!(UNRESOLVED_IMPORT, "import::unresolved");
        assert_eq!(UNVERIFIED_IMPORT, "import::unverified");
    }

    #[test]
    fn a_type_another_file_declares_is_core_s_not_in_scope_not_an_unknown_type() {
        let found = project_messages(&[
            (
                "file:///pkg/src/chat.ids",
                "struct S {\n    m: Message\n}\n",
            ),
            TYPES,
        ]);
        assert_eq!(
            found,
            vec![(
                "'Message' is not in scope — 'Message' is declared in `package::types`: add `use package::types::Message`, or write `package::types::Message`".to_string(),
                Some(NumberOrString::String("reference::not-in-scope".to_string())),
                1,
                7
            )]
        );
    }

    #[test]
    fn a_glob_of_a_project_file_is_expanded_with_what_it_declares() {
        let chat = "use package::types::*\n\nstruct S {\n    m: Message\n    n: Nope\n}\n";
        let found = project_messages(&[("file:///pkg/src/chat.ids", chat), TYPES]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].0.starts_with("'Nope' is not in scope"), "{found:?}");
    }

    #[test]
    fn using_the_real_name_of_an_aliased_import_is_not_in_scope() {
        let chat = "use package::types::Message as Msg\n\nstruct S {\n    m: Message\n}\n";
        let found = project_messages(&[("file:///pkg/src/chat.ids", chat), TYPES]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found[0].1,
            Some(NumberOrString::String("reference::not-in-scope".to_string()))
        );
        assert!(found[0].0.starts_with("'Message' is not in scope"), "{found:?}");
    }

    const MANIFEST_URI: &str = "file:///pkg/config.idp";

    #[test]
    fn a_package_forbidden_annotation_surfaces_as_a_live_diagnostic() {
        // `.idp` has no dotted-key sugar (that's `.ids`-only) - a nested
        // key needs real nested braces here.
        let manifest = "congregation pkg\nspecification_version = 1\n\
            settings = {\n    protocol = {\n        annotations = {\n            \
            envelope = {\n                allowed = false\n            }\n        }\n    }\n}\n";
        let chat = "@envelope = \"jsonrpc\"\nprotocol Chat {\n    function ping() -> string;\n}\n";

        let found =
            project_messages(&[(MANIFEST_URI, manifest), ("file:///pkg/src/chat.ids", chat)]);
        assert!(
            found.iter().any(|(msg, ..)| msg.contains("envelope")),
            "expected a forbidden-annotation diagnostic, got {found:?}"
        );
    }

    #[test]
    fn editing_the_manifest_to_allow_it_clears_the_diagnostic() {
        let manifest = "congregation pkg\nspecification_version = 1\n\
            settings = {\n    protocol = {\n        annotations = {\n            \
            envelope = {\n                allowed = true\n            }\n        }\n    }\n}\n";
        let chat = "@envelope = \"jsonrpc\"\nprotocol Chat {\n    function ping() -> string;\n}\n";

        let found =
            project_messages(&[(MANIFEST_URI, manifest), ("file:///pkg/src/chat.ids", chat)]);
        assert!(
            !found.iter().any(|(msg, ..)| msg.contains("envelope")),
            "expected no forbidden-annotation diagnostic once the manifest allows it, got {found:?}"
        );
    }

    /// `@handshake`'s dictionary form: `comline.handshake@2`'s parameters are checked
    /// as the build checks them, with core's sentence, where it's written.
    #[test]
    fn a_bad_handshake_parameter_is_reported_where_its_written() {
        let manifest = "congregation pkg\nspecification_version = 1\n";
        let good = "@handshake = { name = \"comline.handshake@2\", newer_consumer = refuse, exchange = \"symmetric\" }\n\
            protocol Chat {\n    function ping() -> char[max 16];\n}\n";
        let found =
            project_messages(&[(MANIFEST_URI, manifest), ("file:///pkg/src/chat.ids", good)]);
        assert!(found.is_empty(), "{found:?}");

        for (written, says) in [
            (
                "scope = bogus",
                "handshake `comline.handshake@2`'s `scope` can't be `bogus`",
            ),
            (
                "speed = fast",
                "`speed` isn't a parameter of handshake `comline.handshake@2`",
            ),
        ] {
            let chat = format!(
                "protocol Other {{\n    function a();\n}}\n\
                 @handshake = {{ name = \"comline.handshake@2\", {written} }}\n\
                 protocol Chat {{\n    function ping() -> string;\n}}\n"
            );
            let found = project_messages(&[
                (MANIFEST_URI, manifest),
                ("file:///pkg/src/chat.ids", &chat),
            ]);
            let hit = found.iter().find(|(msg, ..)| msg.contains(says));
            assert!(hit.is_some(), "{written}: {found:?}");
            assert_eq!(
                hit.unwrap().2,
                3,
                "{written}: on the `@handshake` line, {found:?}"
            );
        }

        let chat = "@handshake = { name = \"comline.handshake@1\", scope = package }\n\
            protocol Chat {\n    function ping() -> string;\n}\n";
        let found =
            project_messages(&[(MANIFEST_URI, manifest), ("file:///pkg/src/chat.ids", chat)]);
        assert!(
            found
                .iter()
                .any(|(msg, ..)| msg.contains("handshake `comline.handshake@1` takes no parameters")),
            "{found:?}"
        );
    }

    /// A manifest that allows `@envelope` and declares one namespaced
    /// wire entry of each kind.
    const ENCODINGS_MANIFEST: &str = "congregation pkg\nspecification_version = 1\n\
        settings = {\n    protocol = {\n        annotations = {\n            \
        envelope = {\n                allowed = true\n            }\n        }\n    }\n}\n\
        wire = { declares = {\n    \"com.acme.frames@1\" = { kind = \"envelope\" profile = \"profiles/frames.json\" }\n    \
        \"com.acme.hello@1\" = { kind = \"handshake\" profile = \"profiles/hello.json\" }\n} }\n";

    #[test]
    fn a_declared_namespaced_envelope_and_handshake_are_accepted() {
        let chat = "@envelope = \"com.acme.frames@1\"\n@handshake = \"com.acme.hello@1\"\n\
            protocol Chat {\n    function ping() -> char[max 16];\n}\n";
        let found = project_messages(&[
            (MANIFEST_URI, ENCODINGS_MANIFEST),
            ("file:///pkg/src/chat.ids", chat),
        ]);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn an_undeclared_namespaced_envelope_is_still_an_error() {
        // Declared as a handshake, not an envelope; and one nothing declares.
        for written in ["com.acme.hello@1", "com.acme.nope@1"] {
            let chat = format!(
                "@envelope = \"{written}\"\nprotocol Chat {{\n    function ping() -> string;\n}}\n"
            );
            let found = project_messages(&[
                (MANIFEST_URI, ENCODINGS_MANIFEST),
                ("file:///pkg/src/chat.ids", &chat),
            ]);
            assert!(
                found
                    .iter()
                    .any(|(msg, ..)| msg.contains(&format!("envelope `{written}` isn't declared"))),
                "{found:?}"
            );
        }
    }

    #[test]
    fn a_dependency_declares_wire_entries_too() {
        let dependency = crate::analysis::source::SourceFile::of_dependency(
            Url::parse("file:///deps/frames/config.idp").unwrap(),
            "congregation frames\nspecification_version = 1\n\
             wire = { declares = {\n    \"com.acme.frames@1\" = { kind = \"envelope\" profile = \"p.json\" }\n} }\n"
                .to_string(),
            "frames",
            vec!["frames".to_string()],
        );
        let files = [dependency];
        let project = Project::new(&files);
        assert_eq!(
            project.wire_entries,
            vec![(
                "com.acme.frames@1".to_string(),
                comline_core::wire::WireKind::Envelope
            )]
        );
    }

    #[test]
    fn no_manifest_means_no_package_settings_to_enforce() {
        // No config.idp in view, so nothing can forbid anything.
        let found = project_messages(&[("file:///pkg/src/chat.ids", TYPES.1)]);
        assert!(found.is_empty(), "{found:?}");
    }
}

/// The duplicate-declaration error used to land at 0:0 - `FrozenUnit::Error`
/// carried no span, so the editor had nothing to point at and fell back to
/// the top of the file. Core now spans both declarations; these cover the
/// narrowing from core's declaration-wide spans down to the two names.
#[cfg(test)]
mod duplicate_declaration_tests {
    use super::*;
    use crate::test_support::{diagnostics_in, project_diagnostics};
    use lsp_types::NumberOrString;

    /// The screenshot's file: a struct, an error and a settings preset all
    /// called `Test`.
    const THREE_TESTS: &str = "struct Test {\n    a: string\n}\n\n\
                               error Test {\n    message = \"\"\n}\n\n\
                               /// Restricting some stuff\n\
                               settings Test {\n    validators.allowed = true\n}\n";

    /// The range `source` quotes for an LSP range.
    fn quoted<'a>(source: &'a str, range: &lsp_types::Range) -> &'a str {
        let start = crate::util::position_to_offset(source, range.start).unwrap();
        let end = crate::util::position_to_offset(source, range.end).unwrap();
        &source[start..end]
    }

    #[test]
    fn both_colliding_names_are_underlined_and_nothing_else() {
        let found = diagnostics_in(THREE_TESTS);
        assert_eq!(found.len(), 2, "one error, one linked hint: {found:?}");

        let error = found
            .iter()
            .find(|d| d.severity == Some(DiagnosticSeverity::ERROR))
            .unwrap();
        let hint = found
            .iter()
            .find(|d| d.severity == Some(DiagnosticSeverity::HINT))
            .unwrap();

        // Both land on the name, not on the whole declaration and not at 0:0.
        assert_eq!(quoted(THREE_TESTS, &error.range), "Test");
        assert_eq!(quoted(THREE_TESTS, &hint.range), "Test");
        assert_ne!(error.range, hint.range, "two different declarations");
        assert_eq!(error.range.start.line, 4, "the error, which collided");
        assert_eq!(hint.range.start.line, 0, "the struct, which held the name");

        // And they point at each other.
        assert_eq!(
            error.related_information.as_ref().unwrap()[0]
                .location
                .range,
            hint.range,
        );
        assert_eq!(
            hint.related_information.as_ref().unwrap()[0].location.range,
            error.range,
        );
        assert_eq!(
            error.code,
            Some(NumberOrString::String(DUPLICATE_DECLARATION.to_string()))
        );

        // The hint sends you to the duplicate, not to a settings entry -
        // that wording was true of the only two-site diagnostic there was
        // when it was written.
        assert!(
            hint.message.ends_with("see the error at the duplicate"),
            "{}",
            hint.message
        );
    }

    /// A `settings` preset shares no namespace with a declaration, so the
    /// third `Test` in the file is not part of the collision.
    #[test]
    fn the_settings_preset_is_left_alone() {
        for d in diagnostics_in(THREE_TESTS) {
            assert!(
                d.range.start.line < 9,
                "the settings block was flagged: {d:?}"
            );
        }
    }

    #[test]
    fn the_message_names_the_kinds() {
        let found = diagnostics_in(THREE_TESTS);
        let error = found
            .iter()
            .find(|d| d.severity == Some(DiagnosticSeverity::ERROR))
            .unwrap();
        // Qualified by the schema's own namespace: it's a `test.ids`.
        assert!(
            error.message.contains("error 'test::Test'"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains("rename this error"),
            "{}",
            error.message
        );
        assert_eq!(
            error.related_information.as_ref().unwrap()[0].message,
            "struct 'test::Test' declared here",
        );
    }

    /// A duplicate `settings` block gets the same two-site treatment, and
    /// the same narrowing.
    #[test]
    fn a_duplicate_settings_block_underlines_both_names() {
        let source = "settings Strict {\n    validators.allowed = true\n}\n\n\
                      settings Strict {\n    validators.allowed = false\n}\n";
        let found = diagnostics_in(source);
        let error = found
            .iter()
            .find(|d| d.code == Some(NumberOrString::String(DUPLICATE_BLOCK.to_string())))
            .expect("a duplicate block is reported");
        assert_eq!(quoted(source, &error.range), "Strict");
        let hint = error.related_information.as_ref().unwrap();
        assert_eq!(quoted(source, &hint[0].location.range), "Strict");
        assert_ne!(error.range, hint[0].location.range);
    }

    /// A schema namespace is `src`-relative and package-name-free
    /// throughout (see `imports::namespace_of`), so `src/chat.ids` in
    /// package `app` is `chat` - the same string `comline build` puts in
    /// the schema's own `FrozenUnit::Namespace`, and the same one you'd
    /// write in a `use`.
    #[test]
    fn a_known_namespace_qualifies_the_name() {
        use crate::analysis::source::SourceFile;
        let chat = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let others = [SourceFile::local(
            Url::parse("file:///pkg/config.idp").unwrap(),
            "congregation app\nspecification_version = 1\n".to_string(),
        )];
        let project = Project::with_active(&chat, THREE_TESTS, &others);
        let doc = project.index_of(&chat).unwrap();

        let found = project_diagnostics(&project, doc);
        let error = found
            .iter()
            .find(|d| d.severity == Some(DiagnosticSeverity::ERROR))
            .unwrap();
        assert!(error.message.contains("'chat::Test'"), "{}", error.message);
    }
}

/// Core refuses a schema whose own filename is an IDL keyword or a name a
/// target language's module system has spoken for. That check lives on the
/// build path, which this server doesn't run, so it is mirrored here -
/// otherwise the editor stays quiet about a file that cannot build at all.
#[cfg(test)]
mod reserved_schema_name_tests {
    use super::*;
    use crate::analysis::source::SourceFile;
    use crate::test_support::project_diagnostics;
    use lsp_types::NumberOrString;

    fn diagnostics_for(path: &str) -> Vec<Diagnostic> {
        let uri = Url::parse(path).unwrap();
        let manifest = SourceFile::local(
            Url::parse("file:///pkg/config.idp").unwrap(),
            "congregation pkg\nspecification_version = 1\n\
             dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n"
                .to_string(),
        );
        let others = [manifest];
        let project = Project::with_active(&uri, "struct Thing {\n    id: u64\n}\n", &others);
        let doc = project.index_of(&uri).unwrap();
        project_diagnostics(&project, doc)
    }

    fn reserved(path: &str) -> Option<Diagnostic> {
        diagnostics_for(path)
            .into_iter()
            .find(|d| d.code == Some(NumberOrString::String(RESERVED_SCHEMA_NAME.to_string())))
    }

    #[test]
    fn a_target_module_name_is_flagged_at_the_top_of_the_file() {
        let d = reserved("file:///pkg/src/main.ids").expect("main.ids is reserved");
        assert_eq!(d.severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(
            d.range,
            Range::default(),
            "the file's own name is what's wrong"
        );
        assert!(d.message.contains("'main'"), "{}", d.message);
        assert!(
            d.message.contains("module name in generated code"),
            "{}",
            d.message
        );
    }

    #[test]
    fn a_keyword_gets_the_other_explanation() {
        let d = reserved("file:///pkg/src/self.ids").expect("self.ids is reserved");
        assert!(
            d.message.contains("keyword of the schema language"),
            "{}",
            d.message
        );
    }

    /// A directory segment is as much a module name as the filename is.
    #[test]
    fn a_reserved_directory_segment_is_flagged() {
        assert!(reserved("file:///pkg/src/main/foo.ids").is_some());
    }

    /// It would pass for that package's, whose schemas a build reads as given.
    #[test]
    fn a_name_of_another_package_is_flagged() {
        for (path, owner) in [
            ("std", "the standard library"),
            ("shared", "the dependency 'shared'"),
            ("shared/users", "the dependency 'shared'"),
        ] {
            let d = reserved(&format!("file:///pkg/src/{path}.ids")).expect(path);
            assert!(
                d.message.contains(&format!("named like {owner}")),
                "{}",
                d.message
            );
        }
    }

    #[test]
    fn an_ordinary_name_is_not_flagged() {
        assert!(reserved("file:///pkg/src/greeting.ids").is_none());
        assert!(reserved("file:///pkg/src/users/shared.ids").is_none());
    }
}

/// Editions (core#102): a manifest's `specification_version`, and the
/// words a package's edition deprecates or removes.
#[cfg(test)]
mod edition_tests {
    use super::*;
    use crate::test_support::project_diagnostics;
    use lsp_types::NumberOrString;

    fn covered<'s>(source: &'s str, d: &Diagnostic) -> &'s str {
        let start = crate::util::position_to_offset(source, d.range.start).unwrap();
        let end = crate::util::position_to_offset(source, d.range.end).unwrap();
        &source[start..end]
    }

    // Editions (core#102). Edition 1 deprecates nothing yet, so the schema
    // half runs on a table of its own, as core's tests do: `u8` renamed to
    // `byte`, `optional` removed.
    const RENAMED: comline_core::diagnostics::DiagnosticCode =
        comline_core::diagnostics::DiagnosticCode::warning("deprecation::u8");
    const DROPPED: comline_core::diagnostics::DiagnosticCode =
        comline_core::diagnostics::DiagnosticCode::warning("deprecation::optional");
    const TABLE: &[vocabulary::Deprecation] = &[
        vocabulary::Deprecation {
            word: "u8",
            since: Edition::E1,
            removed: None,
            replacement: Some("byte"),
            code: RENAMED,
            note: "`byte` says what it is",
        },
        vocabulary::Deprecation {
            word: "optional",
            since: Edition::E1,
            removed: Some(Edition::E1),
            replacement: None,
            code: DROPPED,
            note: "write `T?`",
        },
    ];

    fn fix_of(d: &Diagnostic) -> &serde_json::Value {
        &d.data.as_ref().expect("data")[FIX_DATA]
    }

    #[test]
    fn a_manifest_without_an_edition_is_an_error_with_a_fix() {
        let source = "congregation app\nid = \"x\"\n";
        let found = edition_config_diagnostics(source);
        assert_eq!(found.len(), 1, "{found:#?}");
        let d = &found[0];
        assert_eq!(
            d.code,
            Some(NumberOrString::String("edition::missing".into()))
        );
        assert_eq!(d.severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(covered(source, d), "congregation app");
        assert_eq!(fix_of(d)["title"], "Add `specification_version = 1`");
        assert_eq!(
            fix_of(d)["edits"][0]["newText"],
            "\nspecification_version = 1"
        );
        assert_eq!(fix_of(d)["edits"][0]["range"]["start"]["character"], 16);
    }

    #[test]
    fn an_unknown_edition_is_an_error_at_the_number() {
        let source = "congregation app\nspecification_version = 7\n";
        let found = edition_config_diagnostics(source);
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].code,
            Some(NumberOrString::String("edition::unknown".into()))
        );
        assert_eq!(covered(source, &found[0]), "7");
        assert_eq!(fix_of(&found[0])["edits"][0]["newText"], "1");
    }

    #[test]
    fn a_known_or_unparsed_edition_says_nothing() {
        assert!(
            edition_config_diagnostics("congregation app\nspecification_version = 1\n").is_empty()
        );
        assert!(edition_config_diagnostics("congregation app\nsettings = {").is_empty());
    }

    #[test]
    fn a_deprecated_word_is_a_struck_through_warning_with_its_fix() {
        let source = "struct S {\n    a: u8\n    u8_count: u16\n}\n";
        let found = edition_diagnostics(source, Edition::E1, &TABLE[..1]);
        assert_eq!(found.len(), 1, "{found:#?}");
        let d = &found[0];
        assert_eq!(d.severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(d.tags, Some(vec![DiagnosticTag::DEPRECATED]));
        assert_eq!(
            d.code,
            Some(NumberOrString::String("deprecation::u8".into()))
        );
        assert_eq!(covered(source, d), "u8");
        assert!(
            d.message.contains("`byte` says what it is"),
            "{}",
            d.message
        );
        assert_eq!(fix_of(d)["title"], "Replace `u8` with `byte`");
        assert_eq!(fix_of(d)["edits"][0]["newText"], "byte");
    }

    #[test]
    fn a_removed_word_is_an_error_without_a_fix() {
        let source = "struct S {\n    optional a: u16\n}\n";
        let found = edition_diagnostics(source, Edition::E1, &TABLE[1..]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(
            found[0].code,
            Some(NumberOrString::String("edition::removed".into()))
        );
        assert_eq!(found[0].tags, None);
        assert_eq!(found[0].data, None);
    }

    #[test]
    fn the_language_deprecates_nothing_in_a_project_yet() {
        let files: Vec<(Url, String)> = [
            (
                "file:///pkg/src/a.ids",
                "struct S {\n    optional a: u8\n}\n",
            ),
            (
                "file:///pkg/config.idp",
                "congregation app\nspecification_version = 1\n",
            ),
        ]
        .iter()
        .map(|(u, s)| (Url::parse(u).unwrap(), s.to_string()))
        .collect();
        let project = Project::new(files.iter());
        let messages: Vec<String> = project_diagnostics(&project, 0)
            .into_iter()
            .map(|d| d.message)
            .collect();
        assert!(messages.is_empty(), "{messages:?}");
    }

    #[test]
    fn a_projects_edition_comes_from_its_manifest() {
        let files: Vec<(Url, String)> = vec![
            (
                Url::parse("file:///pkg/src/a.ids").unwrap(),
                "struct S {}\n".into(),
            ),
            (
                Url::parse("file:///pkg/config.idp").unwrap(),
                "congregation app\nspecification_version = 1\n".into(),
            ),
        ];
        assert_eq!(Project::new(files.iter()).edition, Edition::E1);
        // None named, or none known: the newest, as core reads it.
        assert_eq!(
            crate::analysis::source::declared_edition("congregation app\n"),
            Edition::LATEST
        );
    }

    #[test]
    fn a_fix_keeps_what_data_already_holds() {
        let fix = Fix::replace("Do it", (0, 1), "x");
        let d = Diagnostic {
            data: Some(serde_json::json!({ "dependency": "dep" })),
            ..Default::default()
        };
        let d = with_fix(d, "ab", Some(&fix));
        let data = d.data.unwrap();
        assert_eq!(data["dependency"], "dep");
        assert_eq!(data[FIX_DATA]["title"], "Do it");
    }
}

/// The chains behind a given-up guarantee (core#314): core's notes in the
/// message, and a warning for what the editor's view can't see.
#[cfg(test)]
mod chain_tests {
    use super::*;
    use comline_core::diagnostics::DiagnosticCode;
    use comline_core::schema::ir::frozen::unit::Guarantee;
    use comline_core::schema::ir::unverified::chain::{
        Chain, ChainCause, Chains, Hop, PackageLink, PackageRef,
    };

    #[test]
    fn a_core_diagnostics_notes_follow_its_message() {
        let diagnostic = comline_core::diagnostics::Diagnostic::new(
            DiagnosticCode::error("bounds::unbounded"),
            "a value without a maximum",
        )
        .with_help("write `char[max N]`")
        .with_notes(vec![
            "`Orders` gives up `bounded_size` through 1 chain:".to_string(),
            "    app::api::Order.blob    `app`: NOT acknowledged".to_string(),
        ]);
        let lsp = from_core("", &diagnostic);
        assert_eq!(
            lsp.message,
            "a value without a maximum — write `char[max N]`\n\
             `Orders` gives up `bounded_size` through 1 chain:\n    \
             app::api::Order.blob    `app`: NOT acknowledged"
        );
        // With none, the message is what it was.
        let plain = comline_core::diagnostics::Diagnostic::new(
            DiagnosticCode::error("bounds::unbounded"),
            "a value without a maximum",
        );
        assert_eq!(from_core("", &plain).message, "a value without a maximum");
    }

    fn unseen_chain() -> Chain {
        Chain {
            guarantee: Guarantee::BoundedSize,
            entries: vec!["Chat.post(note)".to_string()],
            hops: vec![Hop {
                package: PackageRef::own(),
                namespace: "api".to_string(),
                ty: "Note".to_string(),
                member: Some("text".to_string()),
            }],
            cause: ChainCause::Unseen {
                package: None,
                why: "the editor's view has no chain behind `Body`".to_string(),
            },
            links: vec![PackageLink {
                package: PackageRef::own(),
                asked: true,
                acknowledged_by: vec![],
                origin: false,
            }],
        }
    }

    fn chat() -> Vec<FrozenUnit> {
        vec![FrozenUnit::Protocol(unit_items::Protocol {
            docstring: String::new(),
            parameters: vec![],
            name: "Chat".to_string(),
            functions: vec![],
            span: (3, 40),
        })]
    }

    #[test]
    fn a_chain_the_view_cant_see_is_a_warning_with_the_chain_in_its_notes() {
        let chains = HashMap::from([(
            "Chat".to_string(),
            Chains {
                chains: vec![unseen_chain()],
                truncated: false,
            },
        )]);
        let found = unseen_in_view(&chat(), &chains, "app");
        let [warning] = &found[..] else {
            panic!("{found:?}")
        };
        assert_eq!(warning.code.id, UNSEEN_IN_VIEW);
        assert_eq!(warning.effective_severity(), Severity::Warning);
        assert_eq!(warning.span, Some((3, 40)));
        assert!(
            warning
                .message
                .contains("protocol `Chat` gives up `bounded_size`")
                && warning.message.contains("the editor's view can't see")
                && warning.message.contains("has no chain behind `Body`"),
            "{}",
            warning.message
        );
        let notes = warning.notes.join("\n");
        assert!(
            notes.starts_with(
                "`Chat` gives up `bounded_size` through 1 chain, from `Chat.post(note)`:\n"
            ) && notes.contains("app::api::Note.text")
                && notes.contains("`app`: NOT acknowledged")
                && notes.contains(
                    "ends at: a part of the chain can't be seen: \
                     the editor's view has no chain behind `Body`"
                ),
            "{notes}"
        );
        // Through the conversion the editor gets: a warning, notes after it.
        let lsp = from_core("", warning);
        assert_eq!(lsp.severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(
            lsp.code,
            Some(lsp_types::NumberOrString::String(
                UNSEEN_IN_VIEW.to_string()
            ))
        );
        assert!(
            lsp.message.contains("\n`Chat` gives up `bounded_size`"),
            "{}",
            lsp.message
        );
    }

    #[test]
    fn chains_the_view_sees_whole_say_nothing() {
        let mut seen = unseen_chain();
        seen.cause = ChainCause::Unbounded {
            ty: "string".to_string(),
        };
        let chains = HashMap::from([(
            "Chat".to_string(),
            Chains {
                chains: vec![seen],
                truncated: false,
            },
        )]);
        assert!(unseen_in_view(&chat(), &chains, "app").is_empty());
        assert!(unseen_in_view(&chat(), &HashMap::new(), "app").is_empty());
    }
}

/// What `@unverified` is judged against (ComlineProject/language-server#108):
/// the wire entries the package's manifest and its dependencies' declare, the
/// package's `wire` defaults, and the bounds pass - the way
/// `comline build` judges it, and no guess where the view can't.
#[cfg(test)]
mod unverified_judgement_tests {
    use super::*;
    use crate::analysis::source::SourceFile;
    use crate::test_support::project_diagnostics;
    use lsp_types::NumberOrString;

    /// Allows `@unverified`, as a package that uses it has to.
    const ALLOWS: &str = "settings = { annotations = { unverified = { allowed = true } } }\n";
    /// And holds it to strict mode.
    const STRICT: &str =
        "settings = { annotations = { unverified = { allowed = true strict = true } } }\n";
    /// What gives up both agreements for every protocol that states none.
    const NO_HANDSHAKE: &str = "wire = { handshake = \"none\" }\n";

    fn code_of(diagnostic: &Diagnostic) -> &str {
        match &diagnostic.code {
            Some(NumberOrString::String(code)) => code,
            other => panic!("no code: {other:?}"),
        }
    }

    /// Every message the package's `src/chat.ids` gets, with its code.
    fn found(files: &[SourceFile], chat: &Url) -> Vec<(String, String)> {
        let project = Project::new(files);
        let doc = project.index_of(chat).expect("chat.ids parses");
        project_diagnostics(&project, doc)
            .into_iter()
            .map(|d| (code_of(&d).to_string(), d.message))
            .collect()
    }

    /// A package in memory: its manifest (after the header) and its schemas,
    /// `chat` among them. What starts with `shared/` is the dependency's of
    /// that name.
    fn files(manifest: &str, schemas: &[(&str, &str)]) -> Vec<SourceFile> {
        let uri = |path: String| Url::parse(&format!("file:///{path}")).unwrap();
        let header = "specification_version = 1";
        let mut files = vec![SourceFile::local(
            uri("pkg/config.idp".to_string()),
            format!("congregation pkg\n{header}\n{manifest}"),
        )];
        for (name, text) in schemas {
            files.push(match name.strip_prefix("shared/") {
                Some("config") => SourceFile::of_dependency(
                    uri("shared/config.idp".to_string()),
                    format!("congregation shared\n{header}\n{text}"),
                    "shared",
                    vec!["shared".to_string()],
                ),
                Some(name) => SourceFile::of_dependency(
                    uri(format!("shared/src/{name}.ids")),
                    text.to_string(),
                    "shared",
                    vec!["shared".to_string(), name.to_string()],
                ),
                None => SourceFile::local(uri(format!("pkg/src/{name}.ids")), text.to_string()),
            });
        }
        files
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

    /// The package's own `unverified`, in `config.idp`: what is wrong with it is
    /// said at its entry, not at the first place that word is written.
    #[test]
    fn the_packages_own_unverified_is_judged_at_its_entry() {
        let of = |manifest: &str, schemas: &[(&str, &str)]| {
            let files = files(&format!("// unverified\n{manifest}"), schemas);
            let text = files[0].text.to_string();
            let project = Project::new(&files);
            let found = package_unverified_diagnostics(&Names::of(&project), &text);
            for diagnostic in &found {
                let at = text.lines().nth(diagnostic.range.start.line as usize);
                assert!(
                    at.is_some_and(|line| line.starts_with("unverified = ")),
                    "{found:?}"
                );
            }
            Vec::from_iter(found.iter().map(|d| code_of(d).to_string()))
        };
        let chat = ("chat", "protocol Chat {\n    function ping(n: u32);\n}\n");
        for (settings, wire, reasons, code) in [
            (ALLOWS, NO_HANDSHAKE, "\"x\"", None),
            (
                STRICT,
                NO_HANDSHAKE,
                "{ schema_agreement = \"x\" wire_agreement = \"x\" }",
                None,
            ),
            (
                STRICT,
                NO_HANDSHAKE,
                "\"x\"",
                Some("unverified::strict-keyed"),
            ),
            ("", NO_HANDSHAKE, "\"x\"", Some("settings::forbidden")),
            (
                ALLOWS,
                NO_HANDSHAKE,
                "{ bounded_size = \"x\" }",
                Some("unverified::wrong-scope"),
            ),
            (
                ALLOWS,
                "",
                "{ wire_agreement = \"x\" }",
                Some("unverified::not-given-up"),
            ),
        ] {
            let manifest = format!("{settings}{wire}unverified = {reasons}\n");
            assert_eq!(of(&manifest, &[chat]), Vec::from_iter(code), "{manifest}");
        }
        // A file that doesn't parse may hold the protocol that does.
        let manifest = format!("{ALLOWS}unverified = {{ wire_agreement = \"x\" }}\n");
        let found = of(&manifest, &[chat, ("other", "protocol {")]);
        assert!(found.is_empty(), "{found:?}");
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

    /// `lines`, a package that declares an envelope, as a dependency of `app`,
    /// which makes it the package's own wire.
    fn app_over_lines(dir: &Dir, vectors: bool, lines_in_view: bool) -> Vec<(String, String)> {
        let lines_manifest = dir.write(
            "lines/config.idp",
            "congregation lines\nspecification_version = 1\n\
             wire = { declares = {\n    \"com.acme.lines@1\" = { kind = \"envelope\" profile = \"profiles/lines.json\" }\n} }\n",
        );
        dir.write("lines/profiles/lines.json", LINES_PROFILE);
        if vectors {
            dir.write("lines/profiles/lines.vectors.json", "{}");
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
}

/// A `use` that reaches one of the package's own schemas by a bare path is
/// core's error `import::bare-own-schema-path` (ComlineProject/language-server#122,
/// core#282), with core's fix: `package::` written in front of the path.
#[cfg(test)]
mod bare_own_path_tests {
    use super::*;
    use crate::analysis::source::SourceFile;
    use crate::test_support::project_diagnostics;
    use crate::util::position_to_offset;
    use comline_core::schema::ir::compiler::import_resolver::BARE_OWN_SCHEMA_PATH;
    use lsp_types::NumberOrString;

    const MANIFEST: &str = "congregation pkg\nspecification_version = 1\n\n\
        dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n";

    fn local(path: &str, text: &str) -> SourceFile {
        SourceFile::local(
            Url::parse(&format!("file:///pkg/{path}")).unwrap(),
            text.to_string(),
        )
    }

    /// The package: manifest, `types`, `api::common`, a `shared` dependency,
    /// and the file under test, `src/chat.ids`.
    fn package(chat: &str) -> Vec<SourceFile> {
        vec![
            local("config.idp", MANIFEST),
            local("src/chat.ids", chat),
            local(
                "src/types.ids",
                "struct Message {\n    text: string\n}\n\nenum Kind {\n    A\n}\n",
            ),
            local("src/api/common.ids", "struct Error {\n    code: u32\n}\n"),
            SourceFile::of_dependency(
                Url::parse("file:///shared/src/models.ids").unwrap(),
                "struct Thing {\n    id: u64\n}\n".to_string(),
                "shared",
                vec!["shared".to_string(), "models".to_string()],
            ),
        ]
    }

    fn diagnostics_of(files: &[SourceFile]) -> Vec<Diagnostic> {
        let project = Project::new(files);
        let doc = project.index_of(&files[1].uri).expect("chat.ids parses");
        project_diagnostics(&project, doc)
    }

    fn is_bare(d: &Diagnostic) -> bool {
        d.code == Some(NumberOrString::String(BARE_OWN_SCHEMA_PATH.id.to_string()))
    }

    /// `source` with the diagnostic's quick fix applied.
    fn fixed(source: &str, d: &Diagnostic) -> String {
        let edits: Vec<TextEdit> =
            serde_json::from_value(d.data.as_ref().unwrap()[FIX_DATA]["edits"].clone()).unwrap();
        assert_eq!(edits.len(), 1, "{edits:?}");
        let at = position_to_offset(source, edits[0].range.start).unwrap();
        assert_eq!(edits[0].range.start, edits[0].range.end, "an insertion");
        format!("{}{}{}", &source[..at], edits[0].new_text, &source[at..])
    }

    #[test]
    fn the_code_is_the_one_core_exports() {
        assert_eq!(BARE_OWN_SCHEMA_PATH.id, "import::bare-own-schema-path");
    }

    #[test]
    fn a_bare_path_to_an_own_schema_is_core_s_error_worded_as_core_words_it() {
        let chat = "use types::Message\n\nstruct S {\n    id: u64\n}\n";
        let found = diagnostics_of(&package(chat));
        assert_eq!(found.len(), 1, "{found:#?}");
        let d = &found[0];
        assert!(is_bare(d), "{d:?}");
        assert_eq!(d.severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(
            d.message,
            "'types::Message' is one of this package's own schemas, reached by a bare path \
             — write `package::types::Message`: a package's own schemas are reached as \
             `package::...`, `parent::...` or `self::...`"
        );
        assert_eq!(
            (d.range.start.line, d.range.start.character, d.range.end.line),
            (0, 0, 0),
            "the `use` declaration"
        );
        assert_eq!(fix_of(d)["title"], "Write `package::types::Message`");
    }

    fn fix_of(d: &Diagnostic) -> &serde_json::Value {
        &d.data.as_ref().expect("data")[FIX_DATA]
    }

    /// Every form of a `use`: the error, and the fix makes it go away.
    #[test]
    fn every_form_is_an_error_and_its_fix_clears_it() {
        for header in [
            "use types::Message",
            "use types::Message as M",
            "use types",
            "use types::*",
            "use types::{Message, Kind}",
            "use api::common::Error",
        ] {
            let chat = format!("{header}\n\nstruct S {{\n    id: u64\n}}\n");
            let found = diagnostics_of(&package(&chat));
            let bare: Vec<_> = found.iter().filter(|d| is_bare(d)).collect();
            assert_eq!(bare.len(), 1, "`{header}`: {found:#?}");
            assert_eq!(found.len(), 1, "nothing else is said of `{header}`: {found:#?}");

            let repaired = fixed(&chat, bare[0]);
            assert_eq!(repaired, chat.replacen("use ", "use package::", 1), "`{header}`");
            let after = diagnostics_of(&package(&repaired));
            assert!(after.is_empty(), "`{header}` fixed: {after:#?}");
        }
    }

    #[test]
    fn a_bare_path_into_a_nested_directory_gets_the_fix_too() {
        let chat = "use api::common::Error\n\nstruct S {\n    e: Error\n}\n";
        let found = diagnostics_of(&package(chat));
        assert_eq!(fix_of(&found[0])["title"], "Write `package::api::common::Error`");
    }

    #[test]
    fn a_bare_path_is_an_error_without_a_manifest_too() {
        let files = vec![
            local("src/chat.ids", "use types::Message\n\nstruct S {\n    m: Message\n}\n"),
            local("src/types.ids", "struct Message {\n    text: string\n}\n"),
        ];
        let project = Project::new(&files);
        let found = project_diagnostics(&project, 0);
        assert_eq!(found.len(), 1, "{found:#?}");
        assert!(is_bare(&found[0]), "{found:#?}");
    }

    /// Core stops at the bare path: a name the schema doesn't declare is said
    /// once the path is written right.
    #[test]
    fn a_bare_path_to_a_missing_item_is_only_the_bare_error() {
        let chat = "use types::Nope\n\nstruct S {\n    id: u64\n}\n";
        let found = diagnostics_of(&package(chat));
        assert_eq!(found.len(), 1, "{found:#?}");
        assert!(is_bare(&found[0]), "{found:#?}");

        let after = diagnostics_of(&package(&fixed(chat, &found[0])));
        assert_eq!(after.len(), 1, "{after:#?}");
        assert_eq!(
            after[0].code,
            Some(NumberOrString::String(UNRESOLVED_IMPORT.to_string()))
        );
    }

    #[test]
    fn the_prefixes_a_dependency_and_std_are_not_bare() {
        for header in [
            "use package::types::Message",
            "use package::types::*",
            "use shared::models::Thing",
            "use std::http::Request",
        ] {
            let chat = format!("{header}\n\nstruct S {{\n    id: u64\n}}\n");
            let mut files = package(&chat);
            files.extend(crate::analysis::stdlib::files(&crate::analysis::stdlib::root()));
            let found = diagnostics_of(&files);
            assert!(
                !found.iter().any(is_bare),
                "`{header}` is not a bare path to an own schema: {found:#?}"
            );
        }
    }

    #[test]
    fn a_relative_path_is_not_bare() {
        let files = vec![
            local("config.idp", MANIFEST),
            local(
                "src/api/chat.ids",
                "use parent::common::Error\nuse self::inner::Deep\n\nstruct S {\n    e: Error\n    d: Deep\n}\n",
            ),
            local("src/api/common.ids", "struct Error {\n    code: u32\n}\n"),
            local("src/api/chat/inner.ids", "struct Deep {\n    n: u8\n}\n"),
        ];
        let project = Project::new(&files);
        let found = project_diagnostics(&project, 0);
        assert!(!found.iter().any(is_bare), "{found:#?}");
    }

    /// A typo reaches nothing: `import::unresolved`, with its "did you mean".
    #[test]
    fn a_path_that_reaches_nothing_is_unresolved_not_bare() {
        let chat = "use typse::Message\n\nstruct S {\n    id: u64\n}\n";
        let found = diagnostics_of(&package(chat));
        assert_eq!(found.len(), 1, "{found:#?}");
        assert_eq!(
            found[0].code,
            Some(NumberOrString::String(UNRESOLVED_IMPORT.to_string()))
        );
    }

    /// A dependency's own schemas are written against their own package: a
    /// bare path there is not this package's to report.
    #[test]
    fn a_dependencys_own_files_are_not_checked() {
        let mut files = package("struct S {\n    id: u64\n}\n");
        files.push(SourceFile::of_dependency(
            Url::parse("file:///shared/src/other.ids").unwrap(),
            "use models::Thing\n\nstruct Holder {\n    t: Thing\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "other".to_string()],
        ));
        let project = Project::new(&files);
        let doc = project.docs.len() - 1;
        let found = project_diagnostics(&project, doc);
        assert!(!found.iter().any(is_bare), "{found:#?}");
    }
}

/// Qualified references follow the Rust model (ComlineProject/language-server#124,
/// core#290): a name in scope is a declaration, what a `use` brings in or a
/// root; a whole-namespace `use` brings in only its own name; a full path from
/// a root needs no `use`. What the rule refuses is core's own error, with core's
/// fix, which `fix_actions` offers as a quick fix.
#[cfg(test)]
mod reference_tests {
    use super::*;
    use crate::analysis::source::SourceFile;
    use crate::test_support::project_diagnostics;
    use lsp_types::NumberOrString;

    const MANIFEST: &str = "congregation pkg\nspecification_version = 1\n\n\
        dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n";

    fn local(path: &str, text: &str) -> SourceFile {
        SourceFile::local(
            Url::parse(&format!("file:///pkg/{path}")).unwrap(),
            text.to_string(),
        )
    }

    /// The package: manifest, `types` (`User`, `Kind`), the directory
    /// `billing` (`api` with `Invoice`), `presets` (the `settings` `Quiet`), a
    /// `shared` dependency, and the file under test, `src/chat.ids`, first after
    /// the manifest.
    fn package(chat: &str) -> Vec<SourceFile> {
        vec![
            local("config.idp", MANIFEST),
            local("src/chat.ids", chat),
            local(
                "src/types.ids",
                "struct User {\n    id: u64\n}\n\nenum Kind {\n    A\n}\n",
            ),
            local(
                "src/presets.ids",
                "settings Quiet {\n    validators.allowed = true\n}\n",
            ),
            local(
                "src/billing/api.ids",
                "struct Invoice {\n    id: u64\n}\n",
            ),
            SourceFile::of_dependency(
                Url::parse("file:///shared/src/models.ids").unwrap(),
                "struct Thing {\n    id: u64\n}\n".to_string(),
                "shared",
                vec!["shared".to_string(), "models".to_string()],
            ),
        ]
    }

    fn of_chat(chat: &str) -> Vec<Diagnostic> {
        let files = package(chat);
        let project = Project::new(&files);
        let doc = project.index_of(&files[1].uri).expect("chat.ids parses");
        project_diagnostics(&project, doc)
    }

    fn codes(found: &[Diagnostic]) -> Vec<String> {
        found
            .iter()
            .filter_map(|d| match &d.code {
                Some(NumberOrString::String(code)) => Some(code.clone()),
                _ => None,
            })
            .collect()
    }

    /// `source` with the diagnostic's quick fix applied.
    fn fixed(source: &str, d: &Diagnostic) -> String {
        let fix = &d.data.as_ref().expect("a fix")[FIX_DATA];
        let mut edits: Vec<TextEdit> = serde_json::from_value(fix["edits"].clone()).unwrap();
        edits.sort_by_key(|e| std::cmp::Reverse((e.range.start.line, e.range.start.character)));
        edits.iter().fold(source.to_string(), |text, edit| {
            crate::test_support::apply_edit(&text, edit)
        })
    }

    fn title(d: &Diagnostic) -> String {
        d.data.as_ref().expect("a fix")[FIX_DATA]["title"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Every kind of name a schema can write of another, each as `q` and the
    /// name.
    fn using(q: &str) -> String {
        format!(
            "const N: u32 = {q}LIMIT\n\n\
             type Mine = {q}User\n\n\
             struct S {{\n    \
                 @validators = [{q}Short(min = 1)]\n    \
                 name: char[max {q}LIMIT]\n    \
                 @validators = [std::validators::StringBounds(min_chars = {q}LIMIT)]\n    \
                 title: {q}Title\n    \
                 count: {q}Count = 5\n    \
                 kind: {q}Kind = First\n    \
                 users: {q}User[max {q}LIMIT]\n\
             }}\n\n\
             protocol P {{\n    function get({q}User) -> {q}User ! {q}Failed;\n}}\n"
        )
    }

    /// A schema that doesn't parse right now, or whose dependency isn't
    /// fetched, may declare any name: nothing is wrong with one it is asked
    /// for, however a `use` brings it in.
    #[test]
    fn names_of_a_schema_that_can_t_be_read_get_the_benefit_of_the_doubt() {
        const READABLE: &str = "struct User {\n    id: u64\n}\n\nconst LIMIT: u32 = 20\n\n\
            error Failed {\n    message = \"no\"\n}\n\n\
            validator Short for string {\n    min: u32\n    validate {\n        \
            assert(value.length >= params.min, \"x\")\n    }\n}\n\n\
            type Title = char[max 40]\ntype Count = u32\n\nenum Kind {\n    First\n}\n";
        const NAMES: [&str; 7] = ["User", "LIMIT", "Failed", "Short", "Title", "Count", "Kind"];

        let shown = |path: &str, other: Option<&str>, chat: &str| {
            let mut files = vec![
                local(
                    "config.idp",
                    "congregation pkg\nspecification_version = 1\n\n\
                     dependencies = {\n    far = {\n        version = \"1.0.0\"\n        \
                     uri = \"https://example.test/far\"\n        commit = \"abc\"\n    }\n}\n",
                ),
                local("src/chat.ids", chat),
            ];
            files.extend(other.map(|text| local("src/other.ids", text)));
            files.extend(crate::analysis::stdlib::files(
                &crate::analysis::stdlib::root(),
            ));
            let project = Project::new(&files);
            let doc = project.index_of(&files[1].uri).expect("chat.ids parses");
            let mut found = project_diagnostics(&project, doc);
            // That it isn't fetched is said of the `use`.
            found.retain(|d| d.severity != Some(DiagnosticSeverity::INFORMATION));
            assert!(found.is_empty(), "{path}, {other:?}\n{chat}\n{found:?}");
        };
        for (path, other) in [
            ("package::other", Some(READABLE)),
            (
                "package::other",
                Some("struct User {\n    id: u64\n\nconst LIMIT: u32 =\n"),
            ),
            ("far::other", None),
        ] {
            let each = |alias: &dyn Fn(&str) -> String| -> String {
                let lines = NAMES.map(|name| format!("use {path}::{name}{}\n", alias(name)));
                lines.concat()
            };
            let list = NAMES.join(", ");
            for (uses, q) in [
                (format!("use {path}\n"), "other::"),
                (format!("use {path} as o\n"), "o::"),
                (format!("use {path}::*\n"), ""),
                (format!("use {path}::{{{list}}}\n"), ""),
                (each(&|_| String::new()), ""),
                (each(&|name| format!(" as My{name}")), "My"),
                (String::new(), &*format!("{path}::")),
            ] {
                shown(path, other, &format!("{uses}\n{}", using(q)));
            }
        }
    }

    /// The scope rule says what is wrong with a name that isn't in scope, and
    /// validation what is wrong with one that is: never both.
    #[test]
    fn a_throw_of_what_is_no_error_is_reported_once() {
        for (uses, thrown, code) in [
            ("", "Nope", "reference::not-in-scope"),
            ("", "nope::Failed", "reference::qualifier-not-in-scope"),
            ("use package::types\n\n", "types::Nope", "reference::not-in-scope"),
            ("use package::types\n\n", "types::User", "validation::throw-not-an-error"),
            ("use package::presets::Quiet\n\n", "Quiet", "validation::unresolved-throw"),
        ] {
            let found = of_chat(&format!(
                "{uses}protocol P {{\n    function get() -> u64 ! {thrown};\n}}\n"
            ));
            assert_eq!(codes(&found), vec![code], "{thrown}: {found:?}");
        }
    }

    #[test]
    fn the_codes_are_the_ones_core_exports() {
        use comline_core::schema::ir::compiler::references::{
            DEFINED_TWICE, NOT_IN_SCOPE, QUALIFIER_NOT_IN_SCOPE,
        };
        assert_eq!(NOT_IN_SCOPE.id, "reference::not-in-scope");
        assert_eq!(QUALIFIER_NOT_IN_SCOPE.id, "reference::qualifier-not-in-scope");
        assert_eq!(DEFINED_TWICE.id, "reference::defined-twice");
    }

    #[test]
    fn a_full_path_from_a_root_needs_no_use() {
        for chat in [
            "struct S {\n    u: package::types::User\n}\n",
            "struct S {\n    i: package::billing::api::Invoice\n}\n",
            "struct S {\n    t: shared::models::Thing\n}\n",
        ] {
            let found = of_chat(chat);
            assert!(found.is_empty(), "{chat}: {found:#?}");
        }
    }

    #[test]
    fn a_full_path_into_std_needs_no_use() {
        let mut files = package("struct S {\n    r: std::http::Request\n}\n");
        files.extend(crate::analysis::stdlib::files(
            &crate::analysis::stdlib::root(),
        ));
        let project = Project::new(&files);
        let found = project_diagnostics(&project, project.index_of(&files[1].uri).unwrap());
        assert!(found.is_empty(), "{found:#?}");
    }

    #[test]
    fn a_path_goes_down_from_a_name_in_scope_and_through_an_alias() {
        for chat in [
            "use package::types\n\nstruct S {\n    u: types::User\n}\n",
            "use package::billing\n\nstruct S {\n    i: billing::api::Invoice\n}\n",
            "use package::billing::api\n\nstruct S {\n    i: api::Invoice\n}\n",
            "use package::billing::api as b\n\nstruct S {\n    i: b::Invoice\n}\n",
            "use package::types::User\n\nstruct S {\n    u: User\n}\n",
            "use package::types::*\n\nstruct S {\n    u: User\n    k: Kind\n}\n",
            "use shared\n\nstruct S {\n    t: shared::models::Thing\n}\n",
        ] {
            let found = of_chat(chat);
            assert!(found.is_empty(), "{chat}: {found:#?}");
        }
    }

    #[test]
    fn a_bare_name_after_only_a_whole_namespace_use_is_not_in_scope() {
        let chat = "use package::types\n\nstruct S {\n    u: User\n}\n";
        let found = of_chat(chat);
        assert_eq!(codes(&found), ["reference::not-in-scope"], "{found:#?}");
        assert_eq!(
            found[0].message,
            "'User' is not in scope — 'User' is declared in `package::types`: add \
             `use package::types::User`, or write `types::User`"
        );
        assert_eq!(title(&found[0]), "Add `use package::types::User`");
    }

    #[test]
    fn a_qualified_name_after_an_item_use_is_refused_and_the_fix_writes_the_bare_name() {
        let chat = "use package::types::User\n\nstruct S {\n    u: types::User\n}\n";
        let found = of_chat(chat);
        assert_eq!(codes(&found), ["reference::qualifier-not-in-scope"], "{found:#?}");
        assert_eq!(found[0].severity, Some(DiagnosticSeverity::ERROR));
        assert!(found[0].message.starts_with("'types' is not in scope, in `types::User`"));
        assert_eq!(title(&found[0]), "Write `User`");
        let repaired = fixed(chat, &found[0]);
        assert_eq!(
            repaired,
            "use package::types::User\n\nstruct S {\n    u: User\n}\n"
        );
        assert!(of_chat(&repaired).is_empty());
    }

    #[test]
    fn after_an_alias_the_namespace_s_own_name_is_refused() {
        let chat = "use package::types as t\n\nstruct S {\n    u: types::User\n    v: t::User\n}\n";
        let found = of_chat(chat);
        assert_eq!(codes(&found), ["reference::qualifier-not-in-scope"], "{found:#?}");
        assert_eq!(title(&found[0]), "Write `t::User`");
        let repaired = fixed(chat, &found[0]);
        assert!(of_chat(&repaired).is_empty(), "{repaired}");
    }

    #[test]
    fn a_qualifier_that_matches_nothing_is_refused_without_a_fix() {
        let found = of_chat("struct S {\n    u: nothing::User\n}\n");
        assert_eq!(codes(&found), ["reference::qualifier-not-in-scope"], "{found:#?}");
        assert!(found[0].data.is_none(), "nothing declares it: {found:#?}");
    }

    #[test]
    fn a_name_declared_nowhere_is_not_in_scope_and_not_also_an_unknown_type() {
        let found = of_chat("struct S {\n    u: Nope\n}\n");
        assert_eq!(codes(&found), ["reference::not-in-scope"], "{found:#?}");
        assert!(found[0].message.starts_with("'Nope' is not in scope"), "{found:#?}");
        assert!(found[0].data.is_none(), "no fix where nothing declares it");
    }

    #[test]
    fn a_namespace_is_no_type() {
        let found = of_chat("use package::types\n\nstruct S {\n    u: types\n}\n");
        assert_eq!(codes(&found), ["reference::not-in-scope"], "{found:#?}");
        assert!(
            found[0].message.starts_with("'types' is a namespace, not a type"),
            "{found:#?}"
        );
    }

    #[test]
    fn a_name_defined_twice_is_refused_and_the_fix_imports_it_under_an_alias() {
        let chat = "use package::types::User\n\nstruct User {\n    id: u64\n}\n";
        let found = of_chat(chat);
        assert_eq!(codes(&found), ["reference::defined-twice"], "{found:#?}");
        assert_eq!(title(&found[0]), "Import `User` as `TypesUser`");
        let repaired = fixed(chat, &found[0]);
        assert_eq!(
            repaired,
            "use package::types::User as TypesUser\n\nstruct User {\n    id: u64\n}\n"
        );
        assert!(of_chat(&repaired).is_empty(), "{repaired}");

        // Two `use`s that bring in the same name.
        let found = of_chat("use package::types::User\nuse shared::models::Thing as User\n");
        assert_eq!(codes(&found), ["reference::defined-twice"], "{found:#?}");
    }

    #[test]
    fn a_full_path_is_judged_like_a_written_name() {
        // A path into a schema that doesn't declare the name is unknown, as
        // any other name nothing declares.
        let found = of_chat("struct S {\n    u: package::types::Nope\n}\n");
        assert_eq!(codes(&found).len(), 1, "{found:#?}");
    }
}

/// Named connection sets (ComlineProject/language-server#128, core#300): core's
/// `connection::*` findings, each in the file it is about and at the name it
/// is about, and the `connections` table's in `config.idp`.
#[cfg(test)]
mod connection_set_tests {
    use super::*;
    use crate::analysis::source::SourceFile;
    use crate::test_support::project_diagnostics;
    use lsp_types::NumberOrString;

    const HEADER: &str = "congregation app\nspecification_version = 1\n";

    fn manifest(extra: &str) -> SourceFile {
        SourceFile::local(
            Url::parse("file:///pkg/config.idp").unwrap(),
            format!("{HEADER}{extra}"),
        )
    }

    fn schema(name: &str, text: &str) -> SourceFile {
        SourceFile::local(
            Url::parse(&format!("file:///pkg/src/{name}.ids")).unwrap(),
            text.to_string(),
        )
    }

    const OPS: &str = "@connection = admin\nprotocol Ops {\n    function restart();\n}\n";
    const HEALTH: &str =
        "@connection = [admin, public]\nprotocol Health {\n    function ping();\n}\n";

    /// What `file` of the package says: each diagnostic's code, its message
    /// and where it starts and ends (line, character).
    fn said(
        files: &[SourceFile],
        file: &str,
    ) -> Vec<(String, String, (u32, u32), (u32, u32))> {
        let project = Project::new(files);
        let uri = Url::parse(&format!("file:///pkg/src/{file}.ids")).unwrap();
        let doc = project.index_of(&uri).expect("the file parses");
        project_diagnostics(&project, doc)
            .into_iter()
            .filter_map(|d| match d.code {
                Some(NumberOrString::String(code)) => Some((
                    code,
                    d.message,
                    (d.range.start.line, d.range.start.character),
                    (d.range.end.line, d.range.end.character),
                )),
                _ => None,
            })
            .collect()
    }

    /// Only the connection-set findings of [`said`], and the annotation-value
    /// error, which is the one `@connection` shares with every annotation.
    fn sets_said(
        files: &[SourceFile],
        file: &str,
    ) -> Vec<(String, String, (u32, u32), (u32, u32))> {
        said(files, file)
            .into_iter()
            .filter(|(code, ..)| {
                // The ones core's set checks give, not the generation
                // check's (`connection::serve`) beside them.
                const SET_CODES: [&str; 10] = [
                    "connection::unassigned",
                    "connection::not-on-a-connection",
                    "connection::bad-set-name",
                    "connection::name-taken",
                    "connection::unsupported-wire",
                    "connection::wire-mismatch",
                    "connection::unknown-set",
                    "connection::duplicate-set",
                    "connection::empty-list",
                    "validation::annotation-value-mismatch",
                ];
                SET_CODES.contains(&code.as_str())
            })
            .collect()
    }

    #[test]
    fn a_package_whose_sets_are_sound_has_nothing_to_say() {
        let files = [
            manifest("wire = { handshake = \"comline.handshake@2\" }\n"),
            schema("ops", OPS),
            schema("health", HEALTH),
        ];
        assert_eq!(sets_said(&files, "ops"), vec![]);
        assert_eq!(sets_said(&files, "health"), vec![]);
    }

    #[test]
    fn a_package_that_never_writes_one_is_as_before() {
        let files = [
            manifest(""),
            schema("ops", "protocol Ops {\n    function restart();\n}\n"),
        ];
        assert_eq!(sets_said(&files, "ops"), vec![]);
    }

    #[test]
    fn a_protocol_left_out_is_at_its_name_and_only_in_its_own_file() {
        let left = "protocol Left {\n    function out();\n}\n";
        let files = [
            manifest("wire = { handshake = \"comline.handshake@2\" }\n"),
            schema("ops", OPS),
            schema("left", left),
        ];
        let found = sets_said(&files, "left");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "connection::unassigned");
        assert_eq!((found[0].2, found[0].3), ((0, 9), (0, 13)), "on `Left`");
        assert_eq!(sets_said(&files, "ops"), vec![]);
    }

    #[test]
    fn a_name_that_is_not_snake_case_is_underlined_where_it_is_written() {
        let ops = "@connection = Admin\nprotocol Ops {\n    function restart();\n}\n";
        let files = [manifest("wire = { handshake = \"comline.handshake@2\" }\n"), schema("ops", ops)];
        let found = sets_said(&files, "ops");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "connection::bad-set-name");
        assert_eq!((found[0].2, found[0].3), ((0, 14), (0, 19)), "on `Admin`");
    }

    #[test]
    fn a_name_in_a_list_is_underlined_at_the_name() {
        let ops = "@connection = [admin, Public]\nprotocol Ops {\n    function restart();\n}\n";
        let files = [manifest("wire = { handshake = \"comline.handshake@2\" }\n"), schema("ops", ops)];
        let found = sets_said(&files, "ops");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "connection::bad-set-name");
        assert_eq!((found[0].2, found[0].3), ((0, 22), (0, 28)), "on `Public`");
    }

    #[test]
    fn an_empty_list_and_a_repeated_name_are_each_reported() {
        let empty = "@connection = []\nprotocol Ops {\n    function restart();\n}\n";
        let files = [manifest("wire = { handshake = \"comline.handshake@2\" }\n"), schema("ops", empty)];
        let found = sets_said(&files, "ops");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "connection::empty-list");

        let twice = "@connection = [admin, admin]\nprotocol Ops {\n    function restart();\n}\n";
        let files = [manifest("wire = { handshake = \"comline.handshake@2\" }\n"), schema("ops", twice)];
        let found = sets_said(&files, "ops");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "connection::duplicate-set");
    }

    #[test]
    fn a_quoted_name_is_the_annotation_value_error_and_says_to_drop_the_quotes() {
        let quoted = "@connection = \"admin\"\nprotocol Ops {\n    function restart();\n}\n";
        let files = [manifest("wire = { handshake = \"comline.handshake@2\" }\n"), schema("ops", quoted)];
        let found = sets_said(&files, "ops");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "validation::annotation-value-mismatch");
        assert!(found[0].1.contains("drop the quotes"), "{found:?}");
        assert_eq!((found[0].2).0, 0, "on the annotation's line");
    }

    #[test]
    fn a_handshake_that_cannot_have_sets_is_said_with_the_part_that_is_wrong() {
        let files = [manifest("wire = { handshake = \"comline.handshake@1\" }\n"), schema("ops", OPS)];
        let found = sets_said(&files, "ops");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "connection::unsupported-wire");
        assert!(found[0].1.contains("handshake `comline.handshake@1`"), "{found:?}");
        assert!(found[0].1.contains("whole_schema"), "{found:?}");
        // At the set's name.
        assert_eq!((found[0].2, found[0].3), ((0, 14), (0, 19)), "on `admin`");
    }

    #[test]
    fn a_protocol_on_no_connection_cannot_be_in_a_set() {
        let ops = "@connection = admin\n@envelope = \"comline.call@1\"\nprotocol Ops {\n    function restart();\n}\n";
        let files = [
            manifest(
                "wire = { handshake = \"comline.handshake@2\" }\nsettings = { annotations = { envelope = { allowed = true } } }\n",
            ),
            schema("ops", ops),
        ];
        let found = sets_said(&files, "ops");
        let codes: Vec<&str> = found.iter().map(|f| f.0.as_str()).collect();
        assert!(codes.contains(&"connection::not-on-a-connection"), "{found:?}");
        let on_none = found
            .iter()
            .find(|f| f.0 == "connection::not-on-a-connection")
            .unwrap();
        assert_eq!((on_none.2, on_none.3), ((2, 9), (2, 12)), "on `Ops`");
    }

    #[test]
    fn a_set_named_like_a_schema_of_the_package_is_name_taken() {
        let files = [
            manifest("wire = { handshake = \"comline.handshake@2\" }\n"),
            schema("ops", "@connection = shop\nprotocol Ops {\n    function restart();\n}\n"),
            schema("shop_connection", "struct Item {\n    id: u32\n}\n"),
        ];
        let found = sets_said(&files, "ops");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "connection::name-taken");
        assert!(found[0].1.contains("the schema `shop_connection`"), "{found:?}");
    }

    #[test]
    fn a_member_that_disagrees_with_its_sets_handshake_is_a_mismatch_at_the_protocol() {
        // `exchange` is on the wire, so both ends must agree on it.
        let ops = "@connection = admin\n\
                   @handshake = { name = \"comline.handshake@2\", exchange = \"symmetric\" }\n\
                   protocol Ops {\n    function restart();\n}\n";
        let config = "wire = { handshake = { name = \"comline.handshake@2\" exchange = \"offer\" } }\n";
        let files = [manifest(config), schema("ops", ops)];
        let found = sets_said(&files, "ops");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "connection::wire-mismatch");
        assert_eq!((found[0].2, found[0].3), ((2, 9), (2, 12)), "on `Ops`");
    }

    #[test]
    fn a_file_that_does_not_parse_silences_the_package_not_the_others() {
        // `ops` is mid-edit, so what it holds of `@connection` is unknown: no
        // finding about the sets may be made on what the others show.
        let broken = "@connection = admin\nprotocol Ops {\n    function restart(\n";
        let files = [
            manifest("wire = { handshake = \"comline.handshake@2\" }\n"),
            schema("ops", broken),
            schema("left", "protocol Left {\n    function out();\n}\n"),
        ];
        assert_eq!(sets_said(&files, "left"), vec![]);
    }

    #[test]
    fn a_dependency_is_not_judged_by_this_packages_sets() {
        let dependency = SourceFile::of_dependency(
            Url::parse("file:///shared/src/models.ids").unwrap(),
            "protocol Shared {\n    function ping();\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "models".to_string()],
        );
        let files = [
            manifest("wire = { handshake = \"comline.handshake@2\" }\n"),
            schema("ops", OPS),
            dependency,
        ];
        let project = Project::new(&files);
        let doc = project
            .docs
            .iter()
            .position(|d| d.dependency.is_some())
            .expect("the dependency parses");
        assert_eq!(
            project_diagnostics(&project, doc)
                .into_iter()
                .filter(|d| matches!(&d.code, Some(NumberOrString::String(c)) if c.starts_with("connection::") && c != "connection::serve"))
                .count(),
            0
        );
    }

    #[test]
    fn a_forbidden_annotation_is_the_settings_error() {
        let config = "wire = { handshake = \"comline.handshake@2\" }\n\
                      settings = { annotations = { connection = { allowed = false } } }\n";
        let files = [manifest(config), schema("ops", OPS)];
        let found = said(&files, "ops");
        assert!(
            found
                .iter()
                .any(|(code, message, ..)| code == "settings::forbidden" && message.contains("connection")),
            "{found:?}"
        );
    }

    /// The findings about `config.idp`: an entry of the table for a set that
    /// no protocol is in, at its name.
    #[test]
    fn a_table_entry_for_a_set_nobody_is_in_is_reported_in_the_manifest() {
        let config = "wire = { handshake = \"comline.handshake@2\" }\nconnections = {\n    reports = { wire = { envelope = \"comline.call@3\" } }\n}\n";
        let files = [manifest(config), schema("ops", OPS)];
        let project = Project::new(&files);
        let text = format!("{HEADER}{config}");
        let found = manifest_diagnostics_of(&project, &text);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "connection::unknown-set");
        let at = text.find("reports").unwrap();
        assert_eq!(
            found[0].1,
            crate::util::byte_range_to_lsp_range(&text, at, at + "reports".len()),
            "on the entry's name"
        );
    }

    #[test]
    fn a_table_entry_for_a_set_that_is_used_is_fine() {
        let config = "wire = { handshake = \"comline.handshake@2\" }\nconnections = {\n    admin = { wire = { envelope = \"comline.call@3\" } }\n}\n";
        let files = [manifest(config), schema("ops", OPS)];
        let project = Project::new(&files);
        let text = format!("{HEADER}{config}");
        assert_eq!(manifest_diagnostics_of(&project, &text), vec![]);
        assert_eq!(sets_said(&files, "ops"), vec![]);
    }

    fn manifest_diagnostics_of(
        project: &Project,
        text: &str,
    ) -> Vec<(String, lsp_types::Range)> {
        crate::analysis::connections::manifest_diagnostics(project, text)
            .into_iter()
            .filter_map(|d| match d.code {
                Some(NumberOrString::String(code)) => Some((code, d.range)),
                _ => None,
            })
            .collect()
    }
}
