//! Code intelligence service shared by all editors: the project index plus framework providers.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use laravel::Laravel;
use php_analysis::{CompletionItem, Document, StringProvider, TextEdit, Unresolved};
use php_index::{Index, Location};

pub struct Intel {
    root: PathBuf,
    index: RwLock<Index>,
    laravel: RwLock<Option<Laravel>>,
    /// Model columns/relations from Generate Helper Code, re-applied after reindexing.
    helpers: RwLock<Vec<laravel::helper::ModelHelp>>,
    columns: RwLock<laravel::columns::ColumnProvider>,
    framework: RwLock<laravel::framework::FrameworkProvider>,
    ready: AtomicBool,
    repo: Option<git::Repo>,
    /// Routes read from routes/*.php, with the files' modification stamp they were read at.
    routes: std::sync::Mutex<Option<(u128, Arc<Vec<laravel::route_refs::RouteRef>>)>>,
    /// Spelling: the bundled word list plus `.phpcraft/dictionary.txt`.
    dictionary: RwLock<spell::Dictionary>,
    /// Module aliases for JS/TS, read from tsconfig and vite.config once per project.
    js_resolve: std::sync::OnceLock<js_analysis::Resolve>,
    /// `git show HEAD:<path>` results, keyed by the HEAD commit they were read at: opening a
    /// tab must not start a process when HEAD hasn't moved.
    git_base: std::sync::Mutex<std::collections::HashMap<PathBuf, (Option<String>, Option<String>)>>,
}

/// PHP's built-in functions, asked from the `php` binary once (in the background: until then,
/// and without PHP, undefined functions aren't reported).
pub fn builtins() -> &'static php_analysis::Builtins {
    static BUILTINS: std::sync::OnceLock<php_analysis::Builtins> = std::sync::OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    static EMPTY: std::sync::LazyLock<php_analysis::Builtins> = std::sync::LazyLock::new(Default::default);
    STARTED.call_once(|| {
        std::thread::spawn(|| {
            let output = process::command(laravel::php_binary())
                .args(["-r", "echo implode(\"\\n\", get_defined_functions()['internal']);"])
                .output();
            let functions = output.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_lowercase()).filter(|l| !l.is_empty()).collect()).unwrap_or_default();
            let _ = BUILTINS.set(php_analysis::Builtins { functions });
        });
    });
    BUILTINS.get().unwrap_or(&EMPTY)
}

/// Where the on-disk index cache for `root` lives (one file per project).
fn index_cache_file(root: &std::path::Path) -> std::path::PathBuf {
    index_cache(root, ".bin")
}

/// The cache of the project's own files, written by the first pass of a scan: it is looked at
/// before `vendor` is read, so the two passes never write over each other.
fn own_index_cache_file(root: &std::path::Path) -> std::path::PathBuf {
    index_cache(root, "-own.bin")
}

fn index_cache(root: &std::path::Path, suffix: &str) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut hasher);
    crate::config::dir().join("index").join(format!("{:016x}{suffix}", hasher.finish()))
}

impl Intel {
    pub fn new(root: &Path) -> Arc<Self> {
        Arc::new(Self {
            root: root.to_path_buf(),
            index: RwLock::new(Index::new()),
            laravel: RwLock::new(
                laravel::is_laravel_project(root).then(|| Laravel::for_project(root)),
            ),
            helpers: RwLock::new(Vec::new()),
            columns: RwLock::new(Default::default()),
            framework: RwLock::new(Default::default()),
            ready: AtomicBool::new(false),
            repo: git::Repo::discover(root),
            routes: Default::default(),
            dictionary: RwLock::new(spell::Dictionary::load(root)),
            js_resolve: Default::default(),
            git_base: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    /// Builds the index; runs on a background thread.
    ///
    /// Two passes: the project's own files first, published as soon as they are read so
    /// completion and go to declaration work while the dependencies are still being parsed,
    /// then the whole tree with `vendor` in it.
    pub fn scan(&self) {
        let started = Instant::now();
        spell::warm_up();
        let stubs_dir = crate::config::dir().join("stubs");
        let stubs_cache = crate::config::dir().join("index").join("stubs.bin");
        let mut own = Index::scan_cached_skipping(
            &self.root,
            Some(&own_index_cache_file(&self.root)),
            php_index::DEPENDENCY_DIRS,
        );
        // PHP's own classes and functions (the bundled stubs), unpacked once next to the caches.
        // They are needed by the first pass too: `str_replace` and `Exception` are not in the
        // project's own code.
        if let Some(stubs) = php_index::stubs::unpack(&stubs_dir) {
            own.add_dir(&stubs, Some(&stubs_cache));
        }
        if self.is_laravel() {
            laravel::register_mixins(&mut own);
        }
        eprintln!(
            "indexed the project's own {} classes in {:.1?}",
            own.class_count(),
            started.elapsed()
        );
        *self.index.write().unwrap() = own;
        self.ready.store(true, Ordering::Release);

        let mut index = Index::scan_cached(&self.root, Some(&index_cache_file(&self.root)));
        if let Some(stubs) = php_index::stubs::unpack(&stubs_dir) {
            index.add_dir(&stubs, Some(&stubs_cache));
        }
        if self.is_laravel() {
            laravel::register_mixins(&mut index);
        }
        eprintln!(
            "indexed {} classes in {:.1?}",
            index.class_count(),
            started.elapsed()
        );
        *self.index.write().unwrap() = index;
        if self.is_laravel() {
            self.generate_helpers();
        }
    }

    /// Generate Helper Code: computes model columns/relations and adds them to the index.
    /// Returns (models, members). Blocking.
    pub fn generate_helpers(&self) -> (usize, usize) {
        let Some(root) = self.laravel_root() else {
            return (0, 0);
        };
        let settings = laravel::settings::LaravelSettings::load(&self.root).helper;
        let helpers = {
            let index = self.index.read().unwrap();
            laravel::helper::model_helpers(&index, &root, &settings)
        };
        let members = helpers.iter().map(|h| h.members.len()).sum();
        let models = helpers.len();
        *self.columns.write().unwrap() = laravel::columns::ColumnProvider::new(&helpers);
        let framework = {
            let index = self.index.read().unwrap();
            laravel::framework::FrameworkProvider::new(&root, &index, &helpers)
        };
        *self.framework.write().unwrap() = framework;
        *self.helpers.write().unwrap() = helpers;
        self.apply_helpers(None);
        (models, members)
    }

    /// Re-applies helper members, to every model or only those declared in `path`.
    fn apply_helpers(&self, path: Option<&Path>) {
        let helpers = self.helpers.read().unwrap();
        let mut index = self.index.write().unwrap();
        for help in helpers.iter() {
            let in_file =
                path.is_none_or(|p| index.class(&help.fqn).is_some_and(|c| &*c.path == p));
            if in_file {
                index.augment(&help.fqn, help.members.clone());
            }
        }
    }

    /// Remove Model PhpDocs: strips `@property`/`@method` docblock lines from project models.
    /// Returns the files changed.
    pub fn remove_model_phpdocs(&self) -> Vec<PathBuf> {
        let Some(root) = self.laravel_root() else {
            return Vec::new();
        };
        let models = laravel::helper::project_models(&self.index.read().unwrap(), &root);
        let mut changed = Vec::new();
        for model in models {
            let Ok(source) = std::fs::read_to_string(&model.path) else {
                continue;
            };
            if let Some(updated) = laravel::helper::remove_model_phpdocs(&source)
                && std::fs::write(&model.path, &updated).is_ok()
            {
                self.update_file(&model.path, &updated);
                changed.push(model.path.to_path_buf());
            }
        }
        changed
    }

    pub fn repo(&self) -> Option<&git::Repo> {
        self.repo.as_ref()
    }

    /// The file at HEAD, for gutter change markers. New/untracked files yield `None`.
    /// The HEAD version of a file, from the cache while HEAD is where it was.
    pub fn git_base(&self, path: &Path) -> Option<String> {
        let repo = self.repo.as_ref()?;
        let head = self.head_mark(repo);
        let mut cache = self.git_base.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((mark, text)) = cache.get(path)
            && *mark == head
        {
            return text.clone();
        }
        let text = repo.show("HEAD", &repo.relative(path)?);
        if cache.len() > 500 {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), (head, text.clone()));
        text
    }

    /// Where HEAD points, without running git: the branch ref file, or the commit itself.
    ///
    /// A ref kept in `packed-refs` falls back to that file's stamp — git rewrites it whenever
    /// the refs move, so a stale answer is only possible within the same second.
    fn head_mark(&self, repo: &git::Repo) -> Option<String> {
        let git_dir = repo.root().join(".git");
        let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
        let head = head.trim();
        let Some(reference) = head.strip_prefix("ref: ") else {
            return Some(head.to_string());
        };
        match std::fs::read_to_string(git_dir.join(reference)) {
            Ok(sha) => Some(format!("{reference}:{}", sha.trim())),
            Err(_) => std::fs::metadata(git_dir.join("packed-refs"))
                .and_then(|m| m.modified())
                .ok()
                .map(|stamp| format!("{reference}:{stamp:?}")),
        }
    }

    pub fn git_blame(&self, path: &Path) -> Option<Vec<git::BlameLine>> {
        let repo = self.repo.as_ref()?;
        repo.blame(&repo.relative(path)?).ok()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn is_laravel(&self) -> bool {
        self.laravel.read().unwrap().is_some()
    }

    pub fn class_count(&self) -> usize {
        self.index.read().unwrap().class_count()
    }

    /// Re-reads `.phpcraft/laravel.json` (after the settings dialog).
    pub fn reload_settings(&self) {
        *self.laravel.write().unwrap() =
            laravel::is_laravel_project(&self.root).then(|| Laravel::for_project(&self.root));
    }

    fn with_providers<R>(&self, f: impl FnOnce(&[&dyn StringProvider]) -> R) -> R {
        let laravel = self.laravel.read().unwrap();
        let columns = self.columns.read().unwrap();
        let framework = self.framework.read().unwrap();
        let mut providers: Vec<&dyn StringProvider> =
            laravel.iter().map(|l| l as &dyn StringProvider).collect();
        providers.push(&*columns);
        providers.push(&*framework);
        f(&providers)
    }

    /// Laravel application root (may differ from the project root via settings).
    pub fn laravel_root(&self) -> Option<PathBuf> {
        self.laravel
            .read()
            .unwrap()
            .as_ref()
            .map(|l| l.root().to_path_buf())
    }

    /// Drops a file from the index (after it was renamed or deleted).
    pub fn remove_file(&self, path: &Path) {
        self.index.write().unwrap().remove_file(path);
    }

    pub fn update_file(&self, path: &Path, source: &str) {
        if path.extension().is_some_and(|e| e == "php") {
            self.index.write().unwrap().update_file(path, source);
            // Migrations change columns; everything else just needs its helpers back.
            let is_model = self.helpers.read().unwrap().iter().any(|h| {
                self.index
                    .read()
                    .unwrap()
                    .class(&h.fqn)
                    .is_some_and(|c| &*c.path == path)
            });
            if is_model || path.components().any(|c| c.as_os_str() == "migrations") {
                self.generate_helpers();
            } else {
                self.apply_helpers(Some(path));
            }
        }
    }

    /// Runs `f` on the parsed file and the index (Code ▸ Generate and other one-off analyses).
    pub fn with_doc<T>(&self, path: &Path, source: &str, f: impl FnOnce(&Document, &php_index::Index) -> T) -> Option<T> {
        let index = self.index.read().unwrap();
        let doc = Document::parse(path, source)?;
        Some(f(&doc, &index))
    }

    /// Routes from routes/*.php (re-read when those files change).
    fn route_refs(&self) -> Arc<Vec<laravel::route_refs::RouteRef>> {
        let root = self.laravel_root().unwrap_or_else(|| self.root.clone());
        let mut files = Vec::new();
        let mut stack = vec![root.join("routes")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() { stack.push(path) } else { files.push(path) }
            }
        }
        let stamp: u128 = files
            .iter()
            .filter_map(|f| f.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .sum::<u128>()
            + files.len() as u128;
        let mut cache = self.routes.lock().unwrap();
        match cache.as_ref() {
            Some((s, routes)) if *s == stamp => routes.clone(),
            _ => {
                let routes = Arc::new(laravel::route_refs::route_refs(&root));
                *cache = Some((stamp, routes.clone()));
                routes
            }
        }
    }

    /// The gutter's two analysis marks from **one** parse: the inheritance arrows and the
    /// routes that dispatch here. They are recomputed on every keystroke, and parsing the
    /// file twice for them was the largest cost left in the editor.
    pub fn gutter_marks(
        &self,
        path: &Path,
        source: &str,
    ) -> (Vec<php_analysis::InheritanceMark>, Vec<(usize, Vec<(String, Location)>)>) {
        let routes = if self.is_laravel() { Some(self.route_refs()) } else { None };
        let Some(doc) = Document::parse(path, source) else { return (Vec::new(), Vec::new()) };
        let inheritance = if self.is_ready() {
            let index = self.index.read().unwrap();
            php_analysis::inheritance_marks(&doc, &index)
        } else {
            Vec::new()
        };
        let routes = routes.map(|routes| Self::route_marks_in(&doc, source, &routes)).unwrap_or_default();
        (inheritance, routes)
    }

    /// Lines of `source` (classes and methods) that routes dispatch to, with each route's
    /// label and location: the controller gutter marks.
    pub fn route_marks(&self, path: &Path, source: &str) -> Vec<(usize, Vec<(String, Location)>)> {
        if !self.is_laravel() {
            return Vec::new();
        }
        let routes = self.route_refs();
        let Some(doc) = Document::parse(path, source) else { return Vec::new() };
        Self::route_marks_in(&doc, source, &routes)
    }

    /// The route marks of an already parsed file.
    fn route_marks_in(
        doc: &Document,
        source: &str,
        routes: &[laravel::route_refs::RouteRef],
    ) -> Vec<(usize, Vec<(String, Location)>)> {
        let mut marks = Vec::new();
        for class in &doc.symbols.classes {
            let ours: Vec<&laravel::route_refs::RouteRef> = routes.iter().filter(|r| r.controller.eq_ignore_ascii_case(&class.fqn)).collect();
            if ours.is_empty() {
                continue;
            }
            let label = |r: &laravel::route_refs::RouteRef| format!("{} {}{}", r.verb, r.uri, r.name.as_ref().map(|n| format!("  ({n})")).unwrap_or_default());
            let line_of = |byte: usize| source[..byte.min(source.len())].matches('\n').count();
            let class_routes: Vec<(String, Location)> = ours.iter().filter(|r| r.method.is_none() || r.method.as_deref() == Some("__invoke")).map(|r| (label(r), r.location.clone())).collect();
            if !class_routes.is_empty() {
                marks.push((line_of(class.range.start), class_routes));
            }
            for member in class.members.iter().filter(|m| m.kind == php_index::MemberKind::Method) {
                let found: Vec<(String, Location)> = ours.iter().filter(|r| r.method.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(&member.name))).map(|r| (label(r), r.location.clone())).collect();
                if !found.is_empty() {
                    marks.push((line_of(member.range.start), found));
                }
            }
        }
        marks
    }

    /// The project's module aliases: `@/`, tsconfig `paths`, Vite `resolve.alias`.
    pub(crate) fn js_resolve(&self) -> &js_analysis::Resolve {
        self.js_resolve.get_or_init(|| js_analysis::Resolve::load(&self.root))
    }

    /// Reads a file for JS/TS resolution, preferring unsaved editor text.
    fn js_load<'a>(open: &'a [(PathBuf, String)]) -> impl Fn(&Path) -> Option<String> + 'a {
        move |path: &Path| {
            open.iter()
                .find(|(p, _)| p == path)
                .map(|(_, text)| text.clone())
                .or_else(|| std::fs::read_to_string(path).ok())
        }
    }

    /// Go to declaration in JavaScript / TypeScript / Vue script blocks.
    fn js_definition(&self, path: &Path, source: &str, offset: usize) -> Vec<Location> {
        let Some(doc) = js_analysis::parse(path, source) else { return Vec::new() };
        let load = |path: &Path| std::fs::read_to_string(path).ok();
        js_analysis::definition(&doc, offset, self.js_resolve(), &load)
            .into_iter()
            .map(|location| Location { path: location.path, range: location.range })
            .collect()
    }

    /// Completion from local declarations and the exports of imported modules.
    fn js_complete(&self, path: &Path, source: &str, offset: usize) -> Vec<CompletionItem> {
        let Some(doc) = js_analysis::parse(path, source) else { return Vec::new() };
        let load = |path: &Path| std::fs::read_to_string(path).ok();
        let (_, replace) = js_analysis::word_at(source, offset);
        js_analysis::complete(&doc, offset, self.js_resolve(), &load)
            .into_iter()
            .map(|(label, detail, kind)| {
                let kind = match kind {
                    js_analysis::Kind::Function => php_analysis::CompletionKind::Function,
                    js_analysis::Kind::Const | js_analysis::Kind::Enum => {
                        php_analysis::CompletionKind::Constant
                    }
                    _ => php_analysis::CompletionKind::Class,
                };
                CompletionItem::simple(label, detail, kind, replace.clone())
            })
            .collect()
    }

    /// The symbol under `offset`, for Find Usages.
    pub fn symbol_at(&self, path: &Path, source: &str, offset: usize) -> Option<php_analysis::Symbol> {
        if js_analysis::is_js(path) && js_analysis::in_script(source, offset) {
            let doc = js_analysis::parse(path, source)?;
            let load = |path: &Path| std::fs::read_to_string(path).ok();
            let symbol = js_analysis::resolve(&doc, offset, self.js_resolve(), &load)?;
            return Some(php_analysis::Symbol {
                name: symbol.name,
                declaration: Location { path: symbol.declaration.path, range: symbol.declaration.range },
                local: false,
            });
        }
        let index = self.index.read().unwrap();
        let doc = Document::parse(path, source)?;
        php_analysis::symbol_at(&doc, &index, offset)
    }

    /// Every usage of `symbol` in the project's PHP files (vendor/ excluded). `open` gives the
    /// text of files with unsaved changes. Runs on a background thread.
    pub fn find_usages(&self, symbol: &php_analysis::Symbol, open: &[(PathBuf, String)]) -> Vec<Location> {
        if js_analysis::is_js(&symbol.declaration.path) {
            let load = Self::js_load(open);
            let js_symbol = js_analysis::Symbol {
                name: symbol.name.clone(),
                declaration: js_analysis::Location {
                    path: symbol.declaration.path.clone(),
                    range: symbol.declaration.range.clone(),
                },
            };
            let mut found = Vec::new();
            for path in search::list_files(&self.root, false).into_iter().filter(|path| js_analysis::is_js(path)) {
                let Some(text) = load(&path) else { continue };
                let Some(doc) = js_analysis::parse(&path, &text) else { continue };
                for range in js_analysis::usages_in(&doc, &js_symbol, self.js_resolve(), &load) {
                    found.push(Location { path: path.clone(), range });
                }
            }
            return found;
        }
        let files: Vec<PathBuf> = if symbol.local {
            vec![symbol.declaration.path.clone()]
        } else {
            search::list_files(&self.root, false)
                .into_iter()
                .filter(|p| p.extension().is_some_and(|e| e == "php") && !p.to_string_lossy().ends_with(".blade.php"))
                .collect()
        };
        let index = self.index.read().unwrap();
        let mut found = Vec::new();
        for path in files {
            let text = match open.iter().find(|(p, _)| *p == path) {
                Some((_, text)) => text.clone(),
                None => match std::fs::read_to_string(&path) {
                    Ok(text) => text,
                    Err(_) => continue,
                },
            };
            if !text.contains(symbol.name.as_str()) {
                continue;
            }
            let Some(doc) = Document::parse(&path, &text) else { continue };
            found.extend(php_analysis::usages_in(&doc, &index, symbol).into_iter().map(|range| Location { path: path.clone(), range }));
        }
        found
    }

    /// The function or method containing `offset` (Call Hierarchy).
    pub fn caller_name(&self, path: &Path, text: &str, offset: usize) -> Option<String> {
        Document::parse(path, text).map(|doc| php_analysis::caller_name(&doc, offset))
    }

    /// Usages of `symbol` in one file's text.
    pub fn find_usages_in(&self, symbol: &php_analysis::Symbol, path: &Path, text: &str) -> Vec<std::ops::Range<usize>> {
        if js_analysis::is_js(path) {
            let Some(doc) = js_analysis::parse(path, text) else { return Vec::new() };
            let js_symbol = js_analysis::Symbol {
                name: symbol.name.clone(),
                declaration: js_analysis::Location {
                    path: symbol.declaration.path.clone(),
                    range: symbol.declaration.range.clone(),
                },
            };
            let load = |path: &Path| std::fs::read_to_string(path).ok();
            return js_analysis::usages_in(&doc, &js_symbol, self.js_resolve(), &load);
        }
        let index = self.index.read().unwrap();
        Document::parse(path, text).map(|doc| php_analysis::usages_in(&doc, &index, symbol)).unwrap_or_default()
    }

    pub fn goto(&self, path: &Path, source: &str, offset: usize) -> Vec<Location> {
        if path.to_string_lossy().ends_with(".twig") {
            return crate::twig::goto(&self.root, source, offset);
        }
        if js_analysis::is_js(path) && js_analysis::in_script(source, offset) {
            return self.js_definition(path, source, offset);
        }
        let index = self.index.read().unwrap();
        let doc = Document::parse(path, source);
        let found = doc
            .as_ref()
            .map(|doc| {
                self.with_providers(|p| php_analysis::goto_definition(doc, &index, offset, p))
            })
            .unwrap_or_default();
        if !found.is_empty() {
            return found;
        }
        // Blade templates aren't PHP code: fall back to text-based Laravel navigation.
        let text = self
            .laravel
            .read()
            .unwrap()
            .as_ref()
            .map(|l| l.text_goto(source, offset))
            .unwrap_or_default();
        if !text.is_empty() {
            return text;
        }
        // File paths in strings: `__DIR__.'/../bootstrap/app.php'`, `base_path('routes/web.php')`.
        let laravel_root = self.laravel_root().unwrap_or_else(|| self.root.clone());
        let helpers: Vec<(&str, PathBuf)> = [
            ("base_path", ""),
            ("app_path", "app"),
            ("config_path", "config"),
            ("database_path", "database"),
            ("lang_path", "lang"),
            ("public_path", "public"),
            ("resource_path", "resources"),
            ("storage_path", "storage"),
        ]
        .into_iter()
        .map(|(f, dir)| (f, laravel_root.join(dir)))
        .collect();
        let roots = [self.root.clone(), laravel_root.clone()];
        doc.and_then(|doc| php_analysis::file_path_at(&doc, offset, &helpers, &roots))
            .map(|path| vec![Location { path, range: 0..0 }])
            .unwrap_or_default()
    }

    /// Byte range to underline on ⌘+hover, if the symbol under `offset` navigates somewhere.
    pub fn link_at(
        &self,
        path: &Path,
        source: &str,
        offset: usize,
    ) -> Option<std::ops::Range<usize>> {
        if js_analysis::is_js(path) {
            let doc = js_analysis::parse(path, source)?;
            let (_, range) = doc.identifier_at(offset)?;
            return (!self.js_definition(path, source, offset).is_empty()).then_some(range);
        }
        let doc = Document::parse(path, source)?;
        let range =
            php_analysis::reference_range(&doc, offset).or_else(|| word_range(source, offset))?;
        (!self.goto(path, source, offset).is_empty()).then_some(range)
    }

    pub fn complete(&self, path: &Path, source: &str, offset: usize) -> Vec<CompletionItem> {
        let name = path.to_string_lossy();
        if name.ends_with(".twig") {
            return crate::twig::complete(&self.root, source, offset);
        }
        if js_analysis::is_js(path) && js_analysis::in_script(source, offset) {
            return self.js_complete(path, source, offset);
        }
        // Blade: section / stack names, component props as attributes and `$variables`.
        if is_blade(path) {
            let laravel = self.laravel.read().unwrap();
            if let Some(laravel) = laravel.as_ref() {
                if let Some(items) = laravel.slot_completions(source, offset) {
                    return items;
                }
                if let Some(mut items) = laravel.component_attribute_completions(source, offset) {
                    items.extend(laravel::frontend::complete(&self.root, path, source, offset).unwrap_or_default());
                    return items;
                }
            }
            if let Some(items) = laravel::blade::prop_variable_completions(path, source, offset) {
                return items;
            }
        }
        // Markup: Alpine/Livewire/Vue attributes, Tailwind classes, <livewire:…> tags.
        if (name.ends_with(".blade.php") || name.ends_with(".html") || name.ends_with(".htm") || name.ends_with(".vue"))
            && let Some(items) = laravel::frontend::complete(&self.root, path, source, offset)
        {
            return items;
        }
        if name.ends_with(".html") || name.ends_with(".htm") || name.ends_with(".vue") {
            return Vec::new();
        }
        // Blade directives: `@fore` -> `@foreach(...)`.
        if is_blade(path) {
            let word_start = source[..offset]
                .char_indices()
                .rev()
                .take_while(|(_, c)| c.is_ascii_alphanumeric())
                .last()
                .map_or(offset, |(i, _)| i);
            let at_sign = word_start.checked_sub(1).filter(|&i| source.as_bytes()[i] == b'@');
            let after_word_char = at_sign.and_then(|i| i.checked_sub(1)).is_some_and(|i| source.as_bytes()[i].is_ascii_alphanumeric());
            if let Some(at) = at_sign.filter(|_| !after_word_char) {
                let typed = source[word_start..offset].to_ascii_lowercase();
                return laravel::framework::blade_directive_items(at..offset)
                    .into_iter()
                    .filter(|item| item.label[1..].to_ascii_lowercase().starts_with(&typed))
                    .collect();
            }
        }
        let index = self.index.read().unwrap();
        Document::parse(path, source)
            .map(|doc| self.with_providers(|p| php_analysis::complete(&doc, &index, offset, p)))
            .unwrap_or_default()
    }

    /// Inspection problems in a PHP file (none until the index is ready, none for Blade).
    pub fn problems(&self, path: &Path, source: &str) -> Vec<php_analysis::Problem> {
        if is_blade(path) {
            return Vec::new();
        }
        let Some(doc) = Document::parse(path, source) else { return Vec::new() };
        let mut problems = php_analysis::typos(&doc, &self.dictionary.read().unwrap());
        if self.is_ready() {
            problems.extend(php_analysis::inspect(&doc, &self.index.read().unwrap(), builtins()));
            problems.sort_by_key(|p| p.range.start);
        }
        problems
    }

    /// Corrections for a misspelt word.
    pub fn spelling_suggestions(&self, word: &str) -> Vec<String> {
        self.dictionary.read().unwrap().suggestions(word, 5)
    }

    /// Adds a word to the project dictionary (`.phpcraft/dictionary.txt`).
    pub fn save_to_dictionary(&self, word: &str) {
        crate::config::project_dir(&self.root);
        if let Err(err) = self.dictionary.write().unwrap().save_word(word) {
            eprintln!("dictionary: {err}");
        }
    }

    pub fn unresolved(&self, path: &Path, source: &str) -> Vec<Unresolved> {
        if !self.is_ready() || is_blade(path) {
            return Vec::new();
        }
        let index = self.index.read().unwrap();
        Document::parse(path, source)
            .map(|doc| php_analysis::unresolved_classes(&doc, &index))
            .unwrap_or_default()
    }

    /// Where a route's action is defined: controller method, invokable class, or closure line.
    pub fn route_location(&self, route: &laravel::routes::RouteInfo) -> Option<Location> {
        if let Some((class, method)) = route.controller() {
            let index = self.index.read().unwrap();
            if let Some((owner, member)) =
                index.find_member(class, method, &[php_index::MemberKind::Method])
            {
                return Some(Location {
                    path: owner.path.to_path_buf(),
                    range: member.range,
                });
            }
            return index.class_location(class);
        }
        let (file, line) = route.defined_at.as_ref()?;
        let path = self.root.join(file);
        let source = std::fs::read_to_string(&path).ok()?;
        let offset: usize = source
            .split_inclusive('\n')
            .take(line.saturating_sub(1))
            .map(str::len)
            .sum();
        Some(Location {
            path,
            range: offset..offset,
        })
    }

    /// All indexed classes: (short name, FQN, location). Project classes first.
    pub fn class_entries(&self) -> Vec<(String, String, Location)> {
        let index = self.index.read().unwrap();
        let vendor = self.root.join("vendor");
        let mut out: Vec<(bool, String, String, Location)> = index
            .classes()
            .map(|c| {
                let location = Location {
                    path: c.path.to_path_buf(),
                    range: c.range.clone(),
                };
                (
                    c.path.starts_with(&vendor),
                    c.name.clone(),
                    c.fqn.clone(),
                    location,
                )
            })
            .collect();
        out.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        out.into_iter()
            .map(|(_, name, fqn, loc)| (name, fqn, loc))
            .collect()
    }

    /// Project (non-vendor) members and functions: (label, container, icon, location).
    pub fn symbol_entries(&self) -> Vec<(String, String, &'static str, Location)> {
        let index = self.index.read().unwrap();
        let vendor = self.root.join("vendor");
        let mut out = Vec::new();
        for class in index.classes().filter(|c| !c.path.starts_with(&vendor)) {
            for member in class.members.iter().filter(|m| !m.virtual_member) {
                let icon = match member.kind {
                    php_index::MemberKind::Method => "m",
                    php_index::MemberKind::Property => "f",
                    _ => "k",
                };
                out.push((
                    member.name.clone(),
                    class.fqn.clone(),
                    icon,
                    Location {
                        path: class.path.to_path_buf(),
                        range: member.range.clone(),
                    },
                ));
            }
        }
        for function in index.functions().filter(|f| !f.path.starts_with(&vendor)) {
            out.push((
                php_index::short_name(&function.fqn).to_string(),
                php_index::namespace_of(&function.fqn).to_string(),
                "ƒ",
                Location {
                    path: function.path.to_path_buf(),
                    range: function.range.clone(),
                },
            ));
        }
        out
    }

    /// Eloquent models declared in the project (not vendor), as FQNs sorted by short name.
    pub fn models(&self) -> Vec<String> {
        const MODEL: &str = "illuminate\\database\\eloquent\\model";
        let index = self.index.read().unwrap();
        let vendor = self.root.join("vendor");
        let mut models: Vec<String> = index
            .classes()
            .filter(|c| !c.path.starts_with(&vendor))
            .filter(|c| {
                index
                    .ancestors(&c.fqn)
                    .iter()
                    .skip(1)
                    .any(|a| a.fqn.eq_ignore_ascii_case(MODEL))
            })
            .map(|c| c.fqn.clone())
            .collect();
        models.sort_by_key(|f| php_index::short_name(f).to_ascii_lowercase());
        models
    }

    pub fn optimize_imports(&self, path: &Path, source: &str) -> Option<TextEdit> {
        Document::parse(path, source).and_then(|doc| php_analysis::optimize_imports(&doc))
    }

    /// The class declaration under `offset`, for Move Class.
    pub fn moving_class(&self, path: &Path, source: &str, offset: usize) -> Option<php_analysis::Moving> {
        Document::parse(path, source).and_then(|doc| php_analysis::moving_class(&doc, offset))
    }

    /// The file a moved class is written to: header, needed imports and the declarations.
    pub fn moved_class_source(&self, path: &Path, source: &str, class: &php_analysis::Moving, companions: &[php_analysis::Moving], new_namespace: &str) -> Option<String> {
        self.with_doc(path, source, |doc, index| {
            php_analysis::moved_source(doc, index, class, companions, new_namespace)
        })
    }

    /// Declarations of the same file that move together with the class (its trait, interface…).
    pub fn moved_companions(&self, path: &Path, source: &str, class: &php_analysis::Moving) -> Vec<php_analysis::Moving> {
        Document::parse(path, source)
            .map(|doc| php_analysis::companions(&doc, class))
            .unwrap_or_default()
    }

    /// Edits that keep this file's references valid when `class` moves to `new_fqn`.
    pub fn move_class_edits(&self, path: &Path, source: &str, class: &php_analysis::Moving, new_fqn: &str) -> Vec<TextEdit> {
        Document::parse(path, source)
            .map(|doc| php_analysis::reference_edits(&doc, class, new_fqn))
            .unwrap_or_default()
    }

    /// The edit that deletes the moved declaration from its old file.
    pub fn remove_moved_class(&self, path: &Path, source: &str, class: &php_analysis::Moving) -> Option<TextEdit> {
        Document::parse(path, source).map(|doc| php_analysis::removal_edit(&doc, class))
    }

    /// Edits for "Import class" picked in a dialog or quick-fix: `use FQN`, or a qualified
    /// reference when the short name already belongs to another class.
    pub fn import_at(
        &self,
        path: &Path,
        source: &str,
        fqn: &str,
        reference: Option<std::ops::Range<usize>>,
    ) -> Vec<TextEdit> {
        Document::parse(path, source)
            .map(|doc| match reference {
                Some(range) => php_analysis::import_class_at(&doc, fqn, range),
                None => php_analysis::import_edit(&doc, fqn).into_iter().collect(),
            })
            .unwrap_or_default()
    }

    /// FQNs of the classes used in `ranges`, remembered with the copied text.
    pub fn imports_in(&self, path: &Path, source: &str, ranges: &[std::ops::Range<usize>]) -> Vec<String> {
        self.with_doc(path, source, |doc, index| php_analysis::used_imports(doc, index, ranges))
            .unwrap_or_default()
    }

    /// Edits that add the imports pasted code relied on in its source file.
    pub fn paste_imports(
        &self,
        path: &Path,
        source: &str,
        imports: &[String],
        pasted: std::ops::Range<usize>,
    ) -> Vec<TextEdit> {
        Document::parse(path, source)
            .map(|doc| php_analysis::paste_edits(&doc, imports, pasted))
            .unwrap_or_default()
    }
}

fn is_blade(path: &Path) -> bool {
    path.to_string_lossy().ends_with(".blade.php")
}

/// Identifier-ish range around `offset` (used in Blade, where there is no syntax tree).
fn word_range(source: &str, offset: usize) -> Option<std::ops::Range<usize>> {
    let is_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | ':');
    let start = source[..offset]
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map_or(offset, |(i, _)| i);
    let end = source[offset..]
        .find(|c| !is_word(c))
        .map_or(source.len(), |i| offset + i);
    (start < end).then_some(start..end)
}
