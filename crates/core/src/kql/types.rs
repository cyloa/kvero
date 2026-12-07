//! The type names of KQL's answers that may go to the MCP client.

/// The type names of KQL's answers that may go to the MCP client: KQL's own, and the aliases a
/// type may be written with. A column type the client is given comes from `getschema`'s
/// `ColumnType` (a check, which reads no other column of its answer for a type) or from a query
/// answer's column `type` (a run), and both give only KQL's ten words, also for a column
/// declared with an alias (Kustainer, 2026-12-03). `getschema`'s `DataType` gives .NET names
/// (`System.Int64`), but nothing reads it, so none of them is taken. Any other text in a type is
/// no type of KQL's (a value of a hidden query's rows, read as `getschema`'s: the second review
/// of 2026-12-03), and is withheld.
const COLUMN_TYPES: &[&str] =
    &["bool", "datetime", "dynamic", "guid", "int", "long", "real", "string", "timespan", "decimal", "boolean", "date", "double", "int64", "time", "uniqueid"];

/// Whether `t` is one of the type names an answer may give the MCP client ([`COLUMN_TYPES`]),
/// exactly as written there.
pub fn is_column_type(t: &str) -> bool {
    COLUMN_TYPES.contains(&t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_are_taken_as_written() {
        for t in ["string", "long", "boolean", "int64"] {
            assert!(is_column_type(t), "{t}");
        }
        for t in ["String", "Int64", "hunter2", "string "] {
            assert!(!is_column_type(t), "{t}");
        }
    }

    /// The .NET names of `getschema`'s `DataType` come from no answer the client is given (the
    /// check reads `ColumnType`, a run its columns' `type`), so none of them is taken.
    #[test]
    fn dotnet_type_names_are_not_taken() {
        for t in [
            "System.SByte",
            "System.Boolean",
            "System.DateTime",
            "System.Object",
            "System.Guid",
            "System.Int32",
            "System.Int64",
            "System.Double",
            "System.String",
            "System.TimeSpan",
            "System.Data.SqlTypes.SqlDecimal",
        ] {
            assert!(!is_column_type(t), "{t}");
        }
    }
}
