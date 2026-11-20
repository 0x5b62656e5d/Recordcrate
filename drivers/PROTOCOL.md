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

## Methods

### `ping`

```json
{ "name": "recordcrate-drivers", "version": "0.1.0", "protocol": 2 }
```

### `describe`

What the driver can connect to.

```json
{
  "engines": [
    {
      "id": "postgres",
      "name": "PostgreSQL",
      "connection": "network",
      "default_port": 5432,
      "tls": true,
      "schemas": true
    }
  ]
}
```

- `connection` is `"network"` (host, port, user, password, database) or `"file"` (path).
- `tls` says whether the SSL tab applies.
- `schemas` says whether a database contains schemas. Without them, objects sit directly under the database.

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
  "tls": { "mode": "require", "ca_file": null, "cert_file": null, "key_file": null }
}
```

Fields an engine doesn't use are ignored. `tls` may be omitted, which means `disable`.

TLS modes:

| Mode | Behaviour |
|---|---|
| `disable` | No TLS |
| `prefer` | TLS if the server offers it, otherwise plain |
| `require` | TLS, certificate not checked |
| `verify-ca` | TLS, certificate must chain to `ca_file` when given, otherwise to the system roots |
| `verify-full` | As `verify-ca`, and the certificate must match `host` |

Result:

```json
{ "server": "PostgreSQL 18.6", "database": "omnivault" }
```

`database` is the database the connection landed on, which becomes the current one in the app.

### `databases`

```json
[{ "name": "omnivault" }, { "name": "shop" }]
```

Switching database never needs a new process. Every method below names its database, and the driver keeps whatever server connections that requires.

### `schemas`

Params `{ "database": "omnivault" }`. Only called when the engine has `"schemas": true`.

```json
[{ "name": "auth" }, { "name": "public" }]
```

System schemas are left out.

### `objects`

Params `{ "database": "omnivault", "schema": "public" }`; `schema` is null for engines without schemas.

```json
[{ "name": "account", "kind": "table" }, { "name": "active_sessions", "kind": "view" }]
```

`kind` is `"table"` or `"view"`. Key-value engines return an empty list and are browsed at the database level.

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
- `filter` is a key pattern for key-value engines (`sessions:*`) and ignored by others for now.
- `page` is null for the first page, then the `next_page` of the previous result. It is opaque to the app.
- `sort` columns must be columns of the object; anything else is an error.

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

Key-value browse returns the columns `key`, `type`, `ttl` (seconds, null when the key never expires) and `value` (a short preview).

Key-value databases are named `db0`, `db1`, and so on. Keys can't be sorted, so `sort` must be empty.

### `execute`

Runs one statement. The app splits scripts into statements and sends them one at a time, so a driver never has to.

```json
{
  "database": "omnivault",
  "session": "5E0B7C1A-…",
  "query_id": "9F2D…",
  "statement": "SELECT * FROM file_urls WHERE download",
  "limit": 1000
}
```

- `session` keeps server-side state (transactions, temp tables, `SET`) apart between query tabs. Statements with the same `session` and `database` run on the same server connection, one at a time, in the order they arrive. A null `session` uses the connection that `browse` uses.
- `query_id` names this run for `cancel`.
- At most `limit` rows come back; the driver stops reading after that instead of buffering the rest.
- For key-value engines, `statement` is one command line, such as `HGETALL user:1`. Arguments are split on spaces, with single or double quotes around arguments that contain them.

Result:

```json
{
  "columns": [{ "name": "id", "type": "text", "kind": "text" }],
  "rows": [["fu_6s9k9q0"]],
  "affected": null,
  "truncated": false
}
```

- `columns` and `rows` follow the same rules as `browse`. A statement that returns no rows has empty `columns`.
- `affected` is the number of rows changed, or null when the statement doesn't report one.
- `truncated` is true when there were more than `limit` rows.

A key-value reply becomes rows: a list is one row per item in a `value` column, a map is `field` and `value` columns, and anything else is a single row. Nested replies are rendered as JSON text.

### `cancel`

Params `{ "query_id": "9F2D…" }`, result `{}`. Stops that `execute` if it is still running; its response is then the error `"Query cancelled"`. Cancelling something that already finished does nothing. Engines that can't cancel return an error.

### `end_session`

Params `{ "session": "5E0B7C1A-…" }`, result `{}`. Closes the session's server connections, rolling back anything uncommitted. Sent when a query tab closes.
