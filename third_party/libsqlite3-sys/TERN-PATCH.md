# Tern patch: libsqlite3-sys 0.36.0 with SQLite 3.54.1

RUSTSEC-2026-0459 / CVE-2026-119375: SQLite < 3.54.0 can return uninitialized page-cache memory
for a crafted database + `-wal` pair with mismatched page sizes. rusqlite 0.38 (used by Servo's
servo-net and servo-storage at 0.8.0, and by tern-store) pins libsqlite3-sys 0.36, which bundles
SQLite 3.51.1. This copy is libsqlite3-sys 0.36.0 unchanged except `sqlite3/sqlite3.{c,h}` and
`sqlite3ext.h`, replaced with SQLite 3.54.1 from libsqlite3-sys 0.39.1. SQLite keeps its C ABI
backward compatible, so the 3.51.1 pre-generated bindings remain valid (they simply do not
expose newer APIs). Drop this patch when Tern moves to a Servo release on rusqlite >= 0.41.
