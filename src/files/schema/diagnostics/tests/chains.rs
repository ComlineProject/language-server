//! The chains behind a given-up guarantee (core#314): core's notes in the
//! message, and a warning for what the editor's view can't see.

use super::*;
use comline_core::diagnostics::Severity;
use comline_core::schema::ir::frozen::unit::Guarantee;
use comline_core::schema::ir::unverified::chain::{
    Chain, ChainCause, Chains, Hop, PackageLink, PackageRef,
};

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
