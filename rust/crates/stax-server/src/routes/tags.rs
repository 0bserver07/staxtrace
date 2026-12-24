//! `routes/tags.py` — 6 endpoints, wave 6.
//!
//! | Item | Method | FastAPI path | axum path | State |
//! |---|---|---|---|---|
//! | `RS-6-019` | `GET` | `/api/tags` | `/api/tags` | **ported** |
//! | `RS-6-020` | `GET` | `/api/tags/session/{session_id}` | same | **ported** |
//! | `RS-6-021` | `POST` | `/api/tags/session/{session_id}` | same | **ported** |
//! | `RS-6-022` | `DELETE` | `/api/tags/session/{session_id}/{tag}` | same | **ported** |
//! | `RS-6-023` | `GET` | `/api/tags/browse/{tag}` | same | **ported** |
//! | `RS-6-024` | `POST` | `/api/tags/reindex` | same | **ported** — see `TAGS-REINDEX-DIFFER.md` |
//!
//! # `tags.json` is a three-key document and the key order is part of it
//!
//! `services/tag_service.py` keeps `{"auto_tags": {sid: [tag…]}, "manual_tags":
//! {…}, "tag_metadata": {tag: {color, category}}}` in
//! `$STACKUNDERFLOW_HOME/tags.json`, rewritten whole with
//! `json.dumps(data, indent=2)`. `_load_tags` *repairs* a document missing any
//! of the three keys by assigning it — which appends, so a file that only had
//! `manual_tags` comes back as `manual_tags, auto_tags, tag_metadata` and is
//! rewritten in that order. Reproduced: this is a file another tool reads.
//!
//! Every write path here goes through `_load_tags` → mutate → `_save_tags`, so
//! the whole document round-trips on every `POST`/`DELETE`. That is not an
//! optimisation target; it is the contract with anything else holding the file.
//!
//! # `POST /api/tags/reindex`
//!
//! Tags every session anew, see [`auto_tags`]: languages, frameworks and tools
//! from all that was said and done in it, and what it was about from the
//! prompts alone. In what an agent writes, words like "test" and "error" are
//! everywhere.
//!
//! # The `503` legs
//!
//! As in [`super::bookmarks`]: `TagService.__init__` is a `mkdir(exist_ok=True)`
//! and cannot fail on a home the server already opened a store in, so
//! `deps.tag_service is None` never holds and the branch is documented rather
//! than modelled.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::LazyLock;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use regex::bytes::{RegexSet, RegexSetBuilder};
use rusqlite::Connection;
use serde_json::{Map, Value};

use super::search::{elapsed_ms, reindex_failure};
use crate::json::JsonBody;
use crate::services::said;
use crate::state::AppState;

/// `add_manual_tag`'s colour for a tag the vocabulary does not know.
const CUSTOM_COLOR: &str = "#667eea";
/// …and its category.
const CUSTOM_CATEGORY: &str = "custom";

/// Mount this module's endpoints onto `router`.
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
        .route("/api/tags", get(get_tag_cloud_route))
        .route(
            "/api/tags/session/{session_id}",
            get(get_session_tags_route).post(add_manual_tag_route),
        )
        .route(
            "/api/tags/session/{session_id}/{tag}",
            delete(remove_manual_tag_route),
        )
        .route("/api/tags/browse/{tag}", get(browse_tag_route))
        .route("/api/tags/reindex", post(reindex_tags))
}

// ── tags.json ────────────────────────────────────────────────────────────────

/// The loaded document, with `_load_tags`' repair already applied.
///
/// The three sections are `Map`s rather than `HashMap`s because insertion order
/// is observable twice over: it is the file's key order on the next save, and
/// it is the tie-break order of the tag cloud's `sorted(…, key=-count)`.
struct TagDoc {
    /// Key order as loaded, so `_save_tags` writes what `_load_tags` produced.
    order: Vec<String>,
    auto_tags: Map<String, Value>,
    manual_tags: Map<String, Value>,
    tag_metadata: Map<String, Value>,
}

fn tags_file(state: &AppState) -> PathBuf {
    state
        .store_path()
        .parent()
        .map_or_else(|| PathBuf::from("tags.json"), |dir| dir.join("tags.json"))
}

/// `_load_tags` — the document, or the three-empty-sections default.
///
/// A missing file, an `OSError` and a `JSONDecodeError` all yield the same
/// default in `auto_tags, manual_tags, tag_metadata` order. A file that parses
/// but lacks a section gets it **appended**, which is why `order` is tracked.
fn load_tags(state: &AppState) -> TagDoc {
    let default = || TagDoc {
        order: vec![
            "auto_tags".to_owned(),
            "manual_tags".to_owned(),
            "tag_metadata".to_owned(),
        ],
        auto_tags: Map::new(),
        manual_tags: Map::new(),
        tag_metadata: Map::new(),
    };
    let Ok(text) = std::fs::read_to_string(tags_file(state)) else {
        return default();
    };
    let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(&text) else {
        // A JSON scalar or array parses fine but then explodes on `data["…"]`,
        // which `_load_tags` does NOT catch — it only catches OSError and
        // JSONDecodeError. That would 500 the handler. DIV-076: treated as the
        // default document here, because manufacturing CPython's `TypeError`
        // text would be a fiction, and a hand-edited tags.json is not a shape
        // the product produces.
        return default();
    };
    let mut order: Vec<String> = parsed.keys().cloned().collect();
    let section = |key: &str| match parsed.get(key) {
        Some(Value::Object(map)) => map.clone(),
        // `if "auto_tags" not in data: data["auto_tags"] = {}` only fires on a
        // MISSING key; a present-but-wrong-type value survives and then fails
        // on use. Ported as an empty section, same DIV-076 reasoning.
        _ => Map::new(),
    };
    for key in ["auto_tags", "manual_tags", "tag_metadata"] {
        if !parsed.contains_key(key) {
            order.push(key.to_owned());
        }
    }
    TagDoc {
        order,
        auto_tags: section("auto_tags"),
        manual_tags: section("manual_tags"),
        tag_metadata: section("tag_metadata"),
    }
}

/// `_save_tags` — `json.dumps(data, indent=2)`, in the loaded key order.
fn save_tags(state: &AppState, doc: &TagDoc) -> std::io::Result<()> {
    let mut out = Map::new();
    for key in &doc.order {
        let value = match key.as_str() {
            "auto_tags" => Value::Object(doc.auto_tags.clone()),
            "manual_tags" => Value::Object(doc.manual_tags.clone()),
            "tag_metadata" => Value::Object(doc.tag_metadata.clone()),
            // A key the service does not own is carried through untouched —
            // `_save_tags` writes the whole `data` dict it was handed.
            _ => continue,
        };
        out.insert(key.clone(), value);
    }
    std::fs::write(
        tags_file(state),
        stax_memory::pyjson::dumps_pretty(&Value::Object(out)),
    )
}

/// `data["auto_tags"].get(sid, [])` — the string members, in file order.
fn tag_list(section: &Map<String, Value>, session_id: &str) -> Vec<String> {
    section
        .get(session_id)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The `except Exception` funnel: `{"error": …}` with a 500.
fn failure(message: String) -> JsonBody {
    let mut obj = Map::new();
    obj.insert("error".to_owned(), Value::from(message));
    JsonBody::with_status(StatusCode::INTERNAL_SERVER_ERROR, Value::Object(obj))
}

// ── GET /api/tags ────────────────────────────────────────────────────────────

async fn get_tag_cloud_route(State(state): State<AppState>) -> JsonBody {
    match tokio::task::spawn_blocking(move || tag_cloud(&load_tags(&state))).await {
        Ok(payload) => JsonBody::ok(payload),
        Err(err) => failure(format!("Failed to get tag cloud: {err}")),
    }
}

/// `TagService.get_tag_cloud`.
///
/// The count map is a `defaultdict(int)` filled by walking `auto_tags` then
/// `manual_tags`, so its iteration order is first-appearance order; the sort is
/// `key=lambda x: -x[1]` and Python's sort is stable, so tags with equal counts
/// come out in that first-appearance order. A `HashMap` here would randomise
/// every tie — invisible on a one-tag fixture, wrong on a real vocabulary.
fn tag_cloud(doc: &TagDoc) -> Value {
    let mut order: Vec<String> = Vec::new();
    let mut counts: HashMap<String, i64> = HashMap::new();
    let mut sessions: BTreeSet<&String> = BTreeSet::new();

    for section in [&doc.auto_tags, &doc.manual_tags] {
        for (session_id, tags) in section {
            sessions.insert(session_id);
            let Some(tags) = tags.as_array() else {
                continue;
            };
            for tag in tags.iter().filter_map(Value::as_str) {
                let entry = counts.entry(tag.to_owned()).or_insert_with(|| {
                    order.push(tag.to_owned());
                    0
                });
                *entry += 1;
            }
        }
    }

    let mut ranked: Vec<(String, i64)> = order
        .into_iter()
        .map(|tag| {
            let count = counts.get(&tag).copied().unwrap_or_default();
            (tag, count)
        })
        .collect();
    ranked.sort_by_key(|entry| std::cmp::Reverse(entry.1));

    let tags: Vec<Value> = ranked
        .into_iter()
        .map(|(name, count)| {
            let meta = doc.tag_metadata.get(&name);
            let mut obj = Map::new();
            obj.insert("name".to_owned(), Value::from(name.clone()));
            obj.insert("count".to_owned(), Value::from(count));
            obj.insert(
                "category".to_owned(),
                meta.and_then(|m| m.get("category"))
                    .cloned()
                    .unwrap_or_else(|| Value::from(CUSTOM_CATEGORY)),
            );
            obj.insert(
                "color".to_owned(),
                meta.and_then(|m| m.get("color"))
                    .cloned()
                    .unwrap_or_else(|| Value::from(CUSTOM_COLOR)),
            );
            Value::Object(obj)
        })
        .collect();

    let mut obj = Map::new();
    obj.insert("tags".to_owned(), Value::Array(tags));
    obj.insert(
        "total_sessions".to_owned(),
        Value::from(i64::try_from(sessions.len()).unwrap_or(i64::MAX)),
    );
    Value::Object(obj)
}

// ── GET /api/tags/session/{session_id} ───────────────────────────────────────

async fn get_session_tags_route(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> JsonBody {
    match tokio::task::spawn_blocking(move || session_tags(&load_tags(&state), &session_id)).await {
        Ok(payload) => JsonBody::ok(payload),
        Err(err) => failure(format!("Failed to get session tags: {err}")),
    }
}

/// `TagService.get_session_tags`.
///
/// `all` is `sorted(set(auto + manual))` — de-duplicated across both sources
/// and sorted by code point, which is what both CPython's `str` ordering and
/// Rust's `str: Ord` do. `metadata` is keyed off `all`, so it inherits that
/// order and a tag with no metadata gets `{}`, not a fabricated default.
fn session_tags(doc: &TagDoc, session_id: &str) -> Value {
    let auto = tag_list(&doc.auto_tags, session_id);
    let manual = tag_list(&doc.manual_tags, session_id);
    let mut all: Vec<String> = auto.iter().chain(manual.iter()).cloned().collect();
    all.sort();
    all.dedup();

    let mut metadata = Map::new();
    for tag in &all {
        metadata.insert(
            tag.clone(),
            doc.tag_metadata
                .get(tag)
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new())),
        );
    }

    let mut obj = Map::new();
    obj.insert("session_id".to_owned(), Value::from(session_id));
    obj.insert(
        "auto".to_owned(),
        Value::Array(auto.into_iter().map(Value::from).collect()),
    );
    obj.insert(
        "manual".to_owned(),
        Value::Array(manual.into_iter().map(Value::from).collect()),
    );
    obj.insert(
        "all".to_owned(),
        Value::Array(all.into_iter().map(Value::from).collect()),
    );
    obj.insert("metadata".to_owned(), Value::Object(metadata));
    Value::Object(obj)
}

// ── POST /api/tags/session/{session_id} ──────────────────────────────────────

async fn add_manual_tag_route(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    body: Bytes,
) -> JsonBody {
    // `data: dict[str, str]` — pydantic requires an object whose values are ALL
    // strings, so `{"tag": 3}` is a 422 and never reaches the handler's own 400.
    // The whole check is `crate::json::str_dict_body` (DIV-367): this module was
    // the only one of the ten dict-bodied handlers that got the VALUE half
    // right, and it still guessed the container half — it predicted
    // `model_attributes_type` where the reference answers `dict_type`, and
    // rendered `{"detail":"Invalid JSON body"}` for both.
    let data = match crate::json::str_dict_body(&body) {
        Ok(map) => map,
        Err(rejection) => return rejection,
    };
    let tag = data
        .get("tag")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    if tag.is_empty() {
        let mut obj = Map::new();
        obj.insert("detail".to_owned(), Value::from("tag is required"));
        return JsonBody::with_status(StatusCode::BAD_REQUEST, Value::Object(obj));
    }

    match tokio::task::spawn_blocking(move || add_manual_tag(&state, &session_id, &tag)).await {
        Ok(Ok(payload)) => JsonBody::ok(payload),
        Ok(Err(err)) => failure(format!("Failed to add tag: {err}")),
        Err(err) => failure(format!("Failed to add tag: {err}")),
    }
}

/// `TagService.add_manual_tag`.
///
/// The handler already stripped the tag; the service strips **and lowercases**
/// it again, so `POST {"tag": "SQL"}` stores `sql`. An empty result returns the
/// current tags without writing — a distinction the handler's own 400 makes
/// unreachable from HTTP, kept because the service is the contract.
fn add_manual_tag(state: &AppState, session_id: &str, tag: &str) -> std::io::Result<Value> {
    let tag = tag.trim().to_lowercase();
    let mut doc = load_tags(state);
    if tag.is_empty() {
        return Ok(session_tags(&doc, session_id));
    }

    let mut current = tag_list(&doc.manual_tags, session_id);
    if !current.contains(&tag) {
        current.push(tag.clone());
    }
    doc.manual_tags.insert(
        session_id.to_owned(),
        Value::Array(current.into_iter().map(Value::from).collect()),
    );

    if !doc.tag_metadata.contains_key(&tag) {
        let mut meta = Map::new();
        meta.insert("color".to_owned(), Value::from(CUSTOM_COLOR));
        meta.insert("category".to_owned(), Value::from(CUSTOM_CATEGORY));
        doc.tag_metadata.insert(tag, Value::Object(meta));
    }

    save_tags(state, &doc)?;
    Ok(session_tags(&doc, session_id))
}

// ── DELETE /api/tags/session/{session_id}/{tag} ──────────────────────────────

async fn remove_manual_tag_route(
    State(state): State<AppState>,
    Path((session_id, tag)): Path<(String, String)>,
) -> JsonBody {
    match tokio::task::spawn_blocking(move || remove_manual_tag(&state, &session_id, &tag)).await {
        Ok(Ok(payload)) => JsonBody::ok(payload),
        Ok(Err(err)) => failure(format!("Failed to remove tag: {err}")),
        Err(err) => failure(format!("Failed to remove tag: {err}")),
    }
}

/// `TagService.remove_manual_tag`.
///
/// Saves **unconditionally**, even when the session had no such tag and even
/// when it had no entry at all — so a `DELETE` for an unknown tag still
/// rewrites `tags.json`. Reproduced; a "nothing changed, skip the write" fast
/// path would be a behaviour change with a real observable (the file mtime the
/// watcher keys off).
fn remove_manual_tag(state: &AppState, session_id: &str, tag: &str) -> std::io::Result<Value> {
    let tag = tag.trim().to_lowercase();
    let mut doc = load_tags(state);
    if doc.manual_tags.contains_key(session_id) {
        let kept: Vec<String> = tag_list(&doc.manual_tags, session_id)
            .into_iter()
            .filter(|existing| *existing != tag)
            .collect();
        if kept.is_empty() {
            // `del data["manual_tags"][session_id]` — the key goes, not just
            // its value, and the tag cloud's `total_sessions` counts keys.
            doc.manual_tags.remove(session_id);
        } else {
            doc.manual_tags.insert(
                session_id.to_owned(),
                Value::Array(kept.into_iter().map(Value::from).collect()),
            );
        }
    }
    save_tags(state, &doc)?;
    Ok(session_tags(&doc, session_id))
}

// ── GET /api/tags/browse/{tag} ───────────────────────────────────────────────

async fn browse_tag_route(State(state): State<AppState>, Path(tag): Path<String>) -> JsonBody {
    match tokio::task::spawn_blocking(move || {
        let sessions = sessions_by_tag(&load_tags(&state), &tag);
        let mut obj = Map::new();
        // NOTE: the response echoes the RAW path tag, while the lookup used the
        // stripped + lowercased one. `/api/tags/browse/SQL` answers
        // `{"tag": "SQL", …}` with `sql`'s sessions.
        obj.insert("tag".to_owned(), Value::from(tag));
        obj.insert(
            "count".to_owned(),
            Value::from(i64::try_from(sessions.len()).unwrap_or(i64::MAX)),
        );
        let sessions = Value::Array(sessions);
        (obj, sessions)
    })
    .await
    {
        Ok((mut obj, sessions)) => {
            // Rebuilt in the literal's order: tag, sessions, count.
            let count = obj.remove("count").unwrap_or(Value::Null);
            obj.insert("sessions".to_owned(), sessions);
            obj.insert("count".to_owned(), count);
            JsonBody::ok(Value::Object(obj))
        }
        Err(err) => failure(format!("Failed to browse tag: {err}")),
    }
}

/// `TagService.get_sessions_by_tag` — `{"session_id", "source"}`, sorted by id.
///
/// `source` is built by testing the auto set first, so a session carrying the
/// tag both ways gets `["auto", "manual"]` in that order, never the reverse.
fn sessions_by_tag(doc: &TagDoc, tag: &str) -> Vec<Value> {
    let tag = tag.trim().to_lowercase();
    let has = |section: &Map<String, Value>, session_id: &str| {
        tag_list(section, session_id).contains(&tag)
    };

    let mut ids: Vec<String> = doc
        .auto_tags
        .keys()
        .chain(doc.manual_tags.keys())
        .filter(|session_id| has(&doc.auto_tags, session_id) || has(&doc.manual_tags, session_id))
        .cloned()
        .collect();
    ids.sort();
    ids.dedup();

    ids.into_iter()
        .map(|session_id| {
            let mut source: Vec<Value> = Vec::new();
            if has(&doc.auto_tags, &session_id) {
                source.push(Value::from("auto"));
            }
            if has(&doc.manual_tags, &session_id) {
                source.push(Value::from("manual"));
            }
            let mut obj = Map::new();
            obj.insert("session_id".to_owned(), Value::from(session_id));
            obj.insert("source".to_owned(), Value::Array(source));
            Value::Object(obj)
        })
        .collect()
}

// ── the auto-tag vocabulary ─────────────────────────────────────────
//
// Every table below is a mechanical transcription of `tag_service.py`'s
// (and `task_classifier.py`'s) module constants — generated from the Python
// AST rather than retyped, because a single wrong colour or a dropped
// alternative is invisible until `tags.json` diverges by one byte.

/// `LANGUAGE_COLORS` — GitHub's language colours, verbatim.
const LANGUAGE_COLORS: [(&str, &str); 36] = [
    ("python", "#3572A5"),
    ("javascript", "#f1e05a"),
    ("typescript", "#2b7489"),
    ("go", "#00ADD8"),
    ("rust", "#dea584"),
    ("java", "#b07219"),
    ("c", "#555555"),
    ("cpp", "#f34b7d"),
    ("csharp", "#178600"),
    ("ruby", "#701516"),
    ("php", "#4F5D95"),
    ("swift", "#F05138"),
    ("kotlin", "#A97BFF"),
    ("scala", "#c22d40"),
    ("html", "#e34c26"),
    ("css", "#563d7c"),
    ("scss", "#c6538c"),
    ("shell", "#89e051"),
    ("bash", "#89e051"),
    ("lua", "#000080"),
    ("r", "#198CE7"),
    ("dart", "#00B4AB"),
    ("elixir", "#6e4a7e"),
    ("haskell", "#5e5086"),
    ("sql", "#e38c00"),
    ("yaml", "#cb171e"),
    ("json", "#292929"),
    ("toml", "#9c4221"),
    ("markdown", "#083fa1"),
    ("vue", "#41b883"),
    ("svelte", "#ff3e00"),
    ("zig", "#ec915c"),
    ("nix", "#7e7eff"),
    ("proto", "#4a6f8a"),
    ("graphql", "#e10098"),
    ("terraform", "#5C4EE5"),
];

/// `FRAMEWORK_COLORS`.
const FRAMEWORK_COLORS: [(&str, &str); 41] = [
    ("fastapi", "#009688"),
    ("flask", "#000000"),
    ("django", "#092E20"),
    ("express", "#000000"),
    ("react", "#61dafb"),
    ("nextjs", "#000000"),
    ("vue", "#41b883"),
    ("angular", "#dd0031"),
    ("svelte", "#ff3e00"),
    ("tailwind", "#06b6d4"),
    ("pytorch", "#ee4c2c"),
    ("tensorflow", "#ff6f00"),
    ("sqlalchemy", "#d71f00"),
    ("prisma", "#2D3748"),
    ("rails", "#CC0000"),
    ("spring", "#6DB33F"),
    ("nestjs", "#E0234E"),
    ("nuxt", "#00DC82"),
    ("remix", "#000000"),
    ("astro", "#FF5D01"),
    ("vite", "#646CFF"),
    ("webpack", "#8DD6F9"),
    ("docker", "#2496ED"),
    ("kubernetes", "#326CE5"),
    ("terraform", "#5C4EE5"),
    ("ansible", "#EE0000"),
    ("pytest", "#009fe3"),
    ("jest", "#C21325"),
    ("storybook", "#FF4785"),
    ("graphql", "#e10098"),
    ("redis", "#DC382D"),
    ("postgres", "#4169E1"),
    ("mongodb", "#47A248"),
    ("supabase", "#3ECF8E"),
    ("firebase", "#FFCA28"),
    ("aws", "#FF9900"),
    ("gcp", "#4285F4"),
    ("azure", "#0078D4"),
    ("pydantic", "#E92063"),
    ("celery", "#37814A"),
    ("htmx", "#3366CC"),
];

/// `TOPIC_COLORS`.
const TOPIC_COLORS: [(&str, &str); 16] = [
    ("debugging", "#e53e3e"),
    ("testing", "#38a169"),
    ("refactoring", "#805ad5"),
    ("devops", "#2b6cb0"),
    ("authentication", "#d69e2e"),
    ("api-development", "#3182ce"),
    ("frontend-styling", "#ed64a6"),
    ("database", "#dd6b20"),
    ("performance", "#e53e3e"),
    ("security", "#c53030"),
    ("documentation", "#4a5568"),
    ("deployment", "#2b6cb0"),
    ("configuration", "#718096"),
    ("data-processing", "#2d3748"),
    ("migration", "#9b2c2c"),
    ("ci-cd", "#2c5282"),
];

/// `INTENT_COLORS` — auto-only, and already `intent:`-prefixed.
const INTENT_COLORS: [(&str, &str); 6] = [
    ("intent:build", "#10b981"),
    ("intent:fix", "#ef4444"),
    ("intent:explore", "#3b82f6"),
    ("intent:refactor", "#8b5cf6"),
    ("intent:test", "#f59e0b"),
    ("intent:ops", "#64748b"),
];

/// `TOOL_COLORS` — the only tag family that is not lower-cased.
const TOOL_COLORS: [(&str, &str); 14] = [
    ("Read", "#718096"),
    ("Write", "#718096"),
    ("Edit", "#718096"),
    ("MultiEdit", "#718096"),
    ("Bash", "#718096"),
    ("Grep", "#718096"),
    ("Glob", "#718096"),
    ("Agent", "#718096"),
    ("Task", "#718096"),
    ("WebFetch", "#718096"),
    ("WebSearch", "#718096"),
    ("NotebookEdit", "#718096"),
    ("TodoRead", "#718096"),
    ("TodoWrite", "#718096"),
];

/// `EXTENSION_TO_LANGUAGE`.
const EXTENSION_TO_LANGUAGE: [(&str, &str); 56] = [
    (".py", "python"),
    (".pyw", "python"),
    (".pyi", "python"),
    (".js", "javascript"),
    (".jsx", "javascript"),
    (".mjs", "javascript"),
    (".cjs", "javascript"),
    (".ts", "typescript"),
    (".tsx", "typescript"),
    (".mts", "typescript"),
    (".go", "go"),
    (".rs", "rust"),
    (".java", "java"),
    (".c", "c"),
    (".h", "c"),
    (".cpp", "cpp"),
    (".cc", "cpp"),
    (".cxx", "cpp"),
    (".hpp", "cpp"),
    (".cs", "csharp"),
    (".rb", "ruby"),
    (".php", "php"),
    (".swift", "swift"),
    (".kt", "kotlin"),
    (".kts", "kotlin"),
    (".scala", "scala"),
    (".html", "html"),
    (".htm", "html"),
    (".css", "css"),
    (".scss", "scss"),
    (".sass", "scss"),
    (".less", "css"),
    (".sh", "shell"),
    (".bash", "bash"),
    (".zsh", "shell"),
    (".lua", "lua"),
    (".r", "r"),
    (".R", "r"),
    (".dart", "dart"),
    (".ex", "elixir"),
    (".exs", "elixir"),
    (".hs", "haskell"),
    (".sql", "sql"),
    (".yaml", "yaml"),
    (".yml", "yaml"),
    (".json", "json"),
    (".toml", "toml"),
    (".md", "markdown"),
    (".vue", "vue"),
    (".svelte", "svelte"),
    (".zig", "zig"),
    (".nix", "nix"),
    (".proto", "proto"),
    (".graphql", "graphql"),
    (".gql", "graphql"),
    (".tf", "terraform"),
];

/// `code_hint_map` — the fence info-string alias table, declared inside `auto_tag_session`.
const CODE_HINT_MAP: [(&str, &str); 55] = [
    ("python", "python"),
    ("py", "python"),
    ("javascript", "javascript"),
    ("js", "javascript"),
    ("typescript", "typescript"),
    ("ts", "typescript"),
    ("tsx", "typescript"),
    ("jsx", "javascript"),
    ("go", "go"),
    ("golang", "go"),
    ("rust", "rust"),
    ("rs", "rust"),
    ("java", "java"),
    ("c", "c"),
    ("cpp", "cpp"),
    ("csharp", "csharp"),
    ("cs", "csharp"),
    ("ruby", "ruby"),
    ("rb", "ruby"),
    ("php", "php"),
    ("swift", "swift"),
    ("kotlin", "kotlin"),
    ("kt", "kotlin"),
    ("scala", "scala"),
    ("html", "html"),
    ("css", "css"),
    ("scss", "scss"),
    ("sass", "scss"),
    ("shell", "shell"),
    ("bash", "bash"),
    ("sh", "shell"),
    ("zsh", "shell"),
    ("lua", "lua"),
    ("r", "r"),
    ("dart", "dart"),
    ("elixir", "elixir"),
    ("haskell", "haskell"),
    ("sql", "sql"),
    ("yaml", "yaml"),
    ("yml", "yaml"),
    ("json", "json"),
    ("toml", "toml"),
    ("markdown", "markdown"),
    ("md", "markdown"),
    ("vue", "vue"),
    ("svelte", "svelte"),
    ("zig", "zig"),
    ("nix", "nix"),
    ("proto", "proto"),
    ("protobuf", "proto"),
    ("graphql", "graphql"),
    ("gql", "graphql"),
    ("terraform", "terraform"),
    ("tf", "terraform"),
    ("hcl", "terraform"),
];

/// `FRAMEWORK_PATTERNS` — `(regex, framework)`, matched with `re.IGNORECASE`.
const FRAMEWORK_PATTERNS: [(&str, &str); 41] = [
    (
        r#"\bfrom\s+fastapi\b|\bimport\s+fastapi\b|\bFastAPI\b"#,
        "fastapi",
    ),
    (r#"\bfrom\s+flask\b|\bimport\s+flask\b|\bFlask\b"#, "flask"),
    (
        r#"\bfrom\s+django\b|\bimport\s+django\b|\bDjango\b"#,
        "django",
    ),
    (
        r#"\brequire\s*\(\s*['\"]express['\"]\s*\)|\bfrom\s+['\"]express['\"]"#,
        "express",
    ),
    (
        r#"\bimport\s+React\b|\bfrom\s+['\"]react['\"]|\buseState\b|\buseEffect\b"#,
        "react",
    ),
    (
        r#"\bfrom\s+['\"]next['\"/]|\bnext\.config\b|\bgetServerSideProps\b|\bgetStaticProps\b"#,
        "nextjs",
    ),
    (
        r#"\bfrom\s+['\"]vue['\"]|\bcreateApp\b|\bdefineComponent\b|\.vue\b"#,
        "vue",
    ),
    (
        r#"\b@angular\b|\bfrom\s+['\"]@angular\b|\bNgModule\b"#,
        "angular",
    ),
    (r#"\bfrom\s+['\"]svelte['\"]|\b\.svelte\b"#, "svelte"),
    (
        r#"\btailwindcss\b|\btailwind\.config\b|class=\"[^\"]*\b(?:flex|grid|text-|bg-|p-|m-)\b"#,
        "tailwind",
    ),
    (r#"\bimport\s+torch\b|\bfrom\s+torch\b"#, "pytorch"),
    (
        r#"\bimport\s+tensorflow\b|\bfrom\s+tensorflow\b"#,
        "tensorflow",
    ),
    (
        r#"\bfrom\s+sqlalchemy\b|\bimport\s+sqlalchemy\b"#,
        "sqlalchemy",
    ),
    (
        r#"\bfrom\s+['\"]@prisma\b|\bprisma\.schema\b|\bPrismaClient\b"#,
        "prisma",
    ),
    (
        r#"\bRails\b|\bActiveRecord\b|\bActionController\b"#,
        "rails",
    ),
    (r#"\b@SpringBoot\b|\bSpringApplication\b"#, "spring"),
    (r#"\b@nestjs\b|\bfrom\s+['\"]@nestjs\b"#, "nestjs"),
    (r#"\bnuxt\.config\b|\bfrom\s+['\"]nuxt['\"]"#, "nuxt"),
    (r#"\bremix\.config\b|\bfrom\s+['\"]@remix-run\b"#, "remix"),
    (r#"\bastro\.config\b|\bfrom\s+['\"]astro\b"#, "astro"),
    (r#"\bvite\.config\b|\bfrom\s+['\"]vite\b"#, "vite"),
    (r#"\bwebpack\.config\b|\bfrom\s+['\"]webpack\b"#, "webpack"),
    (
        r#"\bDockerfile\b|\bdocker-compose\b|\bdocker\s+build\b"#,
        "docker",
    ),
    (
        r#"\bkubectl\b|\bkubernetes\b|\bk8s\b|\.kube\b"#,
        "kubernetes",
    ),
    (
        r#"\bterraform\b|\b\.tf\b|\bterraform\s+(?:init|plan|apply)\b"#,
        "terraform",
    ),
    (r#"\bansible\b|\bplaybook\b|\b\.ansible\b"#, "ansible"),
    (
        r#"\bimport\s+pytest\b|\bfrom\s+pytest\b|\b@pytest\b|\.pytest\b"#,
        "pytest",
    ),
    (
        r#"\bjest\.config\b|\bdescribe\s*\(\s*['\"]|\bit\s*\(\s*['\"]"#,
        "jest",
    ),
    (r#"\bstorybook\b|\b\.stories\."#, "storybook"),
    (
        r#"\bGraphQL\b|\bgql\`|\btype\s+Query\b|\btype\s+Mutation\b"#,
        "graphql",
    ),
    (r#"\bredis\b|\bRedis\b|\bREDIS_URL\b"#, "redis"),
    (
        r#"\bpostgres\b|\bPostgreSQL\b|\bpg_\b|\bCREATE\s+TABLE\b"#,
        "postgres",
    ),
    (r#"\bmongodb\b|\bMongoClient\b|\bmongoose\b"#, "mongodb"),
    (r#"\bsupabase\b|\bfrom\s+['\"]@supabase\b"#, "supabase"),
    (r#"\bfirebase\b|\bfrom\s+['\"]firebase\b"#, "firebase"),
    (r#"\baws\b|\bboto3\b|\bs3\b|\blambda\b.*\baws\b"#, "aws"),
    (r#"\bgcloud\b|\bgcp\b|\bgoogle\.cloud\b"#, "gcp"),
    (r#"\bazure\b|\bAzure\b|\baz\s+"#, "azure"),
    (
        r#"\bfrom\s+pydantic\b|\bimport\s+pydantic\b|\bBaseModel\b"#,
        "pydantic",
    ),
    (
        r#"\bfrom\s+celery\b|\bimport\s+celery\b|\bcelery\b"#,
        "celery",
    ),
    (r#"\bhtmx\b|\bhx-get\b|\bhx-post\b|\bhx-trigger\b"#, "htmx"),
];

/// `TOPIC_PATTERNS` — `(regex, topic)`, matched with `re.IGNORECASE`.
const TOPIC_PATTERNS: [(&str, &str); 15] = [
    (
        r#"\berror\b|\bbug\b|\bfix\b|\bfixing\b|\bdebug\b|\bbreaking\b|\bbroken\b|\btraceback\b|\bexception\b|\bcrash\b"#,
        "debugging",
    ),
    (
        r#"\btest\b|\btesting\b|\bunit\s*test\b|\btest_\b|\b_test\.|\bspec\b|\bassert\b|\bmock\b"#,
        "testing",
    ),
    (
        r#"\brefactor\b|\brefactoring\b|\bcleanup\b|\brestructure\b|\breorganize\b|\bsimplify\b"#,
        "refactoring",
    ),
    (
        r#"\bdeploy\b|\bdeployment\b|\bdocker\b|\bci/cd\b|\bpipeline\b|\bgithub\s*actions?\b|\bjenkins\b"#,
        "devops",
    ),
    (
        r#"\bauth\b|\bauthoriz\b|\bauthenticat\b|\blogin\b|\bsignup\b|\bsign.?in\b|\bpassword\b|\bjwt\b|\boauth\b|\btoken\b"#,
        "authentication",
    ),
    (
        r#"\bapi\b|\bendpoint\b|\broute\b|\brequest\b|\bresponse\b|\brest\b|\bhttp\b|\bwebhook\b"#,
        "api-development",
    ),
    (
        r#"\bcss\b|\bstyle\b|\bstyling\b|\blayout\b|\bresponsive\b|\banimation\b|\btheme\b|\btailwind\b"#,
        "frontend-styling",
    ),
    (
        r#"\bdatabase\b|\bsql\b|\bquery\b|\bmigration\b|\bschema\b|\bindex\b|\bjoin\b|\borm\b|\btable\b"#,
        "database",
    ),
    (
        r#"\bperformance\b|\boptimiz\b|\blatency\b|\bbenchmark\b|\bcaching\b|\bprofile\b|\bslow\b"#,
        "performance",
    ),
    (
        r#"\bsecurity\b|\bvulnerability\b|\bsanitize\b|\bencrypt\b|\bxss\b|\bcsrf\b|\binjection\b"#,
        "security",
    ),
    (
        r#"\bdocumentation\b|\bdocstring\b|\breadme\b|\bcomment\b|\bjsdoc\b|\btypedoc\b"#,
        "documentation",
    ),
    (
        r#"\bconfig\b|\bconfiguration\b|\bsettings\b|\benv\b|\benvironment\b|\.env\b"#,
        "configuration",
    ),
    (
        r#"\bdata\s*process\b|\betl\b|\bpipeline\b|\btransform\b|\bpandas\b|\bcsv\b|\bparquet\b"#,
        "data-processing",
    ),
    (
        r#"\bmigrat\b|\bupgrade\b|\bdowngrade\b|\balembic\b|\bknex\b"#,
        "migration",
    ),
    (
        r#"\bci\b|\bcd\b|\bgithub.?actions?\b|\bworkflow\b|\bpipeline\b|\bbuild\b"#,
        "ci-cd",
    ),
];

/// What the user wanted to have done.
const INTENT_PATTERNS: [(&str, &str); 6] = [
    (
        r#"\b(add|adding|added|implement|implementing|implemented|create|creating|created|build|building|built|new feature|scaffold|scaffolding|set up|setup)\b"#,
        "intent:build",
    ),
    (
        r#"\b(fix|fixing|fixed|bug|bugs|broken|breaks|breaking|crash|crashes|crashing|error|errors|traceback|stack trace|exception|regression|doesn't work|not working|failing|failed)\b"#,
        "intent:fix",
    ),
    (
        r#"\b(explain|explaining|explained|understand|understanding|walk me through|how does|how do|what does|what is|where is|show me|why is|why does|read|reading|review|reviewing|reviewed|look at|trace)\b"#,
        "intent:explore",
    ),
    (
        r#"\b(refactor|refactoring|refactored|clean up|cleanup|cleaning up|simplify|simplifying|simplified|restructure|restructuring|reorganize|reorganizing|rename|renaming|extract|extracting|inline|consolidate|dedup|deduplicate)\b"#,
        "intent:refactor",
    ),
    (
        r#"\b(test|tests|testing|tested|unit test|integration test|pytest|jest|vitest|mocha|jasmine|rspec|assert|asserts|asserting|mock|mocking|mocked|spec|specs|coverage|tdd)\b"#,
        "intent:test",
    ),
    (
        r#"(?:\b(?:deploy|deploying|deployed|deployment|ci/cd|ci\b|cd\b|github actions|gitlab ci|jenkins|docker|dockerfile|kubernetes|k8s|terraform|ansible|helm|env var|environment variable|nginx|caddy|systemd|pm2)\b|(?:^|\W)\.env\b)"#,
        "intent:ops",
    ),
];

// ── POST /api/tags/reindex ───────────────────────────────────────────────────

/// `reindex_tags` — the route, its clock, and its error wording.
///
/// The 500 message here is `f"Reindex failed: {str(e)}"`, the same string
/// `search.py` uses — even though the log line above it says "Tag reindex
/// error". Transcribed, not tidied.
async fn reindex_tags(State(state): State<AppState>) -> JsonBody {
    let start = std::time::Instant::now();
    match tokio::task::spawn_blocking(move || reindex_all(&state)).await {
        Ok(Ok((sessions, tags))) => JsonBody::ok(serde_json::json!({
            "total_sessions_tagged": sessions,
            "total_tags_assigned": tags,
            "elapsed_ms": elapsed_ms(start),
        })),
        Ok(Err(err)) => reindex_failure(&format!("{err:#}")),
        Err(err) => reindex_failure(&err.to_string()),
    }
}

/// Tag every session anew; how many have a tag, and how many tags that is. What
/// the user added by hand stays.
fn reindex_all(state: &AppState) -> anyhow::Result<(usize, usize)> {
    let tags = auto_tags(&state.connect()?)?;
    let mut doc = load_tags(state);
    doc.auto_tags = tags
        .iter()
        .map(|(session, tags)| (session.clone(), tags.iter().copied().collect()))
        .collect();
    // The colours of tags the user made up are not in the tables.
    let made_up = std::mem::replace(&mut doc.tag_metadata, build_tag_metadata());
    for (tag, look) in made_up {
        doc.tag_metadata.entry(tag).or_insert(look);
    }
    save_tags(state, &doc)?;
    Ok((tags.len(), tags.values().map(BTreeSet::len).sum()))
}

/// `TagService._build_tag_metadata` — five tables, in this order.
///
/// The order is observable: it is the key order of `tag_metadata` in
/// `tags.json`. And the tables **overlap** — `vue`, `svelte`, `graphql` and
/// `terraform` are in both `LANGUAGE_COLORS` and `FRAMEWORK_COLORS`. CPython
/// re-assigning an existing dict key keeps the key where it was and replaces
/// only the value, so those four end up categorised `framework` while sitting
/// in the *language* block. `serde_json`'s `preserve_order` map has exactly
/// that insert semantics, which is why this is a straight transcription and
/// not a merge.
fn build_tag_metadata() -> Map<String, Value> {
    let mut metadata = Map::new();
    let mut add = |table: &[(&str, &str)], category: &str| {
        for (name, color) in table {
            let mut entry = Map::new();
            entry.insert("color".to_owned(), Value::from(*color));
            entry.insert("category".to_owned(), Value::from(category));
            metadata.insert((*name).to_owned(), Value::Object(entry));
        }
    };
    add(&LANGUAGE_COLORS, "language");
    add(&FRAMEWORK_COLORS, "framework");
    add(&TOPIC_COLORS, "topic");
    add(&INTENT_COLORS, "intent");
    add(&TOOL_COLORS, "tool");
    metadata
}

/// The tags of every session that has any. What a sub-agent did counts for the
/// session that started it.
fn auto_tags(store: &Connection) -> rusqlite::Result<BTreeMap<String, BTreeSet<&'static str>>> {
    let mut sessions: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
    for log in said::logs(store)? {
        let mut tags = BTreeSet::new();
        for message in said::messages(store, &log)? {
            if message.is_prompt {
                ABOUT.find(&message.text, &mut tags);
            }
            FRAMEWORKS.find(&message.text, &mut tags);
            for hint in code_fence_hints(&message.text) {
                tags.extend(named(&CODE_HINT_MAP, &hint.to_lowercase()));
            }
            for tool in &message.tools {
                tags.extend(
                    TOOL_COLORS
                        .iter()
                        .map(|(name, _)| *name)
                        .find(|name| name == tool),
                );
            }
        }
        for target in said::targets(store, &log)? {
            FRAMEWORKS.find(&target.file, &mut tags);
            FRAMEWORKS.find(&target.command, &mut tags);
            let extension = path_suffix(&target.file).to_lowercase();
            tags.extend(named(&EXTENSION_TO_LANGUAGE, &extension));
        }
        if !tags.is_empty() {
            sessions
                .entry(log.session_id)
                .or_default()
                .append(&mut tags);
        }
    }
    Ok(sessions)
}

/// What a table has for `key`.
fn named(table: &[(&str, &'static str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, name)| *name)
}

/// `pathlib.PurePath(p).suffix`.
///
/// `i = name.rfind('.'); name[i:] if 0 < i < len(name) - 1 else ''` — so a
/// dotfile (`.bashrc`) and a trailing dot (`a.`) both have no suffix, and the
/// indices are code points.
fn path_suffix(path: &str) -> String {
    let name = crate::pyops::path_name(path);
    let chars: Vec<char> = name.chars().collect();
    match chars.iter().rposition(|ch| *ch == '.') {
        Some(index) if index > 0 && index + 1 < chars.len() => chars[index..].iter().collect(),
        _ => String::new(),
    }
}

/// `re.findall(r"```(\w+)", text)` — the fence info strings, in order.
///
/// `\w+` needs at least one character, so a bare ``` ``` ``` yields nothing and
/// the scan advances by one; a match consumes through the info string, so
/// ```` ```py``` ```` yields `py` once.
fn code_fence_hints(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 3 <= chars.len() {
        if chars[pos] != '`' || chars[pos + 1] != '`' || chars[pos + 2] != '`' {
            pos += 1;
            continue;
        }
        let mut end = pos + 3;
        while end < chars.len() && (chars[end].is_alphanumeric() || chars[end] == '_') {
            end += 1;
        }
        if end == pos + 3 {
            pos += 1;
            continue;
        }
        out.push(chars[pos + 3..end].iter().collect());
        pos = end;
    }
    out
}

/// Tags with what to look for in a text, whatever its case.
struct Patterns {
    /// All in one, so that a text is read once.
    set: RegexSet,
    tags: Vec<&'static str>,
}

/// What a session was about.
static ABOUT: LazyLock<Patterns> =
    LazyLock::new(|| Patterns::new(TOPIC_PATTERNS.iter().chain(&INTENT_PATTERNS)));
/// What it was done with.
static FRAMEWORKS: LazyLock<Patterns> = LazyLock::new(|| Patterns::new(&FRAMEWORK_PATTERNS));

impl Patterns {
    fn new(table: impl IntoIterator<Item = &'static (&'static str, &'static str)>) -> Self {
        let (patterns, tags): (Vec<_>, Vec<_>) = table.into_iter().copied().unzip();
        // Every word looked for is ASCII. With Unicode's idea of a word one
        // accent in a text makes the search many times slower.
        let set = RegexSetBuilder::new(patterns)
            .case_insensitive(true)
            .unicode(false)
            .build()
            .expect("a test compiles them");
        Self { set, tags }
    }

    fn find(&self, text: &str, tags: &mut BTreeSet<&'static str>) {
        let found = self.set.matches(text.as_bytes());
        tags.extend(found.into_iter().map(|i| self.tags[i]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc_from(json: Value) -> TagDoc {
        let Value::Object(parsed) = json else {
            panic!("object")
        };
        let order: Vec<String> = parsed.keys().cloned().collect();
        let section = |key: &str| match parsed.get(key) {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        };
        TagDoc {
            order,
            auto_tags: section("auto_tags"),
            manual_tags: section("manual_tags"),
            tag_metadata: section("tag_metadata"),
        }
    }

    #[test]
    fn the_cloud_ranks_by_count_and_breaks_ties_by_first_appearance() {
        let doc = doc_from(serde_json::json!({
            "auto_tags": {"s1": ["python", "sql"], "s2": ["sql", "rust"]},
            "manual_tags": {"s3": ["sql"]},
            "tag_metadata": {"python": {"color": "#3572A5", "category": "language"}},
        }));
        // sql=3, then python and rust both 1 — python first because it was seen
        // first, which is the stable-sort tie-break, not alphabetical.
        assert_eq!(
            stax_memory::pyjson::dumps_http(&tag_cloud(&doc)),
            concat!(
                r##"{"tags":[{"name":"sql","count":3,"category":"custom","color":"#667eea"},"##,
                r##"{"name":"python","count":1,"category":"language","color":"#3572A5"},"##,
                r##"{"name":"rust","count":1,"category":"custom","color":"#667eea"}],"##,
                r#""total_sessions":3}"#
            )
        );
    }

    #[test]
    fn session_tags_merge_sort_and_dedupe_across_both_sources() {
        let doc = doc_from(serde_json::json!({
            "auto_tags": {"s1": ["sql", "python"]},
            "manual_tags": {"s1": ["sql", "perf"]},
            "tag_metadata": {"sql": {"color": "#c00", "category": "topic"}},
        }));
        assert_eq!(
            stax_memory::pyjson::dumps_http(&session_tags(&doc, "s1")),
            concat!(
                r#"{"session_id":"s1","auto":["sql","python"],"manual":["sql","perf"],"#,
                r#""all":["perf","python","sql"],"#,
                r##""metadata":{"perf":{},"python":{},"sql":{"color":"#c00","category":"topic"}}}"##
            )
        );
    }

    #[test]
    fn an_unknown_session_is_empty_lists_not_an_error() {
        let doc = doc_from(serde_json::json!({
            "auto_tags": {}, "manual_tags": {}, "tag_metadata": {},
        }));
        assert_eq!(
            stax_memory::pyjson::dumps_http(&session_tags(&doc, "nope")),
            r#"{"session_id":"nope","auto":[],"manual":[],"all":[],"metadata":{}}"#
        );
    }

    #[test]
    fn browse_sorts_ids_and_orders_the_source_auto_first() {
        let doc = doc_from(serde_json::json!({
            "auto_tags": {"s2": ["sql"], "s1": ["sql"]},
            "manual_tags": {"s1": ["sql"], "s3": ["other"]},
            "tag_metadata": {},
        }));
        assert_eq!(
            stax_memory::pyjson::dumps_http(&Value::Array(sessions_by_tag(&doc, "SQL"))),
            r#"[{"session_id":"s1","source":["auto","manual"]},{"session_id":"s2","source":["auto"]}]"#
        );
    }

    #[test]
    fn a_repaired_document_appends_the_missing_sections() {
        let dir = std::env::temp_dir().join(format!(
            "stax-tags-{}",
            std::process::id() as u64 + line!() as u64
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let state = AppState::new(
            dir.join("store.db"),
            PathBuf::from("/nonexistent/pkg"),
            crate::state::Config::default(),
        );
        std::fs::write(tags_file(&state), r#"{"manual_tags": {"s1": ["sql"]}}"#).expect("write");
        let doc = load_tags(&state);
        // `manual_tags` keeps its position; the two repaired keys go to the end.
        assert_eq!(doc.order, vec!["manual_tags", "auto_tags", "tag_metadata"]);
        save_tags(&state, &doc).expect("save");
        let text = std::fs::read_to_string(tags_file(&state)).expect("read");
        assert!(text.starts_with("{\n  \"manual_tags\""), "{text}");
        std::fs::remove_dir_all(&dir).ok();
    }

    // ── the reindex writer ──────────────────────────────────────────────────

    #[test]
    fn a_session_is_tagged_by_what_was_asked_said_and_done() {
        let tags = auto_tags(&said::tests::store()).expect("tags");
        let of = |session: &str| tags[session].iter().copied().collect::<Vec<_>>();
        assert_eq!(
            of("s1"),
            [
                "Bash",
                "Edit",
                // The sub-agent's.
                "Grep",
                "Read",
                "debugging",
                // Built by a command.
                "docker",
                "intent:explore",
                "intent:fix",
                "intent:test",
                // Only the sub-agent was asked about it.
                "kubernetes",
                "pytest",
                "python",
                "terraform",
            ]
        );
        assert!(!tags.contains_key("s2"), "\"go on\" says nothing");
        assert!(!tags.contains_key("agent-1"));
    }

    #[test]
    fn the_metadata_block_is_the_references_dict_including_its_overlaps() {
        let meta = build_tag_metadata();
        assert_eq!(meta.len(), 109);
        assert_eq!(
            meta.keys().take(3).collect::<Vec<_>>(),
            vec!["python", "javascript", "typescript"]
        );
        // `vue` is in LANGUAGE_COLORS and again in FRAMEWORK_COLORS. CPython
        // keeps the first POSITION and takes the second VALUE, so it sits at
        // index 29 — inside the language block — carrying `framework`.
        assert_eq!(
            meta.keys().position(|key| key == "vue"),
            Some(29),
            "re-assignment must not move the key"
        );
        assert_eq!(
            meta["vue"],
            serde_json::json!({"color": "#41b883", "category": "framework"})
        );
    }

    #[test]
    fn a_reindex_keeps_what_was_added_by_hand() {
        let dir = std::env::temp_dir().join(format!(
            "stax-tags-reindex-{}-{}",
            std::process::id(),
            line!()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let state = AppState::new(
            dir.join("store.db"),
            PathBuf::from("/nonexistent/pkg"),
            crate::state::Config::default(),
        );
        add_manual_tag(&state, "kept", "MyOwnTag").expect("add");
        assert!(load_tags(&state).tag_metadata.contains_key("myowntag"));

        let mut doc = load_tags(&state);
        doc.auto_tags
            .insert("stale".to_owned(), serde_json::json!(["gone"]));
        save_tags(&state, &doc).expect("save");
        said::tests::store()
            .execute("VACUUM INTO ?", [state.store_path().to_string_lossy()])
            .expect("copy");
        assert_eq!(reindex_all(&state).expect("reindex"), (1, 13));

        let reloaded = load_tags(&state);
        assert!(!reloaded.auto_tags.contains_key("stale"));
        assert!(reloaded.auto_tags.contains_key("s1"));
        assert!(reloaded.manual_tags.contains_key("kept"));
        assert_eq!(reloaded.tag_metadata["myowntag"]["category"], "custom");
        assert_eq!(reloaded.tag_metadata["python"]["category"], "language");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn suffixes_and_fence_hints_follow_cpython_not_intuition() {
        assert_eq!(path_suffix("/a/b/main.tar.gz"), ".gz");
        assert_eq!(path_suffix("/a/.bashrc"), "", "a dotfile has no suffix");
        assert_eq!(path_suffix("/a/trailing."), "", "nor does a trailing dot");
        assert_eq!(path_suffix("plain"), "");
        assert_eq!(path_suffix("/a/b/UPPER.PY").to_lowercase(), ".py");

        assert_eq!(
            code_fence_hints("```python\nx\n``` and ```ts\ny\n``` and ```\nz\n```"),
            vec!["python".to_owned(), "ts".to_owned()]
        );
        assert!(code_fence_hints("``` \nno hint\n```").is_empty());
    }

    #[test]
    fn a_tag_needs_the_whole_word() {
        let find = |patterns: &Patterns, text: &str| {
            let mut tags = BTreeSet::new();
            patterns.find(text, &mut tags);
            tags.into_iter().collect::<Vec<_>>()
        };
        assert_eq!(find(&FRAMEWORKS, "using FASTAPI here"), ["fastapi"]);
        assert_eq!(find(&FRAMEWORKS, "docker    build ."), ["docker"]);
        assert_eq!(find(&FRAMEWORKS, "import x from \"express\""), ["express"]);
        assert_eq!(find(&FRAMEWORKS, "class=\"mt-2 flex\""), ["tailwind"]);
        assert_eq!(find(&FRAMEWORKS, "naïve aws s3 ls"), ["aws"]);
        for nothing in ["awsome", "from express", "class=\"mt-2\" then flex", ""] {
            assert!(find(&FRAMEWORKS, nothing).is_empty(), "{nothing}");
        }

        for deployment in ["edit the .env file", ".env", "terraform it", "CI/CD"] {
            assert!(
                find(&ABOUT, deployment).contains(&"intent:ops"),
                "{deployment}"
            );
        }
        for other in ["a.env", ".environment"] {
            assert!(!find(&ABOUT, other).contains(&"intent:ops"), "{other}");
        }
    }

    #[test]
    fn adding_lowercases_and_stamps_custom_metadata() {
        let dir = std::env::temp_dir().join(format!(
            "stax-tags-{}",
            std::process::id() as u64 + line!() as u64
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let state = AppState::new(
            dir.join("store.db"),
            PathBuf::from("/nonexistent/pkg"),
            crate::state::Config::default(),
        );
        let payload = add_manual_tag(&state, "s1", "  SQL ").expect("add");
        assert_eq!(
            stax_memory::pyjson::dumps_http(&payload),
            concat!(
                r#"{"session_id":"s1","auto":[],"manual":["sql"],"all":["sql"],"#,
                r##""metadata":{"sql":{"color":"#667eea","category":"custom"}}}"##
            )
        );
        // Adding it twice is idempotent, not a duplicate.
        let payload = add_manual_tag(&state, "s1", "sql").expect("add");
        assert_eq!(payload["manual"], serde_json::json!(["sql"]));

        // Removing the last manual tag deletes the session key entirely.
        let payload = remove_manual_tag(&state, "s1", "SQL").expect("remove");
        assert_eq!(payload["manual"], serde_json::json!([]));
        assert!(!load_tags(&state).manual_tags.contains_key("s1"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
