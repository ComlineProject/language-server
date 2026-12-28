use super::*;

fn package(dir: &Path, config: &str, schema: &str) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("config.idp"),
        format!("congregation shop\nspecification_version = 1\n{config}"),
    )
    .unwrap();
    std::fs::write(dir.join("src/api.ids"), schema).unwrap();
}

const SCHEMA: &str = "protocol Orders {\n    function place(id: u64) -> bool;\n}\n\n\
    @envelope = { name = \"jsonrpc\", method_names = \"qualified\" }\n\
    @handshake = \"none\"\n\
    @unverified = \"the 2009 gateway\"\n\
    protocol Legacy {\n    function Legacy();\n}\n";

fn at(needle: &str, nth: usize) -> usize {
    SCHEMA.match_indices(needle).nth(nth).unwrap().0 + 1
}

fn target_at(offset: usize) -> Option<String> {
    let document = crate::parser::parse(SCHEMA).unwrap().document.unwrap();
    let (start, end) = crate::text::word_range_at(SCHEMA, offset).unwrap();
    target(&document, SCHEMA, offset, &SCHEMA[start..end], SCHEMA[..start].ends_with('@'))
}

#[test]
fn a_protocols_name_envelope_and_handshake_are_targets() {
    assert_eq!(target_at(at("Orders", 0)).as_deref(), Some("Orders"));
    assert_eq!(target_at(at("Legacy", 0)).as_deref(), Some("Legacy"));
    assert_eq!(target_at(at("envelope", 0)).as_deref(), Some("Legacy"));
    assert_eq!(target_at(at("handshake", 0)).as_deref(), Some("Legacy"));
    // Not a protocol's name or its wire annotations.
    assert_eq!(target_at(at("unverified", 0)), None);
    assert_eq!(target_at(at("place", 0)), None);
    assert_eq!(
        target_at(at("Legacy", 1)),
        None,
        "a function named like its protocol"
    );
}

#[test]
fn the_summary_is_a_table_of_choices_and_guarantees() {
    let root = std::env::temp_dir().join(format!(
        "comline-lsp-protocol-summary-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    package(
        &root,
        "wire = { envelope = \"comline.call@1\" }\n\
         settings = { annotations = { unverified = { allowed = true } envelope = { allowed = true } } }\n",
        SCHEMA,
    );
    let orders = summary(&root, "api", "Orders").unwrap();
    assert!(
        markdown(&orders).contains("| envelope | `comline.call@1` | config.idp `wire.envelope` |"),
        "{}",
        markdown(&orders)
    );

    let legacy = summary(&root, "api", "Legacy").unwrap();
    assert_eq!(
        markdown(&legacy),
        "**On the wire**\n\n| | | from |\n|---|---|---|\n\
         | format | `json@1` | implied by `jsonrpc@1` |\n\
         | envelope | `jsonrpc@1` (method_names = qualified) | `@envelope` |\n\
         | handshake | `none` | `@handshake` |\n\
         \n**Guarantees**\n\n| guarantee | | why | accepted |\n|---|---|---|---|\n\
         | schema agreement | **given up** | handshake `none` | by each consumer |\n\
         | wire agreement | **given up** | handshake `none` | by each consumer |\n\
         | wire conformance | held |  |  |\n\
         | version honesty | held |  |  |\n\
         | bounded size | held |  |  |\n\
         \n`@unverified`: \"the 2009 gateway\"\n\
         \n**Through**\n\
         \n*schema agreement*, through 1 chain:\n\n\
         1.\n   \
         - `shop`: acknowledged by protocol `Legacy`: \"the 2009 gateway\"\n   \
         - ends at: the protocol's `@handshake = \"none\"`\n\
         \n*wire agreement*, through 1 chain:\n\n\
         1.\n   \
         - `shop`: acknowledged by protocol `Legacy`: \"the 2009 gateway\"\n   \
         - ends at: the protocol's `@handshake = \"none\"`\n"
    );
    assert_eq!(summary(&root, "api", "Missing"), None);

    // Through the hover: on `@handshake`, after what the hover had.
    let uri = Url::from_file_path(root.join("src/api.ids")).unwrap();
    let offset = at("handshake", 0);
    let line = SCHEMA[..offset].matches('\n').count() as u32;
    let character = (offset - SCHEMA[..offset].rfind('\n').map(|i| i + 1).unwrap_or(0)) as u32;
    let before = crate::markup::hover(vec![MarkedString::from_markdown("`@handshake`".into())]);
    let Some(Hover {
        contents: HoverContents::Array(parts),
        ..
    }) = extend(
        Some(before),
        SCHEMA,
        &uri,
        Position { line, character },
        || false,
    )
    else {
        panic!("a hover")
    };
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1], MarkedString::from_markdown(markdown(&legacy)));
    // Elsewhere, the hover is what it was.
    assert_eq!(
        extend(
            None,
            SCHEMA,
            &uri,
            Position {
                line: 1,
                character: 14
            },
            || false,
        ),
        None
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// `Orders` of `c`, which gives up bounded size through `chains` (the JSON
/// of core's `ChainRow`s), as `comline inspect --json` has it.
fn giving_up(chains: serde_json::Value) -> ProtocolSummary {
    let choice = |value: &str| serde_json::json!({ "value": value, "params": {}, "source": "core_default" });
    serde_json::from_value(serde_json::json!({
        "package": "c",
        "dependency": false,
        "schema": "api",
        "name": "Orders",
        "format": choice("comline.packed@1"),
        "envelope": choice("comline.call@3"),
        "handshake": choice("comline.handshake@2"),
        "unverified": true,
        "guarantees": [
            {
                "guarantee": "schema_agreement",
                "held": true,
                "causes": [],
                "reason": null,
                "acceptance": { "state": "not_needed" }
            },
            {
                "guarantee": "bounded_size",
                "held": false,
                "causes": ["`u8[]` has no maximum"],
                "reason": "orders carry uploads as they are",
                "acceptance": { "state": "unknown" },
                "chains": chains
            }
        ]
    }))
    .unwrap()
}

fn marker(scope: &str, path: &str, reason: &str) -> serde_json::Value {
    serde_json::json!({ "scope": scope, "path": path, "reason": reason })
}

#[test]
fn the_chains_of_a_given_up_guarantee_are_listed_under_the_table() {
    let chain = serde_json::json!({
        "from": ["Orders.send(o)"],
        "hops": ["c::api::Order.blob", "b::api::Upload.data", "a::api::Blob"],
        "cause": { "kind": "unbounded", "type": "u8[]" },
        "packages": [
            {
                "package": "c",
                "asked": true,
                "acknowledged_by": [marker("field", "Order.blob", "orders carry uploads as they are")]
            },
            {
                "package": "b",
                "asked": false,
                "acknowledged_by": [marker("field", "Upload.data", "uploads pass through whatever a gives us")]
            },
            {
                "package": "a",
                "asked": false,
                "origin": true,
                "acknowledged_by": [marker("type", "Blob", "legacy gateway, sized by the gateway")]
            }
        ]
    });
    let markdown = markdown(&giving_up(serde_json::json!([chain])));
    let through = markdown.split_once("\n**Through**\n").expect(&markdown).1;
    assert_eq!(
        through,
        "\n*bounded size*, through 1 chain:\n\n\
         1. from `Orders.send(o)`\n   \
         - `c::api::Order.blob` — `c`: acknowledged by field `blob` of `Order`: \"orders carry uploads as they are\"\n   \
         - `b::api::Upload.data` — `b`: not asked; marker on field `data` of `Upload`: \"uploads pass through whatever a gives us\"\n   \
         - `a::api::Blob` — `a` (origin): `u8[]` has no maximum; type `Blob`: \"legacy gateway, sized by the gateway\"\n"
    );
    // After the table and the reason, and the table is as it was.
    assert!(
        markdown.contains(
            "| bounded size | **given up** | `u8[]` has no maximum | by each consumer |\n"
        ),
        "{markdown}"
    );
    assert!(
        markdown.find("**Guarantees**") < markdown.find("**Through**"),
        "{markdown}"
    );
}

#[test]
fn several_chains_are_counted_and_numbered_and_a_held_one_has_none() {
    let chain = |entry: &str, acknowledged: bool| {
        let acks: Vec<serde_json::Value> = if acknowledged {
            vec![marker("protocol", "Orders", "all of it")]
        } else {
            vec![]
        };
        serde_json::json!({
            "from": [entry],
            "hops": ["c::api::Order.blob"],
            "cause": { "kind": "unseen", "detail": "a part of the chain can't be seen: no chain" },
            "packages": [{
                "package": "c",
                "asked": true,
                "acknowledged_by": acks
            }]
        })
    };
    let markdown = markdown(&giving_up(serde_json::json!([
        chain("Orders.send(o)", false),
        chain("Orders.send(p)", true)
    ])));
    for line in [
        "*bounded size*, through 2 chains, 1 not acknowledged in `c`:",
        "1. from `Orders.send(o)`",
        "2. from `Orders.send(p)`",
        "   - `c::api::Order.blob` — `c`: NOT acknowledged",
        "   - `c::api::Order.blob` — `c`: acknowledged by protocol `Orders`: \"all of it\"",
        "   - ends at: a part of the chain can't be seen: no chain",
    ] {
        assert!(markdown.contains(line), "{line}\n{markdown}");
    }
    // Chains a summary doesn't have, or that are none, say nothing.
    let mut without = giving_up(serde_json::json!([]));
    without.guarantees[1].chains = None;
    assert!(!markdown_of(&without).contains("Through"));
    assert!(!markdown_of(&giving_up(serde_json::json!([]))).contains("Through"));
}

fn markdown_of(p: &ProtocolSummary) -> String {
    markdown(p)
}

#[test]
fn a_package_that_reaches_its_dependencys_value_shows_the_chain_in_the_hover() {
    let temp =
        std::env::temp_dir().join(format!("comline-lsp-protocol-chain-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    let identified = |name: &str, id: u8, config: &str, schema: &str| {
        let dir = temp.join(name);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("config.idp"),
            format!(
                "congregation {name}\nid = \"{id:032x}\"\nspecification_version = 1\n\
                 settings = {{ annotations = {{ unverified = {{ allowed = true }} }} }}\n{config}"
            ),
        )
        .unwrap();
        std::fs::write(dir.join("src/api.ids"), schema).unwrap();
        dir
    };
    identified(
        "a",
        1,
        "",
        "@unverified(bounded_size = \"legacy gateway, sized by the gateway\")\ntype Blob = u8[]\n",
    );
    identified(
        "b",
        2,
        "dependencies = {\n    a = { path = \"../a\" }\n}\n",
        "use a::api::Blob\n\nstruct Upload {\n    \
         @unverified(bounded_size = \"uploads pass through whatever a gives us\")\n    data: Blob\n}\n",
    );
    let c = identified(
        "c",
        3,
        "dependencies = {\n    b = { path = \"../b\" }\n}\n",
        "use b::api::Upload\n\nstruct Order {\n    \
         @unverified(bounded_size = \"orders carry uploads as they are\")\n    blob: Upload\n}\n\n\
         protocol Orders {\n    function send(o: Order);\n}\n",
    );
    let orders = summary(&c, "api", "Orders").expect("the package compiles");
    let markdown = markdown(&orders);
    for line in [
        "**Through**",
        "*bounded size*, through 1 chain:",
        "1. from `Orders.send(o)`",
        "   - `c::api::Order.blob` — `c`: acknowledged by field `blob` of `Order`: \"orders carry uploads as they are\"",
        "   - `a::api::Blob` — `a` (origin): `u8[]` has no maximum; type `Blob`: \"legacy gateway, sized by the gateway\"",
    ] {
        assert!(markdown.contains(line), "{line}\n{markdown}");
    }
    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn core_defaults_show_comline2_and_its_parameters() {
    let root = std::env::temp_dir().join(format!(
        "comline-lsp-protocol-defaults-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    package(&root, "", "protocol Plain {\n    function ping();\n}\n");
    let plain = markdown(&summary(&root, "api", "Plain").unwrap());
    for row in [
        "| format | `comline.packed@1` | core's default |",
        "| envelope | `comline.call@3` | core's default |",
        "| handshake | `comline.handshake@2` | core's default |",
        "| `scope` | `protocol` | default; policy: each end applies its own |",
        "| `newer_consumer` | `degrade` | default; policy: each end applies its own |",
        "| `same_version_differs` | `refuse` | default; policy: each end applies its own |",
        "| `exchange` | `offer` | default; wire: both ends must agree |",
        "takes a breaking bump (minor in 0.x) on its next release",
    ] {
        assert!(plain.contains(row), "{row}\n{plain}");
    }

    // Parameters written in config.idp; the old envelope stated keeps
    // the implicit pair and no note.
    package(
        &root,
        "wire = { handshake = { name = \"comline.handshake@2\" exchange = \"symmetric\" } }\n",
        "protocol Plain {\n    function ping();\n}\n",
    );
    let written = markdown(&summary(&root, "api", "Plain").unwrap());
    assert!(
        written.contains(
            "| handshake | `comline.handshake@2` (exchange = symmetric) | config.idp `wire.handshake` |"
        ),
        "{written}"
    );
    assert!(
        written.contains("| `exchange` | `symmetric` | wire: both ends must agree |"),
        "{written}"
    );
    assert!(
        written.contains("| `scope` | `protocol` | default;"),
        "{written}"
    );

    package(
        &root,
        "wire = { envelope = \"comline.call@2\" }\n",
        "protocol Plain {\n    function ping();\n}\n",
    );
    let old = markdown(&summary(&root, "api", "Plain").unwrap());
    assert!(
        old.contains("| envelope | `comline.call@2` | config.idp `wire.envelope` |"),
        "{old}"
    );
    assert!(
        old.contains("| handshake | `comline.handshake@1` | core's default |"),
        "{old}"
    );
    assert!(
        !old.contains("parameters") && !old.contains("breaking bump"),
        "{old}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A package on disk with `schema` as `src/api.ids`, a second schema
/// `src/other.ids`, and the hover of `needle` in `text` (the buffer of
/// `api.ids`) with `others` open besides, as the server asks for it:
/// the hover's parts after what it had, and whether it showed the
/// guarantees.
fn hover_with_open(root: &Path, text: &str, others: &[(&str, &str)], needle: &str) -> String {
    let uri = Url::from_file_path(root.join("src/api.ids")).unwrap();
    let mut open = vec![(uri.clone(), text.to_string())];
    for (file, buffer) in others {
        open.push((
            Url::from_file_path(root.join(file)).unwrap(),
            buffer.to_string(),
        ));
    }
    let offset = text.find(needle).unwrap() + 1;
    let line = text[..offset].matches('\n').count() as u32;
    let character = (offset - text[..offset].rfind('\n').map(|i| i + 1).unwrap_or(0)) as u32;
    let hover = extend(None, text, &uri, Position { line, character }, || {
        unsaved_in_package(&uri, open.iter().map(|(u, t)| (u, t.as_str())))
    });
    let Some(Hover {
        contents: HoverContents::Array(parts),
        ..
    }) = hover
    else {
        panic!("a hover")
    };
    assert_eq!(parts.len(), 1);
    let MarkedString::String(markdown) = &parts[0] else {
        panic!("markdown")
    };
    markdown.clone()
}

const ORDERS: &str = "protocol Orders {\n    function place(id: u64) -> bool;\n}\n";
const OTHER: &str = "protocol Other {\n    function ping();\n}\n";

fn stale_package(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!(
        "comline-lsp-protocol-stale-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    package(&root, "", ORDERS);
    std::fs::write(root.join("src/other.ids"), OTHER).unwrap();
    root
}

fn shows_guarantees(hover: &str) -> bool {
    hover.contains("**On the wire**")
        && hover.contains("**Guarantees**")
        && hover.contains("| schema agreement |")
}

fn says_save_first(hover: &str) -> bool {
    // Only the note: no wire choices and no guarantees.
    hover == format!("*{UNSAVED_NOTE}*\n")
        && !hover.contains("On the wire")
        && !hover.contains("| format |")
        && !hover.contains("held")
        && !hover.contains("given up")
        && !hover.contains("| schema agreement |")
        && !hover.contains("`@unverified`")
}

#[test]
fn a_clean_buffer_shows_the_guarantees() {
    let root = stale_package("clean");
    let hover = hover_with_open(&root, ORDERS, &[], "Orders");
    assert!(shows_guarantees(&hover), "{hover}");
    assert!(!hover.contains("save to see them"), "{hover}");
    // Others open, and saved as they are on disk.
    let hover = hover_with_open(
        &root,
        ORDERS,
        &[
            ("src/other.ids", OTHER),
            (
                "config.idp",
                &std::fs::read_to_string(root.join("config.idp")).unwrap(),
            ),
        ],
        "Orders",
    );
    assert!(shows_guarantees(&hover), "{hover}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_unsaved_edit_in_the_hovered_file_hides_the_guarantees() {
    let root = stale_package("hovered");
    // A handshake written in the buffer, the saved build doesn't have it.
    let edited = format!("@handshake = \"none\"\n{ORDERS}");
    let hover = hover_with_open(&root, &edited, &[], "Orders");
    assert!(says_save_first(&hover), "{hover}");
    assert!(
        hover.contains("Save to see this protocol's wire choices and guarantees"),
        "{hover}"
    );

    // And a removed `@unverified`: the build has it, the buffer not.
    let root_unverified = stale_package("removed");
    package(
        &root_unverified,
        "settings = { annotations = { unverified = { allowed = true } } }\n",
        "@handshake = \"none\"\n@unverified = \"the 2009 gateway\"\nprotocol Orders {\n    function place(id: u64) -> bool;\n}\n",
    );
    let saved = hover_with_open(
        &root_unverified,
        &std::fs::read_to_string(root_unverified.join("src/api.ids")).unwrap(),
        &[],
        "Orders",
    );
    assert!(
        saved.contains("`@unverified`: \"the 2009 gateway\""),
        "{saved}"
    );
    let without =
        "@handshake = \"none\"\nprotocol Orders {\n    function place(id: u64) -> bool;\n}\n";
    let hover = hover_with_open(&root_unverified, without, &[], "Orders");
    assert!(says_save_first(&hover), "{hover}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&root_unverified);
}

#[test]
fn an_unsaved_edit_elsewhere_in_the_package_hides_the_guarantees() {
    let root = stale_package("elsewhere");
    let manifest = std::fs::read_to_string(root.join("config.idp")).unwrap();

    // Another schema of the package.
    let other = format!("{OTHER}\n// edited\n");
    let hover = hover_with_open(&root, ORDERS, &[("src/other.ids", &other)], "Orders");
    assert!(says_save_first(&hover), "{hover}");

    // The package's `config.idp`: its `wire` defaults.
    let edited = format!("{manifest}wire = {{ handshake = \"none\" }}\n");
    let hover = hover_with_open(&root, ORDERS, &[("config.idp", &edited)], "Orders");
    assert!(says_save_first(&hover), "{hover}");

    // A file the build doesn't read, or of another package, doesn't.
    let elsewhere = std::env::temp_dir().join(format!(
        "comline-lsp-protocol-stale-else-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&elsewhere);
    package(&elsewhere, "", ORDERS);
    let uri = Url::from_file_path(root.join("src/api.ids")).unwrap();
    let foreign = Url::from_file_path(elsewhere.join("src/api.ids")).unwrap();
    let notes = Url::from_file_path(root.join("notes.txt")).unwrap();
    assert!(!unsaved_in_package(
        &uri,
        [
            (&uri, ORDERS),
            (&foreign, "protocol Changed {}\n"),
            (&notes, "never saved")
        ]
    ));

    // A buffer never saved is not on disk: it differs.
    let fresh = Url::from_file_path(root.join("src/new.ids")).unwrap();
    assert!(unsaved_in_package(&uri, [(&uri, ORDERS), (&fresh, OTHER)]));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&elsewhere);
}

#[test]
fn line_endings_and_a_trailing_newline_are_not_unsaved_changes() {
    let root = stale_package("endings");
    let crlf = ORDERS.replace('\n', "\r\n");
    let hover = hover_with_open(&root, &crlf, &[], "Orders");
    assert!(shows_guarantees(&hover), "{hover}");
    let no_newline = ORDERS.trim_end();
    let hover = hover_with_open(&root, no_newline, &[], "Orders");
    assert!(shows_guarantees(&hover), "{hover}");
    let more_newlines = format!("{ORDERS}\n\n");
    let hover = hover_with_open(&root, &more_newlines, &[], "Orders");
    assert!(shows_guarantees(&hover), "{hover}");
    // Any other whitespace is one.
    let indented = ORDERS.replace("    function", "  function");
    let hover = hover_with_open(&root, &indented, &[], "Orders");
    assert!(says_save_first(&hover), "{hover}");
    let _ = std::fs::remove_dir_all(&root);
}
