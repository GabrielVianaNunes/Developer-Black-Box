//! Migração única do formato antigo (colunas em claro) para o formato de uma linha cifrada (#111).
//!
//! Garantias: (1) cópia de segurança do arquivo antes de mexer; (2) tudo numa transação, de modo que uma
//! falha ou interrupção deixa o banco antigo exatamente como estava; (3) o que foi gravado é lido de volta,
//! decifrado e comparado com o original antes de confirmar; (4) a cópia de segurança, que tem os dados
//! em claro, é apagada só depois do sucesso (e fica se a migração falhar, para a pessoa poder recuperar).

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};

use crate::fieldcrypt::FieldCipher;
use crate::rowcodec::{
    change_ctx, decode_change, decode_incident, decode_note, encode_change, encode_incident, encode_note, incident_ctx, note_ctx, open,
    seal,
};
use crate::{CaptureState, ConfigChange, Incident, IncidentKind, InvestigationState, Note, Result, Severity, StoreError};

/// O banco tem a tabela `incidents` do formato antigo (coluna `kind` em claro)?
pub fn is_legacy(conn: &Connection) -> Result<bool> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_table_info('incidents') WHERE name = 'kind'", [], |r| r.get(0))?;
    Ok(n > 0)
}

fn backup_path(conn: &Connection) -> Option<PathBuf> {
    let p = conn.path()?;
    if p.is_empty() {
        return None;
    }
    Some(PathBuf::from(format!("{p}.pre-v2.bak")))
}

/// Sobrescreve com zeros e remove (melhor esforço: a cópia tem dados em claro).
fn wipe(p: &Path) {
    if let Ok(m) = fs::metadata(p) {
        let _ = fs::write(p, vec![0u8; m.len() as usize]);
    }
    let _ = fs::remove_file(p);
}

pub fn migrate(conn: &Connection, cipher: Option<&FieldCipher>, before_commit: &dyn Fn() -> Result<()>) -> Result<()> {
    let backup = backup_path(conn);
    if let Some(b) = &backup {
        let _ = fs::remove_file(b); // sobra de uma tentativa anterior
        conn.execute("VACUUM INTO ?1", [b.to_string_lossy().as_ref()])?;
    }
    copy_all(conn, cipher, before_commit)?;
    // Páginas livres com o conteúdo antigo saem do arquivo.
    conn.execute_batch("VACUUM;")?;
    if let Some(b) = backup {
        wipe(&b);
    }
    Ok(())
}

fn bad_col(c: usize) -> rusqlite::Error {
    rusqlite::Error::InvalidColumnType(c, "enum".into(), rusqlite::types::Type::Text)
}

fn read_incidents(conn: &Connection, cipher: Option<&FieldCipher>) -> Result<Vec<Incident>> {
    let mut st = conn.prepare(
        "SELECT id, kind, severity, created_utc_ms, exe_name, summary, state, capture, post_until_utc_ms, segments FROM incidents ORDER BY id",
    )?;
    let raw = st
        .query_map([], |r| {
            let segs: String = r.get(9)?;
            Ok(Incident {
                id: r.get(0)?,
                kind: IncidentKind::parse(&r.get::<_, String>(1)?).ok_or_else(|| bad_col(1))?,
                severity: Severity::parse(&r.get::<_, String>(2)?).ok_or_else(|| bad_col(2))?,
                created_utc_ms: r.get(3)?,
                exe_name: r.get(4)?,
                summary: r.get(5)?,
                state: InvestigationState::parse(&r.get::<_, String>(6)?).ok_or_else(|| bad_col(6))?,
                capture: CaptureState::parse(&r.get::<_, String>(7)?).ok_or_else(|| bad_col(7))?,
                post_until_utc_ms: r.get(8)?,
                segments: segs.split(',').filter_map(|s| s.parse().ok()).collect(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raw.into_iter()
        .map(|mut i| {
            if let Some(e) = i.exe_name.take() {
                i.exe_name = Some(open(cipher, "incidents.exe_name", &e)?);
            }
            Ok(i)
        })
        .collect()
}

fn read_notes(conn: &Connection, cipher: Option<&FieldCipher>) -> Result<Vec<Note>> {
    let mut st = conn.prepare("SELECT id, incident_id, created_utc_ms, text FROM notes ORDER BY id")?;
    let raw = st
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raw.into_iter()
        .map(|(id, incident_id, created_utc_ms, text)| {
            Ok(Note { id, incident_id, created_utc_ms, text: open(cipher, "notes.text", &text)? })
        })
        .collect()
}

fn read_changes(conn: &Connection) -> Result<Vec<ConfigChange>> {
    let mut st = conn.prepare("SELECT id, at_utc_ms, key, change FROM config_history ORDER BY id")?;
    let rows = st
        .query_map([], |r| Ok(ConfigChange { id: r.get(0)?, at_utc_ms: r.get(1)?, key: r.get(2)?, change: r.get(3)? }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn sequence(conn: &Connection, table: &str) -> Result<i64> {
    Ok(conn.query_row("SELECT seq FROM sqlite_sequence WHERE name = ?1", [table], |r| r.get(0)).optional()?.unwrap_or(0))
}

type Rows<'a> = (&'a [Incident], &'a [Note], &'a [ConfigChange]);

/// O que foi lido de volta (decifrado) precisa ser idêntico ao que havia antes de converter.
fn same_as_original(written: Rows, original: Rows) -> Result<()> {
    if written != original {
        return Err(StoreError("migration check failed: what was written does not match the original".into()));
    }
    Ok(())
}

fn copy_all(conn: &Connection, cipher: Option<&FieldCipher>, before_commit: &dyn Fn() -> Result<()>) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    let incidents = read_incidents(&tx, cipher)?;
    let notes = read_notes(&tx, cipher)?;
    let changes = read_changes(&tx)?;
    let seq = (sequence(&tx, "incidents")?, sequence(&tx, "notes")?, sequence(&tx, "config_history")?);

    tx.execute_batch(
        "CREATE TABLE incidents_v2 (id INTEGER PRIMARY KEY AUTOINCREMENT, data TEXT NOT NULL);
         CREATE TABLE notes_v2 (id INTEGER PRIMARY KEY AUTOINCREMENT, incident_id INTEGER NOT NULL, data TEXT NOT NULL);
         CREATE TABLE config_history_v2 (id INTEGER PRIMARY KEY AUTOINCREMENT, data TEXT NOT NULL);",
    )?;
    for i in &incidents {
        tx.execute(
            "INSERT INTO incidents_v2 (id, data) VALUES (?1, ?2)",
            params![i.id, seal(cipher, &incident_ctx(i.id), &encode_incident(i))],
        )?;
    }
    for n in &notes {
        tx.execute(
            "INSERT INTO notes_v2 (id, incident_id, data) VALUES (?1, ?2, ?3)",
            params![n.id, n.incident_id, seal(cipher, &note_ctx(n.id), &encode_note(n.created_utc_ms, &n.text))],
        )?;
    }
    for c in &changes {
        tx.execute(
            "INSERT INTO config_history_v2 (id, data) VALUES (?1, ?2)",
            params![c.id, seal(cipher, &change_ctx(c.id), &encode_change(c.at_utc_ms, &c.key, &c.change))],
        )?;
    }

    // Verificação: lê de volta o que foi gravado, decifra e compara com o original.
    let back_i: Vec<(i64, String)> = tx
        .prepare("SELECT id, data FROM incidents_v2 ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let back_i: Vec<Incident> =
        back_i.into_iter().map(|(id, d)| decode_incident(id, &open(cipher, &incident_ctx(id), &d)?)).collect::<Result<_>>()?;
    let back_n: Vec<(i64, i64, String)> = tx
        .prepare("SELECT id, incident_id, data FROM notes_v2 ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let back_n: Vec<Note> =
        back_n.into_iter().map(|(id, inc, d)| decode_note(id, inc, &open(cipher, &note_ctx(id), &d)?)).collect::<Result<_>>()?;
    let back_c: Vec<(i64, String)> = tx
        .prepare("SELECT id, data FROM config_history_v2 ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let back_c: Vec<ConfigChange> =
        back_c.into_iter().map(|(id, d)| decode_change(id, &open(cipher, &change_ctx(id), &d)?)).collect::<Result<_>>()?;
    same_as_original((&back_i[..], &back_n[..], &back_c[..]), (&incidents[..], &notes[..], &changes[..]))?;
    before_commit()?;

    tx.execute_batch(
        "DROP TABLE incidents; DROP TABLE notes; DROP TABLE config_history;
         ALTER TABLE incidents_v2 RENAME TO incidents;
         ALTER TABLE notes_v2 RENAME TO notes;
         ALTER TABLE config_history_v2 RENAME TO config_history;",
    )?;
    // O contador de ids nunca volta atrás (um id apagado não é reaproveitado).
    for (name, old, max) in [
        ("incidents", seq.0, incidents.iter().map(|i| i.id).max()),
        ("notes", seq.1, notes.iter().map(|n| n.id).max()),
        ("config_history", seq.2, changes.iter().map(|c| c.id).max()),
    ] {
        let next = old.max(max.unwrap_or(0));
        tx.execute("DELETE FROM sqlite_sequence WHERE name = ?1", [name])?;
        if next > 0 {
            tx.execute("INSERT INTO sqlite_sequence (name, seq) VALUES (?1, ?2)", params![name, next])?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    const KEY: [u8; 32] = [5; 32];

    const OLD: &str = "
    CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE config_history (id INTEGER PRIMARY KEY AUTOINCREMENT, at_utc_ms INTEGER NOT NULL, key TEXT NOT NULL, change TEXT NOT NULL);
    CREATE TABLE notes (id INTEGER PRIMARY KEY AUTOINCREMENT, incident_id INTEGER NOT NULL, created_utc_ms INTEGER NOT NULL, text TEXT NOT NULL);
    CREATE TABLE incidents (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, severity TEXT NOT NULL, created_utc_ms INTEGER NOT NULL,
        exe_name TEXT, summary TEXT NOT NULL, state TEXT NOT NULL, capture TEXT NOT NULL, post_until_utc_ms INTEGER NOT NULL,
        segments TEXT NOT NULL DEFAULT '');";

    fn old_db(path: &Path, exe: impl Fn(i64) -> Option<String>, kind: &str) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(OLD).unwrap();
        for n in 1..=3_i64 {
            c.execute(
                "INSERT INTO incidents (kind, severity, created_utc_ms, exe_name, summary, state, capture, post_until_utc_ms, segments)
                 VALUES (?1, 'warning', ?2, ?3, 'synthetic', 'new', 'preserved', ?4, '1,2')",
                params![if n == 2 { kind } else { "manual" }, 1000 * n, exe(n), 1000 * n + 5],
            )
            .unwrap();
        }
        c.execute("INSERT INTO notes (incident_id, created_utc_ms, text) VALUES (1, 7, 'synthetic note')", []).unwrap();
        c.execute("INSERT INTO config_history (at_utc_ms, key, change) VALUES (9, 'k', 'added')", []).unwrap();
        c.execute("DELETE FROM incidents WHERE id = 3", []).unwrap(); // o contador de ids fica em 3
    }

    fn still_old(path: &Path) -> bool {
        is_legacy(&Connection::open(path).unwrap()).unwrap()
    }

    #[test]
    fn an_interrupted_migration_leaves_the_old_database_untouched_and_the_next_open_finishes_it() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("meta.db");
        old_db(&p, |n| Some(format!("app{n}.exe")), "manual");
        let before = fs::read(&p).unwrap();
        let fail =
            Store::init_with(Connection::open(&p).unwrap(), Some(FieldCipher::new(&KEY)), &|| Err(StoreError("simulated stop".into())));
        assert!(fail.is_err());
        assert!(still_old(&p), "rolled back to the old format");
        // o conteúdo do banco não mudou (só pode ter ficado a cópia de segurança)
        let c = Connection::open(&p).unwrap();
        assert_eq!(c.query_row("SELECT COUNT(*) FROM incidents", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        assert_eq!(c.query_row("SELECT exe_name FROM incidents WHERE id = 1", [], |r| r.get::<_, String>(0)).unwrap(), "app1.exe");
        drop(c);
        assert!(!before.is_empty());
        assert!(dir.path().join("meta.db.pre-v2.bak").exists(), "a failed migration keeps the safety copy");
        // a cópia de segurança abre e tem os dados antigos
        let b = Connection::open(dir.path().join("meta.db.pre-v2.bak")).unwrap();
        assert_eq!(b.query_row("SELECT COUNT(*) FROM incidents", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        drop(b);

        let s = Store::open_encrypted(&p, &KEY).unwrap();
        assert!(!still_old(&p));
        assert_eq!(s.list_incidents().unwrap().len(), 2);
        assert_eq!(s.get_incident(1).unwrap().unwrap().exe_name.as_deref(), Some("app1.exe"));
        assert!(!dir.path().join("meta.db.pre-v2.bak").exists(), "removed after the verified migration");
    }

    #[test]
    fn a_bad_row_stops_the_migration_without_touching_anything() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("meta.db");
        old_db(&p, |_| None, "not_a_kind");
        assert!(Store::open_encrypted(&p, &KEY).is_err());
        assert!(still_old(&p), "the old database was not converted and was not damaged");
        let c = Connection::open(&p).unwrap();
        assert_eq!(c.query_row("SELECT COUNT(*) FROM incidents", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        assert_eq!(c.query_row("SELECT COUNT(*) FROM notes", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn old_encrypted_names_migrate_with_the_same_key_and_never_without_it() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("meta.db");
        let c = FieldCipher::new(&KEY);
        old_db(&p, |n| Some(c.encrypt("incidents.exe_name", &format!("secret{n}.exe"))), "manual");

        assert!(Store::open(&p).is_err(), "no key: cannot read the old encrypted names, so nothing is converted");
        assert!(still_old(&p));
        assert!(Store::open_encrypted(&p, &[6; 32]).is_err(), "wrong key");
        assert!(still_old(&p));

        let s = Store::open_encrypted(&p, &KEY).unwrap();
        assert_eq!(s.get_incident(1).unwrap().unwrap().exe_name.as_deref(), Some("secret1.exe"));
        assert_eq!(s.list_notes(1).unwrap()[0].text, "synthetic note");
    }

    #[test]
    fn an_empty_old_database_converts_and_ids_never_go_back() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("meta.db");
        Connection::open(&p).unwrap().execute_batch(OLD).unwrap();
        let s = Store::open_encrypted(&p, &KEY).unwrap();
        assert!(s.list_incidents().unwrap().is_empty());
        drop(s);

        let q = dir.path().join("deleted.db");
        old_db(&q, |_| None, "manual"); // o maior id (3) foi apagado
        let s = Store::open_encrypted(&q, &KEY).unwrap();
        let id = s
            .create_incident(&crate::NewIncident {
                kind: IncidentKind::Manual,
                severity: Severity::Info,
                created_utc_ms: 1,
                exe_name: None,
                summary: "s".into(),
                post_until_utc_ms: 2,
            })
            .unwrap();
        assert_eq!(id, 4, "a deleted id is not reused");
    }

    #[test]
    fn the_check_refuses_any_difference_between_what_was_written_and_the_original() {
        let i = Incident {
            id: 1,
            kind: IncidentKind::Manual,
            severity: Severity::Info,
            created_utc_ms: 5,
            exe_name: None,
            summary: "s".into(),
            state: InvestigationState::New,
            capture: CaptureState::Preserved,
            post_until_utc_ms: 6,
            segments: vec![1],
        };
        let n = Note { id: 1, incident_id: 1, created_utc_ms: 7, text: "t".into() };
        let c = ConfigChange { id: 1, at_utc_ms: 8, key: "k".into(), change: "added".into() };
        let ok = same_as_original((&[i.clone()], &[n.clone()], &[c.clone()]), (&[i.clone()], &[n.clone()], &[c.clone()]));
        assert!(ok.is_ok());
        let off = Incident { created_utc_ms: 6, ..i.clone() };
        assert!(same_as_original((&[off], &[n.clone()], &[c.clone()]), (&[i.clone()], &[n.clone()], &[c.clone()])).is_err());
        assert!(same_as_original((&[i.clone()], &[], &[c.clone()]), (&[i.clone()], &[n.clone()], &[c.clone()])).is_err(), "a missing note");
        let off = ConfigChange { key: "other".into(), ..c.clone() };
        assert!(same_as_original((&[i.clone()], &[n.clone()], &[off]), (&[i], &[n], &[c])).is_err());
    }

    #[test]
    fn the_new_format_is_not_migrated_again() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("meta.db");
        Store::open_encrypted(&p, &KEY).unwrap();
        assert!(!is_legacy(&Connection::open(&p).unwrap()).unwrap());
        Store::open_encrypted(&p, &KEY).unwrap();
        assert!(!dir.path().join("meta.db.pre-v2.bak").exists());
    }
}
