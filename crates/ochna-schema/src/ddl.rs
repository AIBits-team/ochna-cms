//! DDL compiler: [`Operation`] -> PostgreSQL statements.
//!
//! sea-query builds everything it can express (CREATE/ALTER/DROP TABLE,
//! ADD/RENAME/DROP COLUMN, CREATE/DROP INDEX). The few statements it cannot
//! (`ALTER COLUMN ... TYPE ... USING`, SET/DROP NOT NULL, SET/DROP DEFAULT,
//! `ALTER INDEX ... RENAME`) are written by hand, with every identifier passed
//! through [`quote_ident`] and every literal through [`quote_literal`].
//! Identifiers have already been validated against `[a-z][a-z0-9_]*`
//! (see [`crate::ident`]), so neither path can carry user-controlled SQL.

use ochna_core::{Error, Result, Value};
use sea_query::{Alias, ColumnDef, Expr, Index, IndexCreateStatement, PostgresQueryBuilder, Table};

use crate::{
    field::{FieldDef, FieldType},
    ident::{index_name, quote_ident},
    planner::Operation,
};

/// Compile one operation into one or more SQL statements (no trailing `;`).
pub fn compile(op: &Operation) -> Result<Vec<String>> {
    Ok(match op {
        // Registry-only metadata: no SQL on the collection table.
        Operation::SetAnnotations { .. } => Vec::new(),
        Operation::CreateTable { table, columns } => {
            let mut stmt = Table::create();
            stmt.table(Alias::new(table.as_str()));
            // System columns present on every collection table.
            stmt.col(
                ColumnDef::new(Alias::new("id"))
                    .uuid()
                    .not_null()
                    .primary_key()
                    .default(Expr::cust("gen_random_uuid()")),
            );
            stmt.col(
                ColumnDef::new(Alias::new("created_at"))
                    .custom(Alias::new("timestamptz"))
                    .not_null()
                    .default(Expr::cust("now()")),
            );
            stmt.col(
                ColumnDef::new(Alias::new("updated_at"))
                    .custom(Alias::new("timestamptz"))
                    .not_null()
                    .default(Expr::cust("now()")),
            );
            for f in columns {
                stmt.col(column_def(f)?);
            }
            vec![stmt.to_string(PostgresQueryBuilder)]
        }
        Operation::AddColumn { table, field } => vec![
            Table::alter()
                .table(Alias::new(table.as_str()))
                .add_column(column_def(field)?)
                .to_string(PostgresQueryBuilder),
        ],
        Operation::RenameColumn {
            table,
            from,
            to,
            unique,
        } => {
            let mut v = vec![
                Table::alter()
                    .table(Alias::new(table.as_str()))
                    .rename_column(Alias::new(from.as_str()), Alias::new(to.as_str()))
                    .to_string(PostgresQueryBuilder),
            ];
            if *unique {
                v.push(format!(
                    "ALTER INDEX {} RENAME TO {}",
                    quote_ident(&index_name(table, from, "key")),
                    quote_ident(&index_name(table, to, "key")),
                ));
            }
            v
        }
        Operation::AlterColumnType {
            table,
            column,
            from,
            to,
            had_default,
            new_default,
        } => {
            let t = quote_ident(table);
            let c = quote_ident(column);
            let mut v = Vec::new();
            if *had_default {
                v.push(format!("ALTER TABLE {t} ALTER COLUMN {c} DROP DEFAULT"));
            }
            v.push(format!(
                "ALTER TABLE {t} ALTER COLUMN {c} TYPE {} USING {}",
                to.pg_type(),
                using_expr(*from, *to, column)?
            ));
            if let Some(d) = new_default.as_ref().filter(|d| !d.is_null()) {
                v.push(format!(
                    "ALTER TABLE {t} ALTER COLUMN {c} SET DEFAULT {}",
                    sql_literal(*to, d)?
                ));
            }
            v
        }
        Operation::SetNotNull { table, column } => vec![format!(
            "ALTER TABLE {} ALTER COLUMN {} SET NOT NULL",
            quote_ident(table),
            quote_ident(column)
        )],
        Operation::DropNotNull { table, column } => vec![format!(
            "ALTER TABLE {} ALTER COLUMN {} DROP NOT NULL",
            quote_ident(table),
            quote_ident(column)
        )],
        Operation::SetDefault {
            table,
            column,
            field_type,
            default,
        } => {
            let (t, c) = (quote_ident(table), quote_ident(column));
            match default.as_ref().filter(|d| !d.is_null()) {
                Some(d) => vec![format!(
                    "ALTER TABLE {t} ALTER COLUMN {c} SET DEFAULT {}",
                    sql_literal(*field_type, d)?
                )],
                None => vec![format!("ALTER TABLE {t} ALTER COLUMN {c} DROP DEFAULT")],
            }
        }
        Operation::AddIndex {
            table,
            column,
            unique,
        } => {
            let mut idx: IndexCreateStatement = Index::create();
            idx.name(index_name(table, column, "key"))
                .table(Alias::new(table.as_str()))
                .col(Alias::new(column.as_str()));
            if *unique {
                idx.unique();
            }
            vec![idx.to_string(PostgresQueryBuilder)]
        }
        Operation::DropIndex { table, column, .. } => vec![format!(
            "DROP INDEX {}",
            quote_ident(&index_name(table, column, "key"))
        )],
        Operation::DropColumn { table, column } => vec![
            Table::alter()
                .table(Alias::new(table.as_str()))
                .drop_column(Alias::new(column.as_str()))
                .to_string(PostgresQueryBuilder),
        ],
        Operation::DropTable { table } => vec![
            Table::drop()
                .table(Alias::new(table.as_str()))
                .to_string(PostgresQueryBuilder),
        ],
        // Registry-only: the planner marks these `flex` and never compiles them.
        Operation::SetFlexOptions { .. } | Operation::PromoteCollection { .. } => Vec::new(),
    })
}

/// sea-query column definition for a user field.
fn column_def(f: &FieldDef) -> Result<ColumnDef> {
    let mut c = ColumnDef::new(Alias::new(f.name.as_str()));
    match f.field_type {
        FieldType::String => c.string_len(crate::field::STRING_MAX_CHARS as u32),
        FieldType::Text => c.text(),
        FieldType::Integer => c.integer(),
        FieldType::Bigint => c.big_integer(),
        FieldType::Boolean => c.boolean(),
        FieldType::Decimal => c.custom(Alias::new("numeric")),
        FieldType::Timestamp => c.custom(Alias::new("timestamptz")),
        FieldType::Uuid => c.uuid(),
        FieldType::Json => c.json_binary(),
    };
    if !f.nullable {
        c.not_null();
    }
    if let Some(d) = f.default.as_ref().filter(|d| !d.is_null()) {
        c.default(Expr::cust(sql_literal(f.field_type, d)?));
    }
    Ok(c)
}

/// The `USING` expression converting `column` from one field type to another,
/// or an error if no sensible conversion exists. Conversions that depend on the
/// data (e.g. text -> integer) can still fail at execution time; that rolls the
/// whole migration back.
pub fn using_expr(from: FieldType, to: FieldType, column: &str) -> Result<String> {
    use FieldType::*;
    let c = quote_ident(column);
    let pg = to.pg_type();
    let expr = match (from, to) {
        (a, b) if a == b => c,
        // Anything can be wrapped as JSON (strings become JSON strings, etc.).
        (_, Json) => format!("to_jsonb({c})"),
        // JSON scalars are unwrapped through their text form.
        (Json, String | Text) => format!("({c} #>> '{{}}')::{pg}"),
        (Json, _) => format!("({c} #>> '{{}}')::{pg}"),
        (_, String | Text) => format!("{c}::text::{pg}"),
        (String | Text, _) => format!("{c}::{pg}"),
        (a, b) if a.is_numeric() && b.is_numeric() => format!("{c}::{pg}"),
        (Boolean, Integer) => format!("{c}::integer"),
        (Boolean, Bigint) => format!("{c}::integer::bigint"),
        (Boolean, Decimal) => format!("{c}::integer::numeric"),
        (Integer | Bigint | Decimal, Boolean) => format!("({c} <> 0)"),
        (a, b) => {
            return Err(Error::validation(format!(
                "cannot convert a {a} field to {b}"
            )));
        }
    };
    Ok(expr)
}

/// Render a constant default as a SQL literal. The value must already satisfy
/// [`crate::field::validate_default`]; the match below re-checks shapes and
/// errors instead of ever emitting unvalidated text.
pub fn sql_literal(ty: FieldType, v: &Value) -> Result<String> {
    let mismatch = || Error::validation(format!("default value does not match type {ty}"));
    Ok(match (ty, v) {
        (FieldType::String | FieldType::Text, Value::String(s)) => quote_literal(s),
        (FieldType::Integer | FieldType::Bigint, Value::Int(i)) => i.to_string(),
        (FieldType::Boolean, Value::Bool(b)) => b.to_string(),
        (FieldType::Decimal, Value::Int(i)) => i.to_string(),
        (FieldType::Decimal, Value::Float(f)) if f.is_finite() => format!("{f}"),
        (FieldType::Decimal, Value::String(s)) if is_plain_number(s) => s.clone(),
        (FieldType::Timestamp, Value::String(s)) => {
            let ts = chrono::DateTime::parse_from_rfc3339(s).map_err(|_| mismatch())?;
            format!("{}::timestamptz", quote_literal(&ts.to_rfc3339()))
        }
        (FieldType::Uuid, Value::String(s)) => {
            let id = uuid::Uuid::parse_str(s).map_err(|_| mismatch())?;
            format!("{}::uuid", quote_literal(&id.to_string()))
        }
        (FieldType::Json, v) => {
            let json = serde_json::Value::from(v.clone()).to_string();
            format!("{}::jsonb", quote_literal(&json))
        }
        _ => return Err(mismatch()),
    })
}

fn is_plain_number(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let (i, f) = s.split_once('.').map_or((s, None), |(a, b)| (a, Some(b)));
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    digits(i) && f.is_none_or(digits)
}

/// Quote a string literal the way `quote_literal()` does in PostgreSQL:
/// single quotes are doubled; if the text contains a backslash the `E''`
/// form is used so the result is correct regardless of
/// `standard_conforming_strings`.
pub fn quote_literal(s: &str) -> String {
    let escaped = s.replace('\'', "''");
    if s.contains('\\') {
        format!("E'{}'", escaped.replace('\\', "\\\\"))
    } else {
        format!("'{escaped}'")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        field::FieldDef,
        planner::{self, Operation},
    };

    fn sql(op: &Operation) -> Vec<String> {
        compile(op).unwrap()
    }

    #[test]
    fn create_table_has_system_columns_and_typed_columns() {
        let op = Operation::CreateTable {
            table: "c_post".into(),
            columns: vec![
                FieldDef::new("title", FieldType::String).not_null(),
                FieldDef::new("body", FieldType::Text),
                FieldDef::new("views", FieldType::Integer)
                    .not_null()
                    .with_default(Value::Int(0)),
                FieldDef::new("big", FieldType::Bigint),
                FieldDef::new("ok", FieldType::Boolean).with_default(Value::Bool(true)),
                FieldDef::new("price", FieldType::Decimal)
                    .with_default(Value::String("9.90".into())),
                FieldDef::new("at", FieldType::Timestamp),
                FieldDef::new("ref", FieldType::Uuid),
                FieldDef::new("meta", FieldType::Json)
                    .with_default(Value::Object(Default::default())),
            ],
        };
        let s = sql(&op).remove(0);
        assert!(s.starts_with(r#"CREATE TABLE "c_post" ("#), "{s}");
        for expected in [
            r#""id" uuid NOT NULL DEFAULT (gen_random_uuid()) PRIMARY KEY"#,
            r#""created_at" timestamptz NOT NULL DEFAULT (now())"#,
            r#""title" varchar(255) NOT NULL"#,
            r#""body" text"#,
            r#""views" integer NOT NULL DEFAULT (0)"#,
            r#""big" bigint"#,
            r#""ok" bool DEFAULT (true)"#,
            r#""price" numeric DEFAULT (9.90)"#,
            r#""at" timestamptz"#,
            r#""ref" uuid"#,
            r#""meta" jsonb DEFAULT ('{}'::jsonb)"#,
        ] {
            assert!(s.contains(expected), "missing `{expected}` in {s}");
        }
    }

    #[test]
    fn add_rename_drop_statements() {
        let add = Operation::AddColumn {
            table: "c_post".into(),
            field: FieldDef::new("note", FieldType::Text),
        };
        assert_eq!(
            sql(&add),
            vec![r#"ALTER TABLE "c_post" ADD COLUMN "note" text"#]
        );

        let ren = Operation::RenameColumn {
            table: "c_post".into(),
            from: "a".into(),
            to: "b".into(),
            unique: true,
        };
        assert_eq!(
            sql(&ren),
            vec![
                r#"ALTER TABLE "c_post" RENAME COLUMN "a" TO "b""#.to_string(),
                r#"ALTER INDEX "c_post_a_key" RENAME TO "c_post_b_key""#.to_string(),
            ]
        );

        let drop_c = Operation::DropColumn {
            table: "c_post".into(),
            column: "a".into(),
        };
        assert_eq!(
            sql(&drop_c),
            vec![r#"ALTER TABLE "c_post" DROP COLUMN "a""#]
        );
        let drop_t = Operation::DropTable {
            table: "c_post".into(),
        };
        assert_eq!(sql(&drop_t), vec![r#"DROP TABLE "c_post""#]);
    }

    #[test]
    fn index_statements() {
        let add = Operation::AddIndex {
            table: "c_post".into(),
            column: "slug".into(),
            unique: true,
        };
        assert_eq!(
            sql(&add),
            vec![r#"CREATE UNIQUE INDEX "c_post_slug_key" ON "c_post" ("slug")"#]
        );
        let drop = Operation::DropIndex {
            table: "c_post".into(),
            column: "slug".into(),
            unique: true,
        };
        assert_eq!(sql(&drop), vec![r#"DROP INDEX "c_post_slug_key""#]);
    }

    #[test]
    fn alter_type_statements() {
        let op = Operation::AlterColumnType {
            table: "c_post".into(),
            column: "n".into(),
            from: FieldType::Integer,
            to: FieldType::Text,
            had_default: true,
            new_default: Some(Value::String("x".into())),
        };
        assert_eq!(
            sql(&op),
            vec![
                r#"ALTER TABLE "c_post" ALTER COLUMN "n" DROP DEFAULT"#,
                r#"ALTER TABLE "c_post" ALTER COLUMN "n" TYPE text USING "n"::text::text"#,
                r#"ALTER TABLE "c_post" ALTER COLUMN "n" SET DEFAULT 'x'"#,
            ]
        );
    }

    #[test]
    fn null_and_default_statements() {
        assert_eq!(
            sql(&Operation::SetNotNull {
                table: "c_p".into(),
                column: "a".into()
            }),
            vec![r#"ALTER TABLE "c_p" ALTER COLUMN "a" SET NOT NULL"#]
        );
        assert_eq!(
            sql(&Operation::DropNotNull {
                table: "c_p".into(),
                column: "a".into()
            }),
            vec![r#"ALTER TABLE "c_p" ALTER COLUMN "a" DROP NOT NULL"#]
        );
        assert_eq!(
            sql(&Operation::SetDefault {
                table: "c_p".into(),
                column: "a".into(),
                field_type: FieldType::Boolean,
                default: Some(Value::Bool(false)),
            }),
            vec![r#"ALTER TABLE "c_p" ALTER COLUMN "a" SET DEFAULT false"#]
        );
        assert_eq!(
            sql(&Operation::SetDefault {
                table: "c_p".into(),
                column: "a".into(),
                field_type: FieldType::Boolean,
                default: None,
            }),
            vec![r#"ALTER TABLE "c_p" ALTER COLUMN "a" DROP DEFAULT"#]
        );
    }

    #[test]
    fn literals_are_escaped() {
        assert_eq!(quote_literal("it's"), "'it''s'");
        assert_eq!(quote_literal(r"a\b"), r"E'a\\b'");
        assert_eq!(
            quote_literal("'; DROP TABLE x; --"),
            "'''; DROP TABLE x; --'"
        );
        let lit = sql_literal(
            FieldType::Text,
            &Value::String("x'); drop table y; --".into()),
        )
        .unwrap();
        assert_eq!(lit, "'x''); drop table y; --'");
        // string defaults flow through CREATE TABLE escaped as well
        let op = Operation::AddColumn {
            table: "c_p".into(),
            field: FieldDef::new("a", FieldType::Text)
                .with_default(Value::String("o'brien".into())),
        };
        assert!(
            sql(&op)[0].ends_with("DEFAULT ('o''brien')"),
            "{:?}",
            sql(&op)
        );
    }

    #[test]
    fn literals_by_type() {
        let l = |t, v| sql_literal(t, &v).unwrap();
        assert_eq!(l(FieldType::Integer, Value::Int(-5)), "-5");
        assert_eq!(l(FieldType::Decimal, Value::Float(1.5)), "1.5");
        assert_eq!(
            l(FieldType::Decimal, Value::String("-3.25".into())),
            "-3.25"
        );
        assert_eq!(
            l(
                FieldType::Timestamp,
                Value::String("2026-01-02T03:04:05Z".into())
            ),
            "'2026-01-02T03:04:05+00:00'::timestamptz"
        );
        assert_eq!(
            l(
                FieldType::Uuid,
                Value::String("00000000-0000-0000-0000-000000000000".into())
            ),
            "'00000000-0000-0000-0000-000000000000'::uuid"
        );
        assert!(sql_literal(FieldType::Integer, &Value::String("1".into())).is_err());
        assert!(sql_literal(FieldType::Decimal, &Value::String("1;2".into())).is_err());
    }

    #[test]
    fn conversions() {
        use FieldType::*;
        assert_eq!(using_expr(Integer, Bigint, "n").unwrap(), r#""n"::bigint"#);
        assert_eq!(using_expr(String, Integer, "n").unwrap(), r#""n"::integer"#);
        assert_eq!(
            using_expr(Integer, Text, "n").unwrap(),
            r#""n"::text::text"#
        );
        assert_eq!(using_expr(String, Json, "n").unwrap(), r#"to_jsonb("n")"#);
        assert_eq!(
            using_expr(Json, Text, "n").unwrap(),
            r##"("n" #>> '{}')::text"##
        );
        assert_eq!(
            using_expr(Boolean, Integer, "n").unwrap(),
            r#""n"::integer"#
        );
        assert_eq!(using_expr(Integer, Boolean, "n").unwrap(), r#"("n" <> 0)"#);
        assert!(using_expr(Uuid, Timestamp, "n").is_err());
        assert!(using_expr(Uuid, Integer, "n").is_err());
    }

    #[test]
    fn whole_plan_compiles() {
        let mut c = crate::model::CollectionDef::new(
            "post",
            vec![FieldDef::new("slug", FieldType::String).unique()],
        );
        c.assign_ids();
        let plan = planner::diff(None, Some(&c)).unwrap();
        let compiled = plan.compile().unwrap();
        assert_eq!(compiled.len(), 2);
        assert_eq!(compiled[0].kind, "create_table");
        assert_eq!(
            compiled[1].sql,
            vec![r#"CREATE UNIQUE INDEX "c_post_slug_key" ON "c_post" ("slug")"#]
        );
    }
}
