//! `docs/api-reference.md` describes every endpoint, and none that is gone.

use std::collections::BTreeSet;
use std::path::Path;

/// The endpoints of one source file: its `.route("/path", get(…).post(…))`.
fn routes(source: &str, found: &mut BTreeSet<String>) {
    let source = source
        .split("#[cfg(test)]\nmod ")
        .next()
        .unwrap_or_default();
    for part in source.split(".route(").skip(1) {
        let mut depth = 1;
        let end = part.find(|letter| {
            depth += i32::from(letter == '(') - i32::from(letter == ')');
            depth == 0
        });
        let call = &part[..end.unwrap_or(part.len())];
        let Some((path, handlers)) = call
            .trim_start()
            .strip_prefix('"')
            .and_then(|rest| rest.split_once('"'))
        else {
            continue;
        };
        for method in ["get", "post", "put", "delete", "patch"] {
            let named = handlers
                .split(|letter: char| !letter.is_ascii_alphanumeric() && letter != '_')
                .any(|word| word == method);
            if named {
                found.insert(format!("{} {path}", method.to_uppercase()));
            }
        }
    }
}

#[test]
fn the_reference_has_every_endpoint() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut served = BTreeSet::new();
    for file in std::fs::read_dir(here.join("src/routes")).expect("the routes") {
        let file = file.expect("a file").path();
        if file.extension().is_some_and(|kind| kind == "rs") {
            routes(
                &std::fs::read_to_string(&file).expect("a source"),
                &mut served,
            );
        }
    }
    // The page itself, its files, and the proxy, which has one entry for all
    // its methods.
    served.retain(|route| !route.contains("/favicon.ico") && !route.contains("/assets/"));
    served.retain(|route| !route.contains("/ollama-api/"));
    served.insert("GET /ollama-api/{path}".to_owned());
    // Answers for a pair of that name, as `/api/qa/{qa_id}` does.
    served.remove("GET /api/qa/reindex");
    assert!(served.len() > 80, "only {} endpoints found", served.len());

    let page = std::fs::read_to_string(here.join("../../../docs/api-reference.md"))
        .expect("the reference");
    let described: BTreeSet<String> = page
        .lines()
        .filter_map(|line| line.strip_prefix("### "))
        .map(str::to_owned)
        .collect();
    let missing: Vec<_> = served.difference(&described).collect();
    let gone: Vec<_> = described.difference(&served).collect();
    assert!(
        missing.is_empty() && gone.is_empty(),
        "not in docs/api-reference.md: {missing:?}; there, but not served: {gone:?}"
    );
}
