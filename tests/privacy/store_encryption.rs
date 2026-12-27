//! Cifra dos campos sensíveis do SQLite e apagamento seguro. Dados sintéticos.

use std::fs;

use bb_store::{IncidentKind, NewIncident, Severity, Store};

const KEY: [u8; 32] = [7; 32];
const EXE: &str = "very-secret-app.exe";
const NOTE: &str = "my confidential investigation note";
const SETTING: &str = "private-tool.exe";

fn incident(exe: Option<&str>) -> NewIncident {
    NewIncident {
        kind: IncidentKind::Manual,
        severity: Severity::Info,
        created_utc_ms: 1,
        exe_name: exe.map(str::to_owned),
        summary: "Captura manual".into(),
        post_until_utc_ms: 2,
    }
}

fn file_contains(path: &std::path::Path, needle: &str) -> bool {
    let bytes = fs::read(path).unwrap();
    bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// Inteiros ficam em binário no SQLite (big-endian, no menor tamanho): 1777000000000 cabe em 6 bytes.
fn file_has_int(path: &std::path::Path, v: i64) -> bool {
    let b = v.to_be_bytes();
    let bytes = fs::read(path).unwrap();
    bytes.windows(6).any(|w| w == &b[2..])
}

fn fill(s: &Store) -> i64 {
    let id = s.create_incident(&incident(Some(EXE))).unwrap();
    s.add_note(id, 5, NOTE).unwrap();
    s.set_setting("excluded_apps", SETTING).unwrap();
    id
}

#[test]
fn sensitive_fields_are_not_readable_in_the_database_file_but_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.db");
    let id = {
        let s = Store::open_encrypted(&path, &KEY).unwrap();
        fill(&s)
    };
    for secret in [EXE, NOTE, SETTING] {
        assert!(!file_contains(&path, secret), "plaintext found in the database file: {secret}");
    }
    let s = Store::open_encrypted(&path, &KEY).unwrap();
    assert_eq!(s.get_incident(id).unwrap().unwrap().exe_name.as_deref(), Some(EXE));
    assert_eq!(s.list_notes(id).unwrap()[0].text, NOTE);
    assert_eq!(s.get_setting("excluded_apps").unwrap().as_deref(), Some(SETTING));
}

#[test]
fn a_wrong_key_or_no_key_cannot_read_and_never_returns_plaintext_or_garbage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.db");
    let id = {
        let s = Store::open_encrypted(&path, &KEY).unwrap();
        fill(&s)
    };
    let other = Store::open_encrypted(&path, &[8; 32]).unwrap();
    assert!(other.get_incident(id).is_err());
    assert!(other.list_notes(id).is_err());
    assert!(other.get_setting("excluded_apps").is_err());

    let no_key = Store::open(&path).unwrap();
    assert!(no_key.get_incident(id).is_err());
    assert!(no_key.list_notes(id).is_err());
    assert!(no_key.get_setting("excluded_apps").is_err());
}

#[test]
fn legacy_plaintext_is_migrated_and_purged_from_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.db");
    let id = {
        let s = Store::open(&path).unwrap();
        fill(&s)
    };
    for secret in [EXE, NOTE, SETTING] {
        assert!(file_contains(&path, secret), "control: the legacy file should hold plaintext ({secret})");
    }
    let s = Store::open_encrypted(&path, &KEY).unwrap();
    assert_eq!(s.get_incident(id).unwrap().unwrap().exe_name.as_deref(), Some(EXE));
    drop(s);
    for secret in [EXE, NOTE, SETTING] {
        assert!(!file_contains(&path, secret), "plaintext survived the migration: {secret}");
    }
}

#[test]
fn deleted_incidents_and_notes_leave_no_readable_trace_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.db");
    {
        let s = Store::open(&path).unwrap(); // sem cifra: só o apagamento seguro está em teste
        let id = fill(&s);
        assert!(file_contains(&path, NOTE));
        s.delete_incident(id).unwrap();
    }
    assert!(!file_contains(&path, NOTE), "note text survived deletion");
    assert!(!file_contains(&path, EXE), "executable name survived deletion");
}

#[test]
fn ciphertext_cannot_be_moved_between_fields_or_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.db");
    let (a, b) = {
        let s = Store::open_encrypted(&path, &KEY).unwrap();
        let a = fill(&s);
        let b = s.create_incident(&incident(Some("other.exe"))).unwrap();
        (a, b)
    };
    // um atacante local copia o bloco cifrado de um incidente para a anotação
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute("UPDATE notes SET data = (SELECT data FROM incidents WHERE id = ?1)", [a]).unwrap();
    drop(raw);
    let s = Store::open_encrypted(&path, &KEY).unwrap();
    assert!(s.list_notes(a).is_err(), "the table is authenticated");
    drop(s);
    // ... e troca o bloco de um incidente pelo de outro (mudaria horário e tipo)
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute("UPDATE incidents SET data = (SELECT data FROM incidents WHERE id = ?1) WHERE id = ?2", [a, b]).unwrap();
    drop(raw);
    let s = Store::open_encrypted(&path, &KEY).unwrap();
    assert!(s.get_incident(b).is_err(), "the row id is authenticated");
    assert!(s.list_incidents().is_err(), "a tampered row is never silently skipped");
}

/// Texto que descreve o incidente e que antes ficava em claro (coluna por coluna).
const META: [&str; 6] = ["cpu_sustained", "Sustained CPU synthetic", "investigating", "preserved", "capturing", "critical"];

fn rich(s: &Store) -> i64 {
    let id = s
        .create_incident(&NewIncident {
            kind: IncidentKind::CpuSustained,
            severity: Severity::Critical,
            created_utc_ms: 1_777_000_000_123,
            exe_name: Some(EXE.into()),
            summary: "Sustained CPU synthetic".into(),
            post_until_utc_ms: 1_777_000_099_999,
        })
        .unwrap();
    s.set_investigation_state(id, bb_store::InvestigationState::Investigating).unwrap();
    s.set_capture_state(id, bb_store::CaptureState::Preserved).unwrap();
    s.set_segments(id, &[41, 42]).unwrap();
    s.add_note(id, 1_777_000_555_321, NOTE).unwrap();
    s.log_config_change(1_777_000_777_654, "excluded_apps", "added").unwrap();
    id
}

#[test]
fn kind_severity_state_times_and_history_are_not_readable_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.db");
    let id = {
        let s = Store::open_encrypted(&path, &KEY).unwrap();
        rich(&s)
    };
    let mut hidden = META.map(str::to_owned).to_vec();
    hidden.extend(["1777000000123", "1777000099999", "1777000555321", "1777000777654", "excluded_apps", "added"].map(str::to_owned));
    for secret in &hidden {
        assert!(!file_contains(&path, secret), "metadata in plaintext in the database file: {secret}");
    }
    let s = Store::open_encrypted(&path, &KEY).unwrap();
    let i = s.get_incident(id).unwrap().unwrap();
    assert_eq!((i.created_utc_ms, i.post_until_utc_ms, i.segments.clone()), (1_777_000_000_123, 1_777_000_099_999, vec![41, 42]));
    assert_eq!(s.list_notes(id).unwrap()[0].created_utc_ms, 1_777_000_555_321);
    assert_eq!(s.config_history(5).unwrap()[0].at_utc_ms, 1_777_000_777_654);
}

#[test]
fn control_without_a_key_the_same_metadata_is_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.db");
    {
        let s = Store::open(&path).unwrap();
        rich(&s);
    }
    assert!(file_contains(&path, "cpu_sustained") && file_contains(&path, "1777000000123"), "the check above must be able to fail");
}

const LEGACY_SCHEMA: &str = "
CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE config_history (id INTEGER PRIMARY KEY AUTOINCREMENT, at_utc_ms INTEGER NOT NULL, key TEXT NOT NULL, change TEXT NOT NULL);
CREATE TABLE notes (id INTEGER PRIMARY KEY AUTOINCREMENT, incident_id INTEGER NOT NULL, created_utc_ms INTEGER NOT NULL, text TEXT NOT NULL);
CREATE TABLE incidents (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, severity TEXT NOT NULL, created_utc_ms INTEGER NOT NULL,
    exe_name TEXT, summary TEXT NOT NULL, state TEXT NOT NULL, capture TEXT NOT NULL, post_until_utc_ms INTEGER NOT NULL, segments TEXT NOT NULL DEFAULT '');";

fn legacy_db(path: &std::path::Path, incidents: usize) {
    let c = rusqlite::Connection::open(path).unwrap();
    c.execute_batch(LEGACY_SCHEMA).unwrap();
    for n in 0..incidents {
        c.execute(
            "INSERT INTO incidents (kind, severity, created_utc_ms, exe_name, summary, state, capture, post_until_utc_ms, segments)
             VALUES ('cpu_sustained', 'critical', ?1, ?2, 'Sustained CPU synthetic', 'investigating', 'preserved', ?3, '41,42')",
            rusqlite::params![1_777_000_000_000_i64 + n as i64, EXE, 1_777_000_099_999_i64],
        )
        .unwrap();
        c.execute(
            "INSERT INTO notes (incident_id, created_utc_ms, text) VALUES (?1, 1777000555321, ?2)",
            rusqlite::params![n as i64 + 1, NOTE],
        )
        .unwrap();
    }
    c.execute("INSERT INTO config_history (at_utc_ms, key, change) VALUES (1777000777654, 'excluded_apps', 'added')", []).unwrap();
}

#[test]
fn an_old_database_is_converted_once_keeps_its_data_and_leaves_no_plaintext_or_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.db");
    legacy_db(&path, 3);
    for secret in ["cpu_sustained", NOTE, EXE] {
        assert!(file_contains(&path, secret), "control: the old file holds {secret} in plaintext");
    }
    assert!(file_has_int(&path, 1_777_000_000_000), "control: the old file holds the time in plaintext");
    {
        let s = Store::open_encrypted(&path, &KEY).unwrap();
        let all = s.list_incidents().unwrap();
        assert_eq!(all.iter().map(|i| i.id).collect::<Vec<_>>(), vec![3, 2, 1], "newest first");
        assert_eq!(all[0].created_utc_ms, 1_777_000_000_002);
        assert_eq!((all[0].exe_name.as_deref(), all[0].segments.clone()), (Some(EXE), vec![41, 42]));
        assert_eq!(s.list_notes(2).unwrap()[0].text, NOTE);
        assert_eq!(s.config_history(5).unwrap()[0].key, "excluded_apps");
        assert_eq!(s.create_incident(&incident(None)).unwrap(), 4, "ids continue where they were");
    }
    for secret in ["cpu_sustained", "critical", NOTE, EXE] {
        assert!(!file_contains(&path, secret), "plaintext survived the migration: {secret}");
    }
    for t in [1_777_000_000_000_i64, 1_777_000_000_002, 1_777_000_555_321, 1_777_000_777_654, 1_777_000_099_999] {
        assert!(!file_has_int(&path, t), "a time survived the migration in the clear: {t}");
    }
    let backup = dir.path().join("meta.db.pre-v2.bak");
    assert!(!backup.exists(), "the safety copy holds plaintext and is removed after a verified migration");
    // abrir de novo não migra nada e não recria a cópia
    Store::open_encrypted(&path, &KEY).unwrap();
    assert!(!backup.exists());
}

#[test]
fn the_screens_cost_stays_small_with_a_thousand_incidents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.db");
    let s = Store::open_encrypted(&path, &KEY).unwrap();
    for n in 0..1_000 {
        let mut i = incident(Some(EXE));
        i.created_utc_ms = n;
        s.create_incident(&i).unwrap();
    }
    let t = std::time::Instant::now();
    let all = s.list_incidents().unwrap();
    let list = t.elapsed();
    let t = std::time::Instant::now();
    let pending = s.pending_captures().unwrap();
    let pend = t.elapsed();
    println!("1000 incidents (debug build): list_incidents {list:?}, pending_captures {pend:?}");
    assert_eq!((all.len(), pending.len()), (1_000, 1_000));
    assert!(list.as_millis() < 1_500 && pend.as_millis() < 1_500, "too slow: {list:?} / {pend:?}");
}

#[test]
fn config_history_stays_readable_and_holds_no_values() {
    let s = Store::open_in_memory_encrypted(&KEY).unwrap();
    s.log_config_change(1, "excluded_apps", "added").unwrap();
    let h = s.config_history(5).unwrap();
    assert_eq!((h[0].key.as_str(), h[0].change.as_str()), ("excluded_apps", "added"));
}
