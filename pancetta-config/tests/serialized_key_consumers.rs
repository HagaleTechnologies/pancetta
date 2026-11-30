//! A lexical floor for config consumers, not proof of runtime consumption:
//! an unrelated word with the same leaf name also passes. Test-only syntax is
//! excluded item by item, so live code after it remains visible. Config-crate
//! functions called by the station count, except schema plumbing. Default
//! serialization cannot enumerate absent optional values or map entries.
use pancetta_config::Config;
use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use syn::visit::{self, Visit};
use syn::visit_mut::{self, VisitMut};

fn cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .meta
                .require_list()
                .is_ok_and(|list| list.tokens.to_string() == "test")
    })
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

fn add_tokens(tokens: TokenStream, words: &mut BTreeSet<String>, literals: bool) {
    for token in tokens {
        match token {
            TokenTree::Ident(ident) => {
                words.insert(ident.to_string().trim_start_matches("r#").to_owned());
            }
            TokenTree::Literal(lit) if literals => {
                words.extend(
                    lit.to_string()
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .filter(|word| !word.is_empty())
                        .map(str::to_owned),
                );
            }
            TokenTree::Group(group) => add_tokens(group.stream(), words, literals),
            _ => {}
        }
    }
}

fn production_words(source: &str) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    add_tokens(stripped(source).into_token_stream(), &mut words, true);
    words
}

fn collect_words(path: &Path, words: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if !matches!(
                path.file_name().unwrap().to_str().unwrap(),
                "tests" | "target" | "thoughts"
            ) {
                collect_words(&path, words);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let source = std::fs::read_to_string(&path).unwrap();
            // Include the path when a file cannot be parsed.
            let parsed = std::panic::catch_unwind(|| production_words(&source))
                .unwrap_or_else(|_| panic!("cannot read production words from {}", path.display()));
            words.extend(parsed);
        }
    }
}

#[derive(Default)]
struct Methods(BTreeMap<String, BTreeSet<String>>);
impl<'ast> Visit<'ast> for Methods {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let mut words = BTreeSet::new();
        add_tokens(node.block.to_token_stream(), &mut words, false);
        self.0
            .entry(node.sig.ident.to_string())
            .or_default()
            .extend(words);
        visit::visit_item_fn(self, node);
    }
    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        let mut words = BTreeSet::new();
        add_tokens(node.block.to_token_stream(), &mut words, false);
        self.0
            .entry(node.sig.ident.to_string())
            .or_default()
            .extend(words);
        visit::visit_impl_item_fn(self, node);
    }
}

fn collect_methods(path: &Path, methods: &mut Methods) {
    for entry in std::fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if !matches!(
                path.file_name().unwrap().to_str().unwrap(),
                "tests" | "target" | "thoughts"
            ) {
                collect_methods(&path, methods);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let source = std::fs::read_to_string(&path).unwrap();
            methods.visit_file(&stripped(&source));
        }
    }
}

fn called_method_words(methods: &Methods, corpus: &BTreeSet<String>) -> BTreeSet<String> {
    let mut reached = corpus.clone();
    loop {
        let before = reached.len();
        for (name, body) in &methods.0 {
            if !matches!(
                name.as_str(),
                "default" | "merge_with" | "validate_section" | "validate"
            ) && reached.contains(name)
            {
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
        }
        fn default() -> Self { let default_only = 0; Self }
        fn merge_with(&self) { let merge_only = self.merge_only; }
        fn validate_section(&self) { let validation_only = self.validation_only; }
        fn validate(&self) { let validate_only = self.validate_only; }
        fn uncalled(&self) { let uncalled_only = self.uncalled_only; }
    "#;
    let wrapped = format!("struct C; impl C {{ {source} }}");
    let mut methods = Methods::default();
    methods.visit_file(&stripped(&wrapped));
    // The station corpus names `default`, `validate` and `validate_section`,
    // and could name `merge_with`. The first corpus names all four; the second
    // names only `refusal`, so they are reached only through `helper`'s calls.
    // Either way only the plumbing rule keeps their bodies' reads out.
    let named: BTreeSet<String> = [
        "refusal",
        "default",
        "merge_with",
        "validate_section",
        "validate",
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
fn every_serialized_key_has_a_reference() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut words = BTreeSet::new();
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if !matches!(
            path.file_name().unwrap().to_str().unwrap(),
            "pancetta-config" | "pancetta-research"
        ) && path.join("Cargo.toml").is_file()
            && path.join("src").is_dir()
        {
            collect_words(&path.join("src"), &mut words);
        }
    }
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
