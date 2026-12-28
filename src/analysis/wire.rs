//! The package's own `wire`, for the protocols that don't write theirs, and what
//! each gives up with it.

use comline_core::package::config::ir::frozen::{self as config, FrozenUnit as ConfigUnit};
use comline_core::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
use comline_core::schema::ir::compiler::Compile;
use comline_core::schema::ir::frozen::unit::FrozenUnit;
use comline_core::schema::ir::frozen::unit_items;
use comline_core::schema::ir::package_wire::PackageWire;
use comline_core::schema::ir::unverified::{self, WireEntries};

use crate::analysis::project::Project;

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

/// Freezes the package's handshake into `units`, a schema of the package, and
/// then what each protocol gives up. What each takes from the package comes
/// back: it is read first, since a frozen handshake looks like its own.
pub(crate) fn freeze_given_up(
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
