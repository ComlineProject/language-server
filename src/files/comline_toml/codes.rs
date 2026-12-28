//! The `code` of each diagnostic in a `comline.toml`, and the fixes their `data`
//! carries.

/// The text isn't TOML.
pub const SYNTAX: &str = "comline-toml::syntax";
/// A key the file doesn't have.
pub const UNKNOWN_KEY: &str = "comline-toml::unknown-key";
/// A value of the wrong type.
pub const WRONG_TYPE: &str = "comline-toml::wrong-type";
/// A value outside what the key accepts.
pub const BAD_VALUE: &str = "comline-toml::bad-value";
/// A key that moved out of `comline.toml`.
pub const MOVED_KEY: &str = "comline-toml::moved-key";
/// Anything else `comline generation` refuses in the file's shape.
pub const INVALID: &str = "comline-toml::invalid";
/// A language `config.idp` doesn't declare.
pub const UNDECLARED_LANGUAGE: &str = "comline-toml::undeclared-language";
/// A version its generator doesn't handle, or a language without one.
pub const LANG_VERSION: &str = "comline-toml::lang-version";
/// A `wire` key no visible package declares.
pub const UNDECLARED_WIRE_ENTRY: &str = "comline-toml::undeclared-wire-entry";
/// A wire entry the package uses that a target has no mapping for.
pub const UNMAPPED_WIRE_ENTRY: &str = "comline-toml::unmapped-wire-entry";
/// A `generator` path that isn't a file.
pub const GENERATOR_PATH: &str = "comline-toml::generator-path";
/// An installed component that is named and isn't there, or can't be used.
pub const COMPONENT: &str = "comline-toml::component";
/// An installed component that the user hasn't trusted yet.
pub const UNTRUSTED: &str = "comline-toml::untrusted-component";
/// A `package` that isn't a directory with a `config.idp`.
pub const PACKAGE_PATH: &str = "comline-toml::package-path";
/// A `[generate.target.dependency.<name>]` that configures what isn't
/// there: a dependency the package doesn't have, or a `config` file that's
/// missing.
pub const DEPENDENCY_CONFIG: &str = "comline-toml::dependency-config";

/// The fix a diagnostic's `data` carries.
pub const FIX_REPLACE: &str = "replace";
pub const FIX_DECLARE_LANGUAGE: &str = "declare-language";
