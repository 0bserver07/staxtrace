//! `reports/aggregate.py` — the cross-project rollup behind `/api/plan`,
//! `/api/export` and `stax month`.
//!
//! `usage_events.cost_usd` is the source of truth, and this module just sums it.
//!
//! # What is load-bearing
//!
//! * **`if since:` is truthiness.** An empty-string bound is falsy, so the
//!   clause is omitted entirely rather than compared against `""` — which as a
//!   lexicographic lower bound would have matched everything anyway, but as an
//!   *upper* bound would have matched nothing.
//! * **Dict insertion order is the tie-break.** `per_project.sort(key=cost,
//!   reverse=True)` is a stable descending sort, so two projects with identical
//!   cost come out in the order the SQL produced them. The per-slug map is
//!   therefore an insertion-ordered vector here, not a `HashMap`.
//! * **`total_cost` starts at the FLOAT `0.0` and accumulates with `+=`.** Not
//!   `sum()`, so the accumulation is plain (law 3), and the seed being a float
//!   means an empty report renders `0.0` rather than `0`.

use std::collections::HashMap;

use rusqlite::Connection;
use serde_json::{Map, Value};

use crate::scope::Scope;
use crate::worktrees::is_worktree_slug;

/// One row of `by_project`. Key order is the dict-literal order.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectRow {
    /// `name` — the project slug.
    pub name: String,
    /// `cost` — USD.
    pub cost: f64,
    /// `messages` — event count in the window.
    pub messages: i64,
    /// `sessions` — distinct sessions in the window.
    pub sessions: i64,
}

/// What `build_report` returns. Key order is the dict-literal order.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    /// `scope_label` — echoed straight from the scope.
    pub scope_label: String,
    /// `total_cost` — always a float, even at zero.
    pub total_cost: f64,
    /// `total_messages`.
    pub total_messages: i64,
    /// `total_sessions`.
    pub total_sessions: i64,
    /// `by_project` — sorted by cost, descending, stably.
    pub by_project: Vec<ProjectRow>,
}

impl Report {
    /// The report as the JSON object Python builds, in the dict-literal order.
    ///
    /// `/api/plan` reads only `total_cost`, but `reports/export.py` renders the
    /// whole thing, so the key order lives here rather than being re-derived by
    /// each caller.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert(
            "scope_label".to_owned(),
            Value::String(self.scope_label.clone()),
        );
        out.insert("total_cost".to_owned(), Value::from(self.total_cost));
        out.insert(
            "total_messages".to_owned(),
            Value::from(self.total_messages),
        );
        out.insert(
            "total_sessions".to_owned(),
            Value::from(self.total_sessions),
        );
        out.insert(
            "by_project".to_owned(),
            Value::Array(
                self.by_project
                    .iter()
                    .map(|row| {
                        let mut item = Map::new();
                        item.insert("name".to_owned(), Value::String(row.name.clone()));
                        item.insert("cost".to_owned(), Value::from(row.cost));
                        item.insert("messages".to_owned(), Value::from(row.messages));
                        item.insert("sessions".to_owned(), Value::from(row.sessions));
                        Value::Object(item)
                    })
                    .collect(),
            ),
        );
        Value::Object(out)
    }
}

/// One per-slug accumulator — the inner dict of `per_slug`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Entry {
    cost: f64,
    messages: i64,
    sessions: i64,
}

/// An insertion-ordered `dict[str, Entry]`.
///
/// A plain `HashMap` would lose the ordering the stable sort tie-breaks on; a
/// plain `Vec` would make every lookup a walk over the slugs. So: both.
#[derive(Debug, Default)]
struct PerSlug {
    order: Vec<(String, Entry)>,
    index: HashMap<String, usize>,
}

impl PerSlug {
    /// `per_slug.setdefault(slug, {...})` — returns a handle to the entry.
    fn entry(&mut self, slug: &str) -> &mut Entry {
        let position = match self.index.get(slug) {
            Some(position) => *position,
            None => {
                let position = self.order.len();
                self.order.push((slug.to_owned(), Entry::default()));
                self.index.insert(slug.to_owned(), position);
                position
            }
        };
        &mut self.order[position].1
    }

    /// `per_slug.get(slug)`, mutable, WITHOUT inserting.
    fn get_mut(&mut self, slug: &str) -> Option<&mut Entry> {
        let position = *self.index.get(slug)?;
        Some(&mut self.order[position].1)
    }
}

/// `build_report(conn, scope=…, include=…, exclude=…)`.
///
/// `include`/`exclude` are `None` for "no filter" — distinct from `Some(&[])`,
/// which Python spells as an empty list and which filters *everything* out
/// (`include=[]` keeps nothing; `exclude=[]` keeps everything). Both are
/// reproduced by the `is not None` tests below rather than by truthiness,
/// because that is what the Python writes.
///
/// # Errors
/// Any SQLite error from the two (or three) queries.
pub fn build_report(
    conn: &Connection,
    scope: &Scope,
    include: Option<&[String]>,
    exclude: Option<&[String]>,
) -> rusqlite::Result<Report> {
    build_report_for(conn, scope, None, include, exclude)
}

/// [`build_report`] for the projects of one provider, or of all.
///
/// # Errors
/// As [`build_report`].
pub fn build_report_for(
    conn: &Connection,
    scope: &Scope,
    provider: Option<&str>,
    include: Option<&[String]>,
    exclude: Option<&[String]>,
) -> rusqlite::Result<Report> {
    let since = truthy(scope.since.as_deref());
    let until = truthy(scope.until.as_deref());

    let per_slug = per_slug(conn, provider, since, until)?;

    // What was done in a worktree belongs to its project, unless somebody asks
    // for the worktree itself.
    let on = |names: Option<&[String]>, slug: &str| {
        names.is_some_and(|names| names.iter().any(|name| name == slug))
    };
    let mut merged = PerSlug::default();
    for (slug, data) in per_slug.order {
        let project = is_worktree_slug(&slug).unwrap_or(&slug);
        if include.is_some() && !on(include, &slug) && !on(include, project)
            || on(exclude, &slug)
            || on(exclude, project)
        {
            continue;
        }
        let name = if on(include, &slug) { &slug } else { project };
        let entry = merged.entry(name);
        entry.cost += data.cost;
        entry.messages += data.messages;
        entry.sessions += data.sessions;
    }
    let rows = merged.order;

    let mut per_project: Vec<ProjectRow> = Vec::with_capacity(rows.len());
    // `total_cost = 0.0` — a FLOAT seed, so an empty report still renders
    // `0.0`. `total_messages` / `total_sessions` seed at the int `0`.
    let mut total_cost = 0.0_f64;
    let mut total_messages = 0_i64;
    let mut total_sessions = 0_i64;

    for (slug, data) in rows {
        per_project.push(ProjectRow {
            name: slug,
            cost: data.cost,
            messages: data.messages,
            sessions: data.sessions,
        });
        // Plain `+=`, not a compensated sum — Python writes the loop out.
        total_cost += data.cost;
        total_messages += data.messages;
        total_sessions += data.sessions;
    }

    // `sort(key=…, reverse=True)` is a STABLE descending sort: equal costs keep
    // the map's insertion order. Comparing `b` to `a` preserves that; sorting
    // ascending and reversing would not.
    per_project.sort_by(|a, b| {
        b.cost
            .partial_cmp(&a.cost)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    Ok(Report {
        scope_label: scope.label.clone(),
        total_cost,
        total_messages,
        total_sessions,
        by_project: per_project,
    })
}

/// `if since:` — an empty bound is falsy and drops the clause entirely.
fn truthy(bound: Option<&str>) -> Option<&str> {
    bound.filter(|text| !text.is_empty())
}

/// A slug can belong to several providers, one project each.
const OF_PROVIDER: &str = "AND projects.provider = ? ";

/// `_per_slug_from_usage_events` — two passes over the events.
///
/// The SQL is transcribed clause for clause, including the `WHERE 1=1` the
/// optional bounds are appended to and the second query's `COUNT(DISTINCT
/// session_id)` (a distinct-inside-group-by rather than a round trip to
/// `sessions`).
fn per_slug(
    conn: &Connection,
    provider: Option<&str>,
    since: Option<&str>,
    until: Option<&str>,
) -> rusqlite::Result<PerSlug> {
    let mut sql = String::from(
        "SELECT projects.slug AS slug, \
                COALESCE(SUM(usage_events.cost_usd), 0.0) AS cost, \
                SUM(usage_events.calls) AS messages \
         FROM usage_events \
         JOIN projects ON projects.id = usage_events.project_id \
         WHERE 1=1 ",
    );
    let mut params: Vec<&str> = Vec::new();
    if let Some(provider) = provider {
        sql.push_str(OF_PROVIDER);
        params.push(provider);
    }
    if let Some(since) = since {
        sql.push_str("AND usage_events.ts >= ? ");
        params.push(since);
    }
    if let Some(until) = until {
        sql.push_str("AND usage_events.ts <= ? ");
        params.push(until);
    }
    sql.push_str("GROUP BY projects.slug");

    let mut per_slug = PerSlug::default();
    {
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(params.iter()))?;
        while let Some(row) = rows.next()? {
            let slug: String = row.get(0)?;
            // `float(row["cost"] or 0.0)` — the COALESCE already rules NULL out,
            // and the `or` additionally maps a genuine 0.0 to 0.0.
            let cost: Option<f64> = row.get(1)?;
            let messages: Option<i64> = row.get(2)?;
            let entry = per_slug.entry(&slug);
            entry.cost = cost.unwrap_or(0.0);
            entry.messages = messages.unwrap_or(0);
            entry.sessions = 0;
        }
    }

    let mut session_sql = String::from(
        "SELECT projects.slug AS slug, \
                COUNT(DISTINCT usage_events.session_id) AS cnt \
         FROM usage_events \
         JOIN projects ON projects.id = usage_events.project_id \
         WHERE 1=1 ",
    );
    let mut s_params: Vec<&str> = Vec::new();
    if let Some(provider) = provider {
        session_sql.push_str(OF_PROVIDER);
        s_params.push(provider);
    }
    if let Some(since) = since {
        session_sql.push_str("AND usage_events.ts >= ? ");
        s_params.push(since);
    }
    if let Some(until) = until {
        session_sql.push_str("AND usage_events.ts <= ? ");
        s_params.push(until);
    }
    session_sql.push_str("GROUP BY projects.slug");

    let mut stmt = conn.prepare(&session_sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(s_params.iter()))?;
    while let Some(row) = rows.next()? {
        let slug: String = row.get(0)?;
        let count: Option<i64> = row.get(1)?;
        // `if slug in per_slug:` — a slug the first pass did not see is dropped,
        // never inserted. The two queries share a WHERE, so this cannot fire,
        // but the guard is in the Python and the shape is kept.
        if let Some(entry) = per_slug.get_mut(&slug) {
            entry.sessions = count.unwrap_or(0);
        }
    }

    Ok(per_slug)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory");
        conn.execute_batch(
            "CREATE TABLE projects (id INTEGER PRIMARY KEY, slug TEXT NOT NULL,
                 provider TEXT NOT NULL DEFAULT 'claude');
             CREATE TABLE usage_events (
                 id INTEGER PRIMARY KEY, project_id INTEGER NOT NULL,
                 session_id TEXT, ts TEXT, cost_usd REAL, calls INTEGER NOT NULL DEFAULT 1);
             INSERT INTO projects (id, slug) VALUES (1, 'alpha'), (2, 'beta');",
        )
        .expect("schema");
        conn
    }

    fn all_time() -> Scope {
        Scope::new(None, None, "all time")
    }

    #[test]
    fn the_mart_path_sums_cost_and_counts_distinct_sessions() {
        let conn = fixture();
        conn.execute_batch(
            "INSERT INTO usage_events (project_id, session_id, ts, cost_usd) VALUES
                 (1, 'a', '2026-07-01T00:00:00+00:00', 1.5),
                 (1, 'a', '2026-07-02T00:00:00+00:00', 2.5),
                 (1, 'b', '2026-07-03T00:00:00+00:00', 1.0),
                 (2, 'c', '2026-07-04T00:00:00+00:00', 9.0);",
        )
        .expect("rows");

        let report = build_report(&conn, &all_time(), None, None).expect("report");
        assert_eq!(report.total_messages, 4);
        assert_eq!(report.total_sessions, 3);
        assert!((report.total_cost - 14.0).abs() < 1e-12);
        // Sorted by cost, descending: beta ($9) before alpha ($5).
        assert_eq!(
            report
                .by_project
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            vec!["beta", "alpha"]
        );
        assert_eq!(report.by_project[1].sessions, 2);
    }

    #[test]
    fn the_upper_bound_is_inclusive() {
        let conn = fixture();
        conn.execute_batch(
            "INSERT INTO usage_events (project_id, session_id, ts, cost_usd) VALUES
                 (1, 'a', '2026-07-31T00:00:00', 5.0);",
        )
        .expect("rows");
        let scope = Scope::new(
            Some("2026-07-01T00:00:00".to_owned()),
            Some("2026-07-31T00:00:00".to_owned()),
            "plan-period",
        );
        let report = build_report(&conn, &scope, None, None).expect("report");
        assert_eq!(report.total_messages, 1);
    }

    /// The lines of one reply are one message.
    #[test]
    fn a_further_line_of_a_reply_is_no_message() {
        let conn = fixture();
        conn.execute_batch(
            "INSERT INTO usage_events (project_id, session_id, ts, cost_usd, calls) VALUES
                 (1, 'a', '2026-07-01T00:00:00', 5.0, 1), (1, 'a', '2026-07-01T00:00:01', 0.0, 0);",
        )
        .expect("rows");
        let report = build_report(&conn, &all_time(), None, None).expect("report");
        assert_eq!((report.total_messages, report.total_cost), (1, 5.0));
    }

    #[test]
    fn an_empty_report_still_renders_total_cost_as_a_float() {
        // `total_cost = 0.0` seeds a FLOAT. Seeding an int would render `0` and
        // be a one-byte divergence on every quiet window.
        let conn = fixture();
        conn.execute(
            "INSERT INTO usage_events (project_id, session_id, ts, cost_usd) \
             VALUES (1, 'a', '1999-01-01T00:00:00', 1.0)",
            [],
        )
        .expect("insert");
        let scope = Scope::new(
            Some("2026-07-01T00:00:00".to_owned()),
            Some("2026-07-31T23:59:59".to_owned()),
            "plan-period",
        );
        let report = build_report(&conn, &scope, None, None).expect("report");
        assert!(report.by_project.is_empty());
        assert_eq!(
            stax_memory::pyjson::dumps_http(&report.to_value()),
            r#"{"scope_label":"plan-period","total_cost":0.0,"total_messages":0,"total_sessions":0,"by_project":[]}"#
        );
    }

    #[test]
    fn work_in_a_worktree_counts_for_its_project() {
        let conn = fixture();
        conn.execute_batch(
            "INSERT INTO projects (id, slug) VALUES
                 (3, '-c-shop'), (4, '-c-shop--worktrees-a'), (5, '-c-shop--claude-worktrees-b');
             INSERT INTO usage_events (project_id, session_id, ts, cost_usd) VALUES
                 (1, 'a', '2026-07-01T00:00:00', 2.0),
                 (3, 'b', '2026-07-01T00:00:00', 1.0),
                 (4, 'c', '2026-07-01T00:00:00', 4.0),
                 (5, 'd', '2026-07-01T00:00:00', 8.0);",
        )
        .expect("rows");
        let listed = |include: &[&str], exclude: &[&str]| -> Vec<(String, f64, i64)> {
            let owned = |names: &[&str]| {
                names
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect::<Vec<_>>()
            };
            let (include, exclude) = (owned(include), owned(exclude));
            let include = (!include.is_empty()).then_some(include.as_slice());
            build_report(&conn, &all_time(), include, Some(&exclude))
                .expect("report")
                .by_project
                .into_iter()
                .map(|row| (row.name, row.cost, row.sessions))
                .collect()
        };
        let shop = |cost, sessions| ("-c-shop".to_owned(), cost, sessions);
        let alpha = || ("alpha".to_owned(), 2.0, 1);
        assert_eq!(listed(&[], &[]), [shop(13.0, 3), alpha()]);
        assert_eq!(listed(&["-c-shop"], &[]), [shop(13.0, 3)]);
        assert_eq!(listed(&[], &["-c-shop"]), [alpha()]);
        assert_eq!(
            listed(&[], &["-c-shop--worktrees-a"]),
            [shop(9.0, 2), alpha()]
        );
        assert_eq!(
            listed(&["-c-shop--worktrees-a"], &[]),
            [("-c-shop--worktrees-a".to_owned(), 4.0, 1)]
        );
    }

    #[test]
    fn one_provider_leaves_out_the_others_sessions_in_the_same_folder() {
        let conn = fixture();
        conn.execute_batch(
            "INSERT INTO projects (id, slug, provider) VALUES (3, 'alpha', 'codex');
             INSERT INTO usage_events (project_id, session_id, ts, cost_usd) VALUES
                 (1, 'a', '2026-07-01T00:00:00', 1.0),
                 (1, 'b', '2026-07-02T00:00:00', 1.0),
                 (3, 'c', '2026-07-01T00:00:00', 4.0);",
        )
        .expect("rows");
        let counted = |provider| {
            let report =
                build_report_for(&conn, &all_time(), provider, None, None).expect("report");
            (
                report.total_messages,
                report.total_sessions,
                report.total_cost,
            )
        };
        assert_eq!(counted(None), (3, 3, 6.0));
        assert_eq!(counted(Some("claude")), (2, 2, 2.0));
        assert_eq!(counted(Some("codex")), (1, 1, 4.0));
        assert_eq!(counted(Some("cursor")), (0, 0, 0.0));
    }

    #[test]
    fn include_and_exclude_are_none_checks_not_truthiness_checks() {
        let conn = fixture();
        conn.execute_batch(
            "INSERT INTO usage_events (project_id, session_id, ts, cost_usd) VALUES
                 (1, 'a', '2026-07-01T00:00:00', 1.0),
                 (2, 'c', '2026-07-01T00:00:00', 2.0);",
        )
        .expect("rows");

        let both = build_report(&conn, &all_time(), None, None).expect("report");
        assert_eq!(both.by_project.len(), 2);

        let only_alpha =
            build_report(&conn, &all_time(), Some(&["alpha".to_owned()]), None).expect("report");
        assert_eq!(only_alpha.by_project.len(), 1);
        assert_eq!(only_alpha.by_project[0].name, "alpha");

        let without_beta =
            build_report(&conn, &all_time(), None, Some(&["beta".to_owned()])).expect("report");
        assert_eq!(without_beta.by_project.len(), 1);

        // `include=[]` is `is not None`, so it keeps NOTHING — the case a
        // truthiness test would silently turn into "no filter".
        let empty_include = build_report(&conn, &all_time(), Some(&[]), None).expect("report");
        assert!(empty_include.by_project.is_empty());
        assert_eq!(empty_include.total_cost, 0.0);
    }

    #[test]
    fn an_equal_cost_tie_keeps_the_order_the_sql_produced() {
        // `sort(reverse=True)` is stable, so identical costs come out in map
        // order. Sorting ascending and reversing would flip them.
        let conn = fixture();
        conn.execute_batch(
            "INSERT INTO usage_events (project_id, session_id, ts, cost_usd) VALUES
                 (1, 'a', '2026-07-01T00:00:00', 3.0),
                 (2, 'c', '2026-07-01T00:00:00', 3.0);",
        )
        .expect("rows");
        let report = build_report(&conn, &all_time(), None, None).expect("report");
        assert_eq!(
            report
                .by_project
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "beta"]
        );
    }

    #[test]
    fn an_empty_string_bound_is_falsy_and_drops_the_clause() {
        // `if since:` — an empty upper bound compared lexicographically would
        // exclude every row; omitting the clause includes them all.
        let conn = fixture();
        conn.execute(
            "INSERT INTO usage_events (project_id, session_id, ts, cost_usd) \
             VALUES (1, 'a', '2026-07-01T00:00:00', 4.0)",
            [],
        )
        .expect("insert");
        let scope = Scope::new(Some(String::new()), Some(String::new()), "empty bounds");
        let report = build_report(&conn, &scope, None, None).expect("report");
        assert_eq!(report.total_messages, 1);
        assert_eq!(report.total_cost, 4.0);
    }
}
