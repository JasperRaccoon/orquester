//! better-sqlite3 12 over the same SQLite (3.53.2, FTS5), synchronous as in TypeScript.
//!
//! ```
//! use sqlite::{Database, params};
//! # fn main() -> rt_core::Result<()> {
//! let db = Database::new(":memory:")?; // new Database(":memory:")
//! db.exec("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, at INTEGER)")?;
//! let insert = db.prepare("INSERT INTO t (name, at) VALUES (?, ?)")?;
//! let id = db.transaction(|| Ok(insert.run(("ada", 5))?.last_insert_rowid))?; // db.transaction(fn)()
//! let row = db.prepare("SELECT name, at FROM t WHERE id = ?")?.get(id)?; // undefined → None
//! assert_eq!(row.as_ref().and_then(|r| r.text("name")), Some("ada"));
//! let all = db.prepare("SELECT * FROM t WHERE name = :name")?.all(params! { "name" => "ada" })?;
//! assert_eq!(all[0].to_json(), serde_json::json!({ "id": 1, "name": "ada", "at": 5 }));
//! # Ok(()) }
//! ```
//!
//! What JavaScript decides and this keeps: a number binds as a REAL (a column's INTEGER affinity turns it
//! back into an integer; a column without affinity, such as an FTS5 UNINDEXED one, stores `5.0`), so
//! integers do too. Bind [`BigInt`] for an INTEGER. An integer beyond 2^53 reads back rounded, unless
//! [`Statement::safe_integers`] is on.
mod backup;
mod database;
mod error;
mod params;
mod row;
mod statement;
mod value;

pub use backup::{BackupOptions, BackupProgress};
pub use database::{Behavior, Database, Options};
pub use error::SqliteError;
pub use params::{Param, Params};
pub use row::Row;
pub use statement::{ColumnDefinition, RunResult, Statement, StatementIterator};
pub use value::{BigInt, Value};
