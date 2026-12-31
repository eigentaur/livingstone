//! PostgreSQL engine for livingstone.
//!
//! tokio-postgres needs a tokio runtime; GPUI doesn't run one. This crate owns a private
//! multi-thread runtime (2 workers, created on first use) that drives every connection
//! and cancel request. The connection's worker thread (a core thread, never a runtime
//! thread) `block_on`s each call. No tokio type leaves this crate.
//!
//! Public surface: [`PgConnector`].

use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use livingstone_core::driver::{Connector, Engine, Interrupt, Limits, Notice, Output, Param, Query};
use livingstone_core::{Check, Trigger};
use livingstone_core::{
    Access, Column, ColumnMeta, DbError, Dialect, ErrorKind, ForeignKey, Index, Password, PgTarget,
    RelationKind, RelationSummary, Result, Rows, SchemaSummary, ServerInfo, SslMode, TableDetail,
    TableRef, TxStatus, TypeClass, Value,
};
use futures_util::{StreamExt, TryStreamExt, pin_mut};
use postgres_native_tls::MakeTlsConnector;

mod quiet_tls;
use quiet_tls::QuietClose;

/// TLS for queries and cancel requests (see `quiet_tls`).
type Tls = QuietClose<MakeTlsConnector>;
use tokio_postgres::types::{FromSql, Type};
use tokio_postgres::{AsyncMessage, Client, SimpleQueryMessage};

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("livingstone-pg")
        .enable_all()
        .build()
        .expect("tokio runtime")
});

/// Connecting, start to finish.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Cancel requests and the round trip after them.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(5);

type PasswordFn = dyn Fn() -> Result<Option<Password>> + Send + Sync;

/// Connects to a Postgres server. The password is fetched lazily, on the connection's
/// worker thread (keychain prompts never block the UI), each time a connection opens.
pub struct PgConnector {
    target: PgTarget,
    password: Arc<PasswordFn>,
}

impl PgConnector {
    pub fn new(target: PgTarget, password: impl Fn() -> Result<Option<Password>> + Send + Sync + 'static) -> Self {
        Self { target, password: Arc::new(password) }
    }
}

impl Connector for PgConnector {
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }

    fn connect(&self, access: Access) -> Result<Box<dyn Engine>> {
        let t = &self.target;
        let mut cfg = tokio_postgres::Config::new();
        cfg.host(&t.host)
            .port(t.port)
            .user(&t.user)
            .dbname(&t.database)
            .application_name("Livingstone")
            .connect_timeout(Duration::from_secs(10))
            .ssl_mode(match t.ssl_mode {
                SslMode::Disable => tokio_postgres::config::SslMode::Disable,
                SslMode::Prefer => tokio_postgres::config::SslMode::Prefer,
                SslMode::Require => tokio_postgres::config::SslMode::Require,
            });
        if let Some(p) = (self.password)()? {
            cfg.password(p.expose());
        }
        if access == Access::ReadOnly {
            // Enforced by the server from the first statement on.
            cfg.options("-c default_transaction_read_only=on");
        }
        // Like libpq's prefer/require: encrypt, but don't verify the certificate.
        let tls = native_tls::TlsConnector::builder()
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .build()
            .map_err(|e| DbError::new(ErrorKind::Connect, format!("TLS setup: {e}")))?;
        let tls: Tls = QuietClose(MakeTlsConnector::new(tls));

        // `connect_timeout` covers only reaching the port. Through a tunnel that is this
        // Mac, which answers even when the far end is gone.
        let (client, mut connection) = RUNTIME
            .block_on(async { tokio::time::timeout(CONNECT_TIMEOUT, cfg.connect(tls.clone())).await })
            .map_err(|_| DbError::new(ErrorKind::Connect, format!("{}:{} didn't answer within {} s", t.host, t.port, CONNECT_TIMEOUT.as_secs())))?
            .map_err(connect_err)?;
        let notices: Arc<Mutex<Vec<Notice>>> = Default::default();
        let sink = notices.clone();
        RUNTIME.spawn(async move {
            let mut messages = futures_util::stream::poll_fn(move |cx| connection.poll_message(cx));
            while let Some(msg) = messages.next().await {
                match msg {
                    Ok(AsyncMessage::Notice(n)) => sink.lock().unwrap_or_else(|e| e.into_inner()).push(Notice {
                        severity: n.severity().to_owned(),
                        message: n.message().to_owned(),
                    }),
                    Ok(_) => {}
                    Err(_) => break, // the client now reports `closed`
                }
            }
        });
        Ok(Box::new(PgEngine { client, notices, tls, cancels: Default::default(), dead: false }))
    }
}

struct PgEngine {
    client: Client,
    notices: Arc<Mutex<Vec<Notice>>>,
    tls: Tls,
    /// Cancel requests in flight; `settle` waits for them.
    cancels: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    /// The server stopped answering, though nobody hung up.
    dead: bool,
}

struct PgInterrupt {
    token: tokio_postgres::CancelToken,
    tls: Tls,
    cancels: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Interrupt for PgInterrupt {
    fn interrupt(&self) {
        // Non-blocking: the cancel request is its own TCP connection, made on the runtime.
        let (token, tls) = (self.token.clone(), self.tls.clone());
        let handle = RUNTIME.spawn(async move {
            let _ = token.cancel_query(tls).await;
        });
        self.cancels.lock().unwrap_or_else(|e| e.into_inner()).push(handle);
    }
}

fn connect_err(e: tokio_postgres::Error) -> DbError {
    match e.as_db_error() {
        Some(_) => map_err(e, None),
        None => DbError::new(ErrorKind::Connect, e.to_string()),
    }
}

/// tokio-postgres error → DbError. Positions (1-based characters) become 0-based byte
/// offsets into `sql`.
fn map_err(e: tokio_postgres::Error, sql: Option<&str>) -> DbError {
    let Some(db) = e.as_db_error() else {
        // Hung up on, politely or not.
        let io = std::error::Error::source(&e).is_some_and(|s| s.is::<std::io::Error>());
        return if e.is_closed() || io {
            DbError::disconnected()
        } else {
            DbError::new(ErrorKind::Sql, e.to_string())
        };
    };
    let code = db.code().code();
    let kind = match code {
        "28P01" | "28000" => ErrorKind::Auth,
        "57014" => ErrorKind::Cancelled,
        "25006" => ErrorKind::ReadOnly,
        "3D000" => ErrorKind::Connect,
        // The server says goodbye: shut down, restarted, or this connection ended.
        "57P01" | "57P02" | "57P05" | "25P03" => ErrorKind::Disconnected,
        _ => ErrorKind::Sql,
    };
    let mut err = DbError::new(kind, db.message());
    err.code = Some(code.to_owned());
    err.detail = db.detail().map(str::to_owned);
    err.hint = db.hint().map(str::to_owned);
    if let (Some(tokio_postgres::error::ErrorPosition::Original(p)), Some(sql)) = (db.position(), sql) {
        let chars = (*p as usize).saturating_sub(1);
        err.position = Some(sql.char_indices().nth(chars).map(|(b, _)| b).unwrap_or(sql.len()));
    }
    err
}

/// Type class from a type name (and catalog category when known).
fn class_of(typname: &str, category: Option<&str>) -> TypeClass {
    match typname {
        "bool" => TypeClass::Bool,
        "int2" | "int4" | "int8" => TypeClass::Integer,
        "float4" | "float8" => TypeClass::Float,
        "numeric" | "money" => TypeClass::Numeric,
        "text" | "varchar" | "bpchar" | "name" | "citext" | "char" => TypeClass::Text,
        "json" | "jsonb" => TypeClass::Json,
        "bytea" => TypeClass::Bytes,
        "uuid" => TypeClass::Uuid,
        "date" | "time" | "timetz" | "timestamp" | "timestamptz" | "interval" => TypeClass::Temporal,
        _ => match category {
            Some("S") | Some("E") => TypeClass::Text,
            Some("N") => TypeClass::Numeric,
            Some("D") | Some("T") => TypeClass::Temporal,
            Some("B") => TypeClass::Bool,
            _ => TypeClass::Other,
        },
    }
}

fn column_meta(name: &str, ty: &Type) -> ColumnMeta {
    ColumnMeta { name: name.to_owned(), type_name: ty.name().to_owned(), class: class_of(ty.name(), None) }
}

/// Accepts any type, for columns core did not cast (should not happen in practice).
struct Opaque;
impl<'a> FromSql<'a> for Opaque {
    fn from_sql(_: &Type, _: &'a [u8]) -> std::result::Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(Opaque)
    }
    fn accepts(_: &Type) -> bool {
        true
    }
}

/// Binary-format row → values (core-generated queries project non-native types as text).
fn decode_binary(row: &tokio_postgres::Row) -> Result<Vec<Value>> {
    let bad = |e: tokio_postgres::Error| DbError::new(ErrorKind::Internal, format!("decode: {e}"));
    (0..row.len())
        .map(|i| {
            let ty = row.columns()[i].type_();
            Ok(match *ty {
                Type::BOOL => row.try_get::<_, Option<bool>>(i).map_err(bad)?.map_or(Value::Null, Value::Bool),
                Type::INT2 => row.try_get::<_, Option<i16>>(i).map_err(bad)?.map_or(Value::Null, |v| Value::Int(v.into())),
                Type::INT4 => row.try_get::<_, Option<i32>>(i).map_err(bad)?.map_or(Value::Null, |v| Value::Int(v.into())),
                Type::INT8 => row.try_get::<_, Option<i64>>(i).map_err(bad)?.map_or(Value::Null, Value::Int),
                Type::OID => row.try_get::<_, Option<u32>>(i).map_err(bad)?.map_or(Value::Null, |v| Value::Int(v.into())),
                Type::FLOAT4 => row.try_get::<_, Option<f32>>(i).map_err(bad)?.map_or(Value::Null, |v| Value::Float(v.into())),
                Type::FLOAT8 => row.try_get::<_, Option<f64>>(i).map_err(bad)?.map_or(Value::Null, Value::Float),
                Type::BYTEA => row.try_get::<_, Option<Vec<u8>>>(i).map_err(bad)?.map_or(Value::Null, |b| Value::Bytes(livingstone_core::Bytes::Bytea(b))),
                Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => {
                    row.try_get::<_, Option<String>>(i).map_err(bad)?.map_or(Value::Null, Value::Text)
                }
                _ => match row.try_get::<_, Option<Opaque>>(i).map_err(bad)? {
                    None => Value::Null,
                    Some(_) => Value::Text(format!("<{}>", ty.name())),
                },
            })
        })
        .collect()
}

/// Text-format value (simple protocol) → value, using the prepared column type.
fn decode_text(s: Option<&str>, ty: Option<&Type>, cell_limit: usize) -> Value {
    let Some(s) = s else { return Value::Null };
    match ty.map(Type::name) {
        Some("bool") => Value::Bool(s == "t"),
        Some("int2" | "int4" | "int8") => s.parse().map(Value::Int).unwrap_or_else(|_| Value::Text(s.into())),
        Some("float4" | "float8") => s.parse().map(Value::Float).unwrap_or_else(|_| Value::Text(s.into())),
        Some("bytea") => match s.strip_prefix("\\x").and_then(unhex) {
            Some(b) => Value::truncate_bytes(livingstone_core::Bytes::Bytea(b), cell_limit),
            None => Value::truncate_text(s.into(), cell_limit),
        },
        _ => Value::truncate_text(s.into(), cell_limit),
    }
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn params(q: &Query) -> impl ExactSizeIterator<Item = &str> {
    q.params.iter().map(Param::text)
}

fn text(v: &Value) -> String {
    v.to_text().unwrap_or_default()
}

fn regclass(t: &TableRef) -> String {
    let d = Dialect::Postgres;
    format!("{}.{}", d.ident(t.schema.as_deref().unwrap_or("public")), d.ident(&t.name))
}

impl PgEngine {
    fn rows(&self, sql: &str, args: &[&str]) -> Result<Vec<Vec<Value>>> {
        let q = Query { sql: sql.into(), params: args.iter().map(|a| Param::Text((*a).into())).collect() };
        Ok(self.run_query(&q)?.rows)
    }

    fn run_query(&self, q: &Query) -> Result<Rows> {
        RUNTIME.block_on(async {
            let stream = self.client.query_raw(q.sql.as_str(), params(q)).await.map_err(|e| map_err(e, Some(&q.sql)))?;
            pin_mut!(stream);
            let mut columns: Option<Arc<[ColumnMeta]>> = None;
            let mut rows = Vec::new();
            while let Some(row) = stream.try_next().await.map_err(|e| map_err(e, Some(&q.sql)))? {
                if columns.is_none() {
                    columns = Some(row.columns().iter().map(|c| column_meta(c.name(), c.type_())).collect());
                }
                rows.push(decode_binary(&row)?);
            }
            Ok(Rows { columns: columns.unwrap_or_else(|| Arc::from(Vec::new())), rows })
        })
    }
}

const SEP: char = '\u{1f}';

impl Engine for PgEngine {
    fn server_info(&mut self) -> Result<ServerInfo> {
        let t0 = Instant::now();
        let rows = self.rows("SELECT current_setting('server_version')", &[])?;
        let latency = t0.elapsed();
        Ok(ServerInfo { version: format!("PostgreSQL {}", text(&rows[0][0])), latency })
    }

    fn alive(&mut self, probe: Option<Duration>) -> bool {
        if self.dead || self.client.is_closed() {
            return false;
        }
        if let Some(limit) = probe {
            // An empty query: allowed in a failed transaction too, and changes nothing.
            let answer = RUNTIME.block_on(async { tokio::time::timeout(limit, self.client.simple_query("")).await });
            self.dead = !matches!(answer, Ok(Ok(_)));
        }
        !self.dead
    }

    fn interrupter(&self) -> Arc<dyn Interrupt> {
        Arc::new(PgInterrupt { token: self.client.cancel_token(), tls: self.tls.clone(), cancels: self.cancels.clone() })
    }

    /// Wait for in-flight cancel requests, then round-trip a trivial query: a cancel
    /// that arrives late hits that query (retried) or an idle backend (ignored), never
    /// the next real statement.
    fn settle(&mut self) {
        let pending = std::mem::take(&mut *self.cancels.lock().unwrap_or_else(|e| e.into_inner()));
        let settled = RUNTIME.block_on(async {
            tokio::time::timeout(SETTLE_TIMEOUT, async {
                for h in pending {
                    let _ = h.await;
                }
                for _ in 0..2 {
                    if self.client.simple_query("SELECT 1").await.is_ok() {
                        break;
                    }
                }
            })
            .await
        });
        // No answer: this connection is beyond help, the next command gets a new one.
        self.dead |= settled.is_err();
    }

    fn query(&mut self, q: &Query) -> Result<Rows> {
        self.run_query(q)
    }

    fn execute(&mut self, q: &Query) -> Result<u64> {
        RUNTIME.block_on(self.client.execute_raw(q.sql.as_str(), params(q))).map_err(|e| map_err(e, Some(&q.sql)))
    }

    /// Prepare first (column types, and syntax errors with positions), then run through
    /// the simple protocol so every type comes back in its canonical text rendering.
    fn run_user(&mut self, sql: &str, limits: Limits) -> Result<Output> {
        RUNTIME.block_on(async {
            let stmt = self.client.prepare(sql).await.map_err(|e| map_err(e, Some(sql)))?;
            let types: Vec<Type> = stmt.columns().iter().map(|c| c.type_().clone()).collect();
            let meta: Arc<[ColumnMeta]> = stmt.columns().iter().map(|c| column_meta(c.name(), c.type_())).collect();
            drop(stmt);

            let stream = self.client.simple_query_raw(sql).await.map_err(|e| map_err(e, Some(sql)))?;
            pin_mut!(stream);
            let mut rows = Vec::new();
            let mut more_available = false;
            let mut affected = 0;
            while let Some(msg) = stream.try_next().await.map_err(|e| map_err(e, Some(sql)))? {
                match msg {
                    SimpleQueryMessage::Row(r) if rows.len() < limits.max_rows => {
                        rows.push((0..r.len()).map(|i| decode_text(r.get(i), types.get(i), limits.cell_limit)).collect());
                    }
                    // Past the cap: keep reading (the statement must finish; cancelling
                    // could roll back e.g. INSERT … RETURNING) but don't keep the rows.
                    SimpleQueryMessage::Row(_) => more_available = true,
                    SimpleQueryMessage::CommandComplete(n) => affected = n,
                    _ => {}
                }
            }
            Ok(if meta.is_empty() {
                Output::Affected { rows: affected }
            } else {
                Output::Rows { rows: Rows { columns: meta, rows }, more_available }
            })
        })
    }

    /// `now()` is the transaction start; inside an explicit transaction it is earlier
    /// than the current statement. In an aborted transaction the probe fails with 25P02.
    fn tx_status(&mut self) -> Result<TxStatus> {
        match RUNTIME.block_on(self.client.simple_query("SELECT now() <> statement_timestamp()")) {
            Ok(msgs) => {
                let in_tx = msgs.iter().any(|m| matches!(m, SimpleQueryMessage::Row(r) if r.get(0) == Some("t")));
                Ok(if in_tx { TxStatus::InTransaction } else { TxStatus::Idle })
            }
            Err(e) if e.code().map(|c| c.code()) == Some("25P02") => Ok(TxStatus::Failed),
            Err(e) => Err(map_err(e, None)),
        }
    }

    fn drain_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut *self.notices.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn catalog(&mut self) -> Result<Vec<SchemaSummary>> {
        let schemas = self.rows(
            "SELECT nspname::text FROM pg_namespace
             WHERE nspname NOT IN ('pg_catalog', 'information_schema') AND nspname NOT LIKE 'pg\\_toast%' AND nspname NOT LIKE 'pg\\_temp%'
             ORDER BY nspname = 'public' DESC, nspname",
            &[],
        )?;
        let rels = self.rows(
            "SELECT n.nspname::text, c.relname::text, c.relkind::text, c.reltuples::float8,
                    CASE WHEN c.relkind IN ('r', 'p', 'm') THEN pg_total_relation_size(c.oid) END
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind IN ('r', 'p', 'v', 'm') AND NOT c.relispartition
               AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg\\_toast%' AND n.nspname NOT LIKE 'pg\\_temp%'
             ORDER BY 1, 2",
            &[],
        )?;
        Ok(schemas
            .iter()
            .map(|s| {
                let name = text(&s[0]);
                let relations = rels
                    .iter()
                    .filter(|r| text(&r[0]) == name)
                    .map(|r| RelationSummary {
                        table: TableRef::new(Some(&name), &text(&r[1])),
                        kind: match text(&r[2]).as_str() {
                            "v" => RelationKind::View,
                            "m" => RelationKind::MaterializedView,
                            _ => RelationKind::Table,
                        },
                        row_estimate: match r[3] {
                            Value::Float(f) if f >= 0.0 => Some(f as u64),
                            _ => None, // -1: never analyzed
                        },
                        size_bytes: match r[4] {
                            Value::Int(n) => Some(n as u64),
                            _ => None,
                        },
                    })
                    .collect();
                SchemaSummary { name, relations }
            })
            .collect())
    }

    fn table_detail(&mut self, table: &TableRef) -> Result<TableDetail> {
        let rc = regclass(table);
        let kind = match self.rows("SELECT relkind::text FROM pg_class WHERE oid = $1::text::regclass", &[&rc])?.first() {
            Some(r) if text(&r[0]) == "v" => RelationKind::View,
            Some(r) if text(&r[0]) == "m" => RelationKind::MaterializedView,
            Some(_) => RelationKind::Table,
            None => return Err(DbError::new(ErrorKind::Sql, format!("relation {rc} does not exist"))),
        };
        let columns = self
            .rows(
                "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), t.typname::text, t.typcategory::text,
                        NOT a.attnotnull, pg_get_expr(d.adbin, d.adrelid), col_description(a.attrelid, a.attnum),
                        a.attidentity::text, a.attgenerated::text,
                        CASE WHEN bt.typtype = 'e' THEN array_to_string(ARRAY(
                            SELECT enumlabel::text FROM pg_enum WHERE enumtypid = bt.oid ORDER BY enumsortorder), chr(31)) END
                 FROM pg_attribute a
                 JOIN pg_type t ON t.oid = a.atttypid
                 JOIN pg_type bt ON bt.oid = CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE t.oid END
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
                 WHERE a.attrelid = $1::text::regclass AND a.attnum > 0 AND NOT a.attisdropped
                 ORDER BY a.attnum",
                &[&rc],
            )?
            .iter()
            .map(|r| {
                let default = match (text(&r[7]).as_str(), text(&r[8]).as_str()) {
                    ("a", _) => Some("generated always as identity".to_owned()),
                    ("d", _) => Some("generated by default as identity".to_owned()),
                    (_, "s") => r[5].to_text().map(|e| format!("generated always as ({e}) stored")),
                    _ => r[5].to_text(),
                };
                Column {
                    name: text(&r[0]),
                    type_name: text(&r[1]),
                    class: class_of(&text(&r[2]), Some(&text(&r[3]))),
                    nullable: r[4] == Value::Bool(true),
                    default,
                    comment: r[6].to_text(),
                    enum_values: r[9].to_text().map(|v| v.split(SEP).map(str::to_owned).collect()).unwrap_or_default(),
                }
            })
            .collect();
        let pk: Vec<String> = self
            .rows(
                "SELECT a.attname::text FROM pg_index i
                 JOIN LATERAL unnest(i.indkey) WITH ORDINALITY k(attnum, ord) ON true
                 JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                 WHERE i.indrelid = $1::text::regclass AND i.indisprimary ORDER BY k.ord",
                &[&rc],
            )?
            .iter()
            .map(|r| text(&r[0]))
            .collect();
        let indexes = self
            .rows(
                "SELECT ic.relname::text, i.indisunique, i.indisprimary, pg_get_expr(i.indpred, i.indrelid),
                        pg_get_indexdef(i.indexrelid),
                        array_to_string(ARRAY(SELECT pg_get_indexdef(i.indexrelid, k, true)
                                              FROM generate_series(1, i.indnkeyatts) k ORDER BY k), chr(31)),
                        nullif(am.amname::text, 'btree')
                 FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid JOIN pg_am am ON am.oid = ic.relam
                 WHERE i.indrelid = $1::text::regclass ORDER BY i.indisprimary DESC, ic.relname",
                &[&rc],
            )?
            .iter()
            .map(|r| Index {
                name: text(&r[0]),
                unique: r[1] == Value::Bool(true),
                primary: r[2] == Value::Bool(true),
                predicate: r[3].to_text(),
                definition: r[4].to_text(),
                columns: text(&r[5]).split(SEP).map(str::to_owned).collect(),
                method: r[6].to_text(),
            })
            .collect();
        let fks = self.rows(
            "SELECT con.conname::text, sn.nspname::text, sc.relname::text, tn.nspname::text, tc.relname::text,
                    array_to_string(ARRAY(SELECT a.attname FROM unnest(con.conkey) WITH ORDINALITY k(n, o)
                        JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.n ORDER BY k.o), chr(31)),
                    array_to_string(ARRAY(SELECT a.attname FROM unnest(con.confkey) WITH ORDINALITY k(n, o)
                        JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.n ORDER BY k.o), chr(31)),
                    con.confdeltype::text,
                    con.conrelid = $1::text::regclass, con.confupdtype::text
             FROM pg_constraint con
             JOIN pg_class sc ON sc.oid = con.conrelid JOIN pg_namespace sn ON sn.oid = sc.relnamespace
             JOIN pg_class tc ON tc.oid = con.confrelid JOIN pg_namespace tn ON tn.oid = tc.relnamespace
             WHERE con.contype = 'f' AND (con.conrelid = $1::text::regclass OR con.confrelid = $1::text::regclass)
             ORDER BY con.conname",
            &[&rc],
        )?;
        let (mut references, mut referenced_by) = (Vec::new(), Vec::new());
        for r in &fks {
            let fk = ForeignKey {
                name: text(&r[0]),
                from: TableRef::new(Some(&text(&r[1])), &text(&r[2])),
                to: TableRef::new(Some(&text(&r[3])), &text(&r[4])),
                from_columns: text(&r[5]).split(SEP).map(str::to_owned).collect(),
                to_columns: text(&r[6]).split(SEP).map(str::to_owned).collect(),
                on_delete: fk_action(&r[7]),
                on_update: fk_action(&r[9]),
            };
            if fk.to.schema.as_deref() == table.schema.as_deref().or(Some("public")) && fk.to.name == table.name {
                referenced_by.push(fk.clone());
            }
            if r[8] == Value::Bool(true) {
                references.push(fk);
            }
        }
        let schema = table.schema.clone().unwrap_or_else(|| "public".into());
        let mut detail = TableDetail::new(TableRef::new(Some(&schema), &table.name), kind, columns, &pk, indexes, references, referenced_by)?;
        detail.comment = self.rows("SELECT obj_description($1::text::regclass, 'pg_class')", &[&rc])?.first().and_then(|r| r[0].to_text());
        detail.checks = self
            .rows(
                "SELECT conname::text, pg_get_expr(conbin, conrelid, true) FROM pg_constraint
                 WHERE conrelid = $1::text::regclass AND contype = 'c' ORDER BY conname",
                &[&rc],
            )?
            .iter()
            .map(|r| Check { name: r[0].to_text(), expression: text(&r[1]) })
            .collect();
        detail.triggers = self
            .rows(
                "SELECT tgname::text, pg_get_triggerdef(oid) FROM pg_trigger
                 WHERE tgrelid = $1::text::regclass AND NOT tgisinternal ORDER BY tgname",
                &[&rc],
            )?
            .iter()
            .map(|r| Trigger { name: text(&r[0]), definition: text(&r[1]) })
            .collect();
        Ok(detail)
    }

    /// The table as statements that recreate it where nothing exists yet: enum types and
    /// sequences it needs, the table, then indexes, triggers and comments. Names are
    /// quoted only where they need it (`quote_ident`), as pg_get_indexdef does.
    /// Functions, domains and other tables it refers to are not included.
    fn table_ddl(&mut self, table: &TableRef) -> Result<String> {
        let rc = regclass(table);
        let detail = self.table_detail(table)?;
        let head = self.rows(
            "SELECT quote_ident(n.nspname::text) || '.' || quote_ident(c.relname::text),
                    CASE WHEN c.relkind = 'p' THEN pg_get_partkeydef(c.oid) END
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.oid = $1::text::regclass",
            &[&rc],
        )?;
        let (name, partition_by) = (text(&head[0][0]), head[0][1].to_text());
        // Same filter and order as the columns in `table_detail`.
        let names: Vec<String> = self
            .rows(
                "SELECT quote_ident(attname::text) FROM pg_attribute
                 WHERE attrelid = $1::text::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attnum",
                &[&rc],
            )?
            .iter()
            .map(|r| text(&r[0]))
            .collect();
        let mut out: Vec<String> = Vec::new();
        let (mut kind, mut owned) = ("TABLE", Vec::new());
        if detail.kind == RelationKind::Table {
            // Enum types, also behind an array or a domain.
            for r in self.rows(
                "SELECT DISTINCT quote_ident(n.nspname::text) || '.' || quote_ident(e.typname::text),
                        (SELECT string_agg(quote_literal(enumlabel::text), ', ' ORDER BY enumsortorder) FROM pg_enum WHERE enumtypid = e.oid)
                 FROM pg_attribute a
                 JOIN pg_type t ON t.oid = a.atttypid
                 JOIN pg_type e ON e.oid IN (t.oid, t.typelem, t.typbasetype) AND e.typtype = 'e'
                 JOIN pg_namespace n ON n.oid = e.typnamespace
                 WHERE a.attrelid = $1::text::regclass AND a.attnum > 0 AND NOT a.attisdropped ORDER BY 1",
                &[&rc],
            )? {
                out.push(format!("CREATE TYPE {} AS ENUM ({});", text(&r[0]), text(&r[1])));
            }
            // Sequences behind serial columns (an identity column makes its own).
            for r in self.rows(
                "SELECT quote_ident(n.nspname::text) || '.' || quote_ident(s.relname::text), format_type(q.seqtypid, NULL), quote_ident(a.attname::text)
                 FROM pg_depend d
                 JOIN pg_class s ON s.oid = d.objid AND s.relkind = 'S'
                 JOIN pg_namespace n ON n.oid = s.relnamespace
                 JOIN pg_sequence q ON q.seqrelid = s.oid
                 JOIN pg_attribute a ON a.attrelid = d.refobjid AND a.attnum = d.refobjsubid
                 WHERE d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_class'::regclass
                   AND d.refobjid = $1::text::regclass AND d.deptype = 'a' ORDER BY a.attnum",
                &[&rc],
            )? {
                let seq = text(&r[0]);
                out.push(format!("CREATE SEQUENCE {seq} AS {};", text(&r[1])));
                owned.push(format!("ALTER SEQUENCE {seq} OWNED BY {name}.{};", text(&r[2])));
            }
            let mut lines: Vec<String> = detail
                .columns()
                .iter()
                .zip(&names)
                .map(|(c, column)| {
                    let mut l = format!("  {column} {}", c.type_name);
                    match &c.default {
                        Some(d) if d.starts_with("generated ") => l.push_str(&format!(" {}", d.to_uppercase_keywords())),
                        Some(d) => l.push_str(&format!(" DEFAULT {d}")),
                        None => {}
                    }
                    if !c.nullable {
                        l.push_str(" NOT NULL");
                    }
                    l
                })
                .collect();
            for r in self.rows(
                "SELECT quote_ident(conname::text), pg_get_constraintdef(oid, true) FROM pg_constraint
                 WHERE conrelid = $1::text::regclass AND contype IN ('p', 'u', 'f', 'c', 'x')
                 ORDER BY array_position(ARRAY['p', 'u', 'c', 'x', 'f'], contype::text), conname",
                &[&rc],
            )? {
                lines.push(format!("  CONSTRAINT {} {}", text(&r[0]), text(&r[1])));
            }
            let partition_by = partition_by.map(|p| format!(" PARTITION BY {p}")).unwrap_or_default();
            out.push(format!("CREATE TABLE {name} (\n{}\n){partition_by};", lines.join(",\n")));
            out.append(&mut owned);
        } else {
            kind = if detail.kind == RelationKind::View { "VIEW" } else { "MATERIALIZED VIEW" };
            let def = self.rows("SELECT pg_get_viewdef($1::text::regclass, true)", &[&rc])?;
            out.push(format!("CREATE {kind} {name} AS\n{}", text(&def[0][0]).trim_end()));
        }
        for r in self.rows(
            "SELECT pg_get_indexdef(i.indexrelid) FROM pg_index i
             WHERE i.indrelid = $1::text::regclass
               AND NOT EXISTS (SELECT 1 FROM pg_constraint c WHERE c.conindid = i.indexrelid AND c.contype IN ('p', 'u', 'x'))
             ORDER BY 1",
            &[&rc],
        )? {
            out.push(format!("{};", text(&r[0])));
        }
        out.extend(detail.triggers.iter().map(|t| format!("{};", t.definition)));
        let literal = |s: &str| format!("'{}'", s.replace('\'', "''"));
        if let Some(c) = &detail.comment {
            out.push(format!("COMMENT ON {kind} {name} IS {};", literal(c)));
        }
        for (c, column) in detail.columns().iter().zip(&names) {
            if let Some(comment) = &c.comment {
                out.push(format!("COMMENT ON COLUMN {name}.{column} IS {};", literal(comment)));
            }
        }
        Ok(out.join("\n\n"))
    }
}

/// `pg_constraint.confdeltype` / `confupdtype`; "no action", the default, is `None`.
fn fk_action(code: &Value) -> Option<String> {
    let action = match text(code).as_str() {
        "r" => "restrict",
        "c" => "cascade",
        "n" => "set null",
        "d" => "set default",
        _ => return None,
    };
    Some(action.into())
}

trait UpperKeywords {
    fn to_uppercase_keywords(&self) -> String;
}

impl UpperKeywords for str {
    /// `generated always as identity` → `GENERATED ALWAYS AS IDENTITY`, leaving any
    /// parenthesised expression untouched.
    fn to_uppercase_keywords(&self) -> String {
        match self.find('(') {
            Some(i) => {
                let end = self.rfind(')').unwrap_or(self.len() - 1);
                format!("{}{}{}", self[..i].to_uppercase(), &self[i..=end], self[end + 1..].to_uppercase())
            }
            None => self.to_uppercase(),
        }
    }
}
