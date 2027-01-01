# Axum with SeaORM example app, entity-first

Same app as [`axum_example`](../axum_example), but entities in `entity/src/` are the source of truth: `sea-orm-cli entity sync` diffs them against the database and writes migrations.

1. Set `DATABASE_URL` in `.env` and create that database

1. Execute `cargo run` to start the server; it applies pending migrations on start

1. Visit [localhost:8000](http://localhost:8000) in browser

Change schema:

1. Edit entities in `entity/src/`; register new ones in `Entities` (`entity/src/lib.rs`)

1. Create a migration:

    ```bash
    sea-orm-cli entity sync
    ```

1. Apply it to the database: 

    ```bash
    sea-orm-cli migrate up
    ```

Run tests:

```bash
cd api
cargo test
```
