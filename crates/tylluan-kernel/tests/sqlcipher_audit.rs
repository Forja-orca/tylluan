// SQLCipher integration audit — verifies cipher layer is correctly compiled and linked.
// Only compiled when the `encryption` feature is active.
// Run with: cargo test -p tylluan-kernel --test sqlcipher_audit --features encryption
#![cfg(feature = "encryption")]

use rusqlite::Connection;
use std::path::PathBuf;

fn temp_db_path(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("tylluan_sqlcipher_test_{}.db", name));
    p
}

fn cleanup(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
}

/// SQLCipher round-trip: write with key, read with same key, fail with wrong key.
#[test]
fn test_sqlcipher_encrypt_decrypt_roundtrip() {
    let path = temp_db_path("roundtrip");
    cleanup(&path);

    let key_hex = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";

    // Create encrypted DB and write data
    {
        let conn = Connection::open(&path).expect("open for write");
        conn.pragma_update(None, "hexkey", key_hex).expect("set hexkey");
        conn.execute_batch("CREATE TABLE secrets (value TEXT NOT NULL);")
            .expect("create table");
        conn.execute("INSERT INTO secrets VALUES ('classified')", [])
            .expect("insert");
    }

    // Re-open with CORRECT key — must succeed
    {
        let conn = Connection::open(&path).expect("open for read");
        conn.pragma_update(None, "hexkey", key_hex).expect("set hexkey");
        let val: String = conn
            .query_row("SELECT value FROM secrets", [], |r| r.get(0))
            .expect("read with correct key");
        assert_eq!(val, "classified");
    }

    // Re-open with WRONG key — must fail on first query
    {
        let wrong_key = "b".repeat(64);
        let conn = Connection::open(&path).expect("open with wrong key");
        conn.pragma_update(None, "hexkey", &wrong_key)
            .expect("pragma hexkey accepted (validation deferred to query)");
        let result =
            conn.query_row("SELECT value FROM secrets", [], |r| r.get::<_, String>(0));
        assert!(
            result.is_err(),
            "Wrong hexkey must fail on first query against encrypted DB"
        );
    }

    cleanup(&path);
}

/// An unencrypted DB opened without PRAGMA hexkey must remain readable.
#[test]
fn test_unencrypted_db_readable_without_key() {
    let path = temp_db_path("plaintext");
    cleanup(&path);

    {
        let conn = Connection::open(&path).expect("create plaintext db");
        conn.execute_batch("CREATE TABLE data (x INTEGER);").unwrap();
        conn.execute("INSERT INTO data VALUES (99)", []).unwrap();
    }

    {
        let conn = Connection::open(&path).expect("re-open plaintext db");
        let val: i64 = conn
            .query_row("SELECT x FROM data", [], |r| r.get(0))
            .expect("read without key");
        assert_eq!(val, 99);
    }

    cleanup(&path);
}

/// TYLLUAN_DB_KEY validation: key must be exactly 64 lowercase hex chars.
/// Mirrors the validation in config::open_db.
#[test]
fn test_key_format_validation() {
    let is_valid_key = |s: &str| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit());

    assert!(is_valid_key("a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2"));
    assert!(is_valid_key(&"0".repeat(64)));
    assert!(is_valid_key(&"f".repeat(64)));
    assert!(!is_valid_key("short"));
    assert!(!is_valid_key(&"g".repeat(64)));       // 'g' is not hex
    assert!(!is_valid_key(&"a".repeat(63)));        // too short
    assert!(!is_valid_key(&"a".repeat(65)));        // too long
    assert!(!is_valid_key("'; DROP TABLE secrets; --")); // injection attempt
}

// ─── Oleada3-C: migración de bases en claro existentes ─────────────────────
// El binario release lleva SQLCipher y cifra por defecto; una instalación
// anterior con bases en claro debe migrar sin perder datos, sin dejar la
// copia en claro y sin cifrar a medias si algo falla.

use tylluan_kernel::config::{db_file_state, ensure_db_encrypted, DbFileState};

const MIGRATION_KEY: &str = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";

fn make_plaintext_db(path: &std::path::Path) {
    let conn = Connection::open(path).expect("crear base en claro");
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; \
         CREATE TABLE memoria (id INTEGER PRIMARY KEY, texto TEXT NOT NULL); \
         CREATE INDEX idx_memoria_texto ON memoria(texto); \
         INSERT INTO memoria (texto) VALUES ('recuerdo uno'), ('recuerdo dos'); \
         PRAGMA user_version=42;",
    )
    .expect("poblar base en claro");
    // Sin checkpoint a propósito: queda WAL en claro junto a la base, como
    // en una instalación real que se apaga y actualiza.
}

fn read_textos_encrypted(path: &std::path::Path, key_hex: &str) -> Vec<String> {
    let conn = Connection::open(path).expect("abrir cifrada");
    conn.pragma_update(None, "hexkey", key_hex).expect("hexkey");
    let mut stmt = conn
        .prepare("SELECT texto FROM memoria ORDER BY id")
        .expect("preparar select");
    stmt.query_map([], |r| r.get::<_, String>(0))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("filas")
}

#[test]
fn migration_plaintext_to_encrypted_preserves_data_and_removes_plaintext() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("silva.db");
    make_plaintext_db(&path);
    assert_eq!(db_file_state(&path).unwrap(), DbFileState::Plaintext);

    let migrated = ensure_db_encrypted(&path, MIGRATION_KEY).expect("migrar");
    assert!(migrated, "la primera llamada migra");
    assert_eq!(db_file_state(&path).unwrap(), DbFileState::NotPlaintext);
    assert_eq!(
        read_textos_encrypted(&path, MIGRATION_KEY),
        vec!["recuerdo uno".to_string(), "recuerdo dos".to_string()]
    );

    // user_version sobrevive (el kernel versiona esquemas con ella).
    let conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "hexkey", MIGRATION_KEY).unwrap();
    let user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(user_version, 42);
    drop(conn);

    // Ni copia en claro ni sidecars en claro quedan junto a la cifrada.
    for leftover in [
        ".silva.db.pre-encryption.bak",
        ".silva.db.encrypting.tmp",
        "silva.db-wal",
        "silva.db-shm",
    ] {
        assert!(
            !dir.path().join(leftover).exists(),
            "no debe quedar {leftover} tras migrar"
        );
    }

    // Idempotente: segunda llamada no migra ni rompe.
    assert!(!ensure_db_encrypted(&path, MIGRATION_KEY).expect("segunda llamada"));
    assert_eq!(read_textos_encrypted(&path, MIGRATION_KEY).len(), 2);
}

#[test]
fn migration_wrong_key_afterwards_fails_closed_and_keeps_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("silva.db");
    make_plaintext_db(&path);
    ensure_db_encrypted(&path, MIGRATION_KEY).expect("migrar");
    let bytes_before = std::fs::read(&path).unwrap();

    // Clave errónea sobre base ya cifrada: ensure no la da por buena si
    // quedó copia previa, y abrirla falla; el fichero no se toca.
    let wrong = "d".repeat(64);
    let conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "hexkey", &wrong).unwrap();
    assert!(
        conn.query_row("SELECT count(*) FROM memoria", [], |r| r.get::<_, i64>(0))
            .is_err(),
        "clave errónea debe fallar (fail-closed)"
    );
    drop(conn);
    assert_eq!(std::fs::read(&path).unwrap(), bytes_before);
}

#[test]
fn migration_missing_or_empty_db_is_noop() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("nueva.db");
    assert!(!ensure_db_encrypted(&missing, MIGRATION_KEY).expect("ausente"));
    assert!(!missing.exists(), "no se crea fichero en claro al comprobar");

    let empty = dir.path().join("vacia.db");
    std::fs::write(&empty, []).unwrap();
    assert!(!ensure_db_encrypted(&empty, MIGRATION_KEY).expect("vacía"));
}

#[test]
fn migration_rejects_invalid_key_without_touching_plaintext() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("silva.db");
    make_plaintext_db(&path);
    let bytes_before = std::fs::read(&path).unwrap();
    assert!(ensure_db_encrypted(&path, "no-es-hex").is_err());
    assert_eq!(db_file_state(&path).unwrap(), DbFileState::Plaintext);
    assert_eq!(std::fs::read(&path).unwrap(), bytes_before);
}

#[test]
fn migration_ambiguous_plaintext_copies_fail_hard_without_touching() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("silva.db");
    make_plaintext_db(&path);
    // Resto de una migración interrumpida o restauración manual: dos
    // copias en claro. No se adivina cuál manda.
    std::fs::copy(&path, dir.path().join(".silva.db.pre-encryption.bak")).unwrap();
    let err = ensure_db_encrypted(&path, MIGRATION_KEY).unwrap_err();
    assert!(err.to_string().contains("dos copias en claro"), "got: {err}");
    assert_eq!(db_file_state(&path).unwrap(), DbFileState::Plaintext);
}

#[test]
fn migration_recovers_interrupted_swap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("silva.db");
    make_plaintext_db(&path);
    ensure_db_encrypted(&path, MIGRATION_KEY).expect("migrar una vez");

    // Simula el corte entre apartar el original y poner el cifrado:
    // cifrado en el temporal, claro en la copia previa, sitio vacío.
    let plain = dir.path().join("otra.db");
    make_plaintext_db(&plain);
    std::fs::rename(&path, dir.path().join(".silva.db.encrypting.tmp")).unwrap();
    std::fs::rename(&plain, dir.path().join(".silva.db.pre-encryption.bak")).unwrap();
    assert!(!path.exists());

    assert!(ensure_db_encrypted(&path, MIGRATION_KEY).expect("completar intercambio"));
    assert_eq!(db_file_state(&path).unwrap(), DbFileState::NotPlaintext);
    assert_eq!(read_textos_encrypted(&path, MIGRATION_KEY).len(), 2);
    assert!(!dir.path().join(".silva.db.pre-encryption.bak").exists());
}
