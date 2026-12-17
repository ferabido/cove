//! The copy tool: moves an instance's data between the SQLite database and a PostgreSQL database, table
//! by table, in either direction, and compares the two (`verify`). The structure of the data is taken from
//! the PostgreSQL schema that [`super::migrate`] built from the same migrations, so both sides have the same
//! tables and columns; tables that exist on one side only (SQLite's full-text shadow tables) are reported,
//! not copied (the generated `tsvector` columns and the triggers fill the search data again).
//!
//! The copy runs in one transaction on the destination, with the foreign keys of PostgreSQL deferred
//! (`DEFERRABLE INITIALLY IMMEDIATE` constraints, set to deferred) and SQLite's `defer_foreign_keys`, so the
//! order of the tables does not matter. The destination must be empty. Identity sequences continue after
//! the highest id ever used (SQLite's `sqlite_sequence` on the way in, the sequence's last value on the
//! way back), so no id of the source is ever handed out again.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgPool, PgRow};
use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row};

use super::{PgError, migrate};
use crate::Store;

/// What a copy did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CopyReport {
    /// Table and the number of rows copied.
    pub tables: Vec<(String, u64)>,
    /// Tables the source has and the destination has not (SQLite's full-text shadow tables).
    pub skipped: Vec<String>,
}

impl CopyReport {
    /// The total number of rows.
    pub fn rows(&self) -> u64 {
        self.tables.iter().map(|(_, n)| n).sum()
    }
}

/// How a column is stored (all the schema uses).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Int,
    Real,
    Text,
    Blob,
}

#[derive(Debug, Clone)]
struct Column {
    name: String,
    kind: Kind,
}

#[derive(Debug, Clone)]
struct Table {
    name: String,
    /// The columns a copy transfers (generated columns are left out).
    columns: Vec<Column>,
    primary_key: Vec<String>,
    identity: Option<String>,
}

#[derive(Debug, Clone)]
enum Cell {
    Int(Option<i64>),
    Real(Option<f64>),
    Text(Option<String>),
    Blob(Option<Vec<u8>>),
}

impl Cell {
    fn digest(&self, hasher: &mut Sha256) {
        fn tagged(hasher: &mut Sha256, tag: u8, bytes: Option<&[u8]>) {
            match bytes {
                None => hasher.update([0_u8]),
                Some(bytes) => {
                    hasher.update([tag]);
                    hasher.update((bytes.len() as u64).to_le_bytes());
                    hasher.update(bytes);
                }
            }
        }
        match self {
            Cell::Int(v) => tagged(hasher, 1, v.map(i64::to_le_bytes).as_ref().map(|b| &b[..])),
            Cell::Real(v) => tagged(hasher, 2, v.map(f64::to_le_bytes).as_ref().map(|b| &b[..])),
            Cell::Text(v) => tagged(hasher, 3, v.as_deref().map(str::as_bytes)),
            Cell::Blob(v) => tagged(hasher, 4, v.as_deref()),
        }
    }
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn select_list(table: &Table) -> String {
    table
        .columns
        .iter()
        .map(|c| quote(&c.name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The tables of the PostgreSQL schema, with their transferable columns, primary keys and identity.
async fn schema(pg: &PgPool) -> Result<Vec<Table>, PgError> {
    let columns = sqlx::query(
        "SELECT table_name::text, column_name::text, data_type::text, is_generated::text, is_identity::text \
         FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name <> '_cove_migrations' \
         AND table_name IN (SELECT table_name FROM information_schema.tables \
                            WHERE table_schema = current_schema() AND table_type = 'BASE TABLE') \
         ORDER BY table_name, ordinal_position",
    )
    .fetch_all(pg)
    .await?;
    let mut tables: BTreeMap<String, Table> = BTreeMap::new();
    for row in &columns {
        let (table, column, data_type, generated, identity): (String, String, String, String, String) = (
            row.try_get(0)?,
            row.try_get(1)?,
            row.try_get(2)?,
            row.try_get(3)?,
            row.try_get(4)?,
        );
        let entry = tables.entry(table.clone()).or_insert_with(|| Table {
            name: table.clone(),
            columns: Vec::new(),
            primary_key: Vec::new(),
            identity: None,
        });
        if generated != "NEVER" {
            continue;
        }
        let kind = match data_type.as_str() {
            "bigint" => Kind::Int,
            "text" => Kind::Text,
            "bytea" => Kind::Blob,
            "double precision" => Kind::Real,
            other => {
                return Err(PgError::Other(format!(
                    "column {table}.{column} has the type {other}, which the copy tool does not know"
                )));
            }
        };
        if identity == "YES" {
            entry.identity = Some(column.clone());
        }
        entry.columns.push(Column { name: column, kind });
    }
    let keys = sqlx::query(
        "SELECT c.relname::text, a.attname::text FROM pg_index i \
         JOIN pg_class c ON c.oid = i.indrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = ANY (i.indkey) \
         WHERE i.indisprimary AND n.nspname = current_schema() \
         ORDER BY c.relname, array_position(i.indkey::int2[], a.attnum)",
    )
    .fetch_all(pg)
    .await?;
    for row in &keys {
        let (table, column): (String, String) = (row.try_get(0)?, row.try_get(1)?);
        if let Some(entry) = tables.get_mut(&table) {
            entry.primary_key.push(column);
        }
    }
    Ok(tables.into_values().collect())
}

/// The tables the migrations put rows into (`INSERT INTO` at the start of a statement), for example the
/// version of the Actions task protocol. A freshly migrated database holds those rows; the copy replaces
/// them with the source's and does not count them as data.
fn seeded_tables() -> BTreeSet<String> {
    let pattern = regex::Regex::new(r"(?mi)^INSERT INTO (\w+)").expect("a valid pattern");
    let mut tables = BTreeSet::new();
    for migration in crate::store::MIGRATOR
        .iter()
        .filter(|m| !m.migration_type.is_down_migration())
    {
        for found in pattern.captures_iter(migration.sql.as_str()) {
            tables.insert(found[1].to_owned());
        }
    }
    tables
}

async fn pg_is_empty(pg: &PgPool, tables: &[Table]) -> Result<bool, PgError> {
    let seeded = seeded_tables();
    for table in tables.iter().filter(|t| !seeded.contains(&t.name)) {
        let any: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS (SELECT 1 FROM {})",
            quote(&table.name)
        )))
        .fetch_one(pg)
        .await?;
        if any {
            return Ok(false);
        }
    }
    Ok(true)
}

fn sqlite_cell(
    row: &SqliteRow,
    index: usize,
    kind: Kind,
    table: &str,
    column: &str,
) -> Result<Cell, PgError> {
    let wrong = |e: sqlx::Error| PgError::Other(format!("reading {table}.{column} from SQLite: {e}"));
    Ok(match kind {
        Kind::Int => Cell::Int(row.try_get(index).map_err(wrong)?),
        Kind::Real => Cell::Real(row.try_get(index).map_err(wrong)?),
        Kind::Text => Cell::Text(row.try_get(index).map_err(wrong)?),
        Kind::Blob => Cell::Blob(row.try_get(index).map_err(wrong)?),
    })
}

fn pg_cell(row: &PgRow, index: usize, kind: Kind, table: &str, column: &str) -> Result<Cell, PgError> {
    let wrong = |e: sqlx::Error| PgError::Other(format!("reading {table}.{column} from PostgreSQL: {e}"));
    Ok(match kind {
        Kind::Int => Cell::Int(row.try_get(index).map_err(wrong)?),
        Kind::Real => Cell::Real(row.try_get(index).map_err(wrong)?),
        Kind::Text => Cell::Text(row.try_get(index).map_err(wrong)?),
        Kind::Blob => Cell::Blob(row.try_get(index).map_err(wrong)?),
    })
}

macro_rules! bind_cells {
    ($query:expr, $cells:expr) => {{
        let mut query = $query;
        for cell in $cells {
            query = match cell {
                Cell::Int(v) => query.bind(v),
                Cell::Real(v) => query.bind(v),
                Cell::Text(v) => query.bind(v),
                Cell::Blob(v) => query.bind(v),
            };
        }
        query
    }};
}

/// `INSERT INTO t (a, b) VALUES ($1, $2), ($3, $4) ...` for `rows` rows.
fn insert_statement(table: &Table, rows: usize) -> String {
    let width = table.columns.len();
    let mut sql = format!(
        "INSERT INTO {} ({}) VALUES ",
        quote(&table.name),
        select_list(table)
    );
    for row in 0..rows {
        if row > 0 {
            sql.push_str(", ");
        }
        sql.push('(');
        for column in 0..width {
            if column > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&format!("${}", row * width + column + 1));
        }
        sql.push(')');
    }
    sql
}

/// How many rows go into one statement (both databases limit the number of parameters).
fn rows_per_statement(table: &Table) -> usize {
    (30_000 / table.columns.len().max(1)).clamp(1, 500)
}

async fn sqlite_tables(source: &Store) -> Result<BTreeSet<String>, PgError> {
    let names: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name <> '_sqlx_migrations'")
            .fetch_all(source.reader())
            .await
            .map_err(crate::StoreError::from)?;
    Ok(names.into_iter().collect())
}

/// Copies the data of the SQLite database `source` into the PostgreSQL database behind `pg`: the schema is
/// migrated first, the destination must be empty.
pub async fn copy_to_postgres(
    source: &Store,
    pg: &PgPool,
    mut progress: impl FnMut(&str),
) -> Result<CopyReport, PgError> {
    migrate(pg).await?;
    let tables = schema(pg).await?;
    if !pg_is_empty(pg, &tables).await? {
        return Err(PgError::Other(
            "the PostgreSQL database already holds data; copy into an empty database".into(),
        ));
    }
    let have = sqlite_tables(source).await?;
    let known: BTreeSet<&str> = tables.iter().map(|t| t.name.as_str()).collect();
    let mut report = CopyReport {
        skipped: have
            .iter()
            .filter(|name| !known.contains(name.as_str()))
            .cloned()
            .collect(),
        ..CopyReport::default()
    };

    let mut read = source.read().await?;
    let mut tx = pg.begin().await?;
    sqlx::query("SET CONSTRAINTS ALL DEFERRED")
        .execute(&mut *tx)
        .await?;
    for name in seeded_tables()
        .iter()
        .filter(|name| known.contains(name.as_str()))
    {
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {}", quote(name))))
            .execute(&mut *tx)
            .await?;
    }
    for table in tables.iter().filter(|t| have.contains(&t.name)) {
        let select = format!("SELECT {} FROM {}", select_list(table), quote(&table.name));
        let per = rows_per_statement(table);
        let mut batch: Vec<Cell> = Vec::new();
        let mut in_batch = 0_usize;
        let mut copied = 0_u64;
        {
            let mut rows = sqlx::query(AssertSqlSafe(select)).fetch(&mut read);
            while let Some(row) = rows.try_next().await.map_err(crate::StoreError::from)? {
                for (i, column) in table.columns.iter().enumerate() {
                    batch.push(sqlite_cell(&row, i, column.kind, &table.name, &column.name)?);
                }
                in_batch += 1;
                copied += 1;
                if in_batch == per {
                    flush(&mut tx, table, &mut batch, &mut in_batch).await?;
                }
            }
        }
        flush(&mut tx, table, &mut batch, &mut in_batch).await?;
        // The next id is after every id the source ever handed out.
        if let Some(identity) = &table.identity {
            let used: Option<i64> = sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name = $1")
                .bind(&table.name)
                .fetch_optional(&mut read)
                .await
                .map_err(crate::StoreError::from)?;
            let highest: Option<i64> = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT max({}) FROM {}",
                quote(identity),
                quote(&table.name)
            )))
            .fetch_one(&mut *tx)
            .await?;
            let last = used.unwrap_or(0).max(highest.unwrap_or(0));
            if last > 0 {
                sqlx::query("SELECT setval(pg_get_serial_sequence($1, $2), $3, true)")
                    .bind(quote(&table.name))
                    .bind(identity)
                    .bind(last)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        progress(&format!("{}: {copied} rows", table.name));
        report.tables.push((table.name.clone(), copied));
    }
    tx.commit().await?;
    Ok(report)
}

async fn flush(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    table: &Table,
    batch: &mut Vec<Cell>,
    in_batch: &mut usize,
) -> Result<(), PgError> {
    if *in_batch == 0 {
        return Ok(());
    }
    let sql = insert_statement(table, *in_batch);
    bind_cells!(sqlx::query(AssertSqlSafe(sql)), batch.drain(..))
        .execute(&mut **tx)
        .await
        .map_err(|e| PgError::Other(format!("writing {} to PostgreSQL: {e}", table.name)))?;
    *in_batch = 0;
    Ok(())
}

/// Copies the data of the PostgreSQL database back into `target`, a freshly opened (empty) SQLite store.
pub async fn copy_to_sqlite(
    pg: &PgPool,
    target: &Store,
    mut progress: impl FnMut(&str),
) -> Result<CopyReport, PgError> {
    let tables = schema(pg).await?;
    let have = sqlite_tables(target).await?;
    let known: BTreeSet<&str> = tables.iter().map(|t| t.name.as_str()).collect();
    let mut report = CopyReport {
        skipped: have
            .iter()
            .filter(|name| !known.contains(name.as_str()))
            .cloned()
            .collect(),
        ..CopyReport::default()
    };
    let seeded = seeded_tables();
    for table in tables
        .iter()
        .filter(|t| have.contains(&t.name) && !seeded.contains(&t.name))
    {
        let any: Option<i64> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT 1 FROM {} LIMIT 1",
            quote(&table.name)
        )))
        .fetch_optional(target.reader())
        .await
        .map_err(crate::StoreError::from)?;
        if any.is_some() {
            return Err(PgError::Other(
                "the SQLite database already holds data; copy into a new one".into(),
            ));
        }
    }

    let mut tx = target.write().await?;
    sqlx::query("PRAGMA defer_foreign_keys = ON")
        .execute(&mut tx)
        .await
        .map_err(crate::StoreError::from)?;
    for name in seeded.iter().filter(|name| have.contains(name.as_str())) {
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {}", quote(name))))
            .execute(&mut tx)
            .await
            .map_err(crate::StoreError::from)?;
    }
    for table in tables.iter().filter(|t| have.contains(&t.name)) {
        let select = format!("SELECT {} FROM {}", select_list(table), quote(&table.name));
        let per = rows_per_statement(table);
        let mut batch: Vec<Cell> = Vec::new();
        let mut in_batch = 0_usize;
        let mut copied = 0_u64;
        let mut rows = sqlx::query(AssertSqlSafe(select)).fetch(pg);
        while let Some(row) = rows.try_next().await? {
            for (i, column) in table.columns.iter().enumerate() {
                batch.push(pg_cell(&row, i, column.kind, &table.name, &column.name)?);
            }
            in_batch += 1;
            copied += 1;
            if in_batch == per {
                flush_sqlite(&mut tx, table, &mut batch, &mut in_batch).await?;
            }
        }
        drop(rows);
        flush_sqlite(&mut tx, table, &mut batch, &mut in_batch).await?;
        if let Some(identity) = &table.identity {
            let sequence: Option<String> = sqlx::query_scalar("SELECT pg_get_serial_sequence($1, $2)")
                .bind(quote(&table.name))
                .bind(identity)
                .fetch_one(pg)
                .await?;
            if let Some(sequence) = sequence {
                let (last, called): (i64, bool) = sqlx::query_as(AssertSqlSafe(format!(
                    "SELECT last_value, is_called FROM {sequence}"
                )))
                .fetch_one(pg)
                .await?;
                if called && last > 0 {
                    sqlx::query("UPDATE sqlite_sequence SET seq = max(seq, $2) WHERE name = $1")
                        .bind(&table.name)
                        .bind(last)
                        .execute(&mut tx)
                        .await
                        .map_err(crate::StoreError::from)?;
                    sqlx::query(
                        "INSERT INTO sqlite_sequence (name, seq) SELECT $1, $2 \
                         WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = $1)",
                    )
                    .bind(&table.name)
                    .bind(last)
                    .execute(&mut tx)
                    .await
                    .map_err(crate::StoreError::from)?;
                }
            }
        }
        progress(&format!("{}: {copied} rows", table.name));
        report.tables.push((table.name.clone(), copied));
    }
    tx.commit().await?;
    Ok(report)
}

async fn flush_sqlite(
    tx: &mut crate::WriteTx,
    table: &Table,
    batch: &mut Vec<Cell>,
    in_batch: &mut usize,
) -> Result<(), PgError> {
    if *in_batch == 0 {
        return Ok(());
    }
    let sql = insert_statement(table, *in_batch);
    bind_cells!(sqlx::query(AssertSqlSafe(sql)), batch.drain(..))
        .execute(tx)
        .await
        .map_err(|e| PgError::Other(format!("writing {} to SQLite: {e}", table.name)))?;
    *in_batch = 0;
    Ok(())
}

/// One table whose content differs between the two databases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// The table.
    pub table: String,
    /// Rows in SQLite.
    pub sqlite_rows: u64,
    /// Rows in PostgreSQL.
    pub postgres_rows: u64,
}

/// Compares every table of the two databases: row count and a digest over all values in primary key order.
/// Empty: identical.
pub async fn verify(source: &Store, pg: &PgPool) -> Result<Vec<Difference>, PgError> {
    let tables = schema(pg).await?;
    let have = sqlite_tables(source).await?;
    let mut read = source.read().await?;
    let mut differences = Vec::new();
    for table in tables.iter().filter(|t| have.contains(&t.name)) {
        let order = |collate: bool| {
            let keys: Vec<String> = table
                .primary_key
                .iter()
                .map(|name| {
                    let text = table
                        .columns
                        .iter()
                        .any(|c| &c.name == name && c.kind == Kind::Text);
                    if collate && text {
                        format!("{} COLLATE \"C\"", quote(name))
                    } else {
                        quote(name)
                    }
                })
                .collect();
            if keys.is_empty() {
                String::new()
            } else {
                format!(" ORDER BY {}", keys.join(", "))
            }
        };
        let (mut sqlite_hash, mut pg_hash) = (Sha256::new(), Sha256::new());
        let (mut sqlite_rows, mut postgres_rows) = (0_u64, 0_u64);
        let list = select_list(table);
        {
            let sql = format!("SELECT {list} FROM {}{}", quote(&table.name), order(false));
            let mut rows = sqlx::query(AssertSqlSafe(sql)).fetch(&mut read);
            while let Some(row) = rows.try_next().await.map_err(crate::StoreError::from)? {
                for (i, c) in table.columns.iter().enumerate() {
                    sqlite_cell(&row, i, c.kind, &table.name, &c.name)?.digest(&mut sqlite_hash);
                }
                sqlite_rows += 1;
            }
        }
        {
            let sql = format!("SELECT {list} FROM {}{}", quote(&table.name), order(true));
            let mut rows = sqlx::query(AssertSqlSafe(sql)).fetch(pg);
            while let Some(row) = rows.try_next().await? {
                for (i, c) in table.columns.iter().enumerate() {
                    pg_cell(&row, i, c.kind, &table.name, &c.name)?.digest(&mut pg_hash);
                }
                postgres_rows += 1;
            }
        }
        if sqlite_rows != postgres_rows || sqlite_hash.finalize() != pg_hash.finalize() {
            differences.push(Difference {
                table: table.name.clone(),
                sqlite_rows,
                postgres_rows,
            });
        }
    }
    Ok(differences)
}
