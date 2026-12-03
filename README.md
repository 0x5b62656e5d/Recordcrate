<p align="center">
  <img src="Recordcrate/Recordcrate/Assets.xcassets/AppIcon.appiconset/icon_256x256.png" width="128" alt="Recordcrate's icon">
</p>

<h1 align="center">Recordcrate</h1>

<p align="center">
  A native database client for macOS. Every connection lives in one window, from Postgres to Redis to Elasticsearch.
</p>

<p align="center">
  <a href="https://github.com/0x5b62656e5d/Recordcrate/releases/latest"><img src="https://img.shields.io/github/v/release/0x5b62656e5d/Recordcrate?style=for-the-badge&labelColor=333&color=FFB627" alt="Latest version"></a>
  <img src="https://img.shields.io/badge/macOS-27.0%2B-blue?style=for-the-badge&labelColor=333&color=FFB627" alt="Requires macOS 27.0 or later">
</p>

<p align="center">
  <a href="https://github.com/0x5b62656e5d/Recordcrate/releases/latest/download/Recordcrate.zip"><b>Download the latest version</b></a>
  ·
  <a href="https://github.com/0x5b62656e5d/Recordcrate/releases">All releases</a>
</p>

## Install

Recordcrate needs **macOS 27.0** or later. Install it with [Homebrew](https://brew.sh):

```sh
brew install --cask 0x5b62656e5d/benkou/recordcrate
```

Or install it yourself:

1. [Download `Recordcrate.zip`](https://github.com/0x5b62656e5d/Recordcrate/releases/latest/download/Recordcrate.zip) and unzip it.
2. Move `Recordcrate.app` into your **Applications** folder.
3. Open it.

> [!NOTE]
> Recordcrate isn't notarized by Apple, so macOS blocks it the first time you open it. Go to **System Settings > Privacy & Security** and click **Open Anyway**. You only need to do this once, since Recordcrate installs its own updates.

## Features

- **One window for everything.** Every saved connection sits in one sidebar tree: connection, database, schema, table. Pick a database from the sidebar or the toolbar and your query tabs follow it. Table tabs stay on the database they were opened from.
- **Browse and edit data.** Tables open in a fast, paged grid you can sort and filter. Edit cells in place, add, duplicate and delete rows, and review the exact SQL before anything is saved. Changes save together in one transaction. Tables without a primary key work too.
- **Row inspector.** See the selected row as fields or as JSON. Each field gets an editor that fits its type: date and time pickers, menus for booleans and enums, a JSON editor, and clear `NULL` and `DEFAULT` placeholders.
- **Follow foreign keys.** Hover a cell that references another table and click the arrow to open the row it points to.
- **Query editor.** Syntax highlighting and autocomplete for tables, columns and keywords. Run the statement under the cursor, a selection or the whole script, with multiple result sets and a Stop button. Includes a formatter, history and saved favorites.
- **Query plans.** Explain or Explain Analyze any statement and read the plan as a tree, with costs and timings where the database reports them.
- **Edit structure.** Add, change and drop columns, indexes, foreign keys and checks, then preview the DDL before saving. Triggers and each object's DDL are a click away, and you can create, rename and copy tables.
- **Relationship graph.** Lay out a whole schema, or one table and its neighbours, with edges drawn between the actual columns. Drag tables around and the layout is remembered. Export it as PNG, SVG or Mermaid.
- **Import and export.** Import CSV, JSON or SQL files, and export rows as CSV, JSON or `INSERT` statements.
- **Safe mode.** Give any connection one of three modes: off, confirm before every write, or read-only.
- **Secure connections.** TLS with your own CA and client certificates, and SSH tunnels that use your `~/.ssh/config`, your SSH agent, a key or a password. Passwords are stored in your login Keychain.
- **Keyboard first.** Open Quickly (⌘P) jumps to any table, and the Command Palette (⇧⌘P) runs any command. Every shortcut can be changed in Settings.
- **Make it yours.** Light and dark themes, including GitHub, Catppuccin, Gruvbox, Solarized and One. You also pick the editor's font, tab width and keyword case. Your tabs reopen at launch.

## Supported databases

|    Category    |                                                          Databases                                                             |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------ |
|   Relational   | PostgreSQL, CockroachDB, YugabyteDB, MySQL, MariaDB, TiDB, Microsoft SQL Server, Oracle Database, SQLite, Cloudflare D1, Turso |
|   Analytical   |                                                      DuckDB, ClickHouse                                                        |
|    Document    |                                              MongoDB, Elasticsearch, OpenSearch                                                |
|   Key-value    |                                                    Redis, Amazon DynamoDB                                                      |

Not every database supports every feature. For example, Redis has no structure editor, and Elasticsearch queries use the Kibana Dev Tools console syntax instead of SQL. Recordcrate only shows what each database can actually do.

## Usage

- **Add a connection:** press ⌘N, pick a database, and fill in the form. You can also paste a connection URL such as `postgres://user@host:5432/db` and the form fills itself in. Test Connection checks it before you save.
- **Edit a connection:** select it in the sidebar and press ⌘I, or right-click it and choose **Edit Connection…**.
- **Open a table:** click it in the sidebar, or press ⌘P and type its name.
- **Write a query:** press ⌘T for a new query tab. ⌘↩ runs the statement under the cursor, ⇧⌘↩ runs everything, and ⌘. stops it.
- **Edit data:** double-click a cell, then press ⌘S to save or ⌥⌘P to preview the SQL first.
- **Switch views:** the bar under each table switches between **Data**, **Structure** and **JSON**.
- **Settings:** press ⌘,.
- **Updates:** Recordcrate checks once a day and asks before installing. Choose **Recordcrate > Check for Updates…** to check now.

## Your data

- Saved connections live in `~/Library/Application Support/Recordcrate`. Passwords live in your login Keychain, not in that folder.
- Recordcrate talks only to the databases you connect to, plus GitHub to check for updates.
- **Settings > General** can export your preferences to a file and import them back, or reset everything.

## Building from source

You need Xcode 27 or later and a [Rust](https://rustup.rs) toolchain. The database drivers are written in Rust and built automatically as part of the Xcode build.

```sh
git clone https://github.com/0x5b62656e5d/Recordcrate.git
cd Recordcrate
scripts/package.sh
```

This builds `build/Recordcrate.zip`. To sign it with your own certificate, set your team under **Signing & Capabilities** in Xcode first.

The first build takes a while, because it compiles DuckDB from source.

### How it's built

- **The app** is SwiftUI and AppKit. The grid, the query editor and the relationship graph are AppKit, for speed.
- **The drivers** are one Rust helper, `recordcrate-drivers`, inside the app bundle. The app starts one helper process per open connection and talks to it over JSON-RPC on standard input and output. The protocol is documented in [`drivers/PROTOCOL.md`](drivers/PROTOCOL.md).
- **`Packages/RecordcrateKit`** holds what doesn't need a UI: sessions, the RPC client, saved connections, the SQL lexer and formatter, autocomplete, and staged changes.

## Acknowledgements

Third-party software and logos are credited in [`Acknowledgements.md`](Recordcrate/Recordcrate/Resources/Acknowledgements.md).
