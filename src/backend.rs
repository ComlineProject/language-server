//
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

//
use crate::analysis::comline_toml::{self, is_comline_toml};
use crate::analysis::format_config::{self, is_format_config};
use crate::analysis::imports::namespace_of;
use crate::analysis::names::Names;
use crate::analysis::project::Project;
use crate::analysis::source::{self, DeclaredLanguage, SourceFile};
use crate::analysis::{connections, diagnostics, generation, stdlib};
use crate::dependencies;
use crate::document::{Document, DocumentStore};
use crate::parser;
use crate::workspace::{self, WorkspaceIndex};

//
use comline_core::package::layout::SCHEMAS_DIR;
use dashmap::DashMap;
use lsp_types::*;
use tower_lsp::jsonrpc::Result;
use tower_lsp::{Client, LanguageServer};

pub struct Backend {
    client: Client,
    documents: DocumentStore,
    /// Every package schema on disk, open or not (see `workspace`).
    workspace: Arc<WorkspaceIndex>,
    /// The workspace folders, as filesystem paths.
    roots: RwLock<Vec<PathBuf>>,
    /// Each open `config.idp`'s last [`Backend::dependency_check`].
    dependency_checks: DashMap<Url, Arc<DependencyCheck>>,
}

/// What checking a `config.idp` takes from its dependencies, on disk.
struct DependencyCheck {
    /// The text it's for.
    manifest: String,
    diagnostics: Vec<Diagnostic>,
    languages: Vec<(String, DeclaredLanguage)>,
}

impl Backend {
    /// `comline/stdSource`: the text of a std file (`comline-std:/http.ids`),
    /// for a client to show it - std's files are virtual, never on disk.
    /// `null` for a URL that isn't one of them. Params: `{ "uri": ... }`.
    pub async fn std_source(&self, params: TextDocumentIdentifier) -> Result<Option<String>> {
        Ok(stdlib::source(&params.uri))
    }

    pub fn new(client: Client) -> Self {
        Self {
            client,
            documents: DocumentStore::new(),
            workspace: Arc::new(WorkspaceIndex::default()),
            roots: RwLock::new(Vec::new()),
            dependency_checks: DashMap::new(),
        }
    }

    /// The project view `uri` is analysed in, minus `uri` itself: see
    /// [`Backend::package_view`].
    fn other_project_files(&self, uri: &Url) -> Vec<SourceFile> {
        let own = workspace::path_key(uri);
        self.view_of(uri)
            .into_iter()
            .filter(|f| match (&own, workspace::path_key(&f.uri)) {
                (Some(own), Some(key)) => *own != key,
                // Not a file (std's `comline-std:` documents): the URI itself.
                _ => f.uri != *uri,
            })
            .collect()
    }

    /// The project view of the package `uri` belongs to, a schema or its
    /// `config.idp`.
    fn view_of(&self, uri: &Url) -> Vec<SourceFile> {
        self.package_view(workspace::package_src(uri).as_deref())
    }

    /// Everything the package whose `src/` is `src_root` is analysed with: its
    /// schemas (open buffers, else their disk copies), its `config.idp` (which
    /// says what its dependencies are), and its dependencies' schemas under
    /// their declared names (see `dependencies`). Files outside any package
    /// (`None`) see only the open files outside any package.
    fn package_view(&self, src_root: Option<&Path>) -> Vec<SourceFile> {
        let root = src_root.map(workspace::normalize);
        let mut files: Vec<SourceFile> = self
            .documents
            .all()
            .into_iter()
            .filter(|d| {
                is_schema(&d.uri)
                    && !stdlib::is_std(&d.uri)
                    && workspace::package_root(&d.uri) == root
            })
            .map(|d| SourceFile::local(d.uri, d.text))
            .collect();
        files.extend(stdlib::files(&stdlib::root()));
        let Some(src_root) = src_root else {
            return files;
        };

        let open_keys: HashSet<Option<String>> =
            files.iter().map(|f| workspace::path_key(&f.uri)).collect();
        files.extend(
            self.workspace
                .package_files(src_root)
                .into_iter()
                .filter(|(u, _)| !open_keys.contains(&workspace::path_key(u)))
                .map(|(u, text)| SourceFile::local(u, text)),
        );

        if let Some(manifest) = src_root.parent().and_then(manifest_in) {
            if let Some(text) = self.text_of(&manifest) {
                files.push(SourceFile::local(manifest, text));
            }
        }

        for dependency in self.workspace.dependencies_of(src_root) {
            for (url, text) in dependency.files {
                let mut namespace = vec![dependency.name.clone()];
                namespace.extend(namespace_of(&url));
                let text = self.open_text(&url).unwrap_or(text);
                files.push(SourceFile::of_dependency(
                    url,
                    text,
                    &dependency.name,
                    namespace,
                ));
            }
            // Its manifest: what the package says about itself (`//!`).
            if let Some((url, text)) = dependency.manifest {
                let text = self.open_text(&url).unwrap_or(text);
                files.push(SourceFile::of_dependency(
                    url,
                    text,
                    &dependency.name,
                    vec![dependency.name.clone()],
                ));
            }
        }

        files
    }

    /// What a `comline.toml` is checked against: the package it generates (its
    /// `config.idp`, schemas and dependencies), as its own schemas see it. Its
    /// paths (`generator`) stay the file's own.
    fn comline_toml_context(&self, uri: &Url) -> comline_toml::Context {
        let Some(dir) = file_dir(uri) else {
            return comline_toml::Context::default();
        };
        let mut view = match self.generated_package(uri) {
            Some(package) => self.package_view(Some(&package.join(SCHEMAS_DIR))),
            // Reported on the key; only the file's shape is checked.
            None => vec![],
        };
        view.retain(|f| !stdlib::is_std(&f.uri));
        comline_toml::Context::from_files(&view, Some(dir))
    }

    /// The directory of the package the `comline.toml` at `uri` generates: the
    /// one its `package` names, from the file's directory (docs#217), else its
    /// own. `None` when there's no package where it says.
    fn generated_package(&self, uri: &Url) -> Option<PathBuf> {
        let dir = file_dir(uri)?;
        let text = self.text_of(uri);
        let Some(path) = text.and_then(|text| comline_toml::package_path(&text)) else {
            return Some(dir);
        };
        let package = plain(&dir.join(path));
        comline_core::package::config::is_package_path(&package).then_some(package)
    }

    /// A file's text: its open buffer, else its disk copy.
    fn text_of(&self, url: &Url) -> Option<String> {
        self.open_text(url)
            .or_else(|| std::fs::read_to_string(url.to_file_path().ok()?).ok())
    }

    /// The text of a file's open buffer, however the client spells its URI.
    fn open_text(&self, url: &Url) -> Option<String> {
        let key = Some(workspace::path_key(url)?);
        self.documents
            .find(|uri| workspace::path_key(uri) == key)
            .map(|d| d.text)
    }

    /// Re-read the dependencies of the package whose `src/` is `src_root`,
    /// from its `config.idp` buffer if open, else from disk.
    fn reindex_dependencies(&self, src_root: &Path) {
        let manifest = src_root.parent().and_then(manifest_in);
        let open_text = manifest.and_then(|url| self.open_text(&url));
        self.workspace
            .index_dependencies(src_root, open_text.as_deref());
    }

    /// Every `.ids` file, all packages: open buffers first, then the disk
    /// copies of everything else.
    fn all_project_files(&self) -> Vec<(Url, String)> {
        let open: Vec<(Url, String)> = self
            .documents
            .get_all_uris()
            .into_iter()
            .filter(is_schema)
            .filter_map(|u| self.documents.get(&u).map(|d| (u, d.text)))
            .collect();
        let open_keys: HashSet<Option<String>> =
            open.iter().map(|(u, _)| workspace::path_key(u)).collect();

        let disk = self
            .workspace
            .all_files()
            .into_iter()
            .filter(|(u, _)| !open_keys.contains(&workspace::path_key(u)));

        open.into_iter().chain(disk).collect()
    }

    /// Index every package schema under the workspace folders, off the
    /// request loop, then re-check the open files against it.
    async fn scan_workspace(&self) {
        let roots = self.roots.read().map(|r| r.clone()).unwrap_or_default();
        let index = Arc::clone(&self.workspace);
        let scanned = tokio::task::spawn_blocking(move || {
            index.scan(&roots);
            for src_root in index.package_roots() {
                index.index_dependencies(&src_root, None);
            }
            index.len()
        })
        .await
        .unwrap_or(0);

        tracing::info!("Indexed {} schema file(s) in the workspace", scanned);
        // Each manifest was read from disk: an open one says otherwise.
        for uri in self.documents.get_all_uris() {
            if let Some(src_root) = workspace::manifest_package_src(&uri) {
                self.reindex_dependencies(&src_root);
            }
        }
        self.publish_diagnostics().await;
    }
}

/// Whether `uri` is a `.idp` (package/congregation config) document, as
/// opposed to a `.ids` schema. `DocumentStore` carries no language id (just
/// `{uri, version, text}`), so this is a plain extension check wherever it
/// matters — the schema handlers are built against
/// `comline_core::schema::idl::grammar::Document` and must not run on `.idp`
/// text. What the server hovers and completes there comes from
/// `handlers::hovers::idp` and `handlers::connections`; the rest is the
/// client's own (see `comline-vscode`'s `idpSchema.ts`).
fn is_idp(uri: &Url) -> bool {
    uri.path().ends_with(".idp")
}

/// Whether `uri` is a `.ids` schema: not a `.idp`, a `comline.toml` or a
/// `format.idf`, which every schema handler must leave alone.
fn is_schema(uri: &Url) -> bool {
    !is_idp(uri) && !is_comline_toml(uri) && !is_format_config(uri)
}

/// The `config.idp` in `dir`.
fn manifest_in(dir: &Path) -> Option<Url> {
    Url::from_file_path(dir.join(dependencies::MANIFEST)).ok()
}

/// `path` with its `.` and `..` taken out as written, as generation reads a
/// `comline.toml`'s `package`.
fn plain(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                plain.pop();
            }
            other => plain.push(other),
        }
    }
    plain
}

/// The directory of the file at `uri`.
fn file_dir(uri: &Url) -> Option<PathBuf> {
    uri.to_file_path().ok()?.parent().map(PathBuf::from)
}

#[tower_lsp::async_trait]
impl LanguageServer for Backend {
    async fn initialize(&self, params: InitializeParams) -> Result<InitializeResult> {
        tracing::info!("Initializing Comline Language Server");

        #[allow(deprecated)] // `root_uri`: the fallback for clients without workspace folders
        let folders: Vec<Url> = match params.workspace_folders {
            Some(folders) => folders.into_iter().map(|f| f.uri).collect(),
            None => params.root_uri.into_iter().collect(),
        };
        if let Ok(mut roots) = self.roots.write() {
            *roots = folders
                .iter()
                .filter_map(|u| u.to_file_path().ok())
                .collect();
        }

        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                text_document_sync: Some(TextDocumentSyncCapability::Kind(
                    TextDocumentSyncKind::FULL,
                )),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                completion_provider: Some(CompletionOptions {
                    // `:` / `(` / `>` (the back half of `->`) each mark the
                    // start of a type position; `@` marks the start of an
                    // annotation key; ` ` re-triggers a fresh request on
                    // every space so the suggestion list doesn't just
                    // vanish when a type position's `:`/`->`/`(` is
                    // followed by whitespace before the type itself (the
                    // default "trigger on word characters only" behavior
                    // otherwise closes the widget the moment a space is
                    // typed, with nothing re-opening it) — safe to request
                    // on every space since `completion::determine_context`
                    // is itself whitespace-tolerant and returns an
                    // appropriately narrow (often empty) list everywhere
                    // else.
                    trigger_characters: Some(
                        [".", ":", "(", ">", " ", "@"]
                            .iter()
                            .map(|s| s.to_string())
                            .collect(),
                    ),
                    ..Default::default()
                }),
                workspace: Some(WorkspaceServerCapabilities {
                    workspace_folders: Some(WorkspaceFoldersServerCapabilities {
                        supported: Some(true),
                        change_notifications: Some(OneOf::Left(true)),
                    }),
                    file_operations: None,
                }),
                definition_provider: Some(OneOf::Left(true)),
                references_provider: Some(OneOf::Left(true)),
                document_symbol_provider: Some(OneOf::Left(true)),
                workspace_symbol_provider: Some(OneOf::Left(true)),
                rename_provider: Some(OneOf::Right(RenameOptions {
                    prepare_provider: Some(true),
                    work_done_progress_options: WorkDoneProgressOptions::default(),
                })),
                document_formatting_provider: Some(OneOf::Left(true)),
                code_action_provider: Some(CodeActionProviderCapability::Options(
                    CodeActionOptions {
                        code_action_kinds: Some(vec![CodeActionKind::QUICKFIX]),
                        ..Default::default()
                    },
                )),
                semantic_tokens_provider: Some(
                    SemanticTokensServerCapabilities::SemanticTokensOptions(
                        SemanticTokensOptions {
                            legend: SemanticTokensLegend {
                                token_types: crate::handlers::semantic_tokens::LEGEND.to_vec(),
                                token_modifiers: vec![],
                            },
                            range: Some(false),
                            full: Some(SemanticTokensFullOptions::Bool(true)),
                            ..Default::default()
                        },
                    ),
                ),
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "Comline Language Server".to_string(),
                version: Some(crate::version::server_version()),
            }),
        })
    }

    async fn initialized(&self, _params: InitializedParams) {
        tracing::info!("Comline Language Server initialized");
        self.client
            .log_message(MessageType::INFO, "Comline LSP ready")
            .await;

        self.scan_workspace().await;
    }

    async fn shutdown(&self) -> Result<()> {
        tracing::info!("Shutting down Comline Language Server");
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let uri = params.text_document.uri;
        let text = params.text_document.text;
        let version = params.text_document.version;

        tracing::debug!("Document opened: {}", uri);
        self.documents.insert(uri.clone(), version, text);
        self.check_again(&uri).await;
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri;
        let version = params.text_document.version;

        // Each is the whole text as of then: the last one is what it is now.
        if let Some(change) = params.content_changes.into_iter().last() {
            tracing::debug!("Document changed: {}", uri);
            self.documents.update(&uri, version, change.text);
            self.check_again(&uri).await;
        }
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let uri = params.text_document.uri;
        tracing::debug!("Document closed: {}", uri);
        self.documents.remove(&uri);

        // Its buffer is gone from the project view (back to the disk copy,
        // if any), which can change what the other files' imports resolve to.
        self.client
            .publish_diagnostics(uri.clone(), vec![], None)
            .await;
        self.dependency_checks.remove(&uri);
        self.check_again(&uri).await;
    }

    async fn did_change_watched_files(&self, params: DidChangeWatchedFilesParams) {
        let mut changed = false;
        let mut reindex: Vec<PathBuf> = Vec::new();
        // An open formatter config may extend one that changed.
        let format_config = params.changes.iter().any(|c| is_format_config(&c.uri));

        for change in params.changes {
            if let Some(src_root) = workspace::manifest_package_src(&change.uri) {
                reindex.push(src_root);
                // Every package depending on this one shows its `//!` docs.
                if let Ok(path) = change.uri.to_file_path() {
                    reindex.extend(self.workspace.packages_depending_on(&path));
                }
                changed = true;
                continue;
            }
            if !change.uri.path().ends_with(".ids") {
                continue;
            }
            changed = true;
            if change.typ == FileChangeType::DELETED {
                self.workspace.remove(&change.uri);
            } else {
                self.workspace.refresh(&change.uri);
            }
            // A schema of some package's dependency (a sibling package, or a
            // pin `comline package check` just fetched into the deps cache).
            if let Ok(path) = change.uri.to_file_path() {
                reindex.extend(self.workspace.packages_depending_on(&path));
            }
        }

        reindex.sort();
        reindex.dedup();
        for src_root in &reindex {
            self.reindex_dependencies(src_root);
        }

        if changed {
            self.dependency_checks.clear();
            self.publish_diagnostics().await;
        }
        if format_config {
            for uri in self.documents.get_all_uris().into_iter().filter(is_format_config) {
                self.publish_format_config_diagnostics(&uri).await;
            }
        }
    }

    async fn did_change_workspace_folders(&self, params: DidChangeWorkspaceFoldersParams) {
        if let Ok(mut roots) = self.roots.write() {
            let removed: Vec<PathBuf> = params
                .event
                .removed
                .iter()
                .filter_map(|f| f.uri.to_file_path().ok())
                .collect();
            roots.retain(|r| !removed.contains(r));
            roots.extend(
                params
                    .event
                    .added
                    .iter()
                    .filter_map(|f| f.uri.to_file_path().ok()),
            );
        }
        self.scan_workspace().await;
    }

    async fn symbol(
        &self,
        params: WorkspaceSymbolParams,
    ) -> Result<Option<Vec<SymbolInformation>>> {
        use crate::handlers::symbols;
        let found = symbols::get_workspace_symbols(&self.all_project_files(), &params.query);
        Ok((!found.is_empty()).then_some(found))
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        if is_idp(&uri) {
            let Some(document) = self.documents.get(&uri) else {
                return Ok(None);
            };
            // `None` (cursor isn't inside a `settings` block) falls
            // through to VS Code's own idpSchema.ts-backed client
            // provider — an independent registration, merged by VS Code
            // with whatever the server returns, not middleware.
            use crate::handlers::hovers::idp;
            if let Some(found) = idp::get_idp_hover_info(&document.text, position) {
                return Ok(Some(found));
            }
            // A set's entry in `connections`: what the package's protocols
            // say of it, which only the server can.
            return Ok(crate::handlers::connections::idp_hover(
                &document.text,
                position,
                &self.view_of(&uri),
            ));
        }
        if is_comline_toml(&uri) {
            let Some(document) = self.documents.get(&uri) else {
                return Ok(None);
            };
            let context = self.comline_toml_context(&uri);
            return Ok(crate::handlers::comline_toml::hover(
                &document.text,
                position,
                &context,
            ));
        }
        if is_format_config(&uri) {
            return Ok(self.documents.get(&uri).and_then(|document| {
                crate::handlers::format_config::hover(&document.text, position)
            }));
        }

        tracing::debug!("Hover request for {} at {:?}", uri, position);

        let Some(document) = self.documents.get(&uri) else {
            return Ok(None);
        };

        let other_files = self.other_project_files(&uri);

        // Use our hover handler
        let found =
            crate::handlers::hovers::ids::get_hover_info_with_project(&document.text, &uri, position, &other_files);
        // On a protocol's name, `@envelope` or `@handshake`: what it speaks
        // and which guarantees it keeps, as `comline inspect` shows them.
        Ok(crate::handlers::protocol_summary::extend(
            found,
            &document.text,
            &uri,
            position,
            // Its guarantees come from the saved build: not shown while
            // the package has unsaved changes (the buffer's, another open
            // file's, or `config.idp`'s).
            || {
                let open = self.documents.all();
                crate::handlers::protocol_summary::unsaved_in_package(
                    &uri,
                    open.iter().map(|d| (&d.uri, d.text.as_str())),
                )
            },
        ))
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;

        if is_idp(&uri) {
            // Handled client-side (see idpSchema.ts), but for the sets the
            // package's protocols name that `connections` has no entry for.
            let Some(document) = self.documents.get(&uri) else {
                return Ok(None);
            };
            let items = crate::handlers::connections::idp_completion(
                &document.text,
                position,
                &self.view_of(&uri),
            );
            return Ok((!items.is_empty()).then_some(CompletionResponse::Array(items)));
        }
        if is_comline_toml(&uri) {
            let Some(document) = self.documents.get(&uri) else {
                return Ok(None);
            };
            let context = self.comline_toml_context(&uri);
            let items =
                crate::handlers::comline_toml::completion(&document.text, position, &context);
            return Ok((!items.is_empty()).then_some(CompletionResponse::Array(items)));
        }
        if is_format_config(&uri) {
            let Some(document) = self.documents.get(&uri) else {
                return Ok(None);
            };
            let items = crate::handlers::format_config::completion(&document.text, position);
            return Ok((!items.is_empty()).then_some(CompletionResponse::Array(items)));
        }

        tracing::debug!("Completion request for {} at {:?}", uri, position);

        let Some(document) = self.documents.get(&uri) else {
            return Ok(None);
        };

        // Use our completion handler
        use crate::handlers::completion;
        let completions = completion::get_completions_with_project(
            &document.text,
            &uri,
            position,
            &self.other_project_files(&uri),
        );

        Ok((!completions.is_empty()).then_some(CompletionResponse::Array(completions)))
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        if !is_schema(&uri) {
            return Ok(None);
        }

        tracing::debug!("Go-to-definition request for {} at {:?}", uri, position);

        let Some(document) = self.documents.get(&uri) else {
            return Ok(None);
        };

        let other_files = self.other_project_files(&uri);

        // Use our definition handler
        use crate::handlers::definition;
        Ok(definition::find_definition_with_project(
            &document.text,
            &uri,
            position,
            &other_files,
        ))
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        let include_declaration = params.context.include_declaration;

        if !is_schema(&uri) {
            return Ok(None);
        }

        tracing::debug!("Find references request for {} at {:?}", uri, position);

        let Some(document) = self.documents.get(&uri) else {
            return Ok(None);
        };

        // Use our references handler
        use crate::handlers::references;
        let refs = references::find_references_with_project(
            &document.text,
            &uri,
            position,
            include_declaration,
            &self.other_project_files(&uri),
        );

        Ok((!refs.is_empty()).then_some(refs))
    }

    async fn document_symbol(
        &self,
        params: DocumentSymbolParams,
    ) -> Result<Option<DocumentSymbolResponse>> {
        let uri = params.text_document.uri;

        if !is_schema(&uri) {
            return Ok(None);
        }

        tracing::debug!("Document symbols request for {}", uri);

        let Some(document) = self.documents.get(&uri) else {
            return Ok(None);
        };

        // Use our symbols handler
        use crate::handlers::symbols;
        let doc_symbols = symbols::get_document_symbols(&document.text, &uri);

        Ok((!doc_symbols.is_empty()).then_some(DocumentSymbolResponse::Nested(doc_symbols)))
    }

    async fn formatting(&self, params: DocumentFormattingParams) -> Result<Option<Vec<TextEdit>>> {
        let uri = params.text_document.uri;

        // No `is_idp` guard: `comline-formatter` has a style for `.idp` too.
        if is_comline_toml(&uri) {
            return Ok(None); // TOML, not Comline
        }
        if is_format_config(&uri) {
            return Ok(None); // `comline fmt` leaves its own config alone too
        }
        let language = if is_idp(&uri) { comline_formatter::Language::Package } else { comline_formatter::Language::Schema };
        tracing::debug!("Format request for {}", uri);

        let Some(document) = self.documents.get(&uri) else {
            return Ok(None);
        };
        let text = document.text.clone();
        drop(document);

        // The nearest `format.idf` or `comline-format.kdl` above the file, or
        // the defaults. A broken one is said, not guessed around.
        let config = match file_dir(&uri) {
            Some(dir) => comline_formatter::config::for_dir(&dir),
            None => Ok(comline_formatter::config::Config::default()),
        };
        let config = match config {
            Ok(config) => config,
            Err(error) => {
                self.client.show_message(MessageType::ERROR, format!("Formatting: {error}")).await;
                return Ok(None);
            }
        };

        use crate::handlers::formatting;
        match formatting::format_document(&text, language, &config.settings()) {
            Ok(edits) => Ok((!edits.is_empty()).then_some(edits)),
            // A syntax error is already a diagnostic; a rule conflict isn't.
            Err(comline_formatter::Error::Syntax(_)) => Ok(None),
            Err(error) => {
                self.client.show_message(MessageType::ERROR, format!("Formatting: {error}")).await;
                Ok(None)
            }
        }
    }

    async fn rename(&self, params: RenameParams) -> Result<Option<WorkspaceEdit>> {
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        let new_name = params.new_name;

        if !is_schema(&uri) {
            return Ok(None);
        }

        tracing::debug!(
            "Rename request for {} at {:?} to '{}'",
            uri,
            position,
            new_name
        );

        let Some(document) = self.documents.get(&uri) else {
            return Ok(None);
        };

        // Use our rename handler
        use crate::handlers::rename;
        Ok(rename::rename_symbol_with_project(
            &document.text,
            &uri,
            position,
            &new_name,
            &self.other_project_files(&uri),
        ))
    }

    async fn prepare_rename(
        &self,
        params: TextDocumentPositionParams,
    ) -> Result<Option<PrepareRenameResponse>> {
        let uri = params.text_document.uri;

        if !is_schema(&uri) {
            return Ok(None);
        }

        let Some(document) = self.documents.get(&uri) else {
            return Ok(None);
        };

        use crate::handlers::rename;
        Ok(rename::prepare_rename_with_project(
            &document.text,
            &uri,
            params.position,
            &self.other_project_files(&uri),
        )
        .map(PrepareRenameResponse::Range))
    }

    async fn code_action(&self, params: CodeActionParams) -> Result<Option<CodeActionResponse>> {
        let uri = params.text_document.uri.clone();

        let Some(document) = self.documents.get(&uri) else {
            return Ok(None);
        };

        if is_comline_toml(&uri) {
            let manifest = self
                .generated_package(&uri)
                .and_then(|dir| manifest_in(&dir));
            let manifest_text = manifest.as_ref().and_then(|m| self.text_of(m));
            let actions = crate::handlers::comline_toml::code_actions(
                &document.text,
                &uri,
                &params,
                manifest.as_ref().zip(manifest_text.as_deref()),
            );
            return Ok((!actions.is_empty()).then_some(actions));
        }

        if is_format_config(&uri) {
            return Ok(None);
        }

        if is_idp(&uri) {
            let Some(package_dir) = file_dir(&uri)
            else {
                return Ok(None);
            };
            let mut actions =
                crate::acceptance::code_actions(&package_dir, &uri, &document.text, &params);
            actions.extend(crate::handlers::code_actions::fix_actions(&uri, &params));
            return Ok((!actions.is_empty()).then_some(actions));
        }

        use crate::handlers::code_actions;
        let actions = code_actions::get_code_actions_with_project(
            &document.text,
            &uri,
            &params,
            &self.other_project_files(&uri),
        );
        Ok((!actions.is_empty()).then_some(actions))
    }

    async fn semantic_tokens_full(
        &self,
        params: SemanticTokensParams,
    ) -> Result<Option<SemanticTokensResult>> {
        let uri = params.text_document.uri;

        if !is_schema(&uri) {
            return Ok(None);
        }

        tracing::debug!("Semantic tokens request for {}", uri);

        let Some(document) = self.documents.get(&uri) else {
            return Ok(None);
        };

        // Use our semantic tokens handler directly
        Ok(crate::handlers::semantic_tokens::get_semantic_tokens(
            &document.text,
            &uri,
        ))
    }
}

impl Backend {
    /// The file at `uri` was opened, closed or changed: check it, and what
    /// depends on it.
    async fn check_again(&self, uri: &Url) {
        if is_comline_toml(uri) {
            self.publish_comline_toml_diagnostics(uri).await;
            return;
        }
        if is_format_config(uri) {
            self.publish_format_config_diagnostics(uri).await;
            return;
        }
        // A package manifest says what its dependencies are: what the
        // package's schemas resolve against changes with it.
        if let Some(src_root) = workspace::manifest_package_src(uri) {
            self.reindex_dependencies(&src_root);
        }
        self.publish_diagnostics().await;
    }

    /// Re-check every open file and publish its diagnostics. All of them, not
    /// just the one that changed: whether a name is imported, or declared
    /// somewhere at all, depends on the other files of its package too
    /// (`analysis::import_check`) - open or not - and what a `config.idp` says
    /// on its schemas. Parsed trees come from `analysis::parse_cache`, so only
    /// changed files are re-parsed.
    async fn publish_diagnostics(&self) {
        let mut packages: BTreeMap<Option<String>, Vec<Document>> = BTreeMap::new();
        for document in self.documents.all() {
            let has_a_package = is_schema(&document.uri) || is_idp(&document.uri);
            if has_a_package && !stdlib::is_std(&document.uri) {
                packages
                    .entry(workspace::package_root(&document.uri))
                    .or_default()
                    .push(document);
            }
        }

        for documents in packages.into_values() {
            let found = self.package_diagnostics(&documents);
            for (document, diagnostics) in documents.into_iter().zip(found) {
                self.client
                    .publish_diagnostics(document.uri, diagnostics, Some(document.version))
                    .await;
            }
        }

        // What an open `comline.toml` is checked against - the package's
        // languages, wire entries and schemas - may have just changed.
        for uri in self
            .documents
            .get_all_uris()
            .into_iter()
            .filter(is_comline_toml)
        {
            self.publish_comline_toml_diagnostics(&uri).await;
        }
    }

    /// The diagnostics of each of `documents`: open schemas and `config.idp`,
    /// all of one package.
    fn package_diagnostics(&self, documents: &[Document]) -> Vec<Vec<Diagnostic>> {
        let view = self.view_of(&documents[0].uri);
        let project = Project::new(view.iter());
        let names = Names::of(&project);
        documents
            .iter()
            .map(|document| {
                if is_idp(&document.uri) {
                    return self.manifest_diagnostics(document, &names);
                }
                // In the project exactly when it parsed cleanly.
                match project.index_of(&document.uri) {
                    Some(index) => diagnostics::project_diagnostics_with(&project, &names, index),
                    None => parser::parse(&document.text)
                        .map(|parsed| {
                            diagnostics::generate_diagnostics(&document.text, &parsed.errors)
                        })
                        .unwrap_or_default(),
                }
            })
            .collect()
    }

    async fn publish_comline_toml_diagnostics(&self, uri: &Url) {
        let Some(document) = self.documents.get(uri) else {
            return;
        };
        let context = self.comline_toml_context(uri);
        let diagnostics = comline_toml::diagnostics(&document.text, &context);
        self.client
            .publish_diagnostics(uri.clone(), diagnostics, Some(document.version))
            .await;
    }

    async fn publish_format_config_diagnostics(&self, uri: &Url) {
        let Some(document) = self.documents.get(uri) else {
            return;
        };
        let path = uri.to_file_path().ok();
        let diagnostics = format_config::diagnostics(&document.text, path.as_deref());
        self.client
            .publish_diagnostics(uri.clone(), diagnostics, Some(document.version))
            .await;
    }

    /// Everything wrong with the `config.idp` in `document`, the manifest of
    /// `names`' package.
    fn manifest_diagnostics(&self, document: &Document, names: &Names) -> Vec<Diagnostic> {
        let project = names.project();
        let text = &document.text;
        if let Err(errors) = parser::parse_idp(text) {
            return diagnostics::generate_diagnostics(text, &errors);
        }

        let dependencies = self.dependency_check(document);
        let mut found = dependencies.diagnostics.clone();

        // The edition first (core#102): a missing or unknown
        // `specification_version`, at its span and with its fix.
        let edition = diagnostics::edition_config_diagnostics(text);
        let edition_said = !edition.is_empty();
        found.extend(edition);

        // Anything else a build would reject: a non-numeric
        // `specification_version`, a non-dictionary `code_generation`, an
        // unrecognised top-level key, a malformed settings value.
        //
        // Skipped when something above already said it: the dependencies'
        // check covers their block in more detail, and anchors its range at
        // the entry rather than at the top of the file.
        let path = document.uri.to_file_path().ok();
        if let Some(message) = source::manifest_error(text, path.as_deref()) {
            // An unknown edition is the build's error too; the one above says
            // it with a span and a fix.
            let about_edition = edition_said && message.contains("specification_version");
            if !about_edition && !found.iter().any(|d| d.message == message) {
                let at = source::manifest_error_span(text, &message);
                found.push(dependencies::diagnostic(
                    text,
                    at,
                    DiagnosticSeverity::ERROR,
                    message,
                ));
            }
        }

        // A cross-package `settings = dep::settings::Name` that didn't resolve
        // (undeclared dependency, missing block, ambiguous block, malformed
        // shape) - `project_diagnostics_with` never says this itself, since it
        // only runs per `.ids` document, not on the manifest.
        if let Some(message) = &project.settings_error {
            found.push(dependencies::diagnostic(
                text,
                source::key_span(text, "settings"),
                DiagnosticSeverity::ERROR,
                message.clone(),
            ));
        }

        found.extend(diagnostics::package_unverified_diagnostics(names, text));

        // An entry of `connections` for a set no protocol is in.
        found.extend(connections::manifest_diagnostics(project, text));

        // The declared languages themselves, as `comline package build` proves them: a
        // generator for each version, none below a dependency's, and past the
        // verified range a warning.
        found.extend(generation::declaration_diagnostics(
            text,
            &project.languages,
            &project.settings,
            &dependencies.languages,
        ));
        found
    }

    /// What the `config.idp` in `document` takes from its dependencies. Each
    /// of them is compiled for it, so it's kept until the manifest or a file on
    /// disk changes, not done again for every change to a schema.
    fn dependency_check(&self, document: &Document) -> Arc<DependencyCheck> {
        if let Some(check) = self.dependency_checks.get(&document.uri) {
            if check.manifest == document.text {
                return Arc::clone(&check);
            }
        }
        let manifest = document.text.clone();
        let check = Arc::new(match file_dir(&document.uri) {
            Some(dir) => DependencyCheck {
                diagnostics: dependencies::manifest_diagnostics(&dir, &manifest),
                languages: dependencies::dependency_languages(&dir, &manifest),
                manifest,
            },
            None => DependencyCheck {
                diagnostics: vec![],
                languages: vec![],
                manifest,
            },
        });
        self.dependency_checks
            .insert(document.uri.clone(), Arc::clone(&check));
        check
    }
}
