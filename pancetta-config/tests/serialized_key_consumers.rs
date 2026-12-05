//! A lexical floor for config consumers, not proof of runtime consumption:
<<<<<<< HEAD
//! an unrelated identifier with the same leaf name also passes. Only Rust
//! identifiers count; words in string literals and doc comments do not
//! (PAN-524). Test-only syntax is excluded item by item, so live code after it
//! remains visible, and a file reached only through test-only `mod`
//! declarations is left out whole. Config-crate functions called by the
//! station count, except schema plumbing and `Debug::fmt`. Default
//! serialization cannot enumerate absent optional values or map entries.
=======
//! an unrelated word with the same leaf name also passes. Test-only syntax is
//! excluded item by item, so live code after it remains visible. Config-crate
//! functions called by the station count, except schema plumbing and
//! environment overrides. Fixture tests pin the crate, directory and plumbing
//! exclusions. Default serialization cannot enumerate absent optional values
//! or map entries.
>>>>>>> b0963729f3823dcbb52f86fa46f372335daaf455
use pancetta_config::Config;
use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use syn::visit::{self, Visit};
use syn::visit_mut::{self, VisitMut};

fn cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Meta>()
                .is_ok_and(|meta| only_under_test(&meta))
    })
}

fn only_under_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) => {
            let members = list
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                )
                .unwrap_or_else(|_| syn::punctuated::Punctuated::new());
            if list.path.is_ident("all") {
                members.iter().any(only_under_test)
            } else if list.path.is_ident("any") {
                !members.is_empty() && members.iter().all(only_under_test)
            } else {
                false
            }
        }
        syn::Meta::NameValue(_) => false,
    }
}

fn item_is_test(item: &syn::Item) -> bool {
    match item {
        syn::Item::Const(x) => cfg_test(&x.attrs),
        syn::Item::Enum(x) => cfg_test(&x.attrs),
        syn::Item::ExternCrate(x) => cfg_test(&x.attrs),
        syn::Item::Fn(x) => cfg_test(&x.attrs),
        syn::Item::ForeignMod(x) => cfg_test(&x.attrs),
        syn::Item::Impl(x) => cfg_test(&x.attrs),
        syn::Item::Macro(x) => cfg_test(&x.attrs),
        syn::Item::Mod(x) => cfg_test(&x.attrs),
        syn::Item::Static(x) => cfg_test(&x.attrs),
        syn::Item::Struct(x) => cfg_test(&x.attrs),
        syn::Item::Trait(x) => cfg_test(&x.attrs),
        syn::Item::TraitAlias(x) => cfg_test(&x.attrs),
        syn::Item::Type(x) => cfg_test(&x.attrs),
        syn::Item::Union(x) => cfg_test(&x.attrs),
        syn::Item::Use(x) => cfg_test(&x.attrs),
        _ => false,
    }
}

struct StripTests;
impl VisitMut for StripTests {
    fn visit_file_mut(&mut self, node: &mut syn::File) {
        node.items.retain(|x| !item_is_test(x));
        visit_mut::visit_file_mut(self, node);
    }
    fn visit_item_mod_mut(&mut self, node: &mut syn::ItemMod) {
        if let Some((_, items)) = &mut node.content {
            items.retain(|x| !item_is_test(x));
        }
        visit_mut::visit_item_mod_mut(self, node);
    }
    fn visit_item_impl_mut(&mut self, node: &mut syn::ItemImpl) {
        node.items.retain(|x| match x {
            syn::ImplItem::Const(x) => !cfg_test(&x.attrs),
            syn::ImplItem::Fn(x) => !cfg_test(&x.attrs),
            syn::ImplItem::Type(x) => !cfg_test(&x.attrs),
            syn::ImplItem::Macro(x) => !cfg_test(&x.attrs),
            _ => true,
        });
        visit_mut::visit_item_impl_mut(self, node);
    }
    fn visit_item_trait_mut(&mut self, node: &mut syn::ItemTrait) {
        node.items.retain(|x| match x {
            syn::TraitItem::Const(x) => !cfg_test(&x.attrs),
            syn::TraitItem::Fn(x) => !cfg_test(&x.attrs),
            syn::TraitItem::Type(x) => !cfg_test(&x.attrs),
            syn::TraitItem::Macro(x) => !cfg_test(&x.attrs),
            _ => true,
        });
        visit_mut::visit_item_trait_mut(self, node);
    }
    fn visit_item_foreign_mod_mut(&mut self, node: &mut syn::ItemForeignMod) {
        node.items.retain(|x| match x {
            syn::ForeignItem::Fn(x) => !cfg_test(&x.attrs),
            syn::ForeignItem::Static(x) => !cfg_test(&x.attrs),
            syn::ForeignItem::Type(x) => !cfg_test(&x.attrs),
            syn::ForeignItem::Macro(x) => !cfg_test(&x.attrs),
            _ => true,
        });
        visit_mut::visit_item_foreign_mod_mut(self, node);
    }
    fn visit_block_mut(&mut self, node: &mut syn::Block) {
        node.stmts.retain(|x| match x {
            syn::Stmt::Local(x) => !cfg_test(&x.attrs),
            syn::Stmt::Item(x) => !item_is_test(x),
            syn::Stmt::Macro(x) => !cfg_test(&x.attrs),
            _ => true,
        });
        visit_mut::visit_block_mut(self, node);
    }
    fn visit_fields_named_mut(&mut self, node: &mut syn::FieldsNamed) {
        node.named = node
            .named
            .iter()
            .filter(|x| !cfg_test(&x.attrs))
            .cloned()
            .collect();
        visit_mut::visit_fields_named_mut(self, node);
    }
    fn visit_fields_unnamed_mut(&mut self, node: &mut syn::FieldsUnnamed) {
        node.unnamed = node
            .unnamed
            .iter()
            .filter(|x| !cfg_test(&x.attrs))
            .cloned()
            .collect();
        visit_mut::visit_fields_unnamed_mut(self, node);
    }
    fn visit_expr_struct_mut(&mut self, node: &mut syn::ExprStruct) {
        node.fields = node
            .fields
            .iter()
            .filter(|x| !cfg_test(&x.attrs))
            .cloned()
            .collect();
        visit_mut::visit_expr_struct_mut(self, node);
    }
    fn visit_expr_match_mut(&mut self, node: &mut syn::ExprMatch) {
        node.arms.retain(|x| !cfg_test(&x.attrs));
        visit_mut::visit_expr_match_mut(self, node);
    }
}

fn stripped(source: &str) -> syn::File {
    let mut file =
        syn::parse_file(source).unwrap_or_else(|err| panic!("cannot parse Rust source: {err}"));
    StripTests.visit_file_mut(&mut file);
    file
}

<<<<<<< HEAD
fn add_tokens(tokens: TokenStream, words: &mut BTreeSet<String>) {
=======
fn stripped_file(path: &Path) -> syn::File {
    let source = std::fs::read_to_string(path).unwrap();
    let mut file = syn::parse_file(&source)
        .unwrap_or_else(|err| panic!("cannot parse {}: {err}", path.display()));
    StripTests.visit_file_mut(&mut file);
    file
}

/// Crates the runtime corpus never reads: the config crate declares every
/// key, and the research crate is a local-only harness that never ships.
const EXCLUDED_CRATES: &[&str] = &["pancetta-config", "pancetta-research"];

/// Directories the source walkers never enter: test code and build output
/// are not runtime consumers.
const EXCLUDED_DIRS: &[&str] = &["tests", "target", "thoughts"];

fn walked(dir: &Path) -> bool {
    let name = dir.file_name().unwrap().to_str().unwrap();
    !EXCLUDED_DIRS.contains(&name)
}

fn add_tokens(tokens: TokenStream, words: &mut BTreeSet<String>, literals: bool) {
>>>>>>> b0963729f3823dcbb52f86fa46f372335daaf455
    for token in tokens {
        match token {
            TokenTree::Ident(ident) => {
                words.insert(ident.to_string().trim_start_matches("r#").to_owned());
            }
            TokenTree::Group(group) => add_tokens(group.stream(), words),
            // String literals and doc comments (`#[doc = "..."]`) name nothing.
            _ => {}
        }
    }
}

fn production_words(source: &str) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    add_tokens(stripped(source).into_token_stream(), &mut words);
    words
}

fn rust_files(path: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
<<<<<<< HEAD
            if !matches!(
                path.file_name().unwrap().to_str().unwrap(),
                "tests" | "target" | "thoughts"
            ) {
                rust_files(&path, files);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
=======
            if walked(&path) {
                collect_words(&path, words);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            add_tokens(stripped_file(&path).into_token_stream(), words, true);
>>>>>>> b0963729f3823dcbb52f86fa46f372335daaf455
        }
    }
}

/// Lexically resolves `.` and `..` so two spellings of one file compare equal.
fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn path_attr(attrs: &[syn::Attribute]) -> Option<String> {
    attrs.iter().find_map(|attr| match &attr.meta {
        syn::Meta::NameValue(nv) if nv.path.is_ident("path") => match &nv.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) => Some(s.value()),
            _ => None,
        },
        _ => None,
    })
}

/// One out-of-line `mod name;` declaration: the files it can name, and whether
/// it (or an enclosing inline module) is `#[cfg(test)]`.
struct ModDecl {
    targets: Vec<PathBuf>,
    test_only: bool,
}

/// Collects the out-of-line module declarations of `file`, which lives at
/// `path`, resolving default and `#[path]` targets as rustc does.
fn mod_decls(path: &Path, file: &syn::File) -> Vec<ModDecl> {
    let parent = path.parent().unwrap().to_path_buf();
    let stem = path.file_stem().unwrap().to_str().unwrap();
    // `src/bin/<name>.rs` is a binary crate root; a `bin` directory elsewhere
    // is an ordinary module directory.
    let mod_rs = matches!(stem, "lib" | "main" | "mod")
        || (parent.file_name().is_some_and(|dir| dir == "bin")
            && parent
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|dir| dir == "src"));
    let children = if mod_rs {
        parent.clone()
    } else {
        parent.join(stem)
    };
    let mut decls = Vec::new();
    walk_mod_decls(&file.items, &parent, &children, false, false, &mut decls);
    decls
}

fn walk_mod_decls(
    items: &[syn::Item],
    file_dir: &Path,
    module_dir: &Path,
    inline: bool,
    test_only: bool,
    decls: &mut Vec<ModDecl>,
) {
    for item in items {
        let syn::Item::Mod(module) = item else {
            continue;
        };
        let test_only = test_only || cfg_test(&module.attrs);
        let name = module.ident.to_string();
        let name = name.trim_start_matches("r#");
        let explicit = path_attr(&module.attrs);
        match &module.content {
            None => {
                let targets = match explicit {
                    // Outside inline modules `#[path]` is relative to the
                    // declaring file's directory; inside them, to the module
                    // directory plus the inline components.
                    Some(rel) if inline => vec![module_dir.join(rel)],
                    Some(rel) => vec![file_dir.join(rel)],
                    None => vec![
                        module_dir.join(format!("{name}.rs")),
                        module_dir.join(name).join("mod.rs"),
                    ],
                };
                decls.push(ModDecl {
                    targets: targets.iter().map(|t| normalized(t)).collect(),
                    test_only,
                });
            }
            Some((_, nested)) => {
                let nested_dir = match &explicit {
                    Some(rel) => module_dir.join(rel),
                    None => module_dir.join(name),
                };
                walk_mod_decls(nested, file_dir, &nested_dir, true, test_only, decls);
            }
        }
    }
}

/// Parses every Rust file under `src` and drops each file reached only through
/// test-only module declarations, or only from such files, then strips the
/// remaining files' test-only items. A file no declaration names (a crate root)
/// stays; a file a live declaration names stays even if a test also names it.
fn runtime_sources(src: &Path) -> Vec<(PathBuf, syn::File)> {
    let mut files = Vec::new();
    rust_files(src, &mut files);
    let parsed: BTreeMap<PathBuf, (PathBuf, syn::File)> = files
        .into_iter()
        .map(|path| {
            let source = std::fs::read_to_string(&path).unwrap();
            let file = syn::parse_file(&source)
                .unwrap_or_else(|err| panic!("cannot parse {}: {err}", path.display()));
            (normalized(&path), (path, file))
        })
        .collect();
    // Edges from declaring file to declared file, flagged by test-onlyness.
    let mut incoming: BTreeMap<&Path, Vec<(&Path, bool)>> = BTreeMap::new();
    for (key, (path, file)) in &parsed {
        for decl in mod_decls(path, file) {
            if let Some((target, _)) = decl
                .targets
                .iter()
                .find_map(|t| parsed.get_key_value(t.as_path()))
            {
                incoming
                    .entry(target.as_path())
                    .or_default()
                    .push((key.as_path(), decl.test_only));
            }
        }
    }
    let mut live: BTreeSet<&Path> = parsed
        .keys()
        .map(PathBuf::as_path)
        .filter(|key| !incoming.contains_key(key))
        .collect();
    loop {
        let before = live.len();
        for (target, from) in &incoming {
            if from
                .iter()
                .any(|(declarer, test_only)| !test_only && live.contains(declarer))
            {
                live.insert(target);
            }
        }
        if live.len() == before {
            break;
        }
    }
    parsed
        .iter()
        .filter(|(key, _)| live.contains(key.as_path()))
        .map(|(_, (path, file))| {
            let mut file = file.clone();
            StripTests.visit_file_mut(&mut file);
            (path.clone(), file)
        })
        .collect()
}

fn collect_words(src: &Path, words: &mut BTreeSet<String>) {
    for (_, file) in runtime_sources(src) {
        add_tokens(file.into_token_stream(), words);
    }
}

#[derive(Default)]
struct Methods(BTreeMap<String, BTreeSet<String>>);
impl Methods {
    fn record(&mut self, sig: &syn::Signature, block: &syn::Block) {
        let mut words = BTreeSet::new();
<<<<<<< HEAD
        add_tokens(node.block.to_token_stream(), &mut words);
=======
        add_tokens(block.to_token_stream(), &mut words, false);
>>>>>>> b0963729f3823dcbb52f86fa46f372335daaf455
        self.0
            .entry(sig.ident.to_string())
            .or_default()
            .extend(words);
    }
}
impl<'ast> Visit<'ast> for Methods {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.record(&node.sig, &node.block);
        visit::visit_item_fn(self, node);
    }
    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
<<<<<<< HEAD
        let mut words = BTreeSet::new();
        add_tokens(node.block.to_token_stream(), &mut words);
        self.0
            .entry(node.sig.ident.to_string())
            .or_default()
            .extend(words);
=======
        self.record(&node.sig, &node.block);
>>>>>>> b0963729f3823dcbb52f86fa46f372335daaf455
        visit::visit_impl_item_fn(self, node);
    }
    fn visit_trait_item_fn(&mut self, node: &'ast syn::TraitItemFn) {
        if let Some(block) = &node.default {
            self.record(&node.sig, block);
        }
        visit::visit_trait_item_fn(self, node);
    }
}

<<<<<<< HEAD
fn collect_methods(src: &Path, methods: &mut Methods) {
    for (_, file) in runtime_sources(src) {
        methods.visit_file(&file);
=======
fn collect_methods(path: &Path, methods: &mut Methods) {
    for entry in std::fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if walked(&path) {
                collect_methods(&path, methods);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            methods.visit_file(&stripped_file(&path));
        }
>>>>>>> b0963729f3823dcbb52f86fa46f372335daaf455
    }
}

fn runtime_corpus(root: &Path) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        if !EXCLUDED_CRATES.contains(&name)
            && path.join("Cargo.toml").is_file()
            && path.join("src").is_dir()
        {
            collect_words(&path.join("src"), &mut words);
        }
    }
    words
}

/// Config-crate methods that default, merge, validate or override a field
/// without consuming it, so their bodies never count as a read.
const PLUMBING: &[&str] = &[
    "default",
    "merge_with",
    "validate_section",
    "validate",
    "apply_environment",
];

fn called_method_words(methods: &Methods, corpus: &BTreeSet<String>) -> BTreeSet<String> {
    let mut reached = corpus.clone();
    loop {
        let before = reached.len();
        for (name, body) in &methods.0 {
<<<<<<< HEAD
            if !matches!(
                name.as_str(),
                "default" | "merge_with" | "validate_section" | "validate" | "fmt"
            ) && reached.contains(name)
            {
=======
            if !PLUMBING.contains(&name.as_str()) && reached.contains(name) {
>>>>>>> b0963729f3823dcbb52f86fa46f372335daaf455
                reached.extend(body.iter().cloned());
            }
        }
        if reached.len() == before {
            break;
        }
    }
    reached.difference(corpus).cloned().collect()
}

fn config_method_words(corpus: &BTreeSet<String>) -> BTreeSet<String> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut methods = Methods::default();
    collect_methods(&src, &mut methods);
    called_method_words(&methods, corpus)
}

fn leaf_paths(table: &toml::Table, prefix: &str, paths: &mut Vec<String>) {
    for (key, value) in table {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if let toml::Value::Table(table) = value {
            leaf_paths(table, &path, paths);
        } else {
            paths.push(path);
        }
    }
}

fn unreferenced(paths: &[String], words: &BTreeSet<String>) -> Vec<String> {
    paths
        .iter()
        .filter(|path| !words.contains(path.rsplit('.').next().unwrap()))
        .cloned()
        .collect()
}

fn write_fixture(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, body).unwrap();
}

#[test]
fn a_key_without_a_reference_is_reported() {
    let words = BTreeSet::from(["matched_leaf".to_owned()]);
    assert_eq!(
        unreferenced(
            &["zz.pan410_unmatched_leaf".into(), "zz.matched_leaf".into()],
            &words
        ),
        ["zz.pan410_unmatched_leaf"]
    );
}

#[test]
fn cfg_test_items_are_dropped_not_the_rest_of_the_file() {
    let source = r#"
        #[cfg(test)] #[path = "a_tests.rs"] mod a_tests;
        fn live_after() { let retained_name = 1; }
        #[cfg(test)] mod tests { fn hidden_module() {} }
        struct Fields { #[cfg(test)] hidden_field: usize, live_field: usize }
        fn block() { #[cfg(test)] let hidden_local = 1; let live_local = 2; }
    "#;
    let words = production_words(source);
    for word in ["live_after", "retained_name", "live_field", "live_local"] {
        assert!(words.contains(word), "missing {word}");
    }
    for word in ["a_tests", "hidden_module", "hidden_field", "hidden_local"] {
        assert!(!words.contains(word), "test-only {word}");
    }
}

#[test]
fn station_called_config_methods_count_and_plumbing_does_not() {
    let source = r#"
        fn refusal(&self) { let polarity = self.polarity; self.helper(); }
        fn helper(&self) {
            let via_helper = self.via_helper;
            Self::default(); self.merge_with(); self.validate_section(); self.validate();
            self.fmt();
        }
        fn fmt(&self) { let debug_only = self.debug_only; }
        fn default() -> Self { let default_only = 0; Self }
        fn merge_with(&self) { let merge_only = self.merge_only; }
        fn validate_section(&self) { let validation_only = self.validation_only; }
        fn validate(&self) { let validate_only = self.validate_only; }
        fn uncalled(&self) { let uncalled_only = self.uncalled_only; }
    "#;
    let wrapped = format!("struct C; impl C {{ {source} }}");
    let mut methods = Methods::default();
    methods.visit_file(&stripped(&wrapped));
    // The station corpus names `default`, `validate`, `validate_section` and
    // `fmt`, and could name `merge_with`. The first corpus names all five; the
    // second names only `refusal`, so they are reached only through `helper`'s
    // calls. Either way only the plumbing rule keeps their bodies' reads out.
    let named: BTreeSet<String> = [
        "refusal",
        "default",
        "merge_with",
        "validate_section",
        "validate",
        "fmt",
    ]
    .map(str::to_owned)
    .into();
    let called_only = BTreeSet::from(["refusal".to_owned()]);
    for corpus in [named, called_only] {
        let words = called_method_words(&methods, &corpus);
        assert!(words.contains("polarity"));
        assert!(words.contains("via_helper"));
        for word in [
            "default_only",
            "merge_only",
            "validation_only",
            "validate_only",
            "debug_only",
            "uncalled_only",
        ] {
            assert!(
                !words.contains(word),
                "plumbing or uncalled {word} counted from {corpus:?}"
            );
        }
    }
}

#[test]
<<<<<<< HEAD
fn literal_and_doc_only_keys_are_unreferenced() {
    let table: toml::Table = r#"
        [zz]
        pan524_literal_key = 1
        pan524_raw_key = 2
        pan524_doc_key = 3
        pan524_macro_key = 4
        pan524_ident_key = 5
    "#
    .parse()
    .unwrap();
    let mut paths = Vec::new();
    leaf_paths(&table, "", &mut paths);
    let source = r##"
        /// Prose that mentions pan524_doc_key.
        fn live() {
            let text = "a pan524_literal_key in a string";
            let raw = r#"pan524_raw_key"#;
            tracing::info!("logged pan524_macro_key {}", text);
            let pan524_ident_key = raw;
        }
    "##;
    let mut missing = unreferenced(&paths, &production_words(source));
    missing.sort();
    assert_eq!(
        missing,
        [
            "zz.pan524_doc_key",
            "zz.pan524_literal_key",
            "zz.pan524_macro_key",
            "zz.pan524_raw_key",
        ]
=======
fn the_corpus_leaves_out_the_config_and_research_crates() {
    let root = tempfile::tempdir().unwrap();
    for (crate_name, marker) in [
        ("pancetta-config", "pan527_config_only"),
        ("pancetta-research", "pan527_research_only"),
        ("pan527-runtime", "pan527_runtime_read"),
    ] {
        write_fixture(root.path(), &format!("{crate_name}/Cargo.toml"), "");
        write_fixture(
            root.path(),
            &format!("{crate_name}/src/lib.rs"),
            &format!("fn {marker}() {{}}\n"),
        );
    }
    let words = runtime_corpus(root.path());
    assert!(
        words.contains("pan527_runtime_read"),
        "corpus is vacuous without the runtime crate"
    );
    assert!(
        !words.contains("pan527_config_only"),
        "pancetta-config must stay out of the corpus"
    );
    assert!(
        !words.contains("pan527_research_only"),
        "pancetta-research must stay out of the corpus"
>>>>>>> b0963729f3823dcbb52f86fa46f372335daaf455
    );
}

#[test]
<<<<<<< HEAD
fn out_of_line_test_module_identifiers_are_excluded() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let write = |rel: &str, body: &str| {
        let path = src.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    write(
        "lib.rs",
        r#"
        mod live;
        #[cfg(test)] mod helper;
        fn live_below() { let pan524_below_test_decl = 1; }
        #[cfg(test)] #[path = "fixtures_dir/explicit.rs"] mod explicit;
        #[cfg(test)] #[path = "./shared.rs"] mod shared_for_tests;
        mod shared;
        #[cfg(test)] mod inline_tests { mod inline_child; }
        "#,
    );
    write("helper.rs", "fn pan524_helper_only() {} mod nested;");
    write("helper/nested.rs", "fn pan524_nested_only() {}");
    write("fixtures_dir/explicit.rs", "fn pan524_explicit_only() {}");
    write("shared.rs", "fn pan524_shared_word() {}");
    write(
        "inline_tests/inline_child.rs",
        "fn pan524_inline_child() {}",
    );
    write(
        "live.rs",
        r#"
        mod child;
        #[cfg(test)] mod live_tests;
        #[cfg(test)] #[path = "../helper.rs"] mod helper_alias;
        fn pan524_live_word() {}
        "#,
    );
    write("live/child.rs", "fn pan524_live_child() {}");
    write("live/live_tests.rs", "fn pan524_live_tests_only() {}");

    let mut words = BTreeSet::new();
    collect_words(&src, &mut words);
    let paths: Vec<String> = [
        "pan524_below_test_decl",
        "pan524_explicit_only",
        "pan524_helper_only",
        "pan524_inline_child",
        "pan524_live_child",
        "pan524_live_tests_only",
        "pan524_live_word",
        "pan524_nested_only",
        "pan524_shared_word",
    ]
    .map(|leaf| format!("zz.{leaf}"))
    .into();
    assert_eq!(
        unreferenced(&paths, &words),
        [
            "zz.pan524_explicit_only",
            "zz.pan524_helper_only",
            "zz.pan524_inline_child",
            "zz.pan524_live_tests_only",
            "zz.pan524_nested_only",
        ]
=======
fn the_source_walkers_skip_tests_target_and_thoughts_directories() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    write_fixture(
        &src,
        "lib.rs",
        "fn pan527_live() { let pan527_live_read = 1; }\n",
    );
    write_fixture(
        &src,
        "nested/live.rs",
        "fn pan527_nested() { let pan527_nested_read = 1; }\n",
    );
    for dir in ["tests", "target", "thoughts", "nested/tests"] {
        let tag = dir.replace('/', "_");
        write_fixture(
            &src,
            &format!("{dir}/helper.rs"),
            &format!("fn pan527_{tag}_fn() {{ let pan527_{tag}_read = 1; }}\n"),
        );
    }
    let mut words = BTreeSet::new();
    collect_words(&src, &mut words);
    for word in ["pan527_live_read", "pan527_nested_read"] {
        assert!(words.contains(word), "missing {word}");
    }
    let mut methods = Methods::default();
    collect_methods(&src, &mut methods);
    for name in ["pan527_live", "pan527_nested"] {
        assert!(methods.0.contains_key(name), "missing method {name}");
    }
    for dir in ["tests", "target", "thoughts", "nested/tests"] {
        let tag = dir.replace('/', "_");
        assert!(
            !words.contains(&format!("pan527_{tag}_read")),
            "{dir} read counted as production"
        );
        assert!(
            !methods.0.contains_key(&format!("pan527_{tag}_fn")),
            "{dir} function counted as production"
        );
    }
}

#[test]
fn environment_overrides_are_plumbing() {
    let source = r#"
        fn load(&self) { let loaded_read = self.loaded_read; self.apply_environment(); }
        fn apply_environment(&self, config: &mut Config) {
            config.station.pan527_env_only = std::env::var("PANCETTA_X");
        }
    "#;
    let wrapped = format!("struct Loader; impl Loader {{ {source} }}");
    let mut methods = Methods::default();
    methods.visit_file(&stripped(&wrapped));
    let corpora = [
        BTreeSet::from(["load".to_owned(), "apply_environment".to_owned()]),
        BTreeSet::from(["load".to_owned()]),
    ];
    for corpus in corpora {
        let words = called_method_words(&methods, &corpus);
        assert!(
            words.contains("loaded_read"),
            "load body lost from {corpus:?}"
        );
        assert!(
            !words.contains("pan527_env_only"),
            "environment override leaked from {corpus:?}"
        );
    }
}

#[test]
fn every_exclusion_names_a_real_crate_or_config_method() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for crate_name in EXCLUDED_CRATES {
        let manifest = root.join(crate_name).join("Cargo.toml");
        assert!(
            manifest.is_file(),
            "stale exclusion: {crate_name} is not a workspace crate"
        );
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut methods = Methods::default();
    collect_methods(&src, &mut methods);
    for name in PLUMBING {
        assert!(
            methods.0.contains_key(*name),
            "stale exclusion: {name} is not a config-crate method"
        );
    }
}

#[test]
fn an_unparseable_source_file_is_named_by_both_walkers() {
    let root = tempfile::tempdir().unwrap();
    write_fixture(root.path(), "broken_pan527.rs", "fn oops( {\n");
    let walked_words = std::panic::catch_unwind(|| {
        let mut words = BTreeSet::new();
        collect_words(root.path(), &mut words);
    });
    let walked_methods = std::panic::catch_unwind(|| {
        let mut methods = Methods::default();
        collect_methods(root.path(), &mut methods);
    });
    for result in [walked_words, walked_methods] {
        let payload = result
            .unwrap_err()
            .downcast::<String>()
            .expect("panic payload is a String");
        assert!(
            payload.contains("broken_pan527.rs"),
            "panic must name the file: {payload}"
        );
    }
}

#[test]
fn trait_provided_method_bodies_are_recorded() {
    let source = r#"
        trait Section {
            fn provided(&self) { let pan527_trait_read = self.pan527_trait_read; }
            fn required(&self);
        }
    "#;
    let mut methods = Methods::default();
    methods.visit_file(&stripped(source));
    let words = methods
        .0
        .get("provided")
        .expect("provided method must be recorded");
    assert!(
        words.contains("pan527_trait_read"),
        "provided body words missing: {words:?}"
>>>>>>> b0963729f3823dcbb52f86fa46f372335daaf455
    );
}

#[test]
<<<<<<< HEAD
=======
fn all_test_cfg_items_are_dropped_but_any_test_or_feature_stays() {
    let source = r#"
        #[cfg(all(test, unix))] mod pan527_all_test { fn pan527_hidden_a() {} }
        #[cfg(all(unix, test))] fn pan527_hidden_b() {}
        #[cfg(all(test, not(ft8lib_stub)))] fn pan527_hidden_c() {}
        #[cfg(any(test, feature = "sim"))] fn pan527_live_any() {}
        #[cfg(not(test))] fn pan527_live_not() {}
        #[cfg(all(unix, feature = "sim"))] fn pan527_live_all() {}
        #[cfg(unix)] fn pan527_live_unix() {}
    "#;
    let words = production_words(source);
    for word in [
        "pan527_live_any",
        "pan527_live_not",
        "pan527_live_all",
        "pan527_live_unix",
    ] {
        assert!(words.contains(word), "missing live item {word}");
    }
    for word in [
        "pan527_all_test",
        "pan527_hidden_a",
        "pan527_hidden_b",
        "pan527_hidden_c",
    ] {
        assert!(!words.contains(word), "test-only {word} counted");
    }
}

#[test]
>>>>>>> b0963729f3823dcbb52f86fa46f372335daaf455
fn every_serialized_key_has_a_reference() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut words = runtime_corpus(root);
    assert!(!words.is_empty(), "runtime corpus must not be empty");
    words.extend(config_method_words(&words));
    let table: toml::Table = Config::defaults_toml().parse().unwrap();
    let mut paths = Vec::new();
    leaf_paths(&table, "", &mut paths);
    assert!(
        paths.len() > 250,
        "schema walker must cover the generated config"
    );
    let missing = unreferenced(&paths, &words);
    assert!(
        missing.is_empty(),
        "unconsumed keys need a runtime reference: {missing:#?}"
    );
}
