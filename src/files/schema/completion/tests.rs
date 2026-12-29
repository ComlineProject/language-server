use super::*;
use crate::test_support::completions_at;

#[test]
fn test_keyword_completions() {
    let completions = get_keyword_completions();
    assert!(completions.len() >= 5);
    assert!(completions.iter().any(|c| c.label == "struct"));
    assert!(completions.iter().any(|c| c.label == "enum"));
    assert!(completions.iter().any(|c| c.label == "protocol"));
    assert!(completions.iter().any(|c| c.label == "type"));
    assert!(completions.iter().any(|c| c.label == "error"));
    assert!(completions.iter().any(|c| c.label == "settings"));
    assert!(completions.iter().any(|c| c.label == "validator"));
}
/// Completion labels at the end of `source`.
fn labels_at_end(source: &str) -> Vec<String> {
    let line = source.lines().count().saturating_sub(1) as u32;
    let column = source.rsplit('\n').next().unwrap_or("").len() as u32;
    let line = if source.ends_with('\n') {
        line + 1
    } else {
        line
    };
    completions_at(source, line, column)
        .into_iter()
        .map(|c| c.label)
        .collect()
}
#[test]
fn after_a_validators_name_only_for_is_offered() {
    // Offered every top-level keyword, none of which can go there.
    assert_eq!(labels_at_end("validator Positive "), ["for"]);
    assert_eq!(
        labels_at_end("type N = u8\n\nvalidator Positive f"),
        ["for"]
    );
}
#[test]
fn accepting_for_reopens_the_suggestions_on_the_types() {
    let item = completions_at("validator Positive ", 0, 19).remove(0);
    assert_eq!(item.insert_text.as_deref(), Some("for "));
    assert_eq!(
        item.command.map(|c| c.command).as_deref(),
        Some("editor.action.triggerSuggest")
    );
}
#[test]
fn after_for_and_each_comma_the_types_are_offered() {
    for source in [
        "type FixedNum = u8\n\nvalidator Positive for ",
        "type FixedNum = u8\n\nvalidator Positive for u8, ",
        "type FixedNum = u8\n\nvalidator Positive for u8, s",
    ] {
        let labels = labels_at_end(source);
        assert!(labels.iter().any(|l| l == "u8"), "{source:?}: {labels:?}");
        assert!(
            labels.iter().any(|l| l == "string"),
            "{source:?}: {labels:?}"
        );
        assert!(
            labels.iter().any(|l| l == "FixedNum"),
            "{source:?}: {labels:?}"
        );
        for keyword in ["const", "struct", "validator", "for"] {
            assert!(
                !labels.iter().any(|l| l == keyword),
                "{source:?} offered {keyword}: {labels:?}"
            );
        }
    }
}
#[test]
fn a_document_mid_edit_still_offers_its_own_types() {
    // The trailing field doesn't parse, so there's no symbol table; the
    // declarations are found by scanning instead. A name inside a block
    // isn't a declaration.
    let labels = labels_at_end(
        "type Id = u64\nenum Mode { Fast }\nstruct S {\n    struct_like: u8\n    a: ",
    );
    assert!(labels.iter().any(|l| l == "Id"), "{labels:?}");
    assert!(labels.iter().any(|l| l == "Mode"), "{labels:?}");
    assert!(labels.iter().any(|l| l == "S"), "{labels:?}");
    assert!(!labels.iter().any(|l| l == "Fast"), "{labels:?}");
}
#[test]
fn after_a_target_type_nothing_is_offered() {
    // A `,` or the body's `{` comes next.
    assert!(labels_at_end("validator Positive for u8 ").is_empty());
}
#[test]
fn a_validators_body_and_what_follows_it_are_unaffected() {
    // A property's type, after `:`.
    let labels = labels_at_end("validator Range for u8 {\n    max: ");
    assert!(labels.iter().any(|l| l == "u8"), "{labels:?}");
    // A new declaration after a finished validator.
    let labels = labels_at_end("validator Range for u8 {\n}\n\n");
    assert!(labels.iter().any(|l| l == "struct"), "{labels:?}");
}
const BODY_HEAD: &str = "type Name = string\n\nvalidator Bounds for u32, Name {\n    min: u32 = 0\n    label: string\n";
#[test]
fn a_validator_body_offers_validate_where_a_member_starts() {
    // Offered every top-level keyword (`validator` for a `v`).
    assert_eq!(labels_at_end(&format!("{BODY_HEAD}    v")), ["validate"]);
    assert_eq!(labels_at_end("validator V for u8 {\n    "), ["validate"]);
    // A second `validate` block isn't valid.
    let source = format!("{BODY_HEAD}    validate {{\n    }}\n    ");
    assert!(
        labels_at_end(&source).is_empty(),
        "{:?}",
        labels_at_end(&source)
    );
}
#[test]
fn a_property_takes_a_type_and_nothing_else_is_offered() {
    let labels = labels_at_end(&format!("{BODY_HEAD}    max: "));
    assert!(
        labels.iter().any(|l| l == "u32") && labels.iter().any(|l| l == "Name"),
        "{labels:?}"
    );
    // After a property's type, and in its default: nothing.
    assert!(labels_at_end(&format!("{BODY_HEAD}    max: u32 ")).is_empty());
    assert!(labels_at_end(&format!("{BODY_HEAD}    max: u32 = ")).is_empty());
}
#[test]
fn a_validate_block_offers_assert() {
    assert_eq!(
        labels_at_end(&format!("{BODY_HEAD}    validate {{\n        ")),
        ["assert"]
    );
    assert_eq!(
        labels_at_end(&format!("{BODY_HEAD}    validate {{\n        a")),
        ["assert"]
    );
    let after_one =
        format!("{BODY_HEAD}    validate {{\n        assert(value > 0, \"x\")\n        ");
    assert_eq!(labels_at_end(&after_one), ["assert"]);
}
#[test]
fn a_condition_offers_its_roots_accessors_and_properties() {
    let validate = format!("{BODY_HEAD}    validate {{\n        assert(");
    assert_eq!(labels_at_end(&validate), ["value", "params"]);
    assert_eq!(
        labels_at_end(&format!("{validate}value >= ")),
        ["value", "params"]
    );
    // `Name` is an alias of `string`, so `length` may apply.
    assert_eq!(
        labels_at_end(&format!("{validate}value.")),
        ["length", "name"]
    );
    assert_eq!(
        labels_at_end(&format!("{validate}params.")),
        ["min", "label"]
    );
    assert_eq!(
        labels_at_end(&format!("{validate}value > params.min ")),
        ["and", "or"]
    );
    assert_eq!(
        labels_at_end(&format!("{validate}value > 1 and ")),
        ["value", "params"]
    );
    // The message is a string.
    assert!(labels_at_end(&format!("{validate}value > 1, ")).is_empty());
}
#[test]
fn length_is_offered_only_when_a_target_can_have_one() {
    let numbers = "validator Positive for u8, s32 {\n    validate {\n        assert(value.";
    assert_eq!(labels_at_end(numbers), ["name"]);
    let text = "validator Short for string {\n    validate {\n        assert(value.";
    assert_eq!(labels_at_end(text), ["length", "name"]);
}
#[test]
fn the_params_item_reopens_on_the_properties() {
    let source = "validator V for u8 {\n    validate {\n        assert(";
    let items = completions_at(source, 2, 15);
    let params = items.into_iter().find(|c| c.label == "params").unwrap();
    assert_eq!(params.insert_text.as_deref(), Some("params."));
    assert!(params.command.is_some());
}
#[test]
fn the_validator_snippet_writes_for() {
    // Without it, the inserted validator fails the build: it must name
    // the type it checks.
    let validator = get_keyword_completions()
        .into_iter()
        .find(|c| c.label == "validator")
        .unwrap();
    assert_eq!(
        validator.insert_text.as_deref(),
        Some("validator $1 for $2 {\n\t$0\n}")
    );
}
#[test]
fn test_primitive_type_completions() {
    let completions = get_primitive_type_completions();
    assert!(completions.len() >= 10);
    assert!(completions.iter().any(|c| c.label == "s32"));
    assert!(completions.iter().any(|c| c.label == "string"));
    assert!(completions.iter().any(|c| c.label == "bool"));
    // The actual regression check: `i8`/`i16`/`i32`/`i64` are not real
    // Comline syntax and must never be offered.
    for fake in ["i8", "i16", "i32", "i64"] {
        assert!(
            !completions.iter().any(|c| c.label == fake),
            "offered {fake}"
        );
    }
}
#[test]
fn keyword_completions_include_use() {
    // `KeywordKind::Declaration` in `vocabulary`, but was missing from the
    // old hand-maintained list's equivalent check in some call paths —
    // explicit regression guard.
    let completions = get_keyword_completions();
    assert!(completions.iter().any(|c| c.label == "use"));
    // `function` is a real keyword but not a top-level declaration —
    // it only belongs inside a protocol body.
    assert!(!completions.iter().any(|c| c.label == "function"));
}
#[test]
fn typing_a_use_path_offers_path_starts_not_everything() {
    // Once fell through every specific check to `Unknown`, dumping
    // keywords + primitives + every known type after `use `.
    let source = "use pk";
    let labels: Vec<String> = completions_at(source, 0, 6)
        .into_iter()
        .map(|c| c.label)
        .collect();
    assert_eq!(labels, ["self", "parent", "package", "std"]);
}
#[test]
fn test_completion_after_colon() {
    let source = "struct User {\n    name: ";
    // After ":"
    let completions = completions_at(source, 1, 10);
    // Should include types
    assert!(!completions.is_empty());
    assert!(completions.iter().any(|c| c.label == "string"));
}
#[test]
fn test_completion_top_level() {
    let source = "\n";
    let completions = completions_at(source, 0, 0);
    // Should include keywords
    assert!(completions.iter().any(|c| c.label == "struct"));
    assert!(completions.iter().any(|c| c.label == "enum"));
}
#[test]
fn top_level_after_closed_declarations_still_offers_keywords() {
    // A full document that ends with a trailing partial identifier at
    // top level (the common "actively typing a new declaration"
    // shape) fails to parse as a whole — context detection must not
    // depend on the document parsing successfully.
    let source = "enum Language {\n    English\n}\n\nstruct Greeting {\n    message: string\n}\n\nprotocol Thing {\n    function foo();\n}\n\nty";
    let completions = completions_at(source, 11, 2);
    assert!(completions.iter().any(|c| c.label == "type"));
    assert!(completions.iter().any(|c| c.label == "struct"));
    // No primitive types at top level - "u32" etc. can never start a
    // top-level declaration.
    assert!(!completions.iter().any(|c| c.label == "u32"));
}
#[test]
fn protocol_body_offers_function_not_types_or_top_level_keywords() {
    let source = "protocol Thing {\n    function foo();\n    f";
    let completions = completions_at(source, 2, 5);
    assert!(completions.iter().any(|c| c.label == "function"));
    assert!(!completions.iter().any(|c| c.label == "struct"));
    assert!(!completions.iter().any(|c| c.label == "u32"));
}
#[test]
fn typing_a_function_name_offers_nothing() {
    let source = "protocol Thing {\n    function f";
    assert!(completions_at(source, 1, 13).is_empty());
}
#[test]
fn typing_any_declaration_name_offers_nothing() {
    for source in ["struct Us", "enum Sta", "const MA", "type Use", "error No"] {
        let end = source.chars().count() as u32;
        assert!(
            completions_at(source, 0, end).is_empty(),
            "expected no completions while typing the name in {source:?}"
        );
    }
}
#[test]
fn enum_body_offers_nothing() {
    let source = "enum Status {\n    Active\n    P";
    assert!(completions_at(source, 2, 5).is_empty());
}
#[test]
fn named_settings_body_offers_catalog_keys_not_global_keywords() {
    // Direct regression guard: before `EnclosingBlock::Settings`
    // existed, a named block fell through to `CompletionContext::Unknown`
    // (the "walk back past the block's own name" logic skipped past
    // "Test" expecting one more Word behind it, found none matching
    // any known keyword) and offered the same broad keyword/type mix
    // as anywhere else - "validator" (a declaration keyword) showed up
    // for a bare "v".
    let source = "settings Test {\n    v";
    let completions = completions_at(source, 1, 5);
    assert!(
        completions
            .iter()
            .any(|c| c.label == "validators.<name>.allowed"),
        "{completions:?}"
    );
    assert!(
        completions.iter().any(|c| c.label == "validators.allowed"),
        "{completions:?}"
    );
    assert!(
        !completions.iter().any(|c| c.label == "validator"),
        "{completions:?}"
    );
    assert!(
        !completions.iter().any(|c| c.label == "struct"),
        "{completions:?}"
    );
}
#[test]
fn unnamed_settings_body_offers_catalog_keys() {
    // The unnamed case needed its own fix: the "skip the block's own
    // name" step would otherwise skip past `settings` itself (the
    // only Word between the keyword and `{` when there's no name),
    // landing one token too far back.
    let source = "settings {\n    an";
    let completions = completions_at(source, 1, 6);
    assert!(
        completions
            .iter()
            .any(|c| c.label == "annotations.<name>.allowed"),
        "{completions:?}"
    );
}
#[test]
fn after_a_dot_only_the_remaining_segment_is_offered_not_the_whole_path_again() {
    // The reported bug: typing `validators.` re-offered the whole
    // `validators.<name>.allowed` / `validators.allowed` labels, plus
    // entirely unrelated entries (`mode`, `annotations.<name>.allowed`)
    // — because completion never looked at what was already typed.
    // Accepting one of the old labels here would have printed
    // `validators.` twice.
    let source = "settings Test {\n    validators.";
    let completions = completions_at(source, 1, 15);
    let labels: Vec<&str> = completions.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"<name>.allowed"), "{labels:?}");
    assert!(labels.contains(&"allowed"), "{labels:?}");
    assert!(!labels.contains(&"validators.<name>.allowed"), "{labels:?}");
    assert!(!labels.contains(&"validators.allowed"), "{labels:?}");
    assert!(!labels.contains(&"mode"), "{labels:?}");
    assert!(
        !labels.iter().any(|l| l.starts_with("annotations")),
        "{labels:?}"
    );
}
#[test]
fn a_partial_segment_after_a_dot_filters_by_its_own_prefix() {
    // `al` could still become either the literal `allowed` (the coarse
    // form) or the start of a validator's own name (`<name>.allowed`)
    // — both stay candidates; unrelated catalog branches don't.
    let source = "settings Test {\n    validators.al";
    let completions = completions_at(source, 1, 17);
    let labels: Vec<&str> = completions.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"allowed"), "{labels:?}");
    assert!(labels.contains(&"<name>.allowed"), "{labels:?}");
    assert_eq!(labels.len(), 2, "{labels:?}");
}
#[test]
fn settings_insert_text_after_a_dot_only_fills_in_the_rest() {
    let source = "settings Test {\n    validators.";
    let completions = completions_at(source, 1, 15);
    let allowed = completions
        .iter()
        .find(|c| c.label == "allowed")
        .expect("allowed should be offered");
    assert_eq!(
        allowed.insert_text.as_deref(),
        Some("allowed = ${1:true}$0")
    );
}
#[test]
fn settings_completions_are_sourced_from_the_catalog_as_snippets() {
    let source = "settings {\n    m";
    let completions = completions_at(source, 1, 5);
    let mode = completions
        .iter()
        .find(|c| c.label == "mode")
        .expect("mode should be offered");
    // `mode`'s single legal keyword is still inserted finished rather
    // than as a one-item choice list - it just falls out of
    // `Keyword(["replace"])` now instead of being special-cased. The
    // trailing `$0` is the final cursor stop every entry now ends with.
    assert_eq!(mode.insert_text.as_deref(), Some("mode = replace$0"));
    assert_eq!(
        mode.insert_text_format,
        Some(lsp_types::InsertTextFormat::SNIPPET)
    );
    assert_eq!(mode.kind, Some(CompletionItemKind::PROPERTY));
    assert!(mode.detail.is_some());
}
#[test]
fn a_value_of_several_forms_inserts_the_plainest_and_a_dictionary_its_required_keys() {
    use comline_core::config_value::DictKey;
    // `@envelope` takes a name or a dictionary; the name is what's typed.
    let envelope = annotations::lookup("envelope").unwrap();
    assert_eq!(
        annotation_insert_text(envelope).as_deref(),
        Some("envelope = \"${1|jsonrpc@1,comline.call@1,comline.call@2,comline.call@3|}\"$0")
    );
    const KEYS: &[DictKey] = &[
        DictKey {
            key: "name",
            value: ValueType::StrEnum(&[]),
            required: true,
        },
        DictKey {
            key: "level",
            value: ValueType::Integer,
            required: true,
        },
        DictKey {
            key: "note",
            value: ValueType::Str,
            required: false,
        },
    ];
    assert_eq!(
        value_snippet(&ValueType::Dict(KEYS), 1).as_deref(),
        Some("{ name = \"${1||}\", level = ${2:0} }")
    );
}
#[test]
fn envelope_is_marked_forbidden_in_a_default_package() {
    // The built-in default forbids `@envelope`, so the editor used to
    // suggest an annotation that produces a hard build error the
    // moment it is accepted.
    let source = "@\nprotocol Thing {\n}\n";
    let completions = completions_at(source, 0, 1);
    let envelope = completions
        .iter()
        .find(|c| c.label == "envelope")
        .expect("envelope should still be offered, just marked");
    assert!(
        envelope
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("forbidden here by"),
        "got: {:?}",
        envelope.detail
    );
    assert_eq!(
        envelope.tags,
        Some(vec![lsp_types::CompletionItemTag::DEPRECATED])
    );
}
#[test]
fn envelope_is_unmarked_once_the_schema_allows_it() {
    let source = "@\nprotocol Thing {\n}\n\n\
                  settings {\n    annotations.envelope.allowed = true\n}\n";
    let completions = completions_at(source, 0, 1);
    let envelope = completions
        .iter()
        .find(|c| c.label == "envelope")
        .expect("offered");
    assert_eq!(envelope.tags, None, "got: {:?}", envelope.detail);
}
#[test]
fn settings_taken_from_a_dependency_decide_which_annotations_are_marked() {
    use crate::project::source::SourceFile;
    let url = |path: &str| Url::parse(&format!("file:///{path}")).unwrap();
    let files = [
        SourceFile::local(
            url("pkg/config.idp"),
            "congregation app\nspecification_version = 1\n\
             settings = shared::settings::House\n\
             dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n"
                .to_string(),
        ),
        SourceFile::of_dependency(
            url("shared/src/house.ids"),
            "settings House {\n    annotations.envelope.allowed = true\n    \
             annotations.idempotent.allowed = false\n}\n"
                .to_string(),
            "shared",
            vec!["shared".to_string(), "house".to_string()],
        ),
    ];
    let marked = |source: &str, line, column, label: &str| {
        let at = Position::new(line, column);
        let items = get_completions_with_project(source, &url("pkg/src/a.ids"), at, &files);
        let item = items.iter().find(|c| c.label == label).expect(label);
        item.tags.is_some()
    };
    let protocol = "@\nprotocol Thing {\n}\n";
    assert!(!marked(protocol, 0, 1, "envelope"));
    let function = "protocol Thing {\n    @\n    function f();\n}\n";
    assert!(marked(function, 1, 5, "idempotent"));
    // Not in the block, so as Comline's own settings have it.
    assert!(marked(protocol, 0, 1, "unverified"));
}
#[test]
fn an_ordinary_annotation_is_not_marked() {
    let source = "protocol Thing {\n    @\n    function f();\n}\n";
    let completions = completions_at(source, 1, 5);
    let idempotent = completions
        .iter()
        .find(|c| c.label == "idempotent")
        .expect("idempotent should be offered");
    assert_eq!(idempotent.tags, None);
}
#[test]
fn a_decl_scoped_key_is_offered_once_a_decl_path_is_typed() {
    // `enforcement` honours `struct.field.validators.allowed`, but the
    // editor offered nothing here and the list went empty - the
    // unscoped patterns all start with a group name, so typing
    // `struct.` matched none of them.
    let source = "settings {\n    struct.field.";
    let end = source.lines().last().unwrap().chars().count() as u32;
    let completions = completions_at(source, 1, end);
    let labels: Vec<&str> = completions.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"validators.allowed"), "{labels:?}");
    assert!(labels.contains(&"annotations.<name>.allowed"), "{labels:?}");
    // `diagnostics` is project-wide only, so it must not be offered
    // under a declaration path.
    assert!(
        !labels.iter().any(|l| l.starts_with("diagnostics")),
        "{labels:?}"
    );
}
#[test]
fn the_top_level_listing_is_not_buried_by_the_scoped_forms() {
    // Six decl paths crossed with every scopable key would swamp the
    // common case, so the scoped forms appear only once a path is
    // typed.
    let source = "settings {\n    ";
    let completions = completions_at(source, 1, 4);
    let labels: Vec<&str> = completions.iter().map(|c| c.label.as_str()).collect();
    assert!(
        !labels.iter().any(|l| l.starts_with("struct.")),
        "scoped forms should not be offered unprompted: {labels:?}"
    );
    assert!(labels.contains(&"validators.allowed"), "{labels:?}");
}
#[test]
fn the_diagnostics_level_key_inserts_a_usable_entry() {
    // Triple-broken before: it inserted the literal text `<code>` with
    // no tab-stop, unquoted (so it did not parse), and `= true` where
    // one of five level strings is required.
    let source = "settings {\n    d";
    let completions = completions_at(source, 1, 5);
    let level = completions
        .iter()
        .find(|c| c.label == "diagnostics.<code>.level")
        .expect("the diagnostics level key should be offered");
    assert_eq!(
        level.insert_text.as_deref(),
        Some(
            "diagnostics.\"${1:namespace::code}\".level = \
             \"${2|allow,hint,info,warn,error|}\"$0"
        )
    );
}
#[test]
fn the_diagnostics_level_key_survives_typing_past_its_group() {
    // `matching_remaining` treated only the literal `<name>` as a
    // wildcard, so this entry was filtered out the moment anything was
    // typed after `diagnostics.` - exactly when it is most wanted.
    let source = "settings {\n    diagnostics.\"validation::deprecated-type-usage\".";
    let end = source.lines().last().unwrap().chars().count() as u32;
    let completions = completions_at(source, 1, end);
    let labels: Vec<&str> = completions.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"level"), "{labels:?}");
}
#[test]
fn a_bool_key_and_a_level_key_do_not_insert_the_same_value() {
    // The editor assumed every settings key took a boolean. The value
    // half now comes from each key's own `ValueType`.
    let bool_key = settings_insert_text(&["allowed"], &ValueType::Bool);
    assert_eq!(bool_key, "allowed = ${1:true}$0");
    let level = comline_core::settings::catalog::block_summary()
        .iter()
        .find(|d| d.key_pattern == "diagnostics.<code>.level")
        .expect("the registry lists it");
    assert!(
        settings_insert_text(&["level"], &level.value).contains("allow,hint"),
        "a level key offers the level set, not a boolean"
    );
}
#[test]
fn handshakes_dictionary_form_is_offered_with_every_parameter() {
    let info = annotations::lookup("handshake").expect("handshake is an annotation");
    let plain = annotation_insert_text(info).unwrap();
    assert!(
        plain.starts_with("handshake = \"${1|") && plain.contains("comline.handshake@2"),
        "{plain}"
    );
    let dict = dict_form_insert_text(info).expect("handshake has a dictionary form");
    assert!(dict.starts_with("handshake = { name = \"${1|"), "{dict}");
    for part in [
        "scope = ${2|protocol,package|}",
        "newer_consumer = ${3|degrade,refuse|}",
        "same_version_differs = ${4|refuse,warn|}",
        "exchange = ${5|offer,symmetric|}",
    ] {
        assert!(dict.contains(part), "{part} missing from {dict}");
    }
    // Offered beside the plain form, under the same name.
    let items = get_annotation_completions(AnnotationScope::Leading, None, &Default::default());
    let forms: Vec<&CompletionItem> = items
        .iter()
        .filter(|c| c.filter_text.as_deref().unwrap_or(&c.label) == "handshake")
        .collect();
    assert_eq!(forms.len(), 2, "{forms:?}");
    // An annotation with no optional keys has only the plain form.
    let deprecated = annotations::lookup("deprecated").unwrap();
    assert_eq!(dict_form_insert_text(deprecated), None);
}
#[test]
fn envelopes_choice_list_comes_from_core_not_a_local_copy() {
    // This used to be a hardcoded list here. Core is the
    // authority on the set, so the two cannot drift.
    let info = annotations::for_scope(AnnotationScope::Leading)
        .find(|i| i.key == "envelope")
        .expect("envelope is a protocol annotation");
    let snippet = annotation_insert_text(info).expect("envelope takes a value");
    for spelling in config_value::spellings(&info.value) {
        assert!(
            snippet.contains(spelling),
            "{spelling} missing from {snippet}"
        );
    }
}
/// Completion labels at the end of `line` (0-based) of `source`.
fn labels_at_end_of(source: &str, line: u32) -> Vec<String> {
    let text = source.lines().nth(line as usize).unwrap();
    let end = text.chars().count() as u32;
    completions_at(source, line, end)
        .into_iter()
        .map(|c| c.label)
        .collect()
}
#[test]
fn above_a_type_alias_validators_and_deprecated_are_offered() {
    let source = "@\n@deprecated\ntype Name = string\n";
    let labels = labels_at_end_of(source, 0);
    assert!(
        labels.iter().any(|l| l.contains("validators")),
        "{labels:?}"
    );
    assert!(
        labels.iter().any(|l| l.contains("deprecated")),
        "{labels:?}"
    );
    assert!(!labels.iter().any(|l| l.contains("envelope")), "{labels:?}");
}
#[test]
fn above_a_declaration_only_what_goes_on_it_is_offered() {
    // The label of a forbidden one says so after its key.
    let offers = |source: &str, key: &str| {
        labels_at_end_of(source, 0)
            .iter()
            .any(|label| label.split(' ').next() == Some(key))
    };
    let above_struct = "@\nstruct S {\n}\n";
    let above_error = "@\nerror E {\n}\n";
    let above_protocol = "@\nprotocol P {\n}\n";
    for source in [above_struct, above_error, above_protocol] {
        assert!(offers(source, "deprecated"), "{source}");
        assert!(!offers(source, "validators"), "{source}");
    }
    assert!(offers(above_struct, "max_depth"));
    assert!(!offers(above_struct, "envelope"));
    assert!(!offers(above_error, "max_depth"));
    assert!(offers(above_protocol, "envelope"));
    assert!(!offers(above_protocol, "max_depth"));
    // Nothing written below yet: any of them.
    for key in ["max_depth", "envelope", "deprecated"] {
        assert!(offers("@", key), "{key}");
    }
}
#[test]
fn a_number_starts_at_the_least_its_annotation_takes() {
    for (key, snippet) in [
        ("timeout_ms", "timeout_ms = ${1:1}$0"),
        ("max_depth", "max_depth = ${1:1}$0"),
        ("id", "id = ${1:0}$0"),
    ] {
        let info = annotations::lookup(key).unwrap();
        assert_eq!(annotation_insert_text(info).as_deref(), Some(snippet));
    }
}
#[test]
fn a_marker_annotation_inserts_no_value_half() {
    let info = annotations::for_scope(AnnotationScope::Function)
        .find(|i| i.key == "idempotent")
        .expect("idempotent is a function annotation");
    assert_eq!(
        annotation_insert_text(info),
        None,
        "a marker takes no `= value`"
    );
}
#[test]
fn type_position_survives_interior_whitespace() {
    let source = "struct X {\n    test:  "; // two trailing spaces
    let end = source.lines().last().unwrap().chars().count() as u32;
    let completions = completions_at(source, 1, end);
    assert!(completions.iter().any(|c| c.label == "u32"));
}
#[test]
fn type_position_survives_a_partial_type_name() {
    let source = "struct X {\n    test: u";
    let end = source.lines().last().unwrap().chars().count() as u32;
    let completions = completions_at(source, 1, end);
    assert!(completions.iter().any(|c| c.label == "u64"));
}
#[test]
fn union_member_position_offers_types() {
    let source = "struct X {\n    v: union(";
    let end = source.lines().last().unwrap().chars().count() as u32;
    let completions = completions_at(source, 1, end);
    assert!(completions.iter().any(|c| c.label == "u32"));
}
#[test]
fn return_type_position_offers_types() {
    let source = "protocol P {\n    function f() -> ";
    let end = source.lines().last().unwrap().chars().count() as u32;
    let completions = completions_at(source, 1, end);
    assert!(completions.iter().any(|c| c.label == "string"));
}
#[test]
fn function_arg_list_offers_types_not_declaration_keywords() {
    // No `name:` yet - a bare type is also valid grammar here.
    let source = "protocol P {\n    function f(";
    let end = source.lines().last().unwrap().chars().count() as u32;
    let completions = completions_at(source, 1, end);
    assert!(completions.iter().any(|c| c.label == "u32"));
    assert!(!completions.iter().any(|c| c.label == "struct"));
}
#[test]
fn annotation_on_a_field_offers_validators() {
    let source = "struct X {\n    @";
    let completions = completions_at(source, 1, 5);
    assert!(completions.iter().any(|c| c.label == "validators"));
    // Function/leading-only keys shouldn't leak into field scope.
    assert!(!completions.iter().any(|c| c.label == "timeout_ms"));
    assert!(!completions.iter().any(|c| c.label == "envelope"));
}
#[test]
fn annotation_on_a_function_offers_timeout_ms_and_idempotent() {
    let source = "protocol P {\n    @";
    let completions = completions_at(source, 1, 5);
    assert!(completions.iter().any(|c| c.label == "timeout_ms"));
    assert!(!completions.iter().any(|c| c.label == "validators"));
    // `idempotent` is a bare marker — no `=value` snippet, just the
    // key name itself (a client inserts `label` verbatim when
    // `insert_text` is unset).
    let idempotent = completions
        .iter()
        .find(|c| c.label == "idempotent")
        .expect("idempotent should be offered");
    assert!(idempotent.insert_text.is_none());
}
#[test]
fn annotation_at_top_level_offers_envelope() {
    let source = "@";
    let completions = completions_at(source, 0, 1);
    assert!(completions.iter().any(|c| c.label == "envelope"));
    assert!(!completions.iter().any(|c| c.label == "validators"));
    assert!(!completions.iter().any(|c| c.label == "timeout_ms"));
}
#[test]
fn annotation_key_still_resolves_while_partially_typed() {
    // Trailing partial word after `@` is dropped the same way any
    // other in-progress word is, same as `type_position_survives_a_
    // partial_type_name` for `:`.
    let source = "protocol P {\n    @time";
    let completions = completions_at(source, 1, 9);
    assert!(completions.iter().any(|c| c.label == "timeout_ms"));
}
#[test]
fn annotation_in_an_enum_body_offers_nothing() {
    let source = "enum Status {\n    @";
    assert!(completions_at(source, 1, 5).is_empty());
}
#[test]
fn no_completions_inside_comments_or_strings() {
    // inside a `///` docstring
    let src = "/// Message that can be se\nstruct M {}\n";
    assert!(completions_at(src, 0, 25).is_empty());
    // inside a `//` comment after code
    let src = "struct M { a: u8 } // note he\n";
    assert!(completions_at(src, 0, 27).is_empty());
    // inside a string literal
    let src = "error E {\n    message = \"oops re\n}\n";
    assert!(completions_at(src, 1, 20).is_empty());
    // code before a trailing comment on the same line still completes
    let src = "struct M {\n    name:  // a field\n}\n";
    assert!(!completions_at(src, 1, 10).is_empty());
}
#[test]
fn completion_works_after_a_comment_that_is_not_ascii() {
    // The text it's worked out from had a space for each character, not for
    // each byte, so the cursor could be past its end, which panicked.
    let labels = |text: &str| -> Vec<String> {
        let source = format!("// {text}\n\n@");
        let items = completions_at(&source, 2, 1);
        items.into_iter().map(|i| i.label).collect()
    };
    let expected = labels("e");
    assert!(!expected.is_empty());
    assert_eq!(labels(&"é😀".repeat(12)), expected);
}
#[test]
fn completion_works_right_after_a_multi_line_block_comment() {
    // The regression this whole change is for: a block-commented-out
    // declaration sitting earlier in the file must not throw off
    // completion context for real code afterward.
    let source = "/*\nerror Test {\n    message = \"\"\n}\n*/\nstruct M {\n    \n}\n";
    let items = completions_at(source, 6, 4);
    // StructBody context: the one modifier keyword a field can start
    // with. Confirms the commented-out `error Test { ... }` above
    // didn't throw off the brace-balance scan that finds this is
    // inside `struct M`'s body, not `error Test`'s.
    assert!(items.iter().any(|i| i.label == "optional"), "{items:?}");
}
#[test]
fn a_validators_list_is_its_own_context() {
    let at_end = |source: &str| determine_context(source, source.len());
    assert_eq!(at_end("@validators = ["), CompletionContext::ValidatorName);
    assert_eq!(
        at_end("@validators = [St"),
        CompletionContext::ValidatorName
    );
    assert_eq!(
        at_end("struct S {\n    @validators = [A(min = 1), "),
        CompletionContext::ValidatorName
    );
    assert_eq!(
        at_end("@validators = [A(min = 1, m"),
        CompletionContext::ValidatorArgument {
            validator: "A".into(),
            written: vec!["min".into()]
        }
    );
    // An argument's value: nothing to offer.
    assert_eq!(
        at_end("@validators = [A(min = "),
        CompletionContext::DeclarationName
    );
    // Closed: back to whatever follows.
    assert_eq!(at_end("@validators = [A]\n"), CompletionContext::TopLevel);
}
fn validator_completions(source: &str) -> Vec<CompletionItem> {
    let uri = Url::parse("file:///pkg/src/api.ids").unwrap();
    let std = crate::project::stdlib::files(&crate::project::stdlib::root());
    let position = crate::text::offset_to_position(source, source.find('|').unwrap());
    get_completions_with_project(&source.replace('|', ""), &uri, position, &std)
}
#[test]
fn a_validators_list_offers_validators_not_keywords() {
    let items = validator_completions(
        "validator Mine for string {\n}\n\n@validators = [St|]\ntype T = string\n",
    );
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"Mine"), "{labels:?}");
    assert!(labels.contains(&"StringBounds"), "{labels:?}");
    assert!(
        !labels.contains(&"struct") && !labels.contains(&"settings"),
        "{labels:?}"
    );
    // Not imported: it brings its `use` along, after what's in scope.
    let bounds = items.iter().find(|i| i.label == "StringBounds").unwrap();
    let edit = &bounds.additional_text_edits.as_ref().expect("adds the use")[0];
    assert_eq!(edit.new_text, "use std::validators::StringBounds\n\n");
    assert!(bounds
        .sort_text
        .as_deref()
        .unwrap_or_default()
        .starts_with('~'));
}
#[test]
fn an_imported_validator_needs_no_use() {
    let items = validator_completions(
        "use std::validators::StringBounds\n\n@validators = [|]\ntype T = string\n",
    );
    let bounds = items.iter().find(|i| i.label == "StringBounds").unwrap();
    assert!(bounds.additional_text_edits.is_none(), "{bounds:?}");
    assert_eq!(
        items.iter().filter(|i| i.label == "StringBounds").count(),
        1
    );
}
#[test]
fn a_required_property_goes_in_as_a_snippet() {
    let items = validator_completions("validator AtLeast for u32 {\n    min: u32\n    max: u32 = 9\n}\n\n@validators = [|\ntype T = u32\n");
    let at_least = items.iter().find(|i| i.label == "AtLeast").unwrap();
    assert_eq!(at_least.insert_text.as_deref(), Some("AtLeast(min = ${1})"));
    // All defaulted: bare.
    let bounds = items.iter().find(|i| i.label == "StringBounds").unwrap();
    assert_eq!(bounds.insert_text, None);
}
#[test]
fn inside_the_parentheses_the_properties_not_written_yet() {
    let items = validator_completions(
        "use std::validators::StringBounds\n\n@validators = [StringBounds(min_chars = 1, |)]\ntype T = string\n",
    );
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, ["max_chars"]);
    assert_eq!(items[0].insert_text.as_deref(), Some("max_chars = "));
    // Not imported: nothing in scope to complete.
    let items = validator_completions("@validators = [StringBounds(|)]\ntype T = string\n");
    assert!(items.is_empty(), "{items:?}");
}
#[test]
fn test_context_detection() {
    assert_eq!(
        determine_context("name: ", 6),
        CompletionContext::TypePosition
    );
    assert_eq!(determine_context("", 0), CompletionContext::TopLevel);
    assert_eq!(
        determine_context("struct User {\n    ", 18),
        CompletionContext::StructBody
    );
    assert_eq!(
        determine_context("protocol Thing {\n    ", 21),
        CompletionContext::ProtocolBody
    );
    assert_eq!(
        determine_context("struct ", 7),
        CompletionContext::DeclarationName
    );
}
const TYPES: &str = "struct Message {\n    text: string\n}\n\nenum Kind {\n    A\n}\n\nprotocol Api {\n    function f();\n}\n";
/// Completions at the end of `source` (a type position), with
/// `pkg/src/types.ids` open: `(label, detail, adds a use line?)` for every
/// item from another file.
fn imported_items(source: &str) -> Vec<(String, String, Option<String>)> {
    let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let others = [(
        Url::parse("file:///pkg/src/types.ids").unwrap(),
        TYPES.to_string(),
    )];
    let end = crate::text::offset_to_position(source, source.len());
    get_completions_with_project(source, &uri, end, &others)
        .into_iter()
        .filter(|c| c.detail.as_deref().is_some_and(|d| d.contains("types.ids")))
        .map(|c| {
            let edit = c.additional_text_edits.map(|e| e[0].new_text.clone());
            (c.label, c.detail.unwrap(), edit)
        })
        .collect()
}
#[test]
fn imported_types_are_offered_and_the_rest_add_their_use() {
    // Mid-edit: the file doesn't parse, its `use` line still does.
    let items = imported_items("use package::types::Message\n\nstruct S {\n    m: ");
    assert_eq!(
        items,
        vec![
            ("Message".to_string(), "from `types.ids`".to_string(), None),
            (
                "Kind".to_string(),
                "from `types.ids` — adds `use package::types::Kind`".to_string(),
                Some("use package::types::Kind\n".to_string())
            ),
        ],
        "the protocol `Api` isn't a type"
    );
}
#[test]
fn a_use_list_over_several_lines_brings_in_its_names() {
    // Only the line of the `use` was read, so `Message` was offered with a
    // second `use` for it.
    let items = imported_items(
        "use package::types::{\n    // what is sent\n    Message\n}\n\nstruct S {\n    m: ",
    );
    assert_eq!(
        items[0],
        ("Message".to_string(), "from `types.ids`".to_string(), None)
    );
    assert!(items[1].2.is_some(), "`Kind` isn't in the list: {items:?}");
}
#[test]
fn an_alias_is_offered_under_its_alias_only() {
    let items = imported_items("use package::types::Message as Msg\n\nstruct S {\n    m: ");
    let labels: Vec<_> = items
        .iter()
        .map(|(l, d, _)| (l.as_str(), d.as_str()))
        .collect();
    assert!(
        labels.contains(&("Msg", "`Message` from `types.ids`")),
        "{items:?}"
    );
    assert!(
        !labels.iter().any(|(l, _)| *l == "Message"),
        "already imported as `Msg`: {items:?}"
    );
}
#[test]
fn a_glob_brings_in_every_type() {
    let items = imported_items("use package::types::*\n\nstruct S {\n    m: ");
    assert_eq!(items.len(), 2, "{items:?}");
    assert!(items.iter().all(|(_, _, edit)| edit.is_none()), "{items:?}");
}
#[test]
fn without_a_use_every_type_adds_one_at_the_top() {
    let items = imported_items("struct S {\n    m: ");
    assert_eq!(items.len(), 2, "{items:?}");
    assert!(items.iter().any(
        |(l, _, edit)| l == "Message" && edit.as_deref() == Some("use package::types::Message\n\n")
    ));
}
#[test]
fn a_type_declared_here_is_not_offered_from_another_file() {
    let source = "struct Message {\n    mine: bool\n}\n\nstruct S {\n    m: Message\n    n: ";
    let finished = format!("{source}bool\n}}\n");
    let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let others = [(
        Url::parse("file:///pkg/src/types.ids").unwrap(),
        TYPES.to_string(),
    )];
    let at = crate::text::offset_to_position(&finished, source.len());
    let labels: Vec<_> = get_completions_with_project(&finished, &uri, at, &others)
        .into_iter()
        .filter(|c| c.label == "Message")
        .map(|c| c.detail)
        .collect();
    assert_eq!(labels.len(), 1, "only the local `Message`: {labels:?}");
}
fn package_with_dependency(active_uri: &str) -> Vec<crate::project::source::SourceFile> {
    use crate::project::source::SourceFile;
    let _ = active_uri;
    vec![
        SourceFile::local(
            Url::parse("file:///pkg/config.idp").unwrap(),
            "congregation app\nspecification_version = 1\n\ndependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n".to_string(),
        ),
        SourceFile::local(Url::parse("file:///pkg/src/types.ids").unwrap(), "struct User {\n    id: u64\n}\n".to_string()),
        SourceFile::of_dependency(
            Url::parse("file:///shared/src/models.ids").unwrap(),
            "/// A shared thing\nstruct Thing {\n    id: u64\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "models".to_string()],
        ),
    ]
}
#[test]
fn dependency_types_are_offered_after_the_packages_own() {
    let source = "struct S {\n    m: ";
    let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let others = package_with_dependency("file:///pkg/src/chat.ids");
    let end = crate::text::offset_to_position(source, source.len());
    let items = get_completions_with_project(source, &uri, end, &others);
    let user = items
        .iter()
        .find(|c| c.label == "User")
        .expect("the package's own type");
    let thing = items
        .iter()
        .find(|c| c.label == "Thing")
        .expect("the dependency's type");
    assert_eq!(user.sort_text.as_deref(), Some("~User"));
    assert_eq!(thing.sort_text.as_deref(), Some("~~Thing"));
    assert_eq!(
        thing.detail.as_deref(),
        Some("from `models.ids` (dependency `shared`) — adds `use shared::models::Thing`")
    );
    assert_eq!(
        thing.additional_text_edits.as_ref().unwrap()[0].new_text,
        "use shared::models::Thing\n\n"
    );
}

#[test]
fn a_deprecated_keyword_or_primitive_is_tagged_in_completions() {
    use comline_core::diagnostics::DiagnosticCode;
    use comline_core::edition::Edition;
    static DEPRECATED: vocabulary::Deprecation = vocabulary::Deprecation {
        word: "u8",
        since: Edition::E1,
        removed: None,
        replacement: Some("byte"),
        code: DiagnosticCode::warning("deprecation::u8"),
        note: "`byte` says what it is",
    };
    let lookup = |w: &str| (w == "u8").then_some(&DEPRECATED);

    let items = mark_deprecated_words(get_primitive_type_completions(), lookup);
    let u8 = items.iter().find(|i| i.label == "u8").unwrap();
    assert_eq!(
        u8.tags,
        Some(vec![lsp_types::CompletionItemTag::DEPRECATED])
    );
    assert!(u8
        .detail
        .as_deref()
        .unwrap()
        .contains("deprecated since edition 1"));
    let u16 = items.iter().find(|i| i.label == "u16").unwrap();
    assert_eq!(u16.tags, None);

    // Only a word of the language: a field or type of the same name isn't.
    let named = CompletionItem {
        label: "u8".to_string(),
        kind: Some(CompletionItemKind::FIELD),
        ..Default::default()
    };
    assert_eq!(mark_deprecated_words(vec![named], lookup)[0].tags, None);
}

#[test]
fn the_language_deprecates_no_completion_yet() {
    let items = completions_at("", 0, 0);
    assert!(!items.is_empty());
    assert!(items.iter().all(|i| i.tags.is_none()));
}
#[test]
fn an_unimported_own_type_adds_a_package_path_and_a_dependencys_type_its_own_name() {
    let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let files = vec![
        crate::project::source::SourceFile::local(
            Url::parse("file:///pkg/config.idp").unwrap(),
            "congregation app\nspecification_version = 1\n\ndependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n".to_string(),
        ),
        crate::project::source::SourceFile::local(
            Url::parse("file:///pkg/src/api/common.ids").unwrap(),
            "struct Error {\n    code: u32\n}\n".to_string(),
        ),
        crate::project::source::SourceFile::of_dependency(
            Url::parse("file:///shared/src/models.ids").unwrap(),
            "struct Thing {\n    id: u64\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "models".to_string()],
        ),
    ];
    let source = "struct S {\n    m: ";
    let items = get_completions_with_project(source, &uri, crate::text::offset_to_position(source, source.len()), &files);
    let detail = |label: &str| {
        items
            .iter()
            .find(|c| c.label == label)
            .and_then(|c| c.detail.clone())
            .unwrap_or_else(|| panic!("no {label}"))
    };
    assert_eq!(detail("Error"), "from `common.ids` — adds `use package::api::common::Error`");
    assert_eq!(detail("Thing"), "from `models.ids` (dependency `shared`) — adds `use shared::models::Thing`");

    let edit = |label: &str| {
        items
            .iter()
            .find(|c| c.label == label)
            .and_then(|c| c.additional_text_edits.as_ref())
            .map(|edits| edits[0].new_text.clone())
    };
    assert_eq!(edit("Error").as_deref(), Some("use package::api::common::Error\n\n"));
    assert_eq!(edit("Thing").as_deref(), Some("use shared::models::Thing\n\n"));
}

// ---- qualified references (ComlineProject/language-server#124, core#290) ----

use lsp_types::CompletionTextEdit;

/// A package of its own schemas (`types`, a directory `billing`), a dependency
/// and std, and the completions at the end of `source`, written in
/// `pkg/src/<file>`.
fn type_completions_in(file: &str, source: &str) -> Vec<CompletionItem> {
    completions_in_package(file, source, source.len())
}

/// [`type_completions_in`], with the cursor at byte `offset` of `source`.
fn completions_in_package(file: &str, source: &str, offset: usize) -> Vec<CompletionItem> {
    use crate::project::source::SourceFile;
    let uri = Url::parse(&format!("file:///pkg/src/{file}")).unwrap();
    let mut files = vec![
        SourceFile::local(
            Url::parse("file:///pkg/config.idp").unwrap(),
            "congregation app\nspecification_version = 1\n\ndependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n".to_string(),
        ),
        SourceFile::local(
            Url::parse("file:///pkg/src/types.ids").unwrap(),
            TYPES.to_string(),
        ),
        SourceFile::local(
            Url::parse("file:///pkg/src/billing/api.ids").unwrap(),
            "struct Invoice {\n    id: u64\n}\n".to_string(),
        ),
        SourceFile::local(
            Url::parse("file:///pkg/src/billing/ledger.ids").unwrap(),
            "struct Entry {\n    id: u64\n}\n".to_string(),
        ),
        SourceFile::of_dependency(
            Url::parse("file:///shared/src/models.ids").unwrap(),
            "struct Thing {\n    id: u64\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "models".to_string()],
        ),
    ];
    files.extend(crate::project::stdlib::files(&crate::project::stdlib::root()));
    // The file being edited isn't one of the other files.
    files.retain(|file| file.uri != uri);
    let at = crate::text::offset_to_position(source, offset);
    get_completions_with_project(source, &uri, at, &files)
}

fn type_completions(source: &str) -> Vec<CompletionItem> {
    type_completions_in("chat.ids", source)
}

fn labels_of(items: &[CompletionItem]) -> Vec<&str> {
    items.iter().map(|c| c.label.as_str()).collect()
}

#[test]
fn after_a_whole_namespace_use_the_namespace_completes_its_members() {
    let items = type_completions("use package::types\n\nstruct S {\n    a: types::");
    // The types it declares, not its protocol, nor a primitive.
    assert_eq!(labels_of(&items), ["Message", "Kind"]);
    let partial = type_completions("use package::types\n\nstruct S {\n    a: types::Me");
    assert_eq!(labels_of(&partial), ["Message", "Kind"], "the client filters by what's typed");
}

#[test]
fn a_bare_name_of_a_whole_namespace_is_not_offered_but_the_namespace_is() {
    let items = type_completions("use package::types\n\nstruct S {\n    a: ");
    let labels = labels_of(&items);
    assert!(!labels.contains(&"Message"), "no bare name from `types`: {labels:?}");
    assert!(!labels.contains(&"Kind"), "{labels:?}");

    // The name the `use` brought in, to go on with.
    let types = items.iter().find(|c| c.label == "types").expect("the namespace");
    assert_eq!(types.kind, Some(CompletionItemKind::MODULE));
    assert_eq!(types.insert_text.as_deref(), Some("types::"));
    assert_eq!(
        types.command.as_ref().map(|c| c.command.as_str()),
        Some("editor.action.triggerSuggest")
    );

    // And its types, written through it: no `use` to add.
    let message = items.iter().find(|c| c.label == "types::Message").expect("through `types`");
    assert_eq!(message.filter_text.as_deref(), Some("Message"));
    assert!(message.additional_text_edits.is_none(), "{message:?}");
}

#[test]
fn a_type_position_offers_the_names_in_scope_and_the_roots() {
    let items = type_completions("use package::types::Message as Msg\n\nstruct Local {\n    x: u8\n}\n\nstruct S {\n    a: ");
    let labels = labels_of(&items);
    // Declared here, an alias, a primitive.
    for expected in ["Local", "Msg", "u8"] {
        assert!(labels.contains(&expected), "{expected}: {labels:?}");
    }
    // The roots, which go on with `::`.
    for root in ["package", "parent", "self", "std", "shared"] {
        let item = items
            .iter()
            .find(|c| c.label == root)
            .unwrap_or_else(|| panic!("{root}: {labels:?}"));
        match &item.text_edit {
            Some(CompletionTextEdit::Edit(edit)) => assert_eq!(edit.new_text, format!("{root}::")),
            other => panic!("{root}: {other:?}"),
        }
        assert_eq!(
            item.command.as_ref().map(|c| c.command.as_str()),
            Some("editor.action.triggerSuggest")
        );
    }
    // Sorted after what is in scope.
    let sort = |label: &str| {
        items
            .iter()
            .find(|c| c.label == label)
            .and_then(|c| c.sort_text.clone().or_else(|| Some(c.label.clone())))
            .unwrap()
    };
    assert!(sort("Msg") < sort("package"), "{} {}", sort("Msg"), sort("package"));
}

#[test]
fn a_root_completes_the_next_segment() {
    let items = type_completions("struct S {\n    a: package::");
    assert_eq!(labels_of(&items), ["billing", "types"], "the package's own, no dependency");
    // A schema is gone through, so it asks for what is in it.
    let types = items.iter().find(|c| c.label == "types").unwrap();
    match &types.text_edit {
        Some(CompletionTextEdit::Edit(edit)) => assert_eq!(edit.new_text, "types::"),
        other => panic!("{other:?}"),
    }

    let items = type_completions("struct S {\n    a: package::billing::");
    assert_eq!(labels_of(&items), ["api", "ledger"]);
    let items = type_completions("struct S {\n    a: package::billing::api::");
    assert_eq!(labels_of(&items), ["Invoice"]);
    let items = type_completions("struct S {\n    a: package::types::");
    assert_eq!(labels_of(&items), ["Message", "Kind"]);
}

#[test]
fn a_dependency_and_std_complete_too() {
    let items = type_completions("struct S {\n    a: shared::");
    assert_eq!(labels_of(&items), ["models"]);
    let items = type_completions("struct S {\n    a: shared::models::");
    assert_eq!(labels_of(&items), ["Thing"]);

    let items = type_completions("struct S {\n    a: std::http::");
    assert!(items.iter().any(|c| c.label == "Request"), "{:?}", labels_of(&items));
    assert!(items.iter().any(|c| c.label == "HttpMethod"), "{:?}", labels_of(&items));
}

#[test]
fn a_name_through_a_namespace_use_or_an_alias_completes_what_is_under_it() {
    // The directory, then what is under it.
    let items = type_completions("use package::billing\n\nstruct S {\n    a: billing::");
    assert_eq!(labels_of(&items), ["api", "ledger"]);
    let items = type_completions("use package::billing\n\nstruct S {\n    a: billing::api::");
    assert_eq!(labels_of(&items), ["Invoice"]);

    // An alias stands for the namespace; the namespace's own name doesn't.
    let source = "use package::billing::api as b\n\nstruct S {\n    a: b::";
    assert_eq!(labels_of(&type_completions(source)), ["Invoice"]);
    let source = "use package::billing::api as b\n\nstruct S {\n    a: api::";
    assert!(type_completions(source).is_empty(), "`api` isn't in scope");
}

#[test]
fn a_name_that_is_no_qualifier_completes_nothing() {
    // A declaration of the file, or a name imported, has no `::` to go on with.
    let source = "struct Local {\n    x: u8\n}\n\nstruct S {\n    a: Local::";
    assert!(type_completions(source).is_empty());
    let source = "use package::types::Message\n\nstruct S {\n    a: Message::";
    assert!(type_completions(source).is_empty());
    assert!(type_completions("struct S {\n    a: nothing::").is_empty());
}

#[test]
fn parent_and_self_stay_in_the_package() {
    let items = type_completions_in("billing/ledger.ids", "struct S {\n    a: parent::");
    assert_eq!(labels_of(&items), ["api"], "the other schema of the directory");
    // The file's own declarations, read without the line being typed.
    let source = "struct Own {\n    id: u64\n}\n\nstruct S {\n    a: self::\n}\n";
    let at = source.find("self::").unwrap() + "self::".len();
    let items = completions_in_package("billing/ledger.ids", source, at);
    assert_eq!(labels_of(&items), ["Own", "S"]);
}

#[test]
fn an_auto_import_writes_an_item_use_never_a_namespace_use() {
    let items = type_completions("struct S {\n    a: ");
    let mut seen = 0;
    for item in &items {
        let Some(edits) = &item.additional_text_edits else {
            continue;
        };
        seen += 1;
        let written = edits[0].new_text.trim_end();
        assert!(
            written.starts_with("use ") && written.ends_with(&format!("::{}", item.label)),
            "`{}` adds `{written}`",
            item.label
        );
    }
    assert!(seen > 0, "something is offered to import");
}

/// The package's other files for the `@connection` completions: a manifest and
/// two protocols in sets.
fn connection_files() -> Vec<(Url, String)> {
    let file = |path: &str, text: &str| {
        (Url::parse(&format!("file:///pkg/{path}")).unwrap(), text.to_string())
    };
    vec![
        file("config.idp", "congregation app\nspecification_version = 1\n"),
        file(
            "src/ops.ids",
            "@connection = admin\nprotocol Ops {\n    function restart();\n}\n",
        ),
        file(
            "src/health.ids",
            "@connection = [admin, public]\nprotocol Health {\n    function ping();\n}\n",
        ),
    ]
}

/// The labels at the end of `source`, written in `pkg/src/chat.ids`, beside
/// `connection_files`.
fn connection_labels(source: &str) -> Vec<String> {
    let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let at = crate::text::offset_to_position(source, source.len());
    get_completions_with_project(source, &uri, at, &connection_files())
        .into_iter()
        .map(|c| c.label)
        .collect()
}

#[test]
fn after_connection_equals_the_packages_sets_are_offered() {
    assert_eq!(connection_labels("@connection = "), ["admin", "public"]);
    // Still being typed.
    assert_eq!(connection_labels("@connection = pu"), ["admin", "public"]);
}

#[test]
fn in_a_connection_list_the_sets_it_names_are_not_offered_again() {
    assert_eq!(connection_labels("@connection = ["), ["admin", "public"]);
    assert_eq!(connection_labels("@connection = [admin, "), ["public"]);
    assert_eq!(connection_labels("@connection = [admin, public, "), Vec::<String>::new());
}

#[test]
fn a_set_the_file_itself_writes_is_offered_too_but_not_the_one_being_typed() {
    let source = "@connection = reports\nprotocol Report {\n    function run();\n}\n\n@connection = rep";
    let labels = connection_labels(source);
    assert!(labels.contains(&"reports".to_string()), "{labels:?}");
    // What is being typed is nobody's set yet.
    let labels = connection_labels("@connection = brand_new");
    assert!(!labels.contains(&"brand_new".to_string()), "{labels:?}");
}

#[test]
fn with_no_set_anywhere_there_is_nothing_to_offer() {
    assert!(labels_at_end("@connection = ").is_empty());
}

#[test]
fn a_set_names_its_protocols() {
    let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let source = "@connection = ";
    let at = crate::text::offset_to_position(source, source.len());
    let items = get_completions_with_project(source, &uri, at, &connection_files());
    let admin = items.iter().find(|i| i.label == "admin").unwrap();
    assert_eq!(admin.detail.as_deref(), Some("set of 2 protocols"));
    let public = items.iter().find(|i| i.label == "public").unwrap();
    assert_eq!(public.detail.as_deref(), Some("set of `Health`"));
}

#[test]
fn other_annotations_are_not_given_set_names() {
    let labels = connection_labels("@envelope = ");
    assert!(!labels.contains(&"admin".to_string()), "{labels:?}");
    let labels = connection_labels("@connection_pool = ");
    assert!(!labels.contains(&"admin".to_string()), "{labels:?}");
}
