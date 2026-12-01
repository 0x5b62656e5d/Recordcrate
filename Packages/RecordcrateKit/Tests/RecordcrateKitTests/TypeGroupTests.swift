import Testing
@testable import RecordcrateKit

struct TypeGroupTests {
    @Test func groupsPostgresTypesAndItsOwn() {
        let builtIn = ["bigint", "boolean", "character varying", "double precision", "inet", "interval", "jsonb", "text", "timestamp with time zone", "uuid"]
        let groups = TypeGroup.groups(builtIn + ["mood", "audit.text"], builtIn: builtIn)
        #expect(groups == [
            TypeGroup(kind: .text, types: ["character varying", "text"]),
            TypeGroup(kind: .integer, types: ["bigint"]),
            TypeGroup(kind: .decimal, types: ["double precision"]),
            TypeGroup(kind: .boolean, types: ["boolean"]),
            TypeGroup(kind: .date, types: ["interval", "timestamp with time zone"]),
            TypeGroup(kind: .structured, types: ["jsonb"]),
            TypeGroup(kind: .identifier, types: ["uuid"]),
            TypeGroup(kind: .network, types: ["inet"]),
            TypeGroup(kind: .custom, types: ["mood", "audit.text"]),
        ])
    }

    @Test(arguments: [
        ("varchar(255)", TypeGroup.Kind.text), ("nvarchar(max)", .text), ("LowCardinality(String)", .text), ("Nullable(String)", .text), ("UInt64", .integer),
        ("decimal(18,2)", .decimal), ("Decimal(18, 4)", .decimal), ("bit(1)", .boolean), ("DateTime64(3)", .date), ("binary(16)", .binary),
        ("Array(String)", .structured), ("Map(String, String)", .structured), ("uniqueidentifier", .identifier), ("int4range", .other), ("internal", .other),
    ]) func readsTheNameOfAType(_ type: String, _ kind: TypeGroup.Kind) {
        #expect(TypeGroup.kind(of: type) == kind)
    }

    @Test func placesEveryTypeTheEnginesOffer() {
        let types = """
            bigint bigserial boolean bytea character cidr date inet integer interval json jsonb money numeric real serial smallint text uuid xml \
            binary(16) bit(1) blob char(36) datetime decimal(10,2) double float int longblob longtext mediumblob mediumint mediumtext time timestamp \
            tinyblob tinyint tinytext varbinary(255) varchar(255) year INTEGER TEXT REAL BLOB NUMERIC BOOLEAN DATE DATETIME JSON decimal(18,2) \
            nvarchar(max) char(10) uniqueidentifier datetime2 datetimeoffset varbinary(max) UInt8 Int64 Float32 Bool String FixedString(16) UUID Date32 \
            keyword match_only_text long short byte unsigned_long half_float scaled_float date_nanos nested flattened ip
            """.split(whereSeparator: \.isWhitespace).map(String.init)
        #expect(types.filter { TypeGroup.kind(of: $0) == .other } == [])
    }
}
