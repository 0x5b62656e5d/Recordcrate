# Driver protocol

Recordcrate talks to every database through a driver process. The built-in drivers live in `recordcrate-drivers`; a plugin is any other executable that speaks the same protocol.

## Transport

- The app starts one driver process per open connection and talks to it over stdin and stdout.
- Every message is one line of JSON-RPC 2.0. Nothing else may be written to stdout; logs go to stderr.
- Requests can overlap. A driver may answer them in any order, matched by `id`.
- When stdin closes, the driver finishes what it can and exits.

Errors use JSON-RPC error objects:

| Code | Meaning |
|---|---|
| -32700 | The line was not a valid request |
| -32601 | Unknown method |
| -32000 | Anything else; `message` is shown to the user as is |

## Lost connections

Connections die under the driver when the Mac sleeps, the network changes, the server restarts or a proxy closes an idle connection. The driver reconnects with the parameters `connect` was given (TLS, credentials, options, database) and logs every reconnect at info.

- Sockets send TCP keepalive probes (after 30 seconds of silence, every 10 seconds, 3 times) where the client library allows it, so a dead server is noticed even while a statement runs. There is no time limit on a statement, so a long one isn't cut off; `cancel` still stops it.
- A connection that sat idle for more than 60 seconds, measured by the wall clock so that time asleep counts, gets a cheap check with a 5-second limit before it is used again, and is replaced if the check fails. A connection holding a result kept for `fetch` is never checked: the session's next request releases the result before its connection is checked. HTTP engines open new connections after such an idle spell instead of reusing pooled ones.
- A request outside a session that only reads (`databases`, `schemas`, `objects`, `browse`, `structure`, `definition`, `graph`, an `apply` or `alter` preview, `explain` without `analyze`, and an `execute` or analyzed `explain` that is provably read-only) and fails because the connection died, rather than because the server answered with an error, reconnects and runs once more. If that fails too, its error is returned.
- A write (`apply`, `alter` that isn't a preview, including `rename_table` and `copy_table`, `import`, and an `execute` or analyzed `explain` that isn't provably read-only) never runs twice. When the connection died after the write was sent, it fails with `"The connection to the server was lost. It has been reopened; the change may or may not have been saved."` When it provably never reached the server, because the connection was found dead before anything was sent or an HTTP engine couldn't connect, it runs on the new connection.
- A statement is provably read-only when it is one statement that starts with `SELECT`, `SHOW`, `VALUES`, `TABLE`, `DESCRIBE` or `DESC` and contains none of the words `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `INTO`, `CREATE`, `ALTER`, `DROP`, `TRUNCATE`, `GRANT`, `REVOKE`, `CALL`, `DO`, `EXEC`, `EXECUTE`, `NEXTVAL` or `SETVAL`, not even inside a string. Functions it calls are trusted not to write. MongoDB uses the list of reads it allows on a read-only connection, and Redis the server's own command flags.
- In a session, when the session's connection died, the driver reconnects the session and fails that one request with `"The connection to the server was lost and has been reopened. This tab's transaction, temporary tables and session settings are gone. Run the statement again."` It never runs the statement again by itself. The session's next statement runs on the new connection.
- `fetch` never runs again, since a kept result lives on the server and a new connection doesn't have it. When a result kept on a session's connection loses that connection, as on PostgreSQL, CockroachDB, MySQL, MariaDB and Microsoft SQL Server, `fetch` fails with the session message above, and the session's next statement runs on a new connection. Any other kept result that loses its connection fails with `"This result is closed. Run the statement again."`
- When reconnecting fails as well, a read returns the reconnect's error, a session request fails with `"The connection to the server was lost and couldn't be reopened: …"`, and a write with `"The connection to the server was lost and couldn't be reopened (…); the change may or may not have been saved."` The next request tries again.
- `import` keeps its own way of reporting rows that may have stayed, such as `{ "inserted": null, "error": … }` for a connection lost while committing.

MySQL and MariaDB also count a connection the server closed for inactivity, killed, or lost to a shutdown as lost. PostgreSQL and CockroachDB count a fatal error, an administrator shutdown and a connection exception the same way.

ClickHouse and Turso keep a session's state on the server rather than in a connection, so a session survives a dropped connection while nothing is running. When a request in flight is cut off, its reply is lost and with it the session's outcome or Hrana baton, so the session rule applies and the next statement starts a new server session. ClickHouse checks that the server still has the session, so a session lost to a server restart, or expired after an hour without a request, fails with the session message too. A ClickHouse read that runs again replaces the abandoned run of the same `query_id`.

Redis replaces a connection that dropped or didn't answer within 30 seconds; a command that timed out counts as a lost connection.

MongoDB's client library reconnects by itself and retries a read once; a write that lost its connection fails with the message above. A connection that died silently is noticed by its server monitor, within about 25 seconds.

Oracle Database's client library exposes no socket to configure, so the driver runs each connection through a relay inside the driver process, which owns the real socket, its TCP keepalive and its TLS. The client reaches the relay on `127.0.0.1` and must name a random token in its connect descriptor to be let through. An idle connection is checked with a ping. A kept result lives in an open cursor on its connection.

Amazon DynamoDB's SDK retries reads and transactions, which carry an idempotency token, by itself. Other PartiQL writes are sent once.

Elasticsearch and OpenSearch talk HTTP, so like ClickHouse they open new connections after an idle spell. A request counts as a read when `read_only` would allow it, see `connect`, so only those run again after a lost connection.

SQLite and DuckDB have no connection to lose.

## Methods

### `ping`

```json
{ "name": "recordcrate-drivers", "version": "0.1.0", "protocol": 11 }
```

### `describe`

What the driver can connect to.

```json
{
  "engines": [
    {
      "id": "postgres",
      "name": "PostgreSQL",
      "category": "relational",
      "connection": "network",
      "default_port": 5432,
      "tls": true,
      "schemas": true,
      "dialect": "postgres",
      "types": ["bigint", "boolean", "text", "…"],
      "features": ["browse", "sort", "execute", "fetch", "cancel", "sessions", "apply", "structure", "alter", "rename_table", "copy_table", "definition", "comments", "graph", "explain", "analyze", "import", "import_transaction", "script_transaction"]
    }
  ]
}
```

- `category` groups the engine in the app's engine lists: `relational`, `analytical`, `document` or `key_value`. Anything else, or none, shows under Other.
- `connection` is `"network"` (host, port, user, password, database), `"file"` (path) or `"fields"` (the engine's own `fields`).
- `fields` is present only with `"connection": "fields"`. It lists what the connection sheet asks for instead of host, port, user and password:

```json
{ "id": "api_token", "label": "API Token", "kind": "secret", "placeholder": "…", "required": true, "default": null }
```

  - `id` is the key in `connect.fields`, in snake case. A field with the id `database` is the connection's database instead: its value goes in `connect.database`, not `fields`. An engine without one, like DynamoDB, has no database to pick when connecting.
  - `kind` is `"text"` or `"secret"`. Secret values are kept in the Keychain and only ever sent in `connect`.
  - `required` fields must be filled before the app connects. `default` pre-fills a new connection, or is null.
- `tls` says whether the SSL tab applies.
- `schemas` says whether a database contains schemas. Without them, objects sit directly under the database.
- `types` lists the engine's common column types, offered when creating a table. `structure` adds the database's own types for existing tables.
- `dialect` names the language the query editor speaks, which picks its highlighting, statement splitting and quoting: `postgres`, `mysql`, `sqlite`, `tsql`, `clickhouse`, `redis`, `mongo`, `partiql`, `oracle` or `console`, the Kibana Dev Tools console's requests.
- `features` lists what the engine supports, and the app shows only those parts:

| Feature | Meaning |
|---|---|
| `browse` | Tables or keys can be browsed page by page |
| `sort` | Browsed rows can be sorted by a column; without it, `browse` takes no `sort` |
| `execute` | The query editor can run statements |
| `fetch` | `execute` can keep a result open for `fetch` to page through |
| `cancel` | A running statement can be cancelled |
| `sessions` | Query tabs get their own server sessions |
| `apply` | Rows can be edited and saved |
| `structure` | The Structure tab can show a table |
| `alter` | The Structure tab can change a table |
| `rename_table` | `alter` takes `rename_table` |
| `copy_table` | `alter` takes `copy_table` |
| `definition` | `definition` can show an object's DDL |
| `comments` | Tables and columns take comments |
| `graph` | The relationship graph is available |
| `explain` | A statement's plan can be shown without running it |
| `analyze` | A plan can be shown with what happened when the statement ran |
| `import` | Rows can be inserted in bulk |
| `import_transaction` | Several imports can share one transaction |
| `script_transaction` | A transaction around `execute` calls undoes everything in it, table changes included |
| `keys` | The database is a key-value store browsed as a whole, without tables |

### `connect`

Opens the connection. Must succeed before any method below; until then they fail with `"Not connected"`. Calling it again replaces the connection.

```json
{
  "engine": "postgres",
  "host": "localhost",
  "port": 5432,
  "user": "postgres",
  "password": "secret",
  "database": "omnivault",
  "path": null,
  "tls": { "mode": "require", "ca_file": null, "cert_file": null, "key_file": null, "server_name": null },
  "options": {},
  "fields": null,
  "read_only": false
}
```

Fields an engine doesn't use are ignored. `tls` may be omitted, which means `disable`.

`fields` maps the `id`s of an engine's declared fields to their values, secrets included, and may be omitted. Only engines with `"connection": "fields"` read it. Cloudflare D1 takes `account_id` and `api_token`, a token with D1 Read permission, or D1 Edit to change anything.

Turso takes `url` and `auth_token`, a database token. `libsql://` and `wss://` URLs are reached over `https://`, `ws://` over `http://`, and `https://` and `http://` as they are, which also reaches a self-hosted libSQL server. A query string, such as `?authToken=…`, is ignored.

Amazon DynamoDB takes `region`, `endpoint`, `profile`, `access_key_id` and `secret_access_key`, all optional, and ignores `database`. `endpoint` points the client at DynamoDB Local or another compatible server instead of AWS. Credentials come from the access key ID and secret access key when both are given (one without the other is an error), otherwise from `profile`, otherwise from the default chain: environment, shared config and SSO, then the instance or container role. `region` falls back to the profile's region, then `us-east-1`.

`options` holds engine-specific settings taken from a connection URL's query string, and may be omitted. MongoDB reads `"srv": "true"` for a `mongodb+srv://` address, whose hosts come from DNS SRV records and which takes no port, and passes every other option (`authSource`, `replicaSet`, …) on as a URI option. Its `host` may also list several seeds, `a:27017,b:27017`. Credentials authenticate against `admin` unless `authSource` names another database.

`read_only: true` makes the driver refuse every write, enforced as close to the server as the engine allows, so it holds for query tabs too. `apply` and `import` fail with `"This connection is read-only"`.

Microsoft SQL Server has no read-only session. There `read_only` refuses `apply`, `import` and `alter`, rejects `COMMIT` and `ROLLBACK`, and runs each `execute` inside a transaction that is always rolled back, failing if a statement ended that transaction early. Dynamic SQL, procedures and non-transactional commands can still write, so on Microsoft SQL Server it is a safeguard, not a guarantee.

Oracle Database takes the service name, such as `FREEPDB1`, as `database`, and reaches only that one database. On Oracle Database 23ai and later `read_only` runs `ALTER SESSION SET READ_ONLY = TRUE` on every connection, which the server enforces for DML, DDL and dynamic SQL alike; the driver also refuses `apply`, `import`, `alter` and any statement that names `READ_ONLY`, and after every `execute` and `explain` rolls back and sets `READ_ONLY` again. A PL/SQL block that builds the statement turning it off can still write within that block, so it is a strong safeguard, not a guarantee. Older servers have no read-only session, so there `execute` runs only statements that are provably read-only.

Cloudflare D1 allows no `PRAGMA query_only`. There `read_only` refuses `apply`, `import` and `alter`, and `execute` runs a statement only when SQLite's own plan for it, from `EXPLAIN`, opens no write transaction. It takes one statement at a time, so `SELECT 1; DELETE …` is refused whole.

Amazon DynamoDB has no read-only session. There `read_only` refuses `apply`, `import` and `alter`, and `execute` runs only `SELECT` statements; a script with anything else is refused whole.

DuckDB opens the file with DuckDB's read-only access mode, so DuckDB itself refuses every write, query tabs included, and `apply`, `import` and `alter` fail with the message above. `COPY … TO` can still write other files.

Turso refuses `apply`, `import` and `alter` when read-only, and sends `PRAGMA query_only = 1` ahead of every `execute` in the same request, turning it off again after. If the server doesn't honour the pragma, which `connect` checks, it falls back to Cloudflare D1's check of the statement's plan. libsql-server, the self-hosted server, refuses the pragma, so it always gets the plan check.

MongoDB has no read-only session either. There `read_only` refuses `apply`, `import` and `alter`, and `execute` runs only reads: `find`, `findOne`, `countDocuments`, `distinct`, `aggregate` without `$out` or `$merge`, `getCollectionNames`, `show`, and `runCommand` with a command known to only read, such as `ping`, `hello`, `dbStats`, `collStats`, `listIndexes` or `explain`.

Elasticsearch and OpenSearch have no read-only session either. There `read_only` refuses `apply`, `import` and `alter`, and `execute` runs only `GET` and `HEAD` requests and a `POST` whose path ends in `_search`, `_count`, `_msearch`, `_mget` or `_sql`, such as `POST /logs/_search` or `POST /_plugins/_sql`. No `GET` writes, though a search still runs any script it holds, so it is a safeguard; a user or API key with only read privileges is the guarantee.

TLS modes:

| Mode | Behaviour |
|---|---|
| `disable` | No TLS |
| `prefer` | TLS if the server offers it, otherwise plain |
| `require` | TLS, certificate not checked |
| `verify-ca` | TLS, certificate must chain to `ca_file` when given, otherwise to the system roots |
| `verify-full` | As `verify-ca`, and the certificate must match `host` |

`server_name`, when set, replaces `host` for the certificate check and for SNI. The app sets it to the real database host when it connects through an SSH tunnel, where `host` is `127.0.0.1`. Engines that can't do this return an error for `verify-full` with a `server_name` instead of silently checking the wrong name.

Microsoft SQL Server can't check a certificate's chain without also checking its name, so its `verify-ca` behaves like `verify-full`. Its `disable` turns encryption off entirely, which only works when the server allows it.

MongoDB's `verify-ca` behaves like `verify-full` for the same reason, so through an SSH tunnel it offers only `require`. Without a `ca_file` it checks against the Mozilla roots rather than the system's, and it needs the client certificate and key in one PEM file, given as both `cert_file` and `key_file`.

Oracle Database has no in-band TLS negotiation: TLS is a TCPS listener on its own port, often 2484. `prefer` tries a TLS handshake and connects without TLS when it fails.

Result:

```json
{ "server": "PostgreSQL 18.6", "database": "omnivault", "import_limit": null }
```

`database` is the database the connection landed on, which becomes the current one in the app.

Amazon DynamoDB reports its server as `Amazon DynamoDB` and lands on a database named after the region, its only one. Its tables are the objects. Errors are DynamoDB's own messages; a request that can't reach the endpoint says why, e.g. `dispatch failure: io error: … dns error: …`.

Turso talks to the database over libSQL's HTTP protocol, Hrana 3 (`POST /v3/pipeline`), with the token as a bearer token. Its one database is named after the first label of the URL's host, such as `shop-acme` for `libsql://shop-acme.turso.io`, and its server is `Turso (SQLite 3.45.1)`. Errors are libSQL's own messages, without their `SQLite error:` or `SQL string could not be parsed:` prefix or offset suffix.

DuckDB opens the file at `path`, which must exist; a missing one fails with `"No such file: …"` instead of being created. A file another process has open for writing can't be opened, by DuckDB's own lock. The server is `DuckDB 2.0.1`, and the connection lands on the file's own database, named after the file without its extension, such as `shop` for `shop.duckdb`. Parquet and JSON support is built in; other extensions DuckDB loads by itself, which may download them.

Oracle Database reports its server as `Oracle Database 23.26.4.0.0` and lands on its container, as `SYS_CONTEXT('USERENV', 'CON_NAME')` names it, such as `FREEPDB1`. Errors are the server's own, such as `ORA-00942: table or view "APP"."ITEMS" does not exist`.

Elasticsearch and OpenSearch share one driver, which tells them apart by `version.distribution` in `GET /`, whichever of the two `engine` names. The server is `Elasticsearch 8.19.10` or `OpenSearch 2.19.1`, and the connection lands on its one database, named after `cluster_name`. `host` and `port`, 9200 by default, are reached over `https` unless the TLS mode is `disable`; `prefer` falls back to `http` when the `https` connection fails. A `user` sends basic authentication with `password`; an empty `user` with a `password` sends the password as an API key, `Authorization: ApiKey <password>`, in the encoded form Elasticsearch and OpenSearch hand out. Errors are the server's own, written as the root cause's type and reason, such as `index_not_found_exception: no such index [logs]`.

Cloudflare D1 talks to the Cloudflare API over HTTPS. Its databases are the account's D1 databases, named as in the dashboard. Without a database in `connect` it lands on the first by name, and it fails when the account has none. Cloudflare's own error messages are passed on, without SQLite's result code suffix. A request that Cloudflare rate limits is retried once, after the wait Cloudflare asks for, up to 10 seconds.

### `databases`

```json
[{ "name": "omnivault" }, { "name": "shop" }]
```

DuckDB lists the databases attached to it, without `system` and `temp`, so an `ATTACH` in a query tab adds one. Its schemas are each database's own, such as `main`.

MongoDB leaves out `admin`, `config` and `local`, except for the connection's own database, and lists only that one when the user may not list databases. Without a database in `connect` it lands on the first other database, or `test`.

Elasticsearch and OpenSearch list their indices as tables and their aliases and data streams as views, leaving out names that start with `.`, which are system indices and data streams' backing indices, and closed indices.

Switching database never needs a new process. Every method below names its database, and the driver keeps whatever server connections that requires.

### `schemas`

Params `{ "database": "omnivault" }`. Only called when the engine has `"schemas": true`.

```json
[{ "name": "auth" }, { "name": "public" }]
```

System schemas are left out.

Oracle Database lists the users that own objects, leaving out those Oracle maintains, and always the login user, which comes first so the app opens it.

### `objects`

Params `{ "database": "omnivault", "schema": "public" }`; `schema` is null for engines without schemas.

```json
[
  { "name": "account", "kind": "table" },
  { "name": "active_sessions", "kind": "view" },
  { "name": "daily_totals", "kind": "materialized_view" },
  { "name": "add", "kind": "function", "signature": "integer, integer" },
  { "name": "add", "kind": "function", "signature": "integer, text" },
  { "name": "archive", "kind": "procedure", "signature": "integer" },
  { "name": "invoice_number", "kind": "sequence" },
  { "name": "mood", "kind": "type" }
]
```

- `kind` is `"table"`, `"view"`, `"materialized_view"`, `"function"`, `"procedure"`, `"sequence"` or `"type"`. Only tables, views and materialized views can be browsed; every kind can be passed to `definition`.
- `signature` is present on functions and procedures: their argument list as the engine prints it, `""` for none. Overloads share a name, so the name and signature together pick one. Other kinds leave it out.
- Objects come as tables, views and materialized views, then functions, procedures, sequences and types, each group by name.
- Key-value engines return an empty list and are browsed at the database level.

What each engine lists besides tables and views:

| Engine | Materialized views | Functions and procedures | Sequences | Types |
|---|---|---|---|---|
| PostgreSQL | yes | `pg_proc` functions and procedures, without aggregates, window functions or anything an extension owns; `signature` is `oidvectortypes`, e.g. `integer, text` | yes, without those an identity column owns; a `serial` column's sequence is listed | enums, domains and composite types that don't back a table, without extension types |
| CockroachDB | yes | as PostgreSQL, with CockroachDB's type names, e.g. `int4, string` | as PostgreSQL | enums and composite types |
| YugabyteDB | as PostgreSQL | as PostgreSQL | as PostgreSQL | as PostgreSQL |
| MySQL | – | `information_schema.ROUTINES`; `signature` lists each parameter's type, with `OUT` or `INOUT` before those that aren't `IN`, e.g. `int, OUT int` | – | – |
| MariaDB | – | as MySQL, e.g. `int(11), OUT int(11)` | yes | – |
| Microsoft SQL Server | – | scalar, inline and table-valued functions and procedures; `signature` lists each parameter's type, with `OUTPUT` after output parameters, e.g. `int, decimal(10,2) OUTPUT` | yes | alias and table types |
| DuckDB | – | scalar and table macros, with their parameter names as `signature`, e.g. `w, h`; overloads share a name | yes | types made with `CREATE TYPE` |
| Oracle Database | yes | standalone functions and procedures; `signature` lists each argument's type, with `OUT` or `IN OUT` before those that aren't `IN`, e.g. `NUMBER, IN OUT VARCHAR2`. A package is listed as a procedure whose `signature` is `package`, since no kind fits it | yes, without those an identity column owns | object and collection types |
| ClickHouse | yes | SQL user-defined functions, with the lambda's parameters as `signature`, e.g. `a, b`. They belong to the server rather than a database, so every database lists them | – | – |

Dictionaries in ClickHouse stay `table`, since they are read like tables. Oracle Database leaves out synonyms, since no kind fits them, and lists a materialized view's container table only as the materialized view. SQLite, Cloudflare D1, Turso, MongoDB, Elasticsearch, OpenSearch, Redis and Amazon DynamoDB list nothing new.

### `browse`

One page of rows from a table, a view, or a key-value database.

```json
{
  "database": "omnivault",
  "schema": "public",
  "object": "file_urls",
  "sort": [{ "column": "created_at", "descending": true }],
  "filter": null,
  "limit": 50,
  "page": null
}
```

- `object` is null for key-value engines, which browse the whole database.
- `filter` is a key pattern for key-value engines (`sessions:*`). For other engines it is a SQL boolean expression applied as the `WHERE` clause, such as `download AND created_at > now() - interval '1 day'`. It is the user's own SQL and runs as written; the driver only makes sure it can't end the statement and start another. For the `mongo` dialect it is a query document written the way mongosh accepts it: unquoted keys, single or double quotes, trailing commas, `ObjectId("…")`, `ISODate("…")`, `new Date(…)`, `NumberLong`, `NumberInt`, `NumberDecimal`, `/regex/flags`, `true`, `false` and `null`, such as `{ age: { $gt: 30 }, name: /^a/i }`. For the `console` dialect it is a query: a JSON object is query DSL, such as `{"term": {"status": "active"}}`, optionally wrapped in `{"query": …}`, and anything else is a Lucene `query_string`, such as `status:active AND age:>30`.
- `page` is null for the first page, then the `next_page` of the previous result. It is opaque to the app.
- `sort` columns must be columns of the object; anything else is an error. MongoDB sorts by any field, adding `_id` last so pages stay stable. Engines without the `sort` feature take only an empty `sort`.

Result:

```json
{
  "columns": [
    { "name": "id", "type": "text", "kind": "text" },
    { "name": "created_at", "type": "timestamp without time zone", "kind": "timestamp" }
  ],
  "rows": [["fu_6s9k9q0", "2026-11-10 10:00:12"]],
  "next_page": "50",
  "total": { "count": 1204, "exact": true }
}
```

- `type` is the engine's own type name, shown as is.
- `kind` is one of `text`, `integer`, `float`, `decimal`, `boolean`, `date`, `time`, `timestamp`, `json`, `bytes`, `uuid`, `other`. The app picks alignment and editors from it.
- A cell is a string or null. Values are rendered the way the engine prints them, with two fixed rules: booleans are `"true"` / `"false"`, and bytes are lowercase hex prefixed with `\x`.
- `next_page` is null on the last page.
- `total` is null when counting would be expensive; `exact: false` marks an estimate.

Table columns in a `browse` result also carry what editing needs. Query results from `execute` don't.

```json
{
  "name": "owner_id",
  "type": "integer",
  "kind": "integer",
  "nullable": false,
  "default": "nextval('file_urls_id_seq'::regclass)",
  "values": null,
  "references": { "schema": "public", "table": "account", "column": "id" }
}
```

- `nullable` is whether the column accepts NULL.
- `default` is the default expression as the engine prints it, or null.
- `values` lists the allowed values of an enum type, or null.
- `references` names the column a single-column foreign key points to, or null.

The result also has `"primary_key": ["id"]`, the primary key's columns in order, or an empty list when the object has none or is a view.

An Amazon DynamoDB page runs `SELECT * FROM "table"`, with `WHERE` and the filter when one is given, as a PartiQL statement whose `Limit` is `limit`. DynamoDB applies the limit before the filter, so a page can be short or empty while `next_page`, DynamoDB's `NextToken`, is still set. The columns are the partition key, the sort key, then every other attribute in the order it first appears on the page, alphabetical within an item; a missing attribute is null. `type` lists the DynamoDB types seen on the page, such as `S | N`, or the declared type of a key with no items yet. Cells are:

- `S` as is, `N` as DynamoDB's exact number text (kind `decimal`), `BOOL` as `true` or `false`, and `NULL` as null.
- `B` as base64 (kind `text`).
- `M` and `L` as JSON (kind `json`), with numbers written exactly, binary as base64 strings and sets as arrays. `SS`, `NS` and `BS` are JSON arrays (kind `json`).

`primary_key` is the key schema. `total` is DescribeTable's `ItemCount`, which DynamoDB updates about every six hours, so `exact` is false; with a filter it is null.

DuckDB renders a cell the way its own cast to `VARCHAR` does: lists as `[1, 2, NULL]`, structs as `{'a': 1, 'b c': x y}`, maps as `{k=1}`, a union as its member's value, intervals as `1 year 2 months 3 days 04:05:06.789`, `TIMESTAMP WITH TIME ZONE` in UTC with `+00`, and `HUGEINT`, `UHUGEINT`, `DECIMAL` and `BIGNUM` in full. Strings inside a list, struct or map are quoted only when they need it. `TIME WITH TIME ZONE` shows the time without its offset, which DuckDB doesn't hand over. An `ENUM` column's labels are its `values`.

An Oracle Database page runs `SELECT … OFFSET … ROWS FETCH NEXT … ROWS ONLY`. The driver renders cells from the values the client receives: `NUMBER` exactly, `DATE` as `2026-11-10 10:00:12`, `TIMESTAMP` with as many fractional digits as its scale, `INTERVAL DAY TO SECOND` as `+02 03:04:05.500`, `INTERVAL YEAR TO MONTH` as `+02-03`, `BINARY_FLOAT` and `BINARY_DOUBLE` in their shortest exact form (with `Inf`, `-Inf` and `Nan` as Oracle prints them), `VECTOR` as `[1,2,3.5]`, and `CLOB` and `BLOB` whole. Browse asks the server for `TIMESTAMP WITH TIME ZONE` and `WITH LOCAL TIME ZONE` columns as text, such as `2026-11-10 10:00:12.500 EUROPE/PARIS`, and for `JSON` columns as serialized JSON, so the zone and the key order survive. A table without a primary key, other than an index-organized one, gets the pseudocolumns `ROWID` and `ORA_ROWSCN` as its last columns and as its `primary_key`.

A MongoDB page's rows are its documents. The columns are `_id`, then every top-level field in the order it first appears on the page, and a missing field is null. `type` lists the BSON types seen on the page, such as `int | double`, and `kind` follows from them: mixed numbers share a numeric kind, and any object or array makes the column `json`. Scalars are text (an ObjectId as hex, a date as `2026-11-10 10:00:12.500+00:00`); objects and arrays are relaxed Extended JSON. `_id` is the primary key, with the default `ObjectId()`.

An Elasticsearch or OpenSearch page runs `_search` with `track_total_hits`, so `total` is exact. The columns are `_id`, then the mapping's fields in its order, with an object's fields flattened into dotted paths such as `address.city`, then any top-level `_source` field the mapping doesn't cover, typed `unmapped`, in the order it first appears on the page. `nested`, `flattened`, `geo_point` and the like stay one column of kind `json`. `type` is the mapping type; `alias` fields and runtime fields aren't in `_source` and are left out. A cell is the `_source` value as JSON, a string as is, an array or object as compact JSON, and a path into an array of objects collects its values into an array. `_id` is the primary key, with the default `generated`; aliases and data streams have none. A text field sorts by its first `keyword` sub-field, and one without is an error. Pages within `index.max_result_window`, 10,000 by default, use `from` and `size` and read the index as it is now. Past it, the driver opens a point in time (`_pit` on Elasticsearch, `_search/point_in_time` on OpenSearch) kept alive for 5 minutes from its last use and pages with `search_after` and a `_shard_doc` tiebreaker, after the user's sort or `_score`; those pages read the index as it was when the point in time opened, and a page whose point in time expired fails and asks to go back to the first page. A page never holds more than `index.max_result_window` documents, which only matters when that is below `limit`.

### `apply`

Saves edited rows in one transaction. Either every change lands or none do.

```json
{
  "database": "omnivault",
  "schema": "public",
  "object": "file_urls",
  "preview": false,
  "changes": [
    { "op": "update", "match": { "id": "fu_1" }, "values": { "download": "true", "expires_at": null }, "defaults": [] },
    { "op": "insert", "match": null, "values": { "id": "fu_9", "file_key": "a.pdf" }, "defaults": ["created_at"] },
    { "op": "delete", "match": { "id": "fu_2" }, "values": {}, "defaults": [] }
  ]
}
```

- `match` identifies the row: its primary key values, or every column's value when there is no primary key. A null in `match` means the column `IS NULL`.
- `values` maps columns to new values, written as text the same way cells are read (`"true"`, `\x` hex for bytes). Null sets NULL.
- `defaults` lists columns to set to their default.
- An update or delete must hit exactly one row. If one hits none or several, everything rolls back and the error names the change, e.g. `"Change 3 matched 2 rows"`.
- Values are always sent to the server as parameters, never pasted into SQL.

Cloudflare D1 has no `BEGIN`, so it sends the changes as one batch, which D1 runs as a transaction. After each update and delete comes a check that fails the batch unless it hit exactly one row. Other errors can't say which change failed.

DuckDB runs the changes in one transaction, each value cast to its column's type, as in `CAST($1 AS DECIMAL(10,2))`. A table without a primary key matches on every column, so one of several identical rows can't be changed alone. DuckDB checks foreign keys eagerly, so an update to any column of a row that another table references fails.

Turso sends the changes as one Hrana batch between `BEGIN IMMEDIATE` and `COMMIT`, each step running only if the one before it succeeded and a `ROLLBACK` if any failed, with D1's check after each update and delete. Its step errors say which change failed, e.g. `"Change 2: UNIQUE constraint failed: books.id"`.

Oracle Database binds every value as text, which the server converts with the session's formats (`YYYY-MM-DD HH24:MI:SS` for `DATE`, `YYYY-MM-DD HH24:MI:SS.FF` for `TIMESTAMP`, and `… TZR` with a zone), except `RAW` and `BLOB` values, bound as bytes, and `BOOLEAN` values, bound as booleans. A row matched by `ROWID` is also matched by `ORA_ROWSCN`, the commit number of the row's block, because a `ROWID` can change, or come to name another row, when a table is moved, shrunk or flashed back, a partition key is updated, or a deleted row's slot is reused. An update or delete whose row changed since it was read, or shares a block with one that did, matches nothing and fails with `"Change 2 matched no row: it was changed, moved or deleted since it was read. Refresh and try again."`. `ROWID` and `ORA_ROWSCN` can't be changed and are left out of an insert.

Result: `{ "statements": ["UPDATE …", "INSERT …", "DELETE …"], "affected": 3 }`. With `"preview": true`, nothing runs, `affected` is null, and `statements` shows the SQL with the values written in as literals so the user can read what will happen.

MongoDB turns each change into one operation on the document whose `_id` is in `match`: `updateOne` with `$set` for an update, where null sets the field to null, `insertOne` for an insert, and `deleteOne` for a delete. A value is read as the BSON type the field already has in that document, or else the type it has in a sample of the collection, so an edited int stays an int and an edited object or array is read as JSON, Extended JSON or a mongosh literal. A field of unknown type is read as a mongosh literal when it is one, and as a string otherwise. `defaults` may only hold `_id` on an insert, which lets the server make a new ObjectId. `statements` are mongosh calls such as `db.users.updateOne({ _id: ObjectId("…") }, { $set: { name: "Ada" } })`. On a replica set or sharded cluster every change runs in one transaction; a standalone server has no transactions, so the changes run in order and an error also says what already applied, e.g. `"Change 3: … (changes 1, 2 already applied)"`.

Amazon DynamoDB turns each change into one PartiQL statement with its values as parameters: `UPDATE "table" SET "a" = ? … REMOVE "b" WHERE <full key>` for an update, where null removes the attribute, `INSERT INTO "table" VALUE {'a': ?, …}` for an insert, which leaves out null values and fails when the key exists, and `DELETE FROM "table" WHERE <full key>` for a delete. Key attributes can't be changed in place, and nothing has a default. A value keeps the type the attribute already has in that item, or else the declared type of a key or the type seen in a sample of about 100 items, and is a string when none is known: `N` must be a number, `BOOL` `true` or `false`, `B` base64, `M` a JSON object and `L` a JSON array, and `SS`, `NS` and `BS` a non-empty JSON array of strings, numbers or base64 strings. Inside `M` and `L`, JSON objects, arrays, strings, numbers, booleans and null become `M`, `L`, `S`, `N`, `BOOL` and `NULL`, with numbers kept exactly as written. An update or delete first reads the item, failing if it doesn't exist, since DynamoDB deletes a missing item without an error. The statements run with `ExecuteTransaction`, so they land together; a transaction holds at most 100, so more changes run as several, and an error then also says what already applied, e.g. `"Change 101: … (changes 1–100 already applied)"`. `statements` show the PartiQL with the values written in, sets as `<<…>>`.

Elasticsearch and OpenSearch send every change in one `_bulk` request with `refresh=wait_for`, so the changes are searchable when it returns: `create` with the `_id` for an insert that gives one, `index` without one for an insert whose `_id` is in `defaults`, which lets the server make one, `update` with a partial `doc` for an update, and `delete`. A dotted column becomes nested objects, and a partial update merges into the existing ones. A value is read as its field's mapping type: numbers and booleans when they parse, JSON for object-like types, a JSON array for any field when the text is one, and a string otherwise; an unmapped field becomes a number, boolean, object or array when the text is one in JSON. `_id` can't be changed, and only `_id` has a default. `_bulk` has no transactions and runs every item, so an error lists each failed change and what applied, e.g. `"Change 2: matched no document (changes 1, 3 applied)"`. Aliases and data streams can't be edited. `statements` is the `_bulk` request in console syntax.

Key-value browse returns the columns `key`, `type`, `ttl` (seconds, null when the key never expires) and `value` (a short preview).

Key-value databases are named `db0`, `db1`, and so on. Keys can't be sorted, so key-value engines leave out the `sort` feature.

A key-value page can hold more than `limit` keys, or none while `next_page` is still set. Keys come back from the server in batches, and splitting a batch would skip keys whenever the keyspace changes between pages. A key can also appear on two pages.

### `execute`

Runs one statement. The app splits scripts into statements and sends them one at a time, so a driver never has to.

```json
{
  "database": "omnivault",
  "session": "5E0B7C1A-…",
  "query_id": "9F2D…",
  "statement": "SELECT * FROM file_urls WHERE download",
  "limit": 1000,
  "keep": true
}
```

- `session` keeps server-side state (transactions, temp tables, `SET`) apart between query tabs. Statements with the same `session` and `database` run on the same server connection, one at a time, in the order they arrive. A null `session` uses the connection that `browse` uses.
- `query_id` names this run for `cancel`.
- At most `limit` rows come back, from 1 to 100,000; the driver discards the rest instead of buffering it.
- `keep` may be omitted and means false. With `keep: true` on an engine with the `fetch` feature, a result with more than `limit` rows stays open under `query_id`, so `fetch` can read the rest without running the statement again. See `fetch` for how long it stays open.
- For key-value engines, `statement` is one command line, such as `HGETALL user:1`. Arguments are split on spaces, with single or double quotes around arguments that contain them.
- For the `mongo` dialect, `statement` is one mongosh statement: `db.<collection>.find(filter, projection)` with optional `.sort()`, `.limit()` and `.skip()`, `findOne`, `aggregate([…])`, `countDocuments`, `distinct`, `insertOne`, `insertMany`, `updateOne`, `updateMany`, `replaceOne` (each with an optional `{ upsert: true }`), `deleteOne`, `deleteMany`, `createIndex`, `dropIndex` and `drop()`, or `db.aggregate([…])`, `db.runCommand({…})`, `db.getCollectionNames()`, `show collections` and `show dbs`. `db.getCollection("name")` reaches any collection. Arguments are written as in `browse` filters. Anything else is an error that lists what is supported.
- For the `console` dialect, `statement` is one request as the Kibana Dev Tools console writes it: a line with the method (`GET`, `POST`, `PUT`, `DELETE`, `HEAD` or `PATCH`, in any case) and the path, with or without a leading `/` and with an optional query string, then an optional JSON body over any number of lines. Paths ending in `_bulk` or `_msearch` take several JSON documents and are sent as NDJSON. Lines starting with `#` or `//` are comments, and `"""…"""` is a string that may span lines, as in the console. A `_cat` request without a `format` gets `format=json`, so it comes back as a table.

Result:

```json
{
  "columns": [{ "name": "id", "type": "text", "kind": "text" }],
  "rows": [["fu_6s9k9q0"]],
  "affected": null,
  "truncated": false,
  "more": false
}
```

- `columns` and `rows` follow the same rules as `browse`. A statement that returns no rows has empty `columns`.
- `affected` is the number of rows changed, or null when the statement doesn't report one.
- `truncated` is true when there were more than `limit` rows.
- `more` is true when the driver kept the rest of the result for `fetch`, and is always present. It is false without `keep`, when every row fit in `limit`, and when the engine can't hold this result.

Turso runs one statement per `execute`; a string holding several is refused with libSQL's own error. A column's `type` is its declared type, or, for an expression, the storage class of its values as for Cloudflare D1. Integers arrive as text, so they stay exact. A `session` is a Hrana stream, which keeps transactions and settings between statements. libsql-server refuses temporary tables. Turso closes a stream after 10 seconds without a request: the next statement then runs on a new stream, unless the old one had a transaction open, which Turso has rolled back; that statement fails with `"Turso closed this session after it sat idle, rolling back its transaction"` and the one after starts afresh.

DuckDB runs `statement` as given, so it may hold several statements; the result is the last one's. A `session` is a connection of its own to the same database, with its own transaction, temporary tables, settings and `USE`. Before each statement the driver runs `USE` when the connection's current database isn't `database`. A column's `type` is DuckDB's type name, but an `ENUM` in a query result is just `ENUM`. `affected` is reported for `INSERT`, `UPDATE`, `DELETE` and `MERGE`. An error inside a transaction aborts it until `ROLLBACK`, as DuckDB does.

Cloudflare D1 runs `statement` as given, so it may hold several statements; the result is the last one's. Its results carry no declared types, so a column's `type` is the storage class of its values (`INTEGER`, `REAL`, `TEXT` or `BLOB`): `REAL` when any value has a fraction, otherwise that of the first non-null value. D1 sends numbers as JSON, so integers beyond 2^53 lose precision, and a whole `REAL` reads as an integer unless its column is `REAL`.

A key-value reply becomes rows: a list is one row per item in a `value` column, a map is `field` and `value` columns, and anything else is a single row. Nested replies are rendered as JSON text.

Amazon DynamoDB runs `statement` as PartiQL with `ExecuteStatement`. It may hold several statements separated by `;`, which run in order; the result is the last one's. A `SELECT` follows `NextToken` until it has `limit` items or none remain, and `truncated` is true when it stopped with more pages left. Items are flattened as in `browse`, without the key columns first. A statement that returns no items and isn't a `SELECT` returns one row with a `result` column, such as `UPDATE succeeded`; `RETURNING` items come back as rows instead. `affected` is null, since DynamoDB doesn't report one.

Oracle Database runs one statement per `execute`. A trailing `;` is dropped, except after the `END;` of a PL/SQL block or of a `CREATE` of a function, procedure, package, trigger, type, library or Java source, and so is a last line holding only `/`. Statements commit as they run, in a session as outside one, unless the session ran `SET TRANSACTION`; then nothing commits until `COMMIT`, `ROLLBACK` or a DDL statement, which Oracle commits itself. Outside such a transaction a `SELECT … FOR UPDATE` commits at once, so it holds no locks. Creating a PL/SQL unit with compilation errors fails with the errors from `ALL_ERRORS`, e.g. `"P was created with compilation errors:\nPROCEDURE line 1, column 22: PLS-00201: …"`, though the unit exists. Cells are rendered as in `browse`, except that the client converts a value with a time zone to UTC and drops the zone, so it reads `2026-11-10 09:00:12.500 +00:00`, and a `JSON` value's keys come in alphabetical order. The client reads `CLOB` and `BLOB` columns as `LONG` and `LONG RAW`, which the driver reports as `CLOB` and `BLOB`, so a real `LONG` column also reads as `CLOB`.

MongoDB's `find`, `aggregate` and `distinct` return documents flattened as in `browse`. A write returns one row summing it up (`insertedId`, `insertedIds`, `matchedCount`, `modifiedCount` and `upsertedId`, or `deletedCount`) and sets `affected`. `runCommand` returns its reply as one row, and `createIndex` the new index's name.

Elasticsearch and OpenSearch turn the response into rows by its shape: a search's `hits.hits` are rows of `_index` when the hits come from several indices, `_id`, `_score` when any hit has one, and the `_source` flattened into dotted columns, plus any `fields`; a search with no hits but `aggregations` has a row per bucket, with each bucket aggregation's key and `doc_count` and each metric's `value` (or its `value_as_string`, or its parts, such as `stats.max`) as columns, nested bucket aggregations making a row per inner bucket. `_sql` and OpenSearch's `_plugins/_sql` results keep their own columns and types. A found `GET …/_doc/…` and `_mget`'s found documents are rows like hits, `_count` is a `count` column, `_bulk` a row per item with its action, `_id`, status, result and error, and a JSON array, such as a `_cat` table, a row per item. Anything else is one `response` cell of pretty-printed JSON, or of text when the body isn't JSON, and `HEAD` returns its status. A response with an `error` fails with it. `affected` is the number of successful `_bulk` items, 1 for a document created, updated or deleted, or the documents a `_update_by_query`, `_delete_by_query` or `_reindex` changed. Column kinds follow the JSON values seen, and `type` lists their JSON types, such as `long | double`.

### `fetch`

The next rows of a result that `execute` kept.

```json
{ "query_id": "9F2D…", "limit": 1000 }
```

Result:

```json
{ "rows": [["fu_6s9k9q0"]], "more": true }
```

- `rows` continue where the last `execute` or `fetch` of that `query_id` stopped, in order, rendered exactly like the `execute` rows and under its `columns`. At most `limit` come back, from 1 to 100,000.
- `more` is false once the result has run out, and the driver has then released it.
- A `query_id` that isn't kept, or no longer is, fails with `"This result is closed. Run the statement again."`. An error while reading also releases the result. A `fetch` whose connection died fails as described under Lost connections and is never retried.
- Fetches of one result run one at a time, in the order they arrive. A release that arrives during a `fetch`, from `close_result`, `cancel` or anything below, waits for that `fetch` to answer.

The driver releases a kept result, closing its server cursor or stream and freeing the locks and connection it holds:

- when another `execute` or `explain` arrives with the same `session`, before it runs;
- on `end_session` for its session, and on `close_result` or `cancel` with its `query_id`;
- after 10 minutes without a `fetch`;
- whenever the engine can hold only one result per connection and something else needs it, as noted below.

PostgreSQL and CockroachDB keep a result only for a statement with a `session`, since the connection without one also serves `browse`, and keep it on the session's connection. On PostgreSQL, with `keep`, a single statement starting with `SELECT`, `VALUES`, `TABLE` or `WITH` runs through a cursor (`DECLARE`, `FETCH FORWARD`), so the server makes rows only as they are fetched and releasing the result takes one round trip:

- Outside a transaction the driver opens one for the cursor, with `idle_in_transaction_session_timeout` and `transaction_timeout` off inside it, and commits it on release. Nothing else runs on the session in between, since the session's next request releases the result first. An error while fetching rolls it back.
- Inside the user's transaction the cursor is declared under a savepoint and released with `CLOSE`, leaving the transaction as it was. An error while fetching aborts the transaction, as any failed statement does.
- A statement a cursor can't hold, such as one with a data-modifying `WITH`, runs as below instead, with the transaction left as it was.

CockroachDB never uses a cursor here: it ignores both cancel requests and `CANCEL QUERY` while a cursor is fetching, so a kept result there couldn't be stopped. Any other statement, and every kept statement on CockroachDB, keeps its row stream open, and the server waits with the rest of the rows until they are fetched. Releasing a stream works like a result cut off at `limit`: inside a transaction the rest is read to the end so the transaction survives, which takes as long as the rest takes to arrive; otherwise the statement is cancelled. When a string holds several statements, the kept rows end with the statement that was cut off.

MySQL and MariaDB keep the result on the session's connection the same way, again only with a `session`, and release it like a result cut off at `limit`: stopped with `KILL QUERY`, which inside a transaction ends only the statement, not the transaction. Rows already on their way are read and discarded. Inside a transaction, a statement that isn't a single `SELECT`, `SHOW`, `TABLE`, `VALUES` or `WITH` is read to the end instead, since stopping it would undo what it changed. The server drops a client that stops reading for `net_write_timeout`, so the first `keep` on a connection raises the session's `net_write_timeout` to at least 630 seconds, and it stays raised for that connection.

SQLite keeps the statement on its one connection, so any other request, from any tab, releases it first: `browse`, `structure`, another `execute` and the rest. A kept statement holds its read transaction until it is released, which stops other processes from writing to a file in rollback journal mode.

DuckDB keeps the streaming result on the connection that ran it, the session's or, without a session, the one `browse` uses. That connection can do nothing else until the result is released, so the session's next statement releases it first, and a result kept without a session is released by any other request on that connection, such as `browse` or `structure`.

Microsoft SQL Server keeps the result stream on the session's connection, which can do nothing else until the result is released, so only a statement with a `session` is kept. Releasing it works like a result cut off at `limit`: read to the end inside a transaction, otherwise read for up to a second and then cancelled with an attention, which can close the connection. A read-only connection rolls back its transaction once the result is released.

ClickHouse keeps the HTTP response open, with or without a `session`. A ClickHouse session runs one query at a time, so the session's next statement releases the result first. Releasing it closes the response and stops the query with `KILL QUERY … SYNC`. A server that can't buffer the rest may give up on a response nobody has read for longer than its `http_send_timeout`, 30 seconds by default, and `fetch` then fails as for a released result.

Oracle Database keeps a query's cursor open on its connection, with or without a `session`, since a connection holds many open cursors, and `fetch` continues it. A `SELECT … FOR UPDATE` that commits at once isn't kept. Releasing it closes the cursor.

MongoDB keeps the cursor of `find` and `aggregate`, including `db.aggregate`, and `fetch` continues it with `getMore`. The server closes a cursor that sat idle for 10 minutes on its own, after which `fetch` fails as for a released result. Other statements are never kept. Fetched rows use the first page's columns: a field that first appears later is left out.

Amazon DynamoDB keeps the last `SELECT`'s `NextToken` and the items already read past `limit`; `fetch` continues with `ExecuteStatement`. `more` can be true when the remaining pages turn out to be empty, and the next `fetch` then returns no rows and `more: false`. Fetched rows use the first page's columns: an attribute that first appears later is left out. Releasing it only forgets the token.

Cloudflare D1, Turso and Redis can't keep a result, so they leave out `fetch`, ignore `keep` and always report `more: false`.

Elasticsearch and OpenSearch keep the rows of a response already received past `limit`. An `_sql` result with a `cursor`, from `fetch_size`, is read on with the cursor until `limit` is reached, and `fetch` reads on from there; releasing it closes the cursor with `…/_sql/close`.

### `close_result`

Params `{ "query_id": "9F2D…" }`, result `{}`. Releases a kept result. Releasing an unknown or already released one does nothing.

### `explain`

The plan of one statement.

```json
{
  "database": "omnivault",
  "session": "5E0B7C1A-…",
  "query_id": "9F2D…",
  "statement": "SELECT * FROM file_urls WHERE download",
  "analyze": false
}
```

- `session` and `query_id` work as in `execute`, so the plan sees the session's temp tables and settings and `cancel` stops it.
- Without `analyze`, the statement never runs, even on a connection that may write. With it, the statement runs and the plan says what happened. A write really happens, and nothing rolls it back. Engines without the `analyze` feature refuse it.
- On a read-only connection `analyze` refuses a write the same way `execute` does, which on Microsoft SQL Server means running it in a transaction that is always rolled back.
- One statement at a time, except on Microsoft SQL Server, which plans the whole batch.
- A statement that already starts with `EXPLAIN`, `ANALYZE`, `DESCRIBE` or `DESC` is an error, and one the server can't explain fails with the server's message.

Result:

```json
{
  "nodes": [
    {
      "title": "Index Scan",
      "target": "orders o using orders_pkey",
      "details": [{ "label": "Index Cond", "value": "(id = 7)" }],
      "cost": 8.29,
      "rows": 1,
      "actual_rows": 1,
      "time": 0.021,
      "children": []
    }
  ],
  "text": "[ { \"Plan\": … } ]"
}
```

- `nodes` holds one tree for most statements. A node's `children` feed it.
- `title` is the operator and `target` what it works on, or null: a table with its alias, an index, or both.
- `cost` is the estimated cost of the node and everything below it, in the engine's own unit. `rows` is the estimated number of rows.
- `actual_rows` is the number of rows over all loops and `time` the milliseconds spent in the node and below it over all loops. Both are null without `analyze`. In a parallel plan `time` adds up the workers.
- All four numbers are null where the engine doesn't report them.
- `details` are the node's other facts, in order.
- `text` is the plan as the server gave it.

PostgreSQL uses `EXPLAIN (FORMAT JSON)`, with `ANALYZE` and `BUFFERS`. Planning and execution times are details of the root.

CockroachDB uses the text of `EXPLAIN`, which has no costs, and doesn't report a node's inclusive time.

YugabyteDB explains as PostgreSQL. A filter it pushes down to storage shows as `Storage Filter`, without `Rows Removed by Filter`.

MySQL uses `EXPLAIN FORMAT=TREE`. Servers before 8.0.16 and statements that can't be shown as a tree, such as a single-table `DELETE`, fall back to one flat node per row of tabular `EXPLAIN`. Analyzing needs 8.0.18 and a statement MySQL can analyze. MariaDB uses `EXPLAIN FORMAT=JSON` and `ANALYZE FORMAT=JSON`, whose times are per operation rather than inclusive.

SQLite, Cloudflare D1 and Turso use `EXPLAIN QUERY PLAN`, which has no numbers.

DuckDB uses `EXPLAIN (FORMAT JSON)` and `EXPLAIN ANALYZE (FORMAT JSON)`. `rows` is DuckDB's estimated cardinality and `actual_rows` the rows an operator produced. `time` adds up the operators' own timings below a node, and the root carries the query's total time. DuckDB reports no cost. The statement must be a single one, so nothing after a `;` can run.

ClickHouse uses `EXPLAIN json = 1, indexes = 1`, which explains only `SELECT` and has no numbers. Index use is listed in `details`, with the parts and granules selected out of all.

Microsoft SQL Server uses `SET SHOWPLAN_ALL` and `SET STATISTICS PROFILE`, which need the `SHOWPLAN` permission, and reports no times. The driver turns them off again before the connection is used for anything else, or closes it.

Oracle Database uses `EXPLAIN PLAN` and reads `PLAN_TABLE` under a savepoint it then rolls back to, and `text` is `DBMS_XPLAN.DISPLAY`. Analyzing runs the statement with `STATISTICS_LEVEL = ALL`, fetching every row, then reads `V$SQL_PLAN_STATISTICS_ALL` and `DBMS_XPLAN.DISPLAY_CURSOR(…, 'ALLSTATS LAST')`. That needs `SELECT` on `V$SESSION`, `V$SQL_PLAN` and `V$SQL_PLAN_STATISTICS_ALL`, such as through `SELECT_CATALOG_ROLE`; without it, analyzing fails before anything runs. `time` is the last run's elapsed time.

MongoDB uses the `explain` command with `queryPlanner` or `executionStats` verbosity, for `find`, `findOne`, `aggregate`, `countDocuments`, `distinct`, `updateOne`, `updateMany`, `replaceOne`, `deleteOne`, `deleteMany` and `runCommand`. MongoDB runs an analyzed update or delete without applying it. A read-only connection refuses to analyze one all the same.

### `import`

Inserts rows in bulk. The app sends up to 5,000 rows per call.

```json
{
  "database": "omnivault",
  "schema": "public",
  "object": "file_urls",
  "columns": ["id", "file_key"],
  "rows": [["fu_1", "a.pdf"], ["fu_2", null]],
  "transaction": null,
  "finish": null
}
```

- Values are written as text, as in `apply`. Null is NULL, and columns that aren't listed get their default.
- Every row of a call is inserted or none is, up to the `import_limit` of the `connect` result. Null there means however many are sent, and 0 that the database never promises it. Rows go to the server as parameters, many to a statement.
- An unknown column, a column listed twice, no columns, or a row with the wrong number of values is an error.
- An error names the row when it can be known, counting from 1 within the call, e.g. `"Row 37: invalid input syntax for type integer: \"x\""`. SQL databases that can undo a failed statement find the row by retrying parts of it in the same transaction before rolling back.

Result: `{ "inserted": 2 }`. An error response means nothing from the call was inserted. A failure that left rows behind, or may have, is a result instead:

```json
{ "inserted": 100, "error": "Row 111: Duplicate primary key exists in table" }
```

`inserted` is how many rows of the call stayed, or null when nobody can tell, such as when the connection is lost while committing.

With the `import_transaction` feature, several calls can share one transaction:

- `transaction` is an id the app makes up. The first call with a new id opens a transaction on a connection of its own, and later calls with the id add to it, one at a time. Other methods keep their own connections.
- `"finish": "commit"` commits after inserting the call's rows. `"finish": "rollback"` discards everything. `rows` and `columns` may be empty for both. The id is forgotten and its connection closed.
- An error rolls the whole transaction back and forgets the id, so a later call with it starts over. A call that was already waiting fails with `"This import's transaction has already ended"`.
- Rolling back an unknown id does nothing, and committing one inserts just that call's rows.
- A transaction left open ends with the connection or the driver, and nothing is committed.
- Without the feature a non-null `transaction` is an error.

DuckDB inserts many rows to a statement, each value cast to its column's type. A failed statement aborts DuckDB's whole transaction, so to name the row the driver rolls back and replays ever shorter runs of the call's rows in transactions it always rolls back. With a `transaction`, the rows of earlier calls are gone by then and aren't part of the replay. An import transaction is a connection of its own; DuckDB lets other connections write meanwhile and fails whichever commits a conflicting change second.

SQLite can't write through another connection while an import transaction is open; such a write fails as locked after five seconds. Reads go on.

Microsoft SQL Server makes readers of the imported table wait until the transaction ends, unless the database has `READ_COMMITTED_SNAPSHOT` on. Inserting into an identity column fails, as in `apply`.

CockroachDB runs import transactions at low priority, so that readers don't wait for them. Another transaction writing the same rows can abort the import.

MySQL and MariaDB tables whose engine has no transactions, such as MyISAM, keep the rows inserted before an error, which then names a range of rows, and refuse a `transaction`. How many stayed is known only when a single row failed.

Oracle Database inserts the rows as array `INSERT`s of up to 5,000 rows, each behind a savepoint, so a failing one is rolled back to it and halved until the row is found.

ClickHouse sends all rows in one `INSERT`, which is atomic within a partition, so after a failed one nobody can tell what stayed. A null for a column that isn't nullable and an integer out of its type's range are refused, where ClickHouse itself would store something else. Dates are read in any common format. JSON, array, map and tuple columns take JSON.

Cloudflare D1 sends the rows as one batch, as in `apply`, so an error can't name the row.

Turso sends the rows as one Hrana batch between `BEGIN IMMEDIATE` and `COMMIT`, as in `apply`, with as many rows to a statement as 32,766 parameters allow. An error names the row only when its statement held a single row.

MongoDB builds one document per row. A value is read as the type its field has in a sample of the collection. A field of unknown type becomes a number, boolean, object or array when the text is one in JSON, and a string otherwise. Null sets the field to null, except `_id`, which is then generated. A standalone server has no transactions, so the rows before a failing one stay.

Amazon DynamoDB inserts each row as `apply` does, 100 to a transaction, so a row whose key exists fails instead of replacing the item. Values follow MongoDB's rule, with the declared or sampled attribute type, and null leaves the attribute out. A throttled transaction is retried for a while. Transactions before the failing one stay.

Elasticsearch and OpenSearch insert the rows with `_bulk` and `refresh=wait_for`, as `apply` inserts, up to about 10 MB to a request. A row with an `_id` is created and fails when that `_id` exists; one without gets a generated `_id`. `_bulk` keeps the rows that succeed, so an error after the first success is a result naming the first failed row, with how many stayed.

### `cancel`

Params `{ "query_id": "9F2D…" }`, result `{}`. Stops that `execute` or `explain` if it is still running; its response is then the error `"Query cancelled"`. A result kept for `fetch` under that id is released. Cancelling something that already finished does nothing. Engines that can't cancel return an error.

PostgreSQL and CockroachDB cancel with the protocol's cancel request, sent on a new connection that waits up to 5 seconds for the server to close it, since a TCP proxy such as Railway's drops a request whose client hangs up before the proxy has reached the server.

MongoDB tags each statement with the comment `recordcrate:<query_id>`. Cancelling abandons the request and kills the server operation carrying that comment with `killOp`.

Microsoft SQL Server cancels with a TDS attention, after which its client library can't reuse the connection, so the driver closes it and the session's next statement reconnects. The session loses its temporary tables, `SET` options and open transaction. A result cut off at `limit` is read to the end inside a transaction, and otherwise for up to a second before it is cancelled the same way.

DuckDB interrupts the connection running the statement.

Oracle Database's client library can't interrupt a call, so the relay sends the server an interrupt marker on the connection, as SQL*Plus does on Ctrl-C, and the statement fails with ORA-01013, leaving the session and its transaction as they were. Oracle checks for it only while it runs SQL or sends rows; a call waiting on a lock, in `DBMS_SESSION.SLEEP` or the like doesn't notice. If the call still runs two seconds after the interrupt, the driver closes its connection, the session's next statement reconnects, and the session loses its transaction, temporary tables and settings; the server rolls the abandoned session back once its wait ends. An interrupt that arrives just after its call finished would stop the next call instead, so the driver takes it first with a ping.

Cloudflare D1 can't cancel: its HTTP requests run to the end on the server, so it leaves out `cancel`. Turso's Hrana protocol has no way to stop a statement either, so it leaves out `cancel` too.

Amazon DynamoDB cancels by abandoning the request in flight and sending no more: no further pages of a `SELECT` and no further statements of a script. A single write already sent may still land.

Elasticsearch and OpenSearch tag each `execute` request with the `X-Opaque-Id` header set to its `query_id`. Cancelling abandons the HTTP request, which makes the server cancel a search, then cancels every cancellable task carrying that header through the tasks API, which stops `_update_by_query`, `_delete_by_query` and `_reindex`. A request that isn't a task the server can cancel, such as a single document write already sent, may still land.

### `end_session`

Params `{ "session": "5E0B7C1A-…" }`, result `{}`. Releases the session's kept results, then closes its server connections, rolling back anything uncommitted. Sent when a query tab closes.

### `structure`

Params `{ "database": "omnivault", "schema": "public", "object": "file_urls" }`. Everything the Structure tab shows for one table or view.

```json
{
  "kind": "table",
  "comment": null,
  "columns": [
    { "name": "id", "type": "text", "nullable": false, "default": null, "comment": null }
  ],
  "primary_key": ["id"],
  "indexes": [
    { "name": "file_urls_pkey", "columns": ["id"], "unique": true, "primary": true, "method": "btree", "condition": null }
  ],
  "foreign_keys": [
    { "name": "file_urls_owner_fkey", "columns": ["owner_id"], "references": { "schema": "public", "table": "account", "columns": ["id"] }, "on_update": "no action", "on_delete": "cascade" }
  ],
  "checks": [{ "name": "file_urls_size_check", "expression": "size >= 0" }],
  "referenced_by": [
    { "name": "multipart_uploads_file_fkey", "schema": "public", "table": "multipart_uploads", "columns": ["file_id"], "references": ["id"], "on_update": "no action", "on_delete": "cascade" }
  ],
  "triggers": [
    { "name": "touch_updated_at", "timing": "before", "events": ["update"], "enabled": true, "definition": "CREATE TRIGGER …" }
  ],
  "ddl": "CREATE TABLE public.file_urls (…);",
  "size": { "data": 16384, "indexes": 16384, "total": 32768 },
  "options": {
    "types": ["bigint", "boolean", "text", "timestamp with time zone", "…"],
    "index_methods": ["btree", "hash", "gin", "gist", "brin"],
    "actions": ["no action", "restrict", "cascade", "set null", "set default"],
    "comments": true,
    "sections": ["columns", "primary_key", "indexes", "foreign_keys", "checks", "triggers"]
  }
}
```

- Columns are in table order. `type` is the full type as the engine prints it, including length or precision.
- `kind` is `"table"` or `"view"`. A view has no indexes, keys or checks, and its `ddl` is its definition.
- `ddl` recreates the table with its constraints, indexes, triggers and comments, as one script.
- `size` is in bytes, or null where the engine can't tell.
- `referenced_by` lists the foreign keys in other tables of the same database that point at this one: their name, the table they live in, their columns, and the columns here they reference. It is read-only; those keys are changed from their own table.
- `options` drives the editor. `types` offers the engine's common types plus the database's own (enums, domains), and the field still accepts any type. `index_methods` is empty when the engine has only one kind of index. `comments` says whether columns and tables take comments. `sections` lists the parts of the table `alter` can change, drawn from `columns`, `primary_key`, `indexes`, `foreign_keys`, `checks` and `triggers`; the app offers editing only for those.

Amazon DynamoDB lists the key attributes, then the other declared attributes (the keys of its indexes), then the attributes in a sample of about 100 items, each `type` a DynamoDB type such as `S` or `N | S`, and `nullable` unless the attribute is in the table's key or in every sampled item. They are read-only and `sections` is empty. `primary_key` is the key schema. Each global and local secondary index is listed with its keys as `columns`, `method` `global` or `local`, and `condition` its projection and, for a global index, its status, such as `projection INCLUDE (note), status ACTIVE`. `ddl` is the table's `CreateTable` request as JSON, usable with `aws dynamodb create-table --cli-input-json`. `size` is the table's size and its indexes' sizes as DynamoDB reports them.

DuckDB lists the primary key and each `UNIQUE` constraint as an index, then the indexes made with `CREATE INDEX`, whose expressions stay as written. `size` is null, foreign key actions are always `no action`, the only one DuckDB has, and `ddl` is DuckDB's own `CREATE TABLE`, the table's `CREATE INDEX` statements and its comments. `sections` is `columns`, `primary_key` and `indexes`.

Oracle Database reads the structure from the `ALL_*` views. A column's `type` is as Oracle prints it, with `CHAR` after a length counted in characters, e.g. `VARCHAR2(10 CHAR)`. An identity column's `default` is `GENERATED ALWAYS AS IDENTITY` or `GENERATED BY DEFAULT AS IDENTITY`, and a virtual column's is its expression. Checks leave out the `NOT NULL` constraints Oracle names itself. An index's `method` is `btree` or `bitmap`, and a function-based index lists its expressions. `ddl` is `DBMS_METADATA`'s script for the table, its indexes, comments and triggers, without storage clauses, or, for another schema's table it may not read that way, one the driver builds. `size` comes from `USER_SEGMENTS`, so it is null for another schema's tables.

MongoDB infers `columns` from a sample of about 100 documents: every top-level field, its `type` the BSON types seen, and `nullable` when a sampled document lacks the field or holds null. They are read-only, so `sections` is `["indexes"]`. An index's `columns` are its fields and `method` their key type, one of `ascending`, `descending`, `hashed`, `text`, `2dsphere` and `2d`; when the keys mix types, `method` is null and each column reads `field type`, a form `add_index` also accepts. `condition` holds the index's other options as a mongosh document, such as `{ sparse: true }`, `{ expireAfterSeconds: 3600 }` or `{ partialFilterExpression: { … } }`. `_id_` is the primary index. `ddl` is mongosh: `db.createCollection` with the collection's options, such as its validator, and a `createIndex` call for each index, or `db.createView` for a view.

Elasticsearch and OpenSearch list `_id`, then the mapping's fields as in `browse`, `type` the mapping type and `comment` its analyzer, normalizer, date format, sub-fields and disabled indexing or doc values, such as `analyzer english, fields raw (keyword)`. The table's `comment` sums up its settings, such as `1 shard, 1 replica, refresh every 30s`. There are no indexes, keys or checks, and `sections` is `["columns"]`. `ddl` is the `PUT /<index>` request that recreates the index with its aliases, mappings and settings, without the ones the server sets, such as its UUID and creation date. `size` is the primary shards' store size. An alias's or data stream's structure is its mapping, read-only.

### `alter`

Changes a table's structure in one go, in the order given. With `"preview": true`, nothing runs.

```json
{
  "database": "omnivault",
  "schema": "public",
  "object": "file_urls",
  "preview": false,
  "changes": [
    { "op": "add_column", "column": { "name": "size", "type": "bigint", "nullable": true, "default": "0", "comment": null } },
    { "op": "alter_column", "name": "url", "rename": null, "type": "varchar(2048)", "nullable": false, "default": null, "comment": null },
    { "op": "drop_column", "name": "download" },
    { "op": "set_primary_key", "columns": ["id"] },
    { "op": "add_index", "index": { "name": "file_urls_key_idx", "columns": ["file_key"], "unique": true, "method": "btree", "condition": null } },
    { "op": "drop_index", "name": "old_idx" },
    { "op": "add_foreign_key", "foreign_key": { "name": "file_urls_owner_fkey", "columns": ["owner_id"], "references": { "schema": "public", "table": "account", "columns": ["id"] }, "on_update": "no action", "on_delete": "cascade" } },
    { "op": "drop_foreign_key", "name": "file_urls_owner_fkey" },
    { "op": "add_check", "check": { "name": "size_positive", "expression": "size >= 0" } },
    { "op": "drop_check", "name": "size_positive" },
    { "op": "drop_trigger", "name": "touch_updated_at" },
    { "op": "set_comment", "comment": "Uploaded files" }
  ]
}
```

- In `alter_column`, a null field means "leave as is". To drop a default, send `"default": ""`; to clear a comment, send `"comment": ""`.
- `set_primary_key` with an empty list drops the primary key.
- Five more ops act on the whole table and must be the only change in their request:
  - `{ "op": "create_table", "columns": [ … ], "primary_key": ["id"] }` creates `object`.
  - `{ "op": "drop_table" }`
  - `{ "op": "truncate_table" }`
  - `{ "op": "rename_table", "name": "new_name" }` renames `object` within its schema or database. Engines with the `rename_table` feature take it.
  - `{ "op": "copy_table", "name": "new_name", "data": true }` creates `new_name` beside `object` with its columns and, where the engine allows, its defaults, keys, indexes and checks, then copies the rows when `data` is true. Foreign keys and triggers are never copied. Engines with the `copy_table` feature take it.
- How each engine copies a table:
  - PostgreSQL and CockroachDB run `CREATE TABLE … (LIKE … INCLUDING ALL)`, then `INSERT … OVERRIDING SYSTEM VALUE SELECT` over every column that isn't generated. On PostgreSQL each `serial` column of the copy gets its own sequence, `<copy>_<column>_seq`, so the copy no longer depends on the original. Identity and serial sequences are then moved past the copied rows with `setval`.
  - MySQL and MariaDB run `CREATE TABLE … LIKE …`, then `INSERT … SELECT` over every column that isn't generated.
  - Microsoft SQL Server runs `SELECT * INTO`, with `WHERE 1 = 0` when `data` is false, which keeps identity columns but turns computed columns into plain ones. It then adds the primary key, indexes other than columnstore, defaults and checks, letting the server name the constraints, since constraint names are unique per schema. Unique constraints come back as unique indexes.
  - SQLite, Cloudflare D1 and Turso run the table's own `CREATE TABLE` under the new name, then each of its explicit indexes, renamed by swapping a leading table name for the new one or else prefixing the new name, e.g. `items_label` becomes `copy_label` and `by_label` becomes `copy_by_label`, then `INSERT … SELECT` over every column that isn't generated. A foreign key that references the table itself still references the original.
  - DuckDB runs the table's own `CREATE TABLE` under the new name without its foreign keys, then each of its `CREATE INDEX` statements, renamed as on SQLite, then `INSERT … SELECT` over every column that isn't generated. A sequence in a default is shared with the original.
  - ClickHouse runs `CREATE TABLE … AS …`, which copies the engine, ordering key and indexes, then `INSERT … SELECT *`.
  - MongoDB creates the collection with the original's options, such as its validator, creates each index but `_id_`, then copies the documents with `aggregate([{ $out: … }])`. Views can't be copied.
- How each engine renames a table: `ALTER TABLE … RENAME TO …` on PostgreSQL, CockroachDB, SQLite, Cloudflare D1, Turso and DuckDB, `RENAME TABLE … TO …` on MySQL, MariaDB and ClickHouse, `EXEC sp_rename` on Microsoft SQL Server, and `renameCollection` on MongoDB. CockroachDB refuses to rename a table a view depends on.
- Identifiers are always quoted. Types, defaults, check expressions and index conditions are SQL the user wrote and go in as written. Types are checked against a plain pattern (words, digits, spaces, dots, quotes, brackets, parentheses and commas) so a type can't smuggle in another statement.
- Postgres runs everything in one transaction. Engines whose `ALTER TABLE` can't make a change directly (SQLite, for most changes) rebuild the table: create a new one, copy the rows, swap it in, and recreate indexes and triggers, all in one transaction with foreign keys checked at the end.
- MySQL and MariaDB can't roll back DDL, so they put every change except trigger drops into one `ALTER TABLE` statement, which InnoDB applies as a whole. Trigger drops run after it, and if one fails the error also says what already applied, e.g. `"Change 3: … (changes 1, 2 already applied)"`.
- Oracle Database commits around every DDL statement, so it runs the statements one by one, and an error says what already applied, as for MySQL. A column's type, default and nullability change in one `MODIFY`; a dropped default becomes `DEFAULT NULL`, since Oracle can't remove one. Foreign keys take `no action`, `cascade` or `set null` on delete and no update action. `index_methods` are `btree` and `bitmap`, and there are no partial indexes. A new primary key is named `<table>_PK`. A comment set to `""` is removed. It copies a table with `CREATE TABLE … AS SELECT … WHERE 1 = 0`, which keeps types and `NOT NULL`, then adds the defaults, the primary key, unique constraints and checks, letting the server name the constraints, and the indexes, named as for SQLite, then runs `INSERT … SELECT` over every column that isn't virtual. Identity columns become plain columns in the copy. It renames with `ALTER TABLE … RENAME TO …`.
- CockroachDB commits schema changes outside the surrounding transaction, so it runs the statements one by one. If one fails, the error says what already applied, as for MySQL. It changes a primary key with `ALTER PRIMARY KEY`, which keeps the old key as a unique index, and can't drop one, since every CockroachDB table has a primary key.
- YugabyteDB commits each schema change on its own too, so it runs the statements one by one as CockroachDB does. Its indexes report the `lsm` method.
- ClickHouse can't roll back DDL either. It puts column changes into one `ALTER TABLE`, except renames, which run as statements of their own because ClickHouse won't rename and change a column at once; an error says what already applied, as for MySQL. Nullability is part of a ClickHouse type, so `nullable` wraps or unwraps `Nullable(…)`. An index's single `columns` entry is its expression and `method` its type. ClickHouse has no foreign keys, checks or triggers, can't change a primary key, and `create_table` makes a `MergeTree` ordered by the primary key.
- Cloudflare D1 shares SQLite's plan but can't run `BEGIN` or turn foreign keys off, so it sends every statement as one batch, which D1 runs as a transaction. A rebuild starts with `PRAGMA defer_foreign_keys = ON` instead of turning foreign keys off, and D1 checks them when the batch ends. Dropping the old table would still fire the foreign keys that reference it, deleting or nulling rows through `ON DELETE` actions, so D1 refuses to rebuild a table any foreign key references, its own included. Errors can't name the change, and a rebuild's error names the table. `structure` reports no `size`.
- Turso builds the same statements as Cloudflare D1, with the same limits, and runs them as one Hrana batch between `BEGIN IMMEDIATE` and `COMMIT`. libsql-server refuses `PRAGMA legacy_alter_table`, so a rebuild leaves it out, and rebuilding a table that a view or another table's trigger names fails and rolls back. `structure` reports no `size`.
- DuckDB runs everything in one transaction with its own `ALTER TABLE`: columns are added, renamed, retyped with `SET DATA TYPE`, given or stripped of defaults and `NOT NULL`, and dropped, comments are set with `COMMENT ON`, and indexes are made without a condition or method. A primary key can be added to a table without one, but DuckDB can't change or drop one, can't add or drop foreign keys or checks on an existing table and has no triggers, so those are refused. DuckDB itself refuses to rename or drop a column, change its type, or rename the table while an index or another table's foreign key depends on it, and the error names the change. A default that would end the statement and start another is refused.
- Microsoft SQL Server runs everything in one transaction. Defaults are named constraints: changing or dropping one drops the existing constraint by its real name, and new ones are named `DF_<table>_<column>`. A new nullable column with a default fills existing rows. An identity column reports its default as `IDENTITY(seed,increment)`; it can be given when a column is created but not added to or removed from an existing one. Comments are `MS_Description` extended properties.
- MongoDB takes `add_index`, whose `condition` is passed on as index options, `drop_index` and the five whole-table ops: `create_table` makes an empty collection and ignores its columns, and `truncate_table` deletes every document. `statements` are mongosh calls. Index changes can't be rolled back, so they run in order and an error says what already applied, as for MySQL.
- Amazon DynamoDB takes only `create_table` and `drop_table`, and refuses `rename_table` and `copy_table`. `create_table` makes a table keyed on `primary_key`, a partition key and an optional sort key, whose columns' types must be `S`, `N` or `B`; other columns are ignored, billing is `PAY_PER_REQUEST`, and it waits up to 30 seconds for the table to become active. `truncate_table` is refused. `statements` are the API request as JSON after its name, `CreateTable {…}` or `DeleteTable {…}`.

- Elasticsearch and OpenSearch can't change or remove a mapped field, so `alter` takes only `add_column`, which adds new fields to the mapping in one `PUT /<index>/_mapping`, a dotted name as an object's field, and the whole-table ops: `create_table` creates the index with its columns as the mapping, `_id` aside, `drop_table` deletes it, `truncate_table` runs `_delete_by_query` over every document, and `copy_table` creates the new index with the original's mappings and settings and copies the documents with `_reindex`. Both read in batches no larger than the index's `max_result_window`. `rename_table` is refused, since an index can't be renamed. Fields have no defaults. `statements` are the requests in console syntax.
- An error rolls everything back and names the change, e.g. `"Change 2: column \"url\" contains null values"`.
- A rebuild that fails as a whole, such as on the final foreign key check, names the table instead, e.g. `"Rebuilding file_urls: foreign key check failed: …"`.

Result: `{ "statements": ["ALTER TABLE …", "…"] }`, the SQL that ran, or would run when previewing.

### `definition`

The DDL of one object, for showing and editing it.

```json
{ "database": "omnivault", "schema": "public", "object": "add", "kind": "function", "signature": "integer, text" }
```

- `kind` is one of the `objects` kinds. `schema` is null for engines without schemas.
- `signature` picks one overload of a function or procedure, as `objects` reported it. It may be null when only one routine has the name; with several, null is an error.
- Engines with the `definition` feature take it.

Result:

```json
{ "ddl": "CREATE OR REPLACE FUNCTION public.add(a integer, b text)\n RETURNS text\n …" }
```

`ddl` is one runnable statement, in the form that replaces the object in place where the engine has one: `CREATE OR REPLACE` or `CREATE OR ALTER`. Where it has none, it is the plain `CREATE`, which runs only once the object is gone; the driver never adds a `DROP`. Sequences always get the plain `CREATE`, since replacing one restarts it. A table's `ddl` is the `ddl` from `structure`. Asking for a kind the engine doesn't have, such as a sequence on MySQL, is an error like `"MySQL has no sequence to show"`; a missing object is `"No such view: public.active_sessions"`.

| Engine | View | Materialized view | Function and procedure | Sequence | Type |
|---|---|---|---|---|---|
| PostgreSQL | `CREATE OR REPLACE VIEW`, with its options | `CREATE MATERIALIZED VIEW`, with `WITH NO DATA` when it isn't populated | `pg_get_functiondef`, which is `CREATE OR REPLACE` | `CREATE SEQUENCE` with its type, increment, bounds, start, cache and cycle | `CREATE TYPE … AS ENUM`, `CREATE DOMAIN` with its default, `NOT NULL` and checks, or `CREATE TYPE … AS (…)` |
| CockroachDB | as PostgreSQL | as PostgreSQL | `pg_get_functiondef`, made `CREATE OR REPLACE` | as PostgreSQL | enums and composite types as PostgreSQL |
| YugabyteDB | as PostgreSQL | as PostgreSQL | as PostgreSQL | as PostgreSQL, whose cache defaults to 100 | as PostgreSQL |
| MySQL | `SHOW CREATE VIEW`, made `CREATE OR REPLACE` | – | `SHOW CREATE`, plain `CREATE`, since MySQL can't replace a routine | – | – |
| MariaDB | as MySQL | – | `SHOW CREATE`, made `CREATE OR REPLACE` | `SHOW CREATE SEQUENCE` | – |
| Microsoft SQL Server | the module's own text, made `CREATE OR ALTER` | – | the module's own text, made `CREATE OR ALTER` | `CREATE SEQUENCE` with its type, start, increment, bounds, cycle and cache | `CREATE TYPE … FROM` for an alias type, `CREATE TYPE … AS TABLE` with its columns and primary key for a table type |
| ClickHouse | `SHOW CREATE TABLE`, made `CREATE OR REPLACE` | `SHOW CREATE TABLE` | `CREATE OR REPLACE FUNCTION` | – | – |
| Oracle Database | `DBMS_METADATA.GET_DDL`, which is `CREATE OR REPLACE` | `DBMS_METADATA.GET_DDL`, plain `CREATE` | `DBMS_METADATA.GET_DDL`, `CREATE OR REPLACE`; a package's specification and body, separated by a line holding only `/` | `CREATE SEQUENCE` from `DBMS_METADATA` | `DBMS_METADATA.GET_DDL`, with a type body after a `/` line |
| SQLite, Cloudflare D1, Turso | the view's own `CREATE VIEW` | – | – | – | – |
| DuckDB | the view's own `CREATE VIEW`, made `CREATE OR REPLACE` | – | `CREATE OR REPLACE MACRO` with every overload of the name, since replacing one replaces them all; parameter defaults are lost, as DuckDB doesn't report them | `CREATE SEQUENCE` with its increment and bounds, starting where it would continue | `CREATE TYPE … AS` with the type DuckDB reports, such as `ENUM('happy', 'sad')` |
| MongoDB | `db.runCommand({ collMod: …, viewOn: …, pipeline: […] })`, which `execute` runs to change the view in place | – | – | – | – |
| Elasticsearch, OpenSearch | an alias's `POST /_aliases` request adding it to each of its indices with its filter and routing, or a data stream's `PUT /_data_stream/<name>`, after a comment naming the index template it needs | – | – | – | – |

MySQL, MariaDB and Microsoft SQL Server show a routine's definer and other clauses as the server stores them. A routine the user may not read on MySQL or MariaDB, or an encrypted module on Microsoft SQL Server, is an error. A trailing `;` is left off. Microsoft SQL Server forgets `OR ALTER` once a module is created, so a module made with it reads back the same. CLR types on Microsoft SQL Server can't be shown. Where `DBMS_METADATA` fails, as on images without XML DB such as Oracle Database Free lite, or for another schema's object it may not read, Oracle Database builds the statement from `ALL_VIEWS`, `ALL_MVIEWS`, `ALL_SOURCE` and `ALL_SEQUENCES` instead, and a table's `ddl` from its structure. Redis and Amazon DynamoDB have no `definition`.

### `graph`

Params `{ "database": "omnivault", "schema": "public" }`. Every table and view with its columns, and every foreign key between them, for drawing the relationship graph. With `"schema": null` it covers all non-system schemas of the database; engines without schemas ignore it.

```json
{
  "tables": [
    {
      "schema": "public",
      "name": "file_urls",
      "kind": "table",
      "columns": [
        { "name": "id", "type": "bigint", "primary_key": true, "nullable": false },
        { "name": "owner_id", "type": "bigint", "primary_key": false, "nullable": false }
      ]
    }
  ],
  "edges": [
    {
      "name": "file_urls_owner_fkey",
      "from": { "schema": "public", "table": "file_urls", "columns": ["owner_id"] },
      "to": { "schema": "public", "table": "account", "columns": ["id"] },
      "nullable": false,
      "unique": false,
      "on_delete": "cascade"
    }
  ]
}
```

- Columns are in table order. `type` is the full type, as in `structure`.
- An edge goes from the table holding the foreign key to the table it references. With a `schema` given, edges that leave the schema are still listed, and the tables at their far end are included with an empty `columns` list so they can be drawn as stand-ins. A table a key references but that doesn't exist is included the same way.
- Engines without schemas report `schema` as null.
- `nullable` is true when any of the key's columns accepts NULL, and `unique` when the key's columns are also covered by a unique index or the primary key. Together they give the cardinality: one-to-one when `unique`, many-to-one otherwise, and optional when `nullable`.
- `on_delete` uses the same words as `structure`.
- Key-value engines return an error.
