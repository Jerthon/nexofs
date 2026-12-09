//! Runner de migrations transacional. SPEC §10.5.
//!
//! A versão aplicada é rastreada via `PRAGMA user_version` — dispensa uma
//! tabela própria de controle para o schema inicial. Cada entrada da lista
//! é um script idempotente aplicado uma única vez, em ordem, dentro de uma
//! única transação.

use rusqlite::Connection;

struct Migration {
    version: i64,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: include_str!("../../../migrations/0001_init.sql"),
    },
    Migration {
        version: 2,
        sql: include_str!("../../../migrations/0002_fk_child_indexes.sql"),
    },
    Migration {
        version: 3,
        sql: include_str!("../../../migrations/0003_untracked_children.sql"),
    },
    Migration {
        version: 4,
        sql: include_str!("../../../migrations/0004_duplicate_remote_names.sql"),
    },
    Migration {
        version: 5,
        sql: include_str!("../../../migrations/0005_slash_in_names.sql"),
    },
];

pub fn run(conn: &mut Connection) -> rusqlite::Result<()> {
    let current_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;

    for migration in MIGRATIONS.iter().filter(|m| m.version > current_version) {
        let tx = conn.transaction()?;
        tx.execute_batch(migration.sql)?;
        tx.pragma_update(None, "user_version", migration.version)?;
        tx.commit()?;
        tracing::info!(version = migration.version, "migration aplicada");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_once_and_is_idempotent_on_reopen() {
        let mut conn = Connection::open_in_memory().unwrap();
        run(&mut conn).unwrap();

        // Confirma que o schema existe.
        conn.execute("INSERT INTO providers (provider_id, display_name, capabilities_json, created_at, updated_at) VALUES ('fake', 'Fake', '{}', 0, 0)", []).unwrap();

        // Rodar de novo não deve tentar recriar as tabelas.
        run(&mut conn).unwrap();

        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM providers", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn closes_the_false_duplicate_name_conflicts_and_relists_google_folders_without_pending_work() {
        let mut conn = Connection::open_in_memory().unwrap();
        for migration in MIGRATIONS.iter().filter(|m| m.version <= 3) {
            conn.execute_batch(migration.sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 3).unwrap();
        conn.execute_batch(
            "INSERT INTO providers VALUES ('googledrive', 'Google', '{}', 0, 0);
             INSERT INTO providers VALUES ('onedrive', 'OneDrive', '{}', 0, 0);
             INSERT INTO accounts (account_id, provider_id, provider_account_id, account_type, display_name, auth_state, created_at, updated_at) VALUES ('g', 'googledrive', 'g', 'PERSONAL', 'G', 'VALID', 0, 0);
             INSERT INTO accounts (account_id, provider_id, provider_account_id, account_type, display_name, auth_state, created_at, updated_at) VALUES ('o', 'onedrive', 'o', 'PERSONAL', 'O', 'VALID', 0, 0);
             INSERT INTO namespaces (namespace_id, account_id, remote_namespace_id, display_name, namespace_type, mount_path, mount_state, created_at, updated_at) VALUES ('ng', 'g', 'root', 'G', 'PERSONAL', '/g', 'MOUNTED', 0, 0);
             INSERT INTO namespaces (namespace_id, account_id, remote_namespace_id, display_name, namespace_type, mount_path, mount_state, created_at, updated_at) VALUES ('no', 'o', 'root', 'O', 'PERSONAL', '/o', 'MOUNTED', 0, 0);
             INSERT INTO items (item_id, namespace_id, remote_item_id, parent_item_id, name, normalized_name, item_type, children_state, created_at, updated_at) VALUES
                 ('g-root', 'ng', NULL, NULL, '', '', 'DIRECTORY', 'LOADED', 0, 0),
                 ('g-busy', 'ng', 'rb', 'g-root', 'busy', 'busy', 'DIRECTORY', 'LOADED', 0, 0),
                 ('g-remote', 'ng', 'r1', 'g-root', 'a.txt', 'a.txt', 'FILE', 'UNKNOWN', 0, 0),
                 ('g-local', 'ng', NULL, 'g-root', 'b.txt', 'b.txt', 'FILE', 'UNKNOWN', 0, 0),
                 ('g-renamed', 'ng', 'r2', 'g-busy', 'c.txt', 'c.txt', 'FILE', 'UNKNOWN', 0, 0),
                 ('o-root', 'no', NULL, NULL, '', '', 'DIRECTORY', 'LOADED', 0, 0);
             INSERT INTO local_states (item_id, hydration_state, pin_state, sync_state, updated_at) VALUES
                 ('g-remote', 'HYDRATED', 'ONLINE_ONLY', 'CONFLICT', 0),
                 ('g-local', 'HYDRATED', 'ONLINE_ONLY', 'CONFLICT', 0);
             INSERT INTO conflicts (conflict_id, namespace_id, item_id, conflict_type, state, detected_at) VALUES
                 ('falso', 'ng', 'g-remote', 'LOCAL_ONLY_REMOTE_COLLISION', 'OPEN', 0),
                 ('real', 'ng', 'g-local', 'LOCAL_ONLY_REMOTE_COLLISION', 'OPEN', 0);
             INSERT INTO operations (operation_id, namespace_id, item_id, operation_type, state, priority, idempotency_key, payload_json, created_at, updated_at) VALUES
                 ('op', 'ng', 'g-renamed', 'RENAME_ITEM', 'PENDING', 50, 'k', '{}', 0, 0);",
        )
        .unwrap();

        run(&mut conn).unwrap();

        let query = |sql: &str| -> String { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(query("SELECT state FROM conflicts WHERE conflict_id = 'falso'"), "RESOLVED");
        assert_eq!(query("SELECT sync_state FROM local_states WHERE item_id = 'g-remote'"), "CLEAN");
        assert_eq!(query("SELECT state FROM conflicts WHERE conflict_id = 'real'"), "OPEN", "um item local de verdade continua em conflito");
        assert_eq!(query("SELECT sync_state FROM local_states WHERE item_id = 'g-local'"), "CONFLICT");
        assert_eq!(query("SELECT children_state FROM items WHERE item_id = 'g-root'"), "UNKNOWN");
        assert_eq!(query("SELECT children_state FROM items WHERE item_id = 'g-busy'"), "LOADED", "relistar desfaria o rename na fila");
        assert_eq!(query("SELECT children_state FROM items WHERE item_id = 'o-root'"), "LOADED");
    }

    #[test]
    fn replaces_the_slash_the_kernel_rejects_in_indexed_names_unless_a_sibling_already_holds_the_new_name() {
        let mut conn = Connection::open_in_memory().unwrap();
        for migration in MIGRATIONS.iter().filter(|m| m.version <= 4) {
            conn.execute_batch(migration.sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 4).unwrap();
        conn.execute_batch(
            "INSERT INTO providers VALUES ('googledrive', 'Google', '{}', 0, 0);
             INSERT INTO accounts (account_id, provider_id, provider_account_id, account_type, display_name, auth_state, created_at, updated_at) VALUES ('g', 'googledrive', 'g', 'PERSONAL', 'G', 'VALID', 0, 0);
             INSERT INTO namespaces (namespace_id, account_id, remote_namespace_id, display_name, namespace_type, mount_path, mount_state, created_at, updated_at) VALUES ('ng', 'g', 'root', 'G', 'PERSONAL', '/g', 'MOUNTED', 0, 0);
             INSERT INTO items (item_id, namespace_id, remote_item_id, parent_item_id, name, normalized_name, item_type, created_at, updated_at) VALUES
                 ('root', 'ng', NULL, NULL, '', '', 'DIRECTORY', 0, 0),
                 ('slash', 'ng', 'r1', 'root', 'Ata 01/2026', 'ata 01/2026', 'FILE', 0, 0),
                 ('taken', 'ng', 'r2', 'root', 'a/b', 'a/b', 'FILE', 0, 0),
                 ('holder', 'ng', 'r3', 'root', 'a／b', 'a／b', 'FILE', 0, 0);",
        )
        .unwrap();

        run(&mut conn).unwrap();

        let name = |id: &str| -> String { conn.query_row("SELECT name || '|' || normalized_name FROM items WHERE item_id = ?1", [id], |row| row.get(0)).unwrap() };
        assert_eq!(name("slash"), "Ata 01／2026|ata 01／2026");
        assert_eq!(name("taken"), "a/b|a/b", "renomear violaria o índice único e travaria a abertura do banco");
    }
}
