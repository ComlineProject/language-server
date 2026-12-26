//! The generators and documentation renderers `comline component` installed, as
//! `comline generation` and `comline package build` use them: the generator for
//! each language where nothing names one, and the component `comline.toml`
//! names.
//!
//! Only what each answered when it was installed is read. Nothing is run,
//! installed or downloaded from here, and no generator is built in. Where there's
//! no store to know of (the browser), whoever links this library says which
//! generators it has ([`provide`]).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use comline_codegen::protocol::check_description;
use comline_codegen::Registry;
use comline_components::trust::{self, Standing, Trusted};
use comline_components::{Error, Installed, Kind, Name, Store};

/// The languages Comline releases a generator for, as they're declared: what a
/// reader calls each, and its component. The CLI offers the same ones.
const RELEASED: [(&str, &str, &str); 2] = [
    ("rust", "Rust", "comline/rust"),
    ("typescript", "TypeScript", "comline/typescript"),
];

static PROVIDED: OnceLock<Registry> = OnceLock::new();

/// The generators that whoever links this library has itself, which count as
/// built in: an installed one of Comline's takes the place of an older one. To
/// call once, before anything is checked; later calls change nothing.
pub fn provide(generators: Registry) {
    let _ = PROVIDED.set(generators);
}

fn provided() -> &'static Registry {
    #[cfg(test)]
    PROVIDED.get_or_init(tests::released);
    PROVIDED.get_or_init(Registry::new)
}

/// Why there's no generator for a language.
#[derive(Debug, PartialEq, Eq)]
pub enum Missing {
    /// Comline has one, which isn't installed: nothing's wrong with the package.
    NotInstalled(String),
    /// There's none to install, or several to choose from.
    None(String),
}

/// The generators that nothing in `comline.toml` has to name.
pub struct Generators {
    pub registry: Registry,
    /// The languages that several installed components offer, and Comline has
    /// no generator for.
    ambiguous: Vec<(String, String)>,
}

impl Generators {
    fn read(store: Option<&Store>, provided: &Registry) -> Self {
        let Some(store) = store else {
            let mut registry = Registry::new();
            provided.generators().for_each(|g| registry.register(*g));
            return Generators {
                registry,
                ambiguous: vec![],
            };
        };
        let (registry, problems) = store.generators(provided);
        let mut ambiguous = Vec::new();
        for problem in problems {
            if let Error::Ambiguous { what, .. } = &problem {
                ambiguous.push((what.clone(), problem.to_string()));
            } else {
                // The CLI says so too, and doesn't use that one either.
                tracing::warn!("{problem}");
            }
        }
        Generators {
            registry,
            ambiguous,
        }
    }

    /// Why there's no generator for `language`.
    pub fn missing(&self, language: &str) -> Missing {
        let is = |l: &str| l.eq_ignore_ascii_case(language);
        if let Some((_, why)) = self.ambiguous.iter().find(|(l, _)| is(l)) {
            return Missing::None(why.clone());
        }
        match RELEASED.iter().find(|(l, ..)| is(l)) {
            Some((_, title, name)) => Missing::NotInstalled(format!(
                "the {title} generator isn't installed - install it with `comline component add {name}`"
            )),
            None => Missing::None(format!("there's no {language} generator installed")),
        }
    }
}

/// What the store looked like when it was read.
type Seen = Option<(PathBuf, Option<SystemTime>)>;

/// The generators as they are now. The store is read again when something was
/// installed or removed: its directory's time changes with either.
pub fn generators() -> Arc<Generators> {
    static LAST: Mutex<Option<(Seen, Arc<Generators>)>> = Mutex::new(None);

    let store = store();
    let seen: Seen = store
        .as_ref()
        .map(|s| (s.root().to_path_buf(), changed(s.root())));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((when, generators)) = &*last {
        if *when == seen && !seen.as_ref().is_some_and(|(_, time)| recent(*time)) {
            return Arc::clone(generators);
        }
    }
    let generators = Arc::new(Generators::read(store.as_ref(), provided()));
    *last = Some((seen, Arc::clone(&generators)));
    generators
}

fn changed(root: &Path) -> Option<SystemTime> {
    std::fs::metadata(root).and_then(|m| m.modified()).ok()
}

/// Whether another change could still get the same time, as file systems count
/// it.
fn recent(time: Option<SystemTime>) -> bool {
    time.is_some_and(|t| t.elapsed().map_or(true, |age| age < Duration::from_secs(2)))
}

/// The store, if there's one to know of.
fn store() -> Option<Store> {
    #[cfg(test)]
    let root = tests::ROOT.with_borrow(|root| root.clone());
    #[cfg(not(test))]
    let root = comline_components::default_root();
    root.map(Store::at)
}

/// The file that says what the user trusts, if there's one to know of.
fn trust_file() -> Option<PathBuf> {
    #[cfg(test)]
    return tests::ROOT.with_borrow(|root| root.as_ref().map(|r| r.join("trust.json")));
    #[cfg(not(test))]
    trust::default_file()
}

/// Why `comline generation` and `comline doc` ask before they use `component`, or
/// refuse to where nobody can answer, and what to run about it. `None` when they
/// just use it.
pub fn untrusted(component: &Installed) -> Option<String> {
    let trusted = Trusted::read(&trust_file()?)
        // The CLI says so too, with what to do.
        .inspect_err(|e| tracing::warn!("{e}"))
        .ok()?;
    if trusted.standing(component) != Standing::Unsafe {
        return None;
    }
    let (name, version) = (&component.manifest.name, &component.manifest.version);
    Some(if let Some(file) = &component.linked {
        format!(
            "`{name}` is linked to a build, and not by you - if it's yours, link it again with \
             `comline component link {} --name {name}`",
            file.display()
        )
    } else if name.is_official() {
        format!(
            "`{name}` {version} has a name of Comline's own, but wasn't downloaded from Comline - \
             `comline component add {name}` makes sure of it"
        )
    } else {
        format!(
            "`{name}` {version} isn't trusted on this machine yet, and what it writes runs in your \
             programs - once you've looked at who makes it, `comline component trust {name}` \
             trusts this version"
        )
    })
}

/// The installed component that generates `language` where nothing names one.
pub fn default_generator(language: &str) -> Option<Installed> {
    let provided = provided().generators().find(|g| g.language == language);
    let version = provided.and_then(|g| semver::Version::parse(g.version).ok());
    // Several to choose from is reported as such.
    store()?.default_generator(language, version.as_ref()).ok()?
}

/// Which part of a `{ name = "...", version = "..." }` is wrong, and how.
#[derive(Debug, PartialEq, Eq)]
pub enum Unusable {
    /// It isn't a name.
    Name(String),
    /// It isn't a version.
    Version(String),
    /// None is installed under this name.
    Missing(String),
    /// Another version is, not this one.
    MissingVersion(String),
    /// It's installed, but can't do this.
    Component(String),
}

/// The installed component `name`, of `kind`: exactly `version`, else the newest
/// one. `None` when no store is known, so nothing can be said about it.
pub fn named(kind: Kind, name: &str, version: Option<&str>) -> Option<Result<Installed, Unusable>> {
    let store = store()?;
    Some(find(&store, kind, name, version))
}

fn find(
    store: &Store,
    kind: Kind,
    name: &str,
    version: Option<&str>,
) -> Result<Installed, Unusable> {
    let name: Name = name.parse().map_err(Unusable::Name)?;
    let version = version
        .map(|v| {
            semver::Version::parse(v)
                .map_err(|e| Unusable::Version(format!("`{v}` isn't a component's version: {e}")))
        })
        .transpose()?;
    let Some(found) = store.find(&name, version.as_ref()) else {
        let others = versions(store, name.as_str());
        return Err(match version {
            Some(version) if !others.is_empty() => Unusable::MissingVersion(format!(
                "`{name}` {version} isn't installed - installed: {}",
                others.join(", ")
            )),
            _ => {
                let own = RELEASED.iter().any(|(.., own)| *own == name.as_str());
                let from = if own { "" } else { " --from <repository>" };
                Unusable::Missing(format!(
                    "`{name}` isn't installed - install it with `comline component add {name}{from}`"
                ))
            }
        });
    };
    if found.manifest.kind != kind {
        let (is, not) = match kind {
            Kind::Generator => ("documentation renderer", "generator"),
            Kind::Renderer => ("generator", "documentation renderer"),
        };
        return Err(Unusable::Component(format!("`{name}` is a {is}, not a {not}")));
    }
    check_description(name.as_str(), &found.manifest.description).map_err(Unusable::Component)?;
    Ok(found)
}

fn versions(store: &Store, name: &str) -> Vec<String> {
    let mut components = store.list().components;
    components.retain(|c| c.manifest.name.as_str() == name);
    components
        .iter()
        .map(|c| c.manifest.version.to_string())
        .collect()
}

/// The names of the installed components of `kind`.
pub fn installed_names(kind: Kind) -> Vec<String> {
    let mut components = store().map(|s| s.list().components).unwrap_or_default();
    components.retain(|c| c.manifest.kind == kind);
    let mut names: Vec<String> = components
        .iter()
        .map(|c| c.manifest.name.to_string())
        .collect();
    names.dedup();
    names
}

/// The installed versions of the component `name`, the newest first.
pub fn installed_versions(name: &str) -> Vec<String> {
    store().map(|s| versions(&s, name)).unwrap_or_default()
}

#[cfg(test)]
pub mod tests {
    use std::cell::RefCell;

    use comline_codegen::protocol::{self, Description};
    use comline_components::{Manifest, New};

    use super::*;

    thread_local! {
        /// This test's store. The one of whoever runs the tests is never read.
        pub static ROOT: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// What Comline's released generators say of themselves.
    fn descriptions() -> [Manifest; 2] {
        [
            include_str!("../../tests/fixtures/components/comline-gen-rust.json"),
            include_str!("../../tests/fixtures/components/comline-gen-typescript.json"),
        ]
        .map(|json| serde_json::from_str(json).unwrap())
    }

    /// Comline's released generators, which every test here has.
    pub fn released() -> Registry {
        let root = std::env::temp_dir().join(format!("comline-lsp-released-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = TestStore(Store::at(root));
        for manifest in descriptions() {
            store.install(manifest.name.as_str(), manifest.description);
        }
        store.0.generators(&Registry::new()).0
    }

    /// An empty store, which this test's thread uses until this is dropped.
    pub struct TestStore(Store);

    impl TestStore {
        pub fn new(test: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("comline-lsp-components-{test}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            ROOT.set(Some(root.clone()));
            TestStore(Store::at(root))
        }

        fn install(&self, name: &str, description: Description) -> Installed {
            // Different for each, as a file is: its hash is what it's kept by.
            let version = description.languages.iter().map(|l| &l.version);
            let version = version.chain(description.renderers.iter().map(|r| &r.version));
            let section = format!("{name} {}", version.collect::<Vec<_>>()[0]);
            let mut wasm = b"\0asm\x01\0\0\0\0".to_vec();
            wasm.push(section.len() as u8 + 1);
            wasm.push(section.len() as u8);
            wasm.extend(section.as_bytes());
            let name: Name = name.parse().unwrap();
            let new = New {
                repository: trust::own_repository(&name),
                name,
                wasm: &wasm,
                description,
                symbols: None,
                source: None,
            };
            let installed = self.0.install(new).unwrap();
            self.trusted(|t| t.components.extend([(&installed.manifest).into()]));
            installed
        }

        /// Changes what's trusted, which everything installed here is at first.
        pub fn trusted(&self, change: impl FnOnce(&mut Trusted)) {
            let file = self.0.root().join("trust.json");
            let mut trusted = Trusted::read(&file).unwrap();
            change(&mut trusted);
            trusted.write(&file).unwrap();
        }

        /// A generator that says what Comline's Rust one does, for `language`,
        /// from `floor` on.
        pub fn generator(&self, name: &str, version: &str, language: &str, floor: &str) {
            let [rust, _] = descriptions();
            let mut description = rust.description;
            let info = &mut description.languages[0];
            info.id = language.into();
            info.version = version.into();
            info.versions.floor = floor.into();
            self.install(name, description);
        }

        pub fn renderer(&self, name: &str, version: &str) {
            let mut description = protocol::describe(&Registry::new());
            description.renderers = vec![serde_json::from_value(serde_json::json!({
                "id": "pages", "model_versions": [1], "version": version, "sites": false,
            }))
            .unwrap()];
            self.install(name, description);
        }

        fn remove(&self, name: &str) {
            let found = self.0.find(&name.parse().unwrap(), None).unwrap();
            self.0.remove(&found).unwrap();
        }
    }

    impl Drop for TestStore {
        fn drop(&mut self) {
            if ROOT.with_borrow(|root| root.as_deref() == Some(self.0.root())) {
                ROOT.set(None);
            }
            let _ = std::fs::remove_dir_all(self.0.root());
        }
    }

    fn floor(language: &str) -> Option<String> {
        let generators = generators();
        let mut targets = generators.registry.targets().into_iter();
        targets
            .find(|t| t.name == language)
            .map(|t| t.version.to_string())
    }

    #[test]
    fn what_is_installed_counts_without_a_restart() {
        let builtin = floor("rust");
        let store = TestStore::new("restart");
        assert_eq!(floor("rust"), builtin);
        assert_eq!(floor("go"), None);
        store.generator("acme/go", "1.0.0", "go", "1.20");
        store.generator("comline/rust", "99.0.0", "rust", "1.99.0");
        assert_eq!(floor("go").as_deref(), Some("1.20"));
        assert_eq!(floor("rust").as_deref(), Some("1.99.0"));
        store.remove("comline/rust");
        assert_eq!(floor("rust"), builtin);
    }

    #[test]
    fn what_is_not_trusted_says_what_to_run() {
        let store = TestStore::new("trust");
        store.generator("acme/go", "1.0.0", "go", "1.20");
        store.generator("comline/rust", "99.0.0", "rust", "1.99.0");
        let find = |name| named(Kind::Generator, name, None).unwrap().unwrap();
        assert_eq!(untrusted(&find("acme/go")), None);

        store.trusted(|t| t.components.clear());
        let why = untrusted(&find("acme/go")).unwrap();
        assert!(why.contains("`comline component trust acme/go`"), "{why}");
        assert_eq!(untrusted(&find("comline/rust")), None);

        // A file with a name of Comline's own.
        let mut file = find("comline/rust");
        file.manifest.repository = None;
        let why = untrusted(&file).unwrap();
        assert!(why.contains("`comline component add comline/rust`"), "{why}");

        // A build that the store links, and the user didn't.
        let description = find("acme/go").manifest.description;
        let build = Path::new("go.wasm");
        let linked = store.0.link("me/go".parse().unwrap(), build, b"", description);
        let linked = linked.unwrap();
        let why = untrusted(&linked).unwrap();
        assert!(why.contains("--name me/go`"), "{why}");
        let place = linked.linked.clone().unwrap();
        store.trusted(|t| t.links.extend([("me/go".into(), place)]));
        assert_eq!(untrusted(&linked), None);

        // What can't be read isn't a reason to say anything here.
        std::fs::write(store.0.root().join("trust.json"), "{").unwrap();
        assert_eq!(untrusted(&find("acme/go")), None);
    }

    #[test]
    fn why_a_language_has_no_generator() {
        let store = TestStore::new("missing");
        let why = |generators: &Generators, language| match generators.missing(language) {
            Missing::None(why) => why,
            other => panic!("{other:?}"),
        };
        assert!(why(&generators(), "go").contains("no go generator"));
        store.generator("acme/go", "1.0.0", "go", "1.20");
        store.generator("other/go", "1.0.0", "go", "1.20");
        let several = why(&generators(), "go");
        assert!(several.contains("`acme/go`, `other/go`"), "{several}");
        assert_eq!(floor("go"), None);

        let none = Generators::read(Some(&Store::at(store.0.root())), &Registry::new());
        for (language, command) in [
            ("rust", "comline component add comline/rust`"),
            ("TypeScript", "comline component add comline/typescript`"),
        ] {
            let missing = none.missing(language);
            assert!(
                matches!(&missing, Missing::NotInstalled(why) if why.contains(command)),
                "{missing:?}"
            );
        }
    }

    #[test]
    fn a_named_component_is_found_or_says_what_is_wrong() {
        let find = |kind, name, version| named(kind, name, version).unwrap();
        assert!(named(Kind::Generator, "acme/go", None).is_none(), "no store");
        let store = TestStore::new("named");
        store.generator("acme/go", "1.0.0", "go", "1.20");
        store.generator("acme/go", "1.1.0", "go", "1.20");
        store.renderer("acme/pages", "0.1.0");

        let newest = find(Kind::Generator, "acme/go", None).unwrap();
        assert_eq!(newest.manifest.version.to_string(), "1.1.0");
        let exact = find(Kind::Generator, "acme/go", Some("1.0.0")).unwrap();
        assert_eq!(exact.manifest.version.to_string(), "1.0.0");
        assert!(find(Kind::Renderer, "acme/pages", None).is_ok());

        let wrong = |kind, name, version| find(kind, name, version).unwrap_err();
        assert!(matches!(wrong(Kind::Generator, "go", None), Unusable::Name(_)));
        assert!(matches!(
            wrong(Kind::Generator, "acme/go", Some("1")),
            Unusable::Version(_)
        ));
        assert!(matches!(
            wrong(Kind::Generator, "acme/rust", Some("1.0.0")),
            Unusable::Missing(why) if why.contains("comline component add acme/rust --from <repository>")
        ));
        assert_eq!(
            wrong(Kind::Generator, "acme/go", Some("2.0.0")),
            Unusable::MissingVersion(
                "`acme/go` 2.0.0 isn't installed - installed: 1.1.0, 1.0.0".into()
            )
        );
        assert_eq!(
            wrong(Kind::Generator, "acme/pages", None),
            Unusable::Component("`acme/pages` is a documentation renderer, not a generator".into())
        );
        assert_eq!(installed_names(Kind::Generator), ["acme/go"]);
        assert_eq!(installed_names(Kind::Renderer), ["acme/pages"]);
        assert_eq!(installed_versions("acme/go"), ["1.1.0", "1.0.0"]);
    }
}
