public nonisolated struct TypeGroup: Equatable, Sendable {
    public enum Kind: String, CaseIterable, Sendable {
        case text = "Text"
        case integer = "Integer"
        case decimal = "Decimal"
        case boolean = "Boolean"
        case date = "Date & Time"
        case binary = "Binary"
        case structured = "Structured"
        case identifier = "Identifier"
        case network = "Network"
        case other = "Other"
        case custom = "Custom"
    }

    public let kind: Kind
    public let types: [String]

    // Types the engine doesn't list itself, such as enums and domains, are the database's own.
    public static func groups(_ types: [String], builtIn: [String]) -> [TypeGroup] {
        let builtIn = Set(builtIn)
        let byKind = Dictionary(grouping: types) { builtIn.contains($0) ? kind(of: $0) : .custom }
        return Kind.allCases.compactMap { kind in byKind[kind].map { TypeGroup(kind: kind, types: $0) } }
    }

    static func kind(of type: String) -> Kind {
        var name = type.lowercased()[...]
        for wrapper in ["nullable(", "lowcardinality("] where name.hasPrefix(wrapper) { name = name.dropFirst(wrapper.count) }
        name = name.prefix { $0 != "(" && $0 != ")" && $0 != " " }

        switch name {
        case "character", "char", "varchar", "nchar", "nvarchar", "text", "ntext", "tinytext", "mediumtext", "longtext", "string", "fixedstring", "regex", "keyword",
            "constant_keyword", "wildcard", "match_only_text", "search_as_you_type":
            return .text
        case "int", "integer", "tinyint", "smallint", "mediumint", "bigint", "serial", "smallserial", "bigserial", "long", "year", "short", "byte", "unsigned_long":
            return .integer
        case _ where name.wholeMatch(of: /u?int\d+/) != nil:
            return .integer
        case "decimal", "numeric", "real", "double", "float", "float32", "float64", "money", "smallmoney", "half_float", "scaled_float":
            return .decimal
        case "bool", "boolean", "bit":
            return .boolean
        case "date", "date32", "time", "datetime", "datetime2", "datetime64", "datetimeoffset", "smalldatetime", "timestamp", "timestamptz", "interval", "date_nanos":
            return .date
        case "bytea", "blob", "tinyblob", "mediumblob", "longblob", "binary", "varbinary", "bindata", "image", "rowversion":
            return .binary
        case "json", "jsonb", "xml", "array", "map", "tuple", "object", "nested", "flattened":
            return .structured
        case "uuid", "uniqueidentifier", "objectid":
            return .identifier
        case "inet", "cidr", "macaddr", "ipv4", "ipv6", "ip":
            return .network
        default:
            return .other
        }
    }
}
