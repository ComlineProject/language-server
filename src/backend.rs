//
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

//
use crate::analysis::comline_toml::{self, is_comline_toml};
use crate::analysis::imports::namespace_of;
use crate::analysis::names::Names;
use crate::analysis::source::SourceFile;
use crate::analysis::stdlib;
use crate::dependencies;
use crate::document::DocumentStore;
use crate::workspace::{self, WorkspaceIndex};

//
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
        }
    }

    /// The project view `uri` is analysed in, minus `uri` itself: see
    /// [`Backend::package_view`].
    fn other_project_files(&self, uri: &Url) -> Vec<SourceFile> {
        let own = workspace::path_key(uri);
        self.package_view(uri)
            .into_iter()
            .filter(|f| match (&own, workspace::path_key(&f.uri)) {
                (Some(own), Some(key)) => *own != key,
                // Not a file (std's `comline-std:` documents): the URI itself.
                _ => f.uri != *uri,
            })
            .collect()
    }

    /// Everything `uri`'s package is analysed with: its schemas (open
    /// buffers, else their disk copies), its `config.idp` (which says what
    /// its dependencies are), and its dependencies' schemas under their
    /// declared names (see `dependencies`). A file outside any package sees
    /// only the open files outside any package.
    fn package_view(&self, uri: &Url) -> Vec<SourceFile> {
        let root = workspace::package_root(uri);
        let open = self.documents.all();
        let open_text = |url: &Url| {
            let key = workspace::path_key(url);
            open.iter()
                .find(|d| workspace::path_key(&d.uri) == key)
                .map(|d| d.text.clone())
        };

        let mut files: Vec<SourceFile> = open
            .iter()
            .filter(|d| {
                is_schema(&d.uri)
                    && !stdlib::is_std(&d.uri)
                    && workspace::package_root(&d.uri) == root
            })
            .map(|d| SourceFile::local(d.uri.clone(), d.text.clone()))
            .collect();
        files.extend(stdlib::files(&stdlib::root()));
        if root.is_none() {
            return files;
        }

        let open_keys: HashSet<Option<String>> =
            files.iter().map(|f| workspace::path_key(&f.uri)).collect();
        files.extend(
            self.workspace
                .package_files(uri)
                .into_iter()
                .filter(|(u, _)| !open_keys.contains(&workspace::path_key(u)))
                .map(|(u, text)| SourceFile::local(u, text)),
        );

        if let Some(manifest) = manifest_url(uri) {
            let text = open_text(&manifest)
                .or_else(|| std::fs::read_to_string(manifest.to_file_path().ok()?).ok());
            if let Some(text) = text {
                files.push(SourceFile::local(manifest, text));
            }
        }

        for dependency in self.workspace.dependencies_of(uri) {
            for (url, text) in dependency.files {
                let mut namespace = vec![dependency.name.clone()];
                namespace.extend(namespace_of(&url));
                let text = open_text(&url).unwrap_or(text);
                files.push(SourceFile::of_dependency(
                    url,
                    text,
                    &dependency.name,
                    namespace,
                ));
            }
            // Its manifest: what the package says about itself (`//!`).
            if let Some((url, text)) = dependency.manifest {
                let text = open_text(&url).unwrap_or(text);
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

    /// What a `comline.toml` is checked against: the package it generates
    /// (its `config.idp`, schemas and dependencies), seen as one of the
    /// package's schemas would see it. That's the package its `package`
    /// names, from the file's directory (docs#217), else the one in its own
    /// directory. Its paths (`generator`) stay the file's own.
    fn comline_toml_context(&self, uri: &Url) -> comline_toml::Context {
        let Some(dir) = file_dir(uri)
        else {
            return comline_toml::Context::default();
        };
        let named = self
            .text_of(uri)
            .and_then(|text| comline_toml::package_path(&text));
        let package = match named {
            Some(path) => {
                let package = plain(&dir.join(path));
                // Reported on the key; only the file's shape is checked.
                if !comline_core::package::config::is_package_path(&package) {
                    return comline_toml::Context::from_files::<SourceFile>(&[], Some(dir));
                }
                package
            }
            None => dir.clone(),
        };
        // A stand-in for a file under the package's `src/`: never read, it
        // only places the view.
        let probe = package
            .join(comline_core::package::layout::SCHEMAS_DIR)
            .join(".comline.toml.ids");
        let view = match Url::from_file_path(&probe) {
            Ok(probe) => self.package_view(&probe),
            Err(()) => vec![],
        };
        let mut view: Vec<SourceFile> = view
            .into_iter()
            .filter(|f| !stdlib::is_std(&f.uri))
            .collect();
        // `package_view` finds the manifest from the schemas root; without a
        // `src/` on disk, read it from beside `comline.toml` instead.
        if crate::analysis::source::own_manifest(&view).is_none() {
            if let Some(manifest) = manifest_in(&package) {
                if let Some(text) = self.text_of(&manifest) {
                    view.push(SourceFile::local(manifest, text));
                }
            }
        }
        comline_toml::Context::from_files(&view, Some(dir))
    }

    /// A file's text: its open buffer, else its disk copy.
    fn text_of(&self, url: &Url) -> Option<String> {
        self.open_text(&workspace::path_key(url))
            .or_else(|| std::fs::read_to_string(url.to_file_path().ok()?).ok())
    }

    /// The text of the open buffer whose path key is `key`.
    fn open_text(&self, key: &Option<String>) -> Option<String> {
        self.documents
            .get_all_uris()
            .into_iter()
            .find(|u| workspace::path_key(u) == *key)
            .and_then(|u| self.documents.get(&u))
            .map(|d| d.text)
    }

    /// Re-read the dependencies of the package whose `src/` is `src_root`,
    /// from its `config.idp` buffer if open, else from disk.
    fn reindex_dependencies(&self, src_root: &std::path::Path) {
        let manifest = src_root
            .parent()
            .map(|dir| dir.join(dependencies::MANIFEST));
        let open_text = manifest.and_then(|path| {
            self.open_text(&Url::from_file_path(&path).ok().and_then(|u| workspace::path_key(&u)))
        });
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
        self.publish_ids_diagnostics().await;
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

/// Whether `uri` is a `.ids` schema: neither a `.idp` nor a `comline.toml`,
/// which every schema handler must leave alone.
fn is_schema(uri: &Url) -> bool {
    !is_idp(uri) && !is_comline_toml(uri)
}

/// The `config.idp` of `uri`'s package (next to its `src/`), if it has one.
fn manifest_url(uri: &Url) -> Option<Url> {
    let path = uri.to_file_path().ok()?;
    manifest_in(comline_core::package::layout::schemas_root_for(&path)?.parent()?)
}

/// The `config.idp` in `dir`.
fn manifest_in(dir: &std::path::Path) -> Option<Url> {
    Url::from_file_path(dir.join(dependencies::MANIFEST)).ok()
}

/// `path` with its `.` and `..` taken out as written, as generation reads a
/// `comline.toml`'s `package`.
fn plain(path: &std::path::Path) -> PathBuf {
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

/// For a package manifest (`config.idp`), its package's `src/` directory.
fn manifest_package_src(uri: &Url) -> Option<PathBuf> {
    let path = uri.to_file_path().ok()?;
    if path.file_name()? != dependencies::MANIFEST {
        return None;
    }
    Some(
        path.parent()?
            .join(comline_core::package::layout::SCHEMAS_DIR),
    )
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
                                // Order must match the indices in
                                // `handlers::semantic_tokens` (`LEGEND_TYPES`).
                                token_types: vec![
                                    SemanticTokenType::KEYWORD,
                                    SemanticTokenType::TYPE,
                                    SemanticTokenType::STRING,
                                    SemanticTokenType::COMMENT,
                                    SemanticTokenType::NUMBER,
                                    SemanticTokenType::DECORATOR,
                                    SemanticTokenType::NAMESPACE,
                                    SemanticTokenType::VARIABLE,
                                ],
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

        // Parse and send diagnostics
        self.parse_and_publish_diagnostics(&uri).await;
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri;
        let version = params.text_document.version;

        // Each is the whole text as of then: the last one is what it is now.
        if let Some(change) = params.content_changes.into_iter().last() {
            tracing::debug!("Document changed: {}", uri);
            self.documents.update(&uri, version, change.text);

            // Re-parse and send diagnostics
            self.parse_and_publish_diagnostics(&uri).await;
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
        if let Some(src_root) = manifest_package_src(&uri) {
            self.reindex_dependencies(&src_root);
        }
        self.publish_ids_diagnostics().await;
    }

    async fn did_change_watched_files(&self, params: DidChangeWatchedFilesParams) {
        let mut changed = false;
        let mut reindex: Vec<PathBuf> = Vec::new();

        for change in params.changes {
            if let Some(src_root) = manifest_package_src(&change.uri) {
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
            // pin `comline check` just fetched into the deps cache).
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
            self.publish_ids_diagnostics().await;
            self.publish_open_manifest_diagnostics().await;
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
                &self.package_view(&uri),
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
                &self.package_view(&uri),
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
            let manifest = file_dir(&uri).and_then(|dir| manifest_in(&dir));
            let manifest_text = manifest.as_ref().and_then(|m| self.text_of(m));
            let actions = crate::handlers::comline_toml::code_actions(
                &document.text,
                &uri,
                &params,
                manifest.as_ref().zip(manifest_text.as_deref()),
            );
            return Ok((!actions.is_empty()).then_some(actions));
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
    /// Parse a document and publish diagnostics — `.idp` and `.ids` take
    /// different paths (different grammars, and `.idp` gets parse-error
    /// diagnostics only, no semantic validation pass — see
    /// `parser::IdpParseResult`'s doc comment for why).
    async fn parse_and_publish_diagnostics(&self, uri: &Url) {
        if is_comline_toml(uri) {
            self.publish_comline_toml_diagnostics(uri).await;
            return;
        }
        if is_idp(uri) {
            self.parse_and_publish_idp_diagnostics(uri).await;
            // A package manifest says what its dependencies are: what the
            // package's schemas resolve against changes with it.
            if let Some(src_root) = manifest_package_src(uri) {
                self.reindex_dependencies(&src_root);
                self.publish_ids_diagnostics().await;
            }
        } else {
            self.publish_ids_diagnostics().await;
        }
    }

    /// Re-check every open `.ids` file and publish its diagnostics. All of
    /// them, not just the one that changed: whether a name is imported, or
    /// declared somewhere at all, depends on the other files of its package
    /// too (`analysis::import_check`) - open or not. Parsed trees come from
    /// `analysis::parse_cache`, so only changed files are re-parsed.
    async fn publish_ids_diagnostics(&self) {
        use crate::analysis::diagnostics;
        use crate::analysis::project::Project;
        use crate::parser;

        let open: Vec<crate::document::Document> = self
            .documents
            .all()
            .into_iter()
            .filter(|d| is_schema(&d.uri) && !stdlib::is_std(&d.uri))
            .collect();

        let mut packages: BTreeMap<Option<String>, Vec<&crate::document::Document>> =
            BTreeMap::new();
        for document in &open {
            packages
                .entry(workspace::package_root(&document.uri))
                .or_default()
                .push(document);
        }

        for documents in packages.values() {
            let view = self.package_view(&documents[0].uri);
            let project = Project::new(view.iter());

            // What each file's names are is asked of the one `Names` the
            // package shares, which holds `Rc`s and so is dropped before the
            // first `await`.
            let computed: Vec<_> = {
                let names = Names::of(&project);
                documents
                    .iter()
                    .map(|document| {
                        // In the project exactly when it parsed cleanly.
                        let lsp_diagnostics = match project.index_of(&document.uri) {
                            Some(index) => {
                                diagnostics::project_diagnostics_with(&project, &names, index)
                            }
                            None => parser::parse(&document.text)
                                .map(|result| {
                                    diagnostics::generate_diagnostics(
                                        &document.text,
                                        &result.errors,
                                    )
                                })
                                .unwrap_or_default(),
                        };
                        (document, lsp_diagnostics)
                    })
                    .collect()
            };

            for (document, lsp_diagnostics) in computed {
                self.client
                    .publish_diagnostics(
                        document.uri.clone(),
                        lsp_diagnostics,
                        Some(document.version),
                    )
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

    /// Re-publish every open `config.idp`'s diagnostics - whether a
    /// dependency is fetched can change without the manifest itself changing.
    async fn publish_open_manifest_diagnostics(&self) {
        for uri in self.documents.get_all_uris() {
            if is_idp(&uri) {
                self.parse_and_publish_idp_diagnostics(&uri).await;
            }
        }
    }

    async fn parse_and_publish_idp_diagnostics(&self, uri: &Url) {
        use crate::analysis::diagnostics;
        use crate::analysis::project::Project;
        use crate::parser;
        use crate::util::keyword_span;

        let document = match self.documents.get(uri) {
            Some(doc) => doc,
            None => return,
        };

        match parser::parse_idp(&document.text) {
            Ok(result) => {
                let mut lsp_diagnostics =
                    diagnostics::generate_diagnostics(&document.text, &result.errors);
                if !result.has_errors() {
                    if let Some(package_dir) = file_dir(uri)
                    {
                        lsp_diagnostics.extend(dependencies::manifest_diagnostics(
                            &package_dir,
                            &document.text,
                        ));
                    }

                    // Anything else a build would reject: a non-numeric
                    // `specification_version`, a non-dictionary
                    // `code_generation`, an unrecognised top-level key, a
                    // malformed settings value. All of these were panics
                    // in core, which killed this process outright, so
                    // there was never an error here to report - a manifest
                    // a build refuses produced no editor feedback at all.
                    //
                    // Skipped when something above already said it:
                    // `manifest_diagnostics` covers the dependency block
                    // in more detail, and anchors its range at the entry
                    // rather than at the top of the file.
                    // The edition first (core#102): a missing or unknown
                    // `specification_version`, at its span and with its fix.
                    let edition = diagnostics::edition_config_diagnostics(&document.text);
                    let edition_said = !edition.is_empty();
                    lsp_diagnostics.extend(edition);

                    if let Some(message) = crate::analysis::source::manifest_error(
                        &document.text,
                        document.uri.to_file_path().ok().as_deref(),
                    ) {
                        // An unknown edition is the build's error too;
                        // the one above says it with a span and a fix.
                        let about_edition =
                            edition_said && message.contains("specification_version");
                        if !about_edition && !lsp_diagnostics.iter().any(|d| d.message == message) {
                            let (start, end) = crate::analysis::source::manifest_error_span(
                                &document.text,
                                &message,
                            );
                            lsp_diagnostics.push(dependencies::diagnostic(
                                &document.text,
                                (start, end),
                                DiagnosticSeverity::ERROR,
                                message,
                            ));
                        }
                    }

                    // A cross-package `settings = dep::settings::Name` that
                    // didn't resolve (undeclared dependency, missing block,
                    // ambiguous block, malformed shape) - `project_diagnostics`
                    // never sees this itself, since it only runs per `.ids`
                    // document, not on the manifest.
                    let view = self.package_view(uri);
                    let project = Project::new(view.iter());
                    if let Some(message) = project.settings_error.clone() {
                        lsp_diagnostics.push(dependencies::diagnostic(
                            &document.text,
                            keyword_span(&document.text, "settings"),
                            DiagnosticSeverity::ERROR,
                            message,
                        ));
                    }

                    // An entry of `connections` for a set no protocol is in.
                    lsp_diagnostics.extend(crate::analysis::connections::manifest_diagnostics(
                        &project,
                        &document.text,
                    ));

                    // The declared languages themselves, as `comline build`
                    // proves them: a generator for each version, none below
                    // a dependency's, and past the verified range a warning.
                    let dependency_languages = file_dir(uri)
                        .map(|dir| dependencies::dependency_languages(&dir, &document.text))
                        .unwrap_or_default();
                    lsp_diagnostics.extend(crate::analysis::generation::declaration_diagnostics(
                        &document.text,
                        &project.languages,
                        &project.settings,
                        &dependency_languages,
                    ));
                }

                if result.has_errors() {
                    tracing::debug!(
                        ".idp parse errors for {}: {} error(s)",
                        uri,
                        result.errors.len()
                    );
                } else {
                    tracing::debug!("Successfully parsed .idp {}", uri);
                }

                self.client
                    .publish_diagnostics(uri.clone(), lsp_diagnostics, Some(document.version))
                    .await;
            }
            Err(e) => {
                tracing::error!("Failed to parse .idp {}: {}", uri, e);
                self.client
                    .publish_diagnostics(uri.clone(), vec![], Some(document.version))
                    .await;
            }
        }
    }
}
