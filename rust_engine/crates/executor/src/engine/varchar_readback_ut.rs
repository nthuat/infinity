// Copyright(C) 2026 InfiniFlow, Inc. All rights reserved.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     https://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! An index built from rows the table already holds sees each `VARCHAR` cell
//! as the text it was stored as.
//!
//! The rows an index build, an import or a reopen reads back used to have
//! their type guessed from the text, so `'007'` came back as the integer 7,
//! `'1e3'` as the float 1000 and `'-0'` as 0. A secondary index keyed the hash
//! of that number's text and a full-text index its token, and a lookup of the
//! cell's own text found nothing. A row the index took from an insert was
//! keyed by its text, so the answer depended on how the row reached the index.

use super::*;
use std::path::Path;
use tempfile::tempdir;

/// Cells that read like a number - leading zeros, a decimal, an exponent, a
/// negative zero, a negative integer - and one that does not.
const CELLS: [&str; 6] = ["007", "1.5", "1e3", "-0", "-1", "plain text"];

async fn open(dir: &Path) -> Engine {
    Engine::open_async(dir, Default::default()).await.unwrap()
}

async fn ids(e: &Engine, sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    for result in e.execute(sql).await.unwrap() {
        if let QueryResult::Rows { .. } = result {
            out.extend(result.rows_text().into_iter().map(|row| row[0].clone()));
        }
    }
    out.sort_by_key(|id| id.parse::<i64>().unwrap());
    out
}

/// Rows `from..to` of `table`, row `i` holding `CELLS[i % 6]`.
async fn insert(e: &Engine, table: &str, from: usize, to: usize) {
    let values: Vec<String> = (from..to)
        .map(|i| format!("({i}, '{}')", CELLS[i % CELLS.len()]))
        .collect();
    e.execute(&format!(
        "INSERT INTO {table} VALUES {};",
        values.join(", ")
    ))
    .await
    .unwrap();
}

/// `table` answers `v = '<cell>'` for every cell as the unindexed copy `u`
/// does, and `u` answers with the rows that hold the cell.
async fn check(e: &Engine, table: &str, rows: usize, context: &str) {
    for cell in CELLS {
        let want: Vec<String> = (0..rows)
            .filter(|i| CELLS[i % CELLS.len()] == cell)
            .map(|i| i.to_string())
            .collect();
        let scan = ids(e, &format!("SELECT id FROM u WHERE v = '{cell}';")).await;
        assert_eq!(scan, want, "{context}: the unindexed copy, v = '{cell}'");
        let got = ids(e, &format!("SELECT id FROM {table} WHERE v = '{cell}';")).await;
        assert_eq!(got, scan, "{context}: {table}, v = '{cell}'");
    }
}

/// Both layouts a secondary index is written in: its build over rows the
/// table holds (`b`), a dump of the rows its memory tail took from inserts
/// (`d`), and a reopen that maps the chunks or indexes the rows again.
#[tokio::test]
async fn a_varchar_index_finds_a_number_like_cell_by_its_text() {
    for option in ["", " WITH (cardinality = low)"] {
        let dir = tempdir().unwrap();
        let e = open(dir.path()).await;
        for table in ["b", "d", "u"] {
            e.execute(&format!("CREATE TABLE {table} (id INT, v VARCHAR);"))
                .await
                .unwrap();
        }
        insert(&e, "b", 0, 36).await;
        insert(&e, "u", 0, 36).await;
        e.flush().await.unwrap();
        e.execute(&format!("CREATE INDEX i ON b (v){option};"))
            .await
            .unwrap();
        check(&e, "b", 36, &format!("build{option}")).await;

        e.execute(&format!("CREATE INDEX i ON d (v){option};"))
            .await
            .unwrap();
        insert(&e, "d", 0, 36).await;
        e.dump_index_transaction("d", "i").await.unwrap();
        check(&e, "d", 36, &format!("dump{option}")).await;
        e.flush().await.unwrap();
        drop(e);

        let e = open(dir.path()).await;
        check(&e, "b", 36, &format!("build{option}, reopened")).await;
        check(&e, "d", 36, &format!("dump{option}, reopened")).await;
    }
}

/// `MATCH TEXT` on `b` (indexed over rows it held) and `f` (indexed row by
/// row) finds each number-like cell by its own text, not by a number's.
async fn check_fulltext(e: &Engine, context: &str) {
    let rows_of = |cell: &str| -> Vec<String> {
        (0..36usize)
            .filter(|i| CELLS[i % CELLS.len()] == cell)
            .map(|i| i.to_string())
            .collect()
    };
    for table in ["b", "f"] {
        for (term, want) in [
            ("007", rows_of("007")),
            ("1e3", rows_of("1e3")),
            ("7", Vec::new()),
            ("1000", Vec::new()),
        ] {
            let got = ids(
                e,
                &format!("SELECT id FROM {table} SEARCH MATCH TEXT (v, '{term}', 100);"),
            )
            .await;
            assert_eq!(got, want, "{context}: {table}, MATCH '{term}'");
        }
    }
}

/// A full-text index over rows the table holds tokenizes each cell's text,
/// as one fed row by row does: `'007'` is the term `007`, not `7`, and `'1e3'`
/// is `1e3`, not `1000`. A reopen indexes the rows no chunk holds the same way.
#[tokio::test]
async fn a_fulltext_index_built_over_rows_tokenizes_a_number_like_cell_as_text() {
    let dir = tempdir().unwrap();
    let e = open(dir.path()).await;
    for table in ["b", "f"] {
        e.execute(&format!("CREATE TABLE {table} (id INT, v VARCHAR);"))
            .await
            .unwrap();
    }
    insert(&e, "b", 0, 36).await;
    e.flush().await.unwrap();
    e.execute("CREATE INDEX x ON b (v) USING FULLTEXT;")
        .await
        .unwrap();
    e.execute("CREATE INDEX x ON f (v) USING FULLTEXT;")
        .await
        .unwrap();
    insert(&e, "f", 0, 36).await;
    check_fulltext(&e, "in the session").await;
    e.flush().await.unwrap();
    drop(e);

    let e = open(dir.path()).await;
    check_fulltext(&e, "reopened").await;
}

/// `SELECT id, v FROM <table>` in id order, as text.
async fn id_and_text(e: &Engine, table: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for result in e
        .execute(&format!("SELECT id, v FROM {table} ORDER BY id;"))
        .await
        .unwrap()
    {
        out.extend(result.rows_text());
    }
    out
}

/// Every copy holds the number as the text `1.500000`, and the indexed copies
/// answer `v = '1.500000'` as the unindexed `u` does.
async fn check_update(e: &Engine, context: &str) {
    let want = [["0", "abc"], ["1", "1.500000"], ["2", "1.500000"]];
    for table in ["b", "d", "u"] {
        assert_eq!(
            id_and_text(e, table).await,
            want,
            "{context}: scan of {table}"
        );
    }
    let scan = ids(e, "SELECT id FROM u WHERE v = '1.500000';").await;
    assert_eq!(
        scan,
        ["1", "2"],
        "{context}: the unindexed copy, v = '1.500000'"
    );
    for table in ["b", "d"] {
        let got = ids(e, &format!("SELECT id FROM {table} WHERE v = '1.500000';")).await;
        assert_eq!(got, scan, "{context}: {table}, v = '1.500000'");
    }
    for table in ["b", "d", "u"] {
        let got = ids(e, &format!("SELECT id FROM {table} WHERE v = '1.5';")).await;
        assert!(
            got.is_empty(),
            "{context}: {table}, v = '1.5' found {got:?}"
        );
    }
}

/// `UPDATE … SET v = 1.5` on a `VARCHAR` stores what `INSERT … VALUES (1.5)`
/// stores, the text `1.500000`: the reference casts a SET value to its column's
/// type. Left a number, the cell read `1.500000` in a scan but `1.5` in an index
/// build and a checkpoint, so `v = '1.500000'` lost the row after a checkpoint.
/// `d` is indexed before the update, `b` after it, and `u` not at all.
#[tokio::test]
async fn an_update_stores_a_number_in_a_varchar_column_as_text() {
    for option in ["", " WITH (cardinality = low)"] {
        let dir = tempdir().unwrap();
        let e = open(dir.path()).await;
        for table in ["b", "d", "u"] {
            e.execute(&format!("CREATE TABLE {table} (id INT, v VARCHAR);"))
                .await
                .unwrap();
        }
        e.execute(&format!("CREATE INDEX i ON d (v){option};"))
            .await
            .unwrap();
        for table in ["b", "d", "u"] {
            e.execute(&format!(
                "INSERT INTO {table} VALUES (0, 'abc'), (1, 'abc'), (2, 1.5);"
            ))
            .await
            .unwrap();
            e.execute(&format!("UPDATE {table} SET v = 1.5 WHERE id = 1;"))
                .await
                .unwrap();
        }
        e.execute(&format!("CREATE INDEX i ON b (v){option};"))
            .await
            .unwrap();
        check_update(&e, &format!("before a checkpoint{option}")).await;
        e.flush().await.unwrap();
        check_update(&e, &format!("after a flush{option}")).await;
        drop(e);

        let e = open(dir.path()).await;
        check_update(&e, &format!("reopened{option}")).await;
    }
}

/// Every column of `r`, as text, one row at a time: a scan renders a column
/// that mixes integers and floats as floats.
async fn all_columns(e: &Engine) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for id in 0..4 {
        for result in e
            .execute(&format!("SELECT id, v, j, d, n, e FROM r WHERE id = {id};"))
            .await
            .unwrap()
        {
            out.extend(result.rows_text());
        }
    }
    out
}

/// An updated row is in the WAL as the value it stores, so a restart without
/// a checkpoint gives it back.
///
/// The WAL row of an `UPDATE` used to be rebuilt from the stored cell, and a
/// cell the WAL encoder has no form for - a `JSON` holding the number `'1'`, a
/// `VARCHAR` holding `1.5`, an `EMBEDDING` the `UPDATE` leaves as it is -
/// dropped the whole append: the restart replayed the delete alone and the
/// rows were gone. The second update rewrites rows whose `JSON` cell already
/// holds a number.
#[tokio::test]
async fn an_updated_row_survives_a_restart_without_a_checkpoint() {
    let dir = tempdir().unwrap();
    let e = open(dir.path()).await;
    e.execute("CREATE TABLE r (id INT, v VARCHAR, j JSON, d DOUBLE, n INT, e EMBEDDING(FLOAT,2));")
        .await
        .unwrap();
    e.execute(
        "INSERT INTO r VALUES (0, 'a', '{\"k\":0}', 0.5, 0, [0.5,1.25]), \
         (1, 'a', '{\"k\":1}', 0.5, 1, [0.5,1.25]), (2, 'a', '{\"k\":2}', 0.5, 2, [0.5,1.25]), \
         (3, 'a', '{\"k\":3}', 0.5, 3, [0.5,1.25]);",
    )
    .await
    .unwrap();
    e.flush().await.unwrap();
    for (id, json) in [(0, "1"), (1, "2.5"), (2, "1.50"), (3, "1")] {
        e.execute(&format!(
            "UPDATE r SET v = 1.5, j = '{json}', d = '2.5', n = n + 10 WHERE id = {id};"
        ))
        .await
        .unwrap();
    }
    e.execute("UPDATE r SET n = n + 1 WHERE id >= 2;")
        .await
        .unwrap();
    let session = all_columns(&e).await;
    drop(e);

    let e = open(dir.path()).await;
    let restarted = all_columns(&e).await;
    let ids = |rows: &[Vec<String>]| rows.iter().map(|row| row[0].clone()).collect::<Vec<_>>();
    assert_eq!(
        ids(&restarted),
        ["0", "1", "2", "3"],
        "rows after a restart"
    );
    assert_eq!(restarted, session, "values after a restart");
    // The values are the cast ones (`1.5` into `VARCHAR` is `"1.500000"`).
    let want = [
        ["0", "1.500000", "1", "2.500000", "10", "[0.5,1.25]"],
        ["1", "1.500000", "2.500000", "2.500000", "11", "[0.5,1.25]"],
        ["2", "1.500000", "1.500000", "2.500000", "13", "[0.5,1.25]"],
        ["3", "1.500000", "1", "2.500000", "14", "[0.5,1.25]"],
    ];
    assert_eq!(restarted, want, "the cast values");
    e.flush().await.unwrap();
    assert_eq!(all_columns(&e).await, want, "after a flush");
    drop(e);

    let e = open(dir.path()).await;
    assert_eq!(all_columns(&e).await, want, "reopened");
}

/// Each row of `table` as `id=v`, in id order.
async fn id_and_value(e: &Engine, table: &str) -> Vec<String> {
    let mut out = Vec::new();
    for result in e
        .execute(&format!("SELECT id, v FROM {table} ORDER BY id;"))
        .await
        .unwrap()
    {
        out.extend(result.rows_text().iter().map(|row| row.join("=")));
    }
    out
}

/// An `INSERT` of `rows` rows into `table (id, v)`, the last one holding
/// `last`: one row more than a commit takes, so the request is split into
/// batches and checked whole before the first one commits.
fn split_insert(table: &str, cell: &str, last: &str) -> String {
    let rows = Engine::MAX_APPEND_ROWS + 1;
    let values: Vec<String> = (0..rows)
        .map(|i| {
            let v = if i + 1 == rows { last } else { cell };
            format!("({}, {v})", 100 + i)
        })
        .collect();
    format!("INSERT INTO {table} VALUES {};", values.join(", "))
}

/// Refuses each statement with `error`, runs each of `no_row` as an
/// `UPDATE` of no row, and leaves `table` holding `want` in the session,
/// after a flush and reopened.
async fn check_refused(
    dir: &Path,
    e: Engine,
    table: &str,
    statements: &[String],
    no_row: &[&str],
    error: &str,
    want: &[&str],
) {
    for sql in no_row {
        let got = e.execute(sql).await.unwrap();
        assert!(
            matches!(got.as_slice(), [QueryResult::Updated { count: 0 }]),
            "`{sql}`: {got:?}"
        );
    }
    for sql in statements {
        let got = e.execute(sql).await.map(|_| ()).unwrap_err().to_string();
        assert!(
            got.contains(error),
            "`{}`: {got}",
            &sql[..sql.len().min(60)]
        );
    }
    assert_eq!(id_and_value(&e, table).await, want, "in the session");
    e.flush().await.unwrap();
    assert_eq!(id_and_value(&e, table).await, want, "after a flush");
    drop(e);
    let e = open(dir).await;
    assert_eq!(id_and_value(&e, table).await, want, "reopened");
}

/// A value whose cast is a NULL is refused in a NOT NULL column, by an
/// `INSERT` and an `UPDATE` alike, and the refused statement changes no row.
///
/// The text `'NULL'` is a NULL in a `VARCHAR` cell: the block format reads the
/// text `null` as one. The NOT NULL check looked at the written literal only,
/// so `SET v = 'NULL'`, `SET v = w` with `w` NULL and an `INSERT` of `'null'`
/// each stored a NULL. An `UPDATE` casts its SET values only for the rows it
/// rewrites, as the reference does, so one that matches no row updates
/// nothing; a written `NULL` is refused at once, as it always was.
#[tokio::test]
async fn a_null_cast_is_refused_in_a_not_null_column() {
    let dir = tempdir().unwrap();
    let e = open(dir.path()).await;
    e.execute("CREATE TABLE t (id INT, v VARCHAR NOT NULL, w VARCHAR);")
        .await
        .unwrap();
    e.execute("INSERT INTO t VALUES (1, 'a', NULL);")
        .await
        .unwrap();
    let statements = [
        "UPDATE t SET v = 'NULL' WHERE id = 1;".to_string(),
        "UPDATE t SET v = 'null' WHERE id = 1;".to_string(),
        "UPDATE t SET v = w WHERE id = 1;".to_string(),
        "UPDATE t SET v = NULL WHERE id = 9;".to_string(),
        "INSERT INTO t VALUES (2, 'null', 'b');".to_string(),
        "INSERT INTO t VALUES (2, NULL, 'b');".to_string(),
        split_insert("t (id, v)", "'b'", "'null'"),
    ];
    let error = "null value in NOT NULL column 'v'";
    let no_row = ["UPDATE t SET v = 'null' WHERE id = 9;"];
    check_refused(dir.path(), e, "t", &statements, &no_row, error, &["1=a"]).await;
}

/// A value is taken or refused by the text written, before its cast, by an
/// `INSERT` of any size, an `INSERT … SELECT` and an `UPDATE` alike.
///
/// A `BOOLEAN` takes `true`, `false`, `1` and `0`; `'01'` is none of them,
/// though it parses to 1. The cast ran before the check, so an `INSERT` that
/// fit one commit took `'01'` as 1 while a larger one refused it, and an
/// `UPDATE`, which checked nothing, stored the text `01`, read back as `false`
/// after a checkpoint.
#[tokio::test]
async fn a_written_value_is_checked_before_its_cast() {
    let dir = tempdir().unwrap();
    let e = open(dir.path()).await;
    e.execute("CREATE TABLE b (id INT, v BOOLEAN);")
        .await
        .unwrap();
    e.execute("INSERT INTO b VALUES (1, 'true'), (2, 'false');")
        .await
        .unwrap();
    let statements = [
        "INSERT INTO b VALUES (3, '01');".to_string(),
        split_insert("b", "'true'", "'01'"),
        "UPDATE b SET v = '01' WHERE id = 2;".to_string(),
        "INSERT INTO b SELECT 3, '01';".to_string(),
        "INSERT INTO b SELECT 3, 7;".to_string(),
    ];
    let error = "Boolean type should be true or false";
    let no_row = ["UPDATE b SET v = '01' WHERE id = 9;"];
    check_refused(
        dir.path(),
        e,
        "b",
        &statements,
        &no_row,
        error,
        &["1=true", "2=false"],
    )
    .await;
}

/// Text with nothing in it, `''` or `' '`, is no number and no boolean: an
/// `INSERT` of any size, an `INSERT … SELECT` and an `UPDATE` that rewrites a
/// row refuse it, as the reference's cast does.
///
/// A number column took it and held the text, which its block cannot hold:
/// every later checkpoint failed and the row was lost at a restart. A
/// `BOOLEAN` read it as `false` once checkpointed.
#[tokio::test]
async fn empty_text_is_refused_in_a_number_or_boolean_column() {
    let conversion = "not supported type conversion";
    let boolean = "Boolean type should be true or false";
    for (ty, seed, want, error) in [
        ("INT", "5", "1=5", conversion),
        ("DOUBLE", "2.5", "1=2.500000", conversion),
        ("BOOLEAN", "true", "1=true", boolean),
    ] {
        let dir = tempdir().unwrap();
        let e = open(dir.path()).await;
        e.execute(&format!("CREATE TABLE z (id INT, v {ty});"))
            .await
            .unwrap();
        e.execute(&format!("INSERT INTO z VALUES (1, {seed});"))
            .await
            .unwrap();
        let mut statements = Vec::new();
        for text in ["''", "' '"] {
            statements.extend([
                format!("INSERT INTO z VALUES (2, {text});"),
                split_insert("z", seed, text),
                format!("INSERT INTO z SELECT 2, {text};"),
                format!("UPDATE z SET v = {text} WHERE id = 1;"),
            ]);
        }
        let no_row = [
            "UPDATE z SET v = '' WHERE id = 9;",
            "UPDATE z SET v = ' ' WHERE id = 9;",
        ];
        check_refused(dir.path(), e, "z", &statements, &no_row, error, &[want]).await;
    }
}

/// Each row of `c` as `id|v|b`, in id order.
async fn rows_of_c(e: &Engine) -> Vec<String> {
    let mut out = Vec::new();
    for result in e
        .execute("SELECT id, v, b FROM c ORDER BY id;")
        .await
        .unwrap()
    {
        out.extend(result.rows_text().iter().map(|row| row.join("|")));
    }
    out
}

/// A number written to `VARCHAR` or `BOOLEAN` takes one cast, whichever
/// statement writes it: `INSERT … VALUES`, `INSERT … SELECT` and `UPDATE`.
///
/// `INSERT … SELECT` had a cast of its own, which wrote `1.5` into `VARCHAR`
/// as `"1.5"` where the others write `"1.500000"`, and `1` into `BOOLEAN` as
/// `true` where `VALUES` left `1` until a checkpoint.
#[tokio::test]
async fn every_write_casts_a_number_the_same_way() {
    let dir = tempdir().unwrap();
    let e = open(dir.path()).await;
    e.execute("CREATE TABLE c (id INT, v VARCHAR, b BOOLEAN);")
        .await
        .unwrap();
    for sql in [
        "INSERT INTO c VALUES (0, 1.5, 1);",
        "INSERT INTO c SELECT 1, 1.5, 1;",
        "INSERT INTO c VALUES (2, 'a', 'false');",
        "UPDATE c SET v = 1.5 WHERE id = 2;",
    ] {
        e.execute(sql).await.unwrap();
    }
    let want = ["0|1.500000|true", "1|1.500000|true", "2|1.500000|false"];
    assert_eq!(rows_of_c(&e).await, want, "in the session");
    drop(e);
    let e = open(dir.path()).await;
    assert_eq!(rows_of_c(&e).await, want, "after a restart");
    e.flush().await.unwrap();
    assert_eq!(rows_of_c(&e).await, want, "after a flush");
}
