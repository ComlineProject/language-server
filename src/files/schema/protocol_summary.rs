//! Hover on a protocol's name, or on its `@envelope` or `@handshake`: what it
//! resolves to on the wire, where each choice came from, and which
//! guarantees it keeps. The same summary as `comline inspect`, from the same
//! model (`comline_core::inspect`).
//!
//! It needs the package compiled, as `comline inspect` does: the package's
//! `wire` defaults and the wire entries it can see all count.
//! The package is compiled from disk, with nothing fetched, so it shows the
//! last saved state; a package that doesn't compile that way shows nothing.
//!
//! The saved state is not the buffer's: an unsaved `@handshake = "none"`, or
//! a removed `@unverified`, changes what is guaranteed and the saved build
//! doesn't know. So when any open file the build reads (a schema of the
//! package, or its `config.idp`) differs from disk, the whole summary (the
//! wire choices and the guarantees) is left out and a line says why - never
//! a guarantee claimed from a stale view (see [`markdown_unsaved`]).

use std::panic::{self, AssertUnwindSafe};
use std::path::Path;

use comline_core::inspect::{self, Acceptance, ChainMarker, ChainRow, ProtocolSummary, Source};
use comline_core::schema::idl::annotations::{self, HandshakeValue};
use comline_core::schema::idl::grammar::{Declaration, Document};
use comline_core::schema::ir::unverified::chain::text::MAX_SHOWN;
use lsp_types::{Hover, HoverContents, MarkedString, Position, Url};

use crate::text::{position_to_offset, word_range_at};

/// The protocol a hover at `offset` is about: its name, or an `@envelope` /
/// `@handshake` written on it. `word` is the word under the cursor and
/// `annotation_key` whether an `@` precedes it.
pub fn target(
    document: &Document,
    source: &str,
    offset: usize,
    word: &str,
    annotation_key: bool,
) -> Option<String> {
    for declaration in &document.0 {
        let Declaration::Protocol(protocol) = &declaration.value else {
            continue;
        };
        let (start, end) = declaration.span;
        if offset < start || offset > end {
            continue;
        }
        if annotation_key {
            if matches!(word, "envelope" | "handshake")
                && protocol
                    .annotations()
                    .iter()
                    .any(|a| a.key.as_str() == word)
            {
                return Some(protocol.name());
            }
            return None;
        }
        // The name itself, not a function or type of the same name inside.
        let before = source[start..offset.min(source.len())]
            .trim_end_matches(|c: char| c.is_alphanumeric() || c == '_')
            .trim_end();
        if word == protocol.name() && before.ends_with("protocol") {
            return Some(protocol.name());
        }
    }
    None
}

/// The summary of protocol `name` in schema `schema` (`api`), from the
/// package at `package_dir` compiled from disk.
pub fn summary(package_dir: &Path, schema: &str, name: &str) -> Option<ProtocolSummary> {
    let compiled = panic::catch_unwind(AssertUnwindSafe(|| {
        comline_core::package::build::compile_package_without_fetching(package_dir)
    }));
    let Ok(Ok(context)) = compiled else {
        return None;
    };
    inspect::protocol(&context, schema, name)
}

/// The summary as markdown: the choices, then a table of guarantees, then
/// the chains behind the ones given up.
pub fn markdown(p: &ProtocolSummary) -> String {
    let mut out = choices(p);
    out.push_str(&guarantees(p));
    out.push_str(&through(p));
    out
}

/// The summary for a package whose view differs from disk: only
/// [`UNSAVED_NOTE`]. The summary is of the saved build, so neither its wire
/// choices nor its guarantees are the buffer's to claim.
pub fn markdown_unsaved() -> String {
    format!("*{UNSAVED_NOTE}*\n")
}

/// What the hover says in place of the summary.
pub const UNSAVED_NOTE: &str = "The open file has unsaved changes. \
    Save to see this protocol's wire choices and guarantees, \
    which come from the saved build.";

/// The choices: what the protocol speaks, and where each came from.
fn choices(p: &ProtocolSummary) -> String {
    let mut out = String::from("**On the wire**\n\n| | | from |\n|---|---|---|\n");
    for (key, choice) in [
        ("format", &p.format),
        ("envelope", &p.envelope),
        ("handshake", &p.handshake),
    ] {
        let mut value = format!("`{}`", choice.value);
        if !choice.params.is_empty() {
            let params: Vec<String> = choice
                .params
                .iter()
                .map(|(k, v)| format!("{k} = {v}"))
                .collect();
            value.push_str(&format!(" ({})", params.join(", ")));
        }
        let from = match choice.source {
            Source::Annotation => format!("`@{key}`"),
            Source::PackageDefault => format!("config.idp `wire.{key}`"),
            Source::CoreDefault => "core's default".to_string(),
            // Whichever envelope writes its payloads as JSON, by its facts.
            Source::Envelope => format!("implied by `{}`", p.envelope.value),
        };
        out.push_str(&format!("| {key} | {value} | {from} |\n"));
    }

    // A handshake that takes parameters: every one, as it's in effect.
    let handshake = HandshakeValue::with(
        &p.handshake.value,
        p.handshake
            .params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str())),
    );
    let params = annotations::handshake_params(&handshake.name);
    if !params.is_empty() {
        out.push_str(&format!(
            "\n**`{}`'s parameters**\n\n| parameter | value | |\n|---|---|---|\n",
            handshake.name
        ));
        for param in params {
            let value = handshake.param(param.key).unwrap_or_default();
            let mut notes = vec![];
            if !handshake.params.contains_key(param.key) {
                notes.push("default");
            }
            notes.push(if param.wire {
                "wire: both ends must agree"
            } else {
                "policy: each end applies its own"
            });
            out.push_str(&format!(
                "| `{}` | `{value}` | {} |\n",
                param.key,
                notes.join("; ")
            ));
        }
    }
    // Core's defaults moved (runtime#15): a package released before that and
    // taking them now gets them frozen in, a wire change.
    let takes_new_default = (p.envelope.source == Source::CoreDefault
        && p.envelope.value == annotations::DEFAULT_ENVELOPE)
        || (p.handshake.source == Source::CoreDefault
            && p.handshake.value == annotations::DEFAULT_HANDSHAKE);
    if takes_new_default {
        out.push_str(&format!(
            "\n*Core's defaults are `{}` and `{}` since `comline.handshake@2`. A package released before then, taking them, \
             takes a breaking bump (minor in 0.x) on its next release. Stating `wire.envelope = \"{}\"` keeps the old wire.*\n",
            annotations::DEFAULT_ENVELOPE,
            annotations::DEFAULT_HANDSHAKE,
            annotations::IMPLICIT_ENVELOPE,
        ));
    }

    out
}

/// The table of guarantees, and the `@unverified` reason behind it.
fn guarantees(p: &ProtocolSummary) -> String {
    let mut out = String::new();
    out.push_str("\n**Guarantees**\n\n| guarantee | | why | accepted |\n|---|---|---|---|\n");
    for row in &p.guarantees {
        let state = if row.held { "held" } else { "**given up**" };
        let why = row.causes.join("; ");
        let accepted = match &row.acceptance {
            Acceptance::NotNeeded => String::new(),
            Acceptance::Unknown => "by each consumer".to_string(),
            Acceptance::Accepted(by) => format!("by {by}"),
            Acceptance::NotAccepted => "**not accepted**".to_string(),
        };
        out.push_str(&format!(
            "| {} | {state} | {} | {accepted} |\n",
            row.guarantee.describe(),
            cell(&why)
        ));
    }
    if let Some(reason) = p.guarantees.iter().find_map(|g| g.reason.as_deref()) {
        out.push_str(&format!("\n`@unverified`: \"{}\"\n", reason));
    }
    out
}

/// Under the table, for each given-up guarantee with chains (core#314): the
/// hops of each chain, outward from the consumer, and the state of each
/// package on it, worded as core words a diagnostic's note; a chain with no
/// hop is the state of its package and where it ends. Nothing for a summary
/// read back from the store, which keeps no chains, or one that gives nothing
/// up.
fn through(p: &ProtocolSummary) -> String {
    let mut out = String::new();
    let mut heading = false;
    for row in p.guarantees.iter().filter(|row| !row.held) {
        // Every chain, the ones with no hop too (a handshake the protocol's
        // own package sets): its package's acknowledgement and reason, then
        // where it ends.
        let chains: Vec<&ChainRow> = row.chains.iter().flatten().collect();
        if chains.is_empty() {
            continue;
        }
        if !heading {
            out.push_str("\n**Through**\n");
            heading = true;
        }
        let total = chains.len();
        let counted = if total == 1 {
            String::new()
        } else {
            let unacknowledged = chains
                .iter()
                .filter(|chain| {
                    chain
                        .packages
                        .first()
                        .is_some_and(|p| p.asked && p.acknowledged_by.is_empty())
                })
                .count();
            let built = chains[0]
                .packages
                .first()
                .map(|p| p.package.as_str())
                .unwrap_or_default();
            if unacknowledged == 0 {
                format!(", all acknowledged in `{built}`")
            } else {
                format!(", {unacknowledged} not acknowledged in `{built}`")
            }
        };
        out.push_str(&format!(
            "\n*{}*, through {total} {}{counted}:\n\n",
            row.guarantee.describe(),
            if total == 1 { "chain" } else { "chains" },
        ));
        for (index, chain) in chains.iter().take(MAX_SHOWN).enumerate() {
            let from = chain
                .from
                .iter()
                .map(|entry| format!("`{entry}`"))
                .collect::<Vec<_>>()
                .join(", ");
            if from.is_empty() {
                out.push_str(&format!("{}.\n", index + 1));
            } else {
                out.push_str(&format!("{}. from {from}\n", index + 1));
            }
            for line in chain_lines(chain) {
                out.push_str(&format!("   - {}\n", cell(&line)));
            }
        }
        if total > MAX_SHOWN {
            out.push_str(&format!("\nand {} more\n", total - MAX_SHOWN));
        }
    }
    out
}

/// One line for each hop of the chain, with the state of each package on the
/// last hop of its own; a hop is in the package its text starts with
/// (`c::api::Order.blob`). The words are the ones of core's `chain/text.rs`,
/// which renders the chains of a build and not the rows `inspect` makes of
/// them.
fn chain_lines(chain: &ChainRow) -> Vec<String> {
    let package_of = |hop: &str| {
        chain.packages.iter().position(|p| {
            hop.strip_prefix(p.package.as_str())
                .is_some_and(|rest| rest.starts_with("::"))
        })
    };
    let mut lines = vec![];
    for (index, hop) in chain.hops.iter().enumerate() {
        let package = package_of(hop);
        let last_of_package = chain
            .hops
            .get(index + 1)
            .is_none_or(|next| package_of(next) != package);
        lines.push(match package.filter(|_| last_of_package) {
            Some(package) => format!("`{hop}` — {}", package_state(chain, package)),
            None => format!("`{hop}`"),
        });
    }
    // A package on the chain that no hop is in.
    for index in 0..chain.packages.len() {
        if !chain.hops.iter().any(|hop| package_of(hop) == Some(index)) {
            lines.push(package_state(chain, index));
        }
    }
    if !chain.packages.iter().any(|p| p.origin) {
        lines.push(format!("ends at: {}", cause(chain)));
    }
    lines
}

/// Where a chain ends, in words.
fn cause(chain: &ChainRow) -> String {
    let cause = &chain.cause;
    match (cause.kind.as_str(), &cause.ty, &cause.detail) {
        (_, _, Some(detail)) => detail.clone(),
        ("unbounded_depth", Some(ty), None) => {
            format!("`{ty}` can contain itself, with no depth limit")
        }
        (_, Some(ty), None) => format!("`{ty}` has no maximum"),
        (kind, None, None) => kind.to_string(),
    }
}

/// What one package says about a chain.
fn package_state(chain: &ChainRow, index: usize) -> String {
    let package = &chain.packages[index];
    let name = format!("`{}`", package.package);
    let acks = package
        .acknowledged_by
        .iter()
        .map(|marker| format!("{}: \"{}\"", marker_site(marker), marker.reason))
        .collect::<Vec<_>>()
        .join("; ");
    if package.origin {
        let head = format!("{name} (origin): {}", cause(chain));
        return match (package.asked, acks.is_empty()) {
            (true, true) => format!("{head}; NOT acknowledged"),
            (true, false) => format!("{head}; acknowledged by {acks}"),
            (false, true) => head,
            (false, false) => format!("{head}; {acks}"),
        };
    }
    match (package.asked, acks.is_empty()) {
        (true, true) => format!("{name}: NOT acknowledged"),
        (true, false) => format!("{name}: acknowledged by {acks}"),
        (false, true) => format!("{name}: not asked"),
        (false, false) => format!("{name}: not asked; marker on {acks}"),
    }
}

/// Where a marker sits, in words: `field `data` of `Upload``.
fn marker_site(marker: &ChainMarker) -> String {
    let path = &marker.path;
    match marker.scope.as_str() {
        "package" => "the package's `unverified`".to_string(),
        "protocol" => format!("protocol `{path}`"),
        "function" => format!("function `{path}`"),
        "argument" => match path.split_once('(') {
            Some((function, rest)) => {
                format!("argument `{}` of `{function}`", rest.trim_end_matches(')'))
            }
            None => format!("argument `{path}`"),
        },
        "field" => match path.rsplit_once('.') {
            Some((ty, field)) => format!("field `{field}` of `{ty}`"),
            None => format!("field `{path}`"),
        },
        _ => format!("type `{path}`"),
    }
}

/// `hover` with the summary added, when the cursor at `position` in
/// `source` (the file at `uri`) is on a protocol's name or on its `@envelope`
/// or `@handshake`, and the package compiles. Otherwise `hover` unchanged.
///
/// `unsaved` says whether the package's view differs from disk (see
/// [`unsaved_in_package`]); it is asked only when there is a summary to
/// show. When it does, the summary is replaced by [`UNSAVED_NOTE`].
pub fn extend(
    hover: Option<Hover>,
    source: &str,
    uri: &Url,
    position: Position,
    unsaved: impl FnOnce() -> bool,
) -> Option<Hover> {
    let Some(summary) = (|| {
        let offset = position_to_offset(source, position)?;
        let (start, end) = word_range_at(source, offset)?;
        let word = &source[start..end];
        let annotation_key = source[..start].ends_with('@');
        let document = crate::parser::parse_document(source)?;
        let name = target(&document, source, offset, word, annotation_key)?;
        let package_dir = package_dir(uri)?;
        let schema = crate::project::imports::namespace_of(uri).join("::");
        summary(&package_dir, &schema, &name)
    })() else {
        return hover;
    };
    let summary = MarkedString::from_markdown(if unsaved() {
        markdown_unsaved()
    } else {
        markdown(&summary)
    });
    let mut parts = match hover {
        None => vec![],
        Some(Hover {
            contents: HoverContents::Array(parts),
            ..
        }) => parts,
        Some(Hover {
            contents: HoverContents::Scalar(part),
            ..
        }) => vec![part],
        Some(Hover {
            contents: HoverContents::Markup(markup),
            ..
        }) => vec![MarkedString::from_markdown(markup.value)],
    };
    parts.push(summary);
    Some(crate::markup::hover(parts))
}

/// The package directory a schema file at `uri` belongs to: the parent of
/// its `src/`. None in the browser, where nothing is on disk.
#[cfg(not(target_arch = "wasm32"))]
fn package_dir(uri: &Url) -> Option<std::path::PathBuf> {
    let path = uri.to_file_path().ok()?;
    Some(
        comline_core::package::layout::schemas_root_for(&path)?
            .parent()?
            .to_path_buf(),
    )
}

#[cfg(target_arch = "wasm32")]
fn package_dir(_uri: &Url) -> Option<std::path::PathBuf> {
    None
}

/// A package's manifest, next to its `src/`.
#[cfg(not(target_arch = "wasm32"))]
const MANIFEST: &str = "config.idp";

/// Whether the package of the schema at `uri` is seen differently by the
/// server than by the saved build: any of `open` (every open document, as
/// its URI and buffer text) that the build reads - a schema of the same
/// package, or its `config.idp` - differs from the file on disk. The hovered
/// document is one of them, and so is an edit in another file of the package.
///
/// Where there is no disk to compare with (the browser, or a `uri` that is
/// no package file), it is conservatively `true`.
#[cfg(not(target_arch = "wasm32"))]
pub fn unsaved_in_package<'a>(
    uri: &Url,
    open: impl IntoIterator<Item = (&'a Url, &'a str)>,
) -> bool {
    let Some(dir) = package_dir(uri) else {
        return true;
    };
    let src = dir.join(comline_core::package::layout::SCHEMAS_DIR);
    let manifest = dir.join(MANIFEST);
    open.into_iter().any(|(url, text)| {
        let Ok(path) = url.to_file_path() else {
            return false;
        };
        let read = same_path(&path, &manifest)
            || (path.extension().is_some_and(|e| e == "ids")
                && comline_core::package::layout::schemas_root_for(&path)
                    .is_some_and(|root| same_path(&root, &src)));
        read && differs_from_disk(&path, text)
    })
}

#[cfg(target_arch = "wasm32")]
pub fn unsaved_in_package<'a>(
    _uri: &Url,
    _open: impl IntoIterator<Item = (&'a Url, &'a str)>,
) -> bool {
    true
}

/// Whether the buffer `text` is not what is saved at `path`: a file that
/// can't be read (never saved, or gone) differs. A trailing newline or CRLF
/// line endings alone are not a difference - nothing the build reads.
#[cfg(not(target_arch = "wasm32"))]
fn differs_from_disk(path: &Path, text: &str) -> bool {
    let normal = |s: &str| s.replace("\r\n", "\n").trim_end_matches('\n').to_string();
    match std::fs::read_to_string(path) {
        Ok(saved) => normal(&saved) != normal(text),
        Err(_) => true,
    }
}

/// The same file, however the two spell it (Windows is case-blind).
#[cfg(not(target_arch = "wasm32"))]
fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// A table cell: no `|` or line break of its own.
fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

#[cfg(test)]
mod tests;
