//! Full-text search helpers shared by the store's searches.

/// The fewest characters the trigram index can look up: a shorter query has no trigram, so it matches nothing there.
const TRIGRAM: usize = 3;

/// The FTS5 query that finds the rows holding `raw` (trimmed) as a substring, or `None` when it is shorter than a
/// trigram or holds a NUL, which FTS5 refuses as an unterminated string, and the search must read the rows themselves. The text is one quoted phrase with its quotes doubled, so
/// FTS5 operators, column filters, prefixes and brackets in it are literal characters and never a syntax error.
///
/// The trigram index folds case for all of Unicode while `LIKE` folds ASCII only, so the rows it finds are a superset
/// of what `LIKE` matches: a caller keeps its `LIKE` next to it for the exact result and uses this to narrow the rows.
pub(super) fn fts5_trigram_query(raw: &str) -> Option<String> {
    let text = raw.trim();
    (text.chars().count() >= TRIGRAM && !text.contains('\0')).then(|| format!("\"{}\"", text.replace('"', "\"\"")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_queries_fall_back_and_longer_ones_become_one_quoted_phrase() {
        assert_eq!(fts5_trigram_query(""), None);
        assert_eq!(fts5_trigram_query("  ab  "), None, "two characters after trimming");
        assert_eq!(fts5_trigram_query("会議"), None, "characters are counted, not bytes");
        assert_eq!(fts5_trigram_query(" abc "), Some("\"abc\"".into()));
        assert_eq!(fts5_trigram_query("会議メモ"), Some("\"会議メモ\"".into()));
        assert_eq!(fts5_trigram_query("a b"), Some("\"a b\"".into()), "inner spaces are part of the phrase");
        assert_eq!(fts5_trigram_query("\"foo\" AND (bar)*:^ -not"), Some("\"\"\"foo\"\" AND (bar)*:^ -not\"".into()));
        assert_eq!(fts5_trigram_query("\"\"\""), Some("\"\"\"\"\"\"\"\"".into()));
        assert_eq!(fts5_trigram_query("ab\0cd"), None, "FTS5 refuses a NUL, so the query scans");
    }

    #[test]
    fn every_built_query_parses_as_a_literal_phrase() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE t USING fts5(body, tokenize = 'trigram');
             INSERT INTO t (body) VALUES ('say \"foo\" AND (bar)*:^ -not here'), ('NEAR(a b) OR c'), ('plain words');",
        )
        .unwrap();
        let hits = |q: &str| -> i64 {
            let phrase = fts5_trigram_query(q).expect("long enough");
            conn.query_row("SELECT COUNT(*) FROM t WHERE t MATCH ?1", [phrase], |r| r.get(0)).unwrap()
        };
        assert_eq!(hits("\"foo\" AND (bar)*:^ -not"), 1);
        assert_eq!(hits("NEAR(a b)"), 1);
        assert_eq!(hits("OR c"), 1);
        assert_eq!(hits("body:plain"), 0, "a column filter is literal text");
        assert_eq!(hits("words"), 1);
        for literal in ["AND", "NOT x", "ab*", "^pl", "(((", "\"\"\"", "-+-", ":::", "NEAR(", "x OR"] {
            hits(literal);
        }
    }

    use super::super::history::tests::entry;
    use super::super::rows::{SELECT_HISTORY, row_to_entry};
    use super::super::*;

    fn search(s: &Store, q: &str, limit: Option<usize>) -> Vec<HistoryEntry> {
        s.list_history(&HistoryFilter { query: Some(q.into()), limit, ..Default::default() }).unwrap()
    }

    /// The history search as it was before the index: `LIKE` over every row.
    fn scanned(s: &Store, q: &str, limit: Option<usize>) -> Vec<HistoryEntry> {
        let esc = q.trim().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let sql = format!(
            "{SELECT_HISTORY} WHERE (raw LIKE ?1 ESCAPE '\\' OR polished LIKE ?1 ESCAPE '\\' OR source LIKE ?1 ESCAPE '\\')
             ORDER BY ts DESC, id DESC LIMIT ?2"
        );
        let c = s.conn();
        let mut stmt = c.prepare(&sql).unwrap();
        let limit = limit.map_or(-1, |n| n as i64);
        stmt.query_map(rusqlite::params![format!("%{esc}%"), limit], row_to_entry)
            .unwrap()
            .map(|row| row.unwrap())
            .collect()
    }

    fn plan(s: &Store, q: &str) -> String {
        let (sql, args) =
            Store::list_query(&HistoryFilter { query: Some(q.into()), limit: Some(50), ..Default::default() });
        let c = s.conn();
        let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let rows = stmt.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(3)).unwrap();
        rows.map(|row| row.unwrap()).collect::<Vec<_>>().join("\n")
    }

    fn index_matches_history(s: &Store) {
        s.conn().execute("INSERT INTO history_fts (history_fts, rank) VALUES ('integrity-check', 1)", ()).unwrap();
    }

    const QUERIES: &[&str] = &[
        "会",
        "会議",
        "会議メモ",
        "メモを",
        "项目",
        "项目进度",
        "进度报告",
        "Bedrock",
        "bedrock",
        "BEDROCK",
        "be",
        "rock ",
        " rock",
        "ÄRGER",
        "ärger",
        "Ärger",
        "%",
        "100%",
        "_",
        "a_b",
        "\\",
        "c:\\dir",
        "\"foo\" AND (bar)*:^ -not",
        "AND",
        "NEAR(",
        "foo\"",
        "**",
        "no such text",
        "  ",
        "",
    ];

    fn seeded() -> Store {
        let s = Store::open_in_memory().unwrap();
        let rows = [
            ("えーと 会議メモを送ります", Some("会議メモを送ります。")),
            ("项目进度报告 本周完成", Some("项目进度报告：本周完成。")),
            ("we deployed bedrock today", Some("We deployed Bedrock today.")),
            ("nur ärger hier", None),
            ("100% done with a_b", None),
            ("path c:\\dir\\file", None),
            ("say \"foo\" AND (bar)*:^ -not here", Some("NEAR(a b) and foo\" end")),
            ("**stars**", None),
            ("BEDROCK SHOUTED", None),
        ];
        for (i, (raw, polished)) in rows.into_iter().enumerate() {
            s.add_history(&entry(i as i64 * 10, "Notes", "ja", raw, polished)).unwrap();
        }
        let mut command = entry(5, "Mail", "en", "make it shorter", Some("Short."));
        command.source = Some("会議メモの長い本文".into());
        s.add_history(&command).unwrap();
        s
    }

    #[test]
    fn the_indexed_search_lists_what_the_scan_listed() {
        let s = seeded();
        for q in QUERIES {
            for limit in [None, Some(1), Some(2)] {
                assert_eq!(search(&s, q, limit), scanned(&s, q, limit), "query {q:?} limit {limit:?}");
            }
        }
        let raws = |q: &str| search(&s, q, None).into_iter().map(|e| e.raw).collect::<Vec<_>>();
        assert_eq!(raws("会議メモ"), ["make it shorter", "えーと 会議メモを送ります"], "a command's source counts");
        assert_eq!(raws("项目进度").len(), 1);
        assert_eq!(raws("bedrock"), raws("BEDROCK"), "ASCII case folds as with LIKE");
        assert_eq!(raws("bedrock").len(), 2);
        assert_eq!(raws("ärger"), ["nur ärger hier"]);
        assert_eq!(raws("ÄRGER"), Vec::<String>::new(), "non-ASCII case stays exact as with LIKE");
        assert_eq!(raws("Ärger"), Vec::<String>::new());
        assert_eq!(raws("\"foo\" AND (bar)*:^ -not").len(), 1);
        assert_eq!(raws("NEAR(").len(), 1);
    }

    #[test]
    fn a_query_with_a_nul_scans_instead_of_failing() {
        let s = seeded();
        s.add_history(&entry(100, "Notes", "en", "ab\0cd tail", None)).unwrap();
        for q in ["ab\0cd", "\0", "foo\0 AND bar"] {
            let found = s.list_history(&HistoryFilter { query: Some(q.into()), ..Default::default() });
            assert_eq!(found.expect("a NUL never fails the search"), scanned(&s, q, None), "query {q:?}");
            assert!(!plan(&s, q).contains("history_fts"), "{q:?} reads the index");
        }
    }

    #[test]
    fn three_characters_or_more_read_the_index_and_fewer_scan() {
        let s = seeded();
        for q in ["会議メモ", "项目进度", "Bedrock", "\"foo\" AND (bar)*:^ -not", "abc"] {
            let plan = plan(&s, q);
            assert!(plan.contains("history_fts VIRTUAL TABLE INDEX"), "{q:?} does not use the index: {plan}");
        }
        for q in ["会議", "be", "%"] {
            let plan = plan(&s, q);
            assert!(!plan.contains("history_fts"), "{q:?} reads the index: {plan}");
        }
    }

    #[test]
    fn every_write_keeps_the_index_in_step() {
        let s = Store::open_in_memory().unwrap();
        let id = s.add_history(&entry(10, "Notes", "ja", "最初の会議メモ", None)).unwrap();
        let other = s.add_history(&entry(20, "Notes", "en", "unrelated words", None)).unwrap();
        let ids = |q: &str| search(&s, q, None).into_iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(ids("会議メモ"), [id]);

        s.set_polished(id, "Bedrock polished it", "bedrock:example", 10).unwrap();
        assert_eq!(ids("bedrock polished"), [id], "polishing again indexes the new text");
        assert_eq!(ids("会議メモ"), [id], "the raw words stay searchable");
        index_matches_history(&s);

        s.complete_history(
            id,
            "新しい认识结果",
            Some("项目进度更新"),
            "zh",
            &Default::default(),
            &Default::default(),
            None,
        )
        .unwrap();
        assert_eq!(ids("会議メモ"), Vec::<i64>::new(), "replaced words are gone from the index");
        assert_eq!(ids("bedrock polished"), Vec::<i64>::new());
        assert_eq!(ids("项目进度"), [id]);
        assert_eq!(ids("认识结果"), [id]);

        s.conn().execute("UPDATE history SET source = 'quoted source text' WHERE id = ?1", [other]).unwrap();
        assert_eq!(ids("source text"), [other]);
        s.conn().execute("UPDATE history SET source = NULL, app = 'Mail' WHERE id = ?1", [other]).unwrap();
        assert_eq!(ids("source text"), Vec::<i64>::new());
        index_matches_history(&s);

        s.delete_history(id).unwrap();
        assert_eq!(ids("项目进度"), Vec::<i64>::new(), "a deleted row never comes back");
        let indexed: i64 = s
            .conn()
            .query_row("SELECT COUNT(*) FROM history_fts WHERE history_fts MATCH '\"项目进度\"'", (), |r| r.get(0))
            .unwrap();
        assert_eq!(indexed, 0);
        s.delete_history(other).unwrap();
        index_matches_history(&s);
        assert!(search(&s, "words", None).is_empty());
    }

    #[test]
    fn a_thousand_rows_list_the_same_through_the_index() {
        let s = Store::open_in_memory().unwrap();
        let words = ["会議メモ", "项目进度", "Bedrock", "bedrock", "100%_done", "\"quoted\" (x)*", "plain"];
        for i in 0..1_200i64 {
            let raw = format!("{} {} row {i}", words[i as usize % words.len()], words[(i as usize / 7) % words.len()]);
            let polished = (i % 3 == 0).then(|| format!("{} polished", words[(i as usize + 3) % words.len()]));
            let id = s.add_history(&entry(i * 13 % 500, "Notes", "ja", &raw, polished.as_deref())).unwrap();
            if i % 11 == 0 {
                s.delete_history(id).unwrap();
            } else if i % 17 == 0 {
                s.set_polished(id, "edited later", "local:polish", 1).unwrap();
            }
        }
        index_matches_history(&s);
        for q in [
            "会議メモ",
            "项目进度",
            "bedrock",
            "BEDROCK",
            "100%_done",
            "\"quoted\" (x)*",
            "edited later",
            "row 1",
            "ro",
        ] {
            for limit in [None, Some(1), Some(25), Some(2_000)] {
                let found = search(&s, q, limit);
                assert_eq!(found, scanned(&s, q, limit), "query {q:?} limit {limit:?}");
                if limit.is_none() && q != "ro" {
                    assert!(!found.is_empty(), "{q:?} finds rows");
                }
            }
        }
    }
}
