//! Metadados locais em SQLite: incidentes e seus manifestos de evidência.
//!
//! Sem campos de texto livre: o resumo de um incidente é gerado a partir de
//! enums e números. Os dados de atividade em si ficam nos segmentos cifrados.

mod fieldcrypt;
mod legacy;
mod rowcodec;

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

use fieldcrypt::{is_encrypted, FieldCipher};

macro_rules! text_enum {
    ($name:ident { $($variant:ident => $s:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name { $($variant),+ }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $s),+ }
            }
            pub fn parse(s: &str) -> Option<Self> {
                match s { $($s => Some($name::$variant),)+ _ => None }
            }
        }
    };
}

text_enum!(IncidentKind {
    Manual => "manual",
    CpuSustained => "cpu_sustained",
    MemoryHigh => "memory_high",
    UnexpectedExit => "unexpected_exit",
    AppHang => "app_hang",
    UnexpectedShutdown => "unexpected_shutdown",
    BlueScreen => "blue_screen",
    HardwareError => "hardware_error",
    Throttling => "throttling",
});
text_enum!(Severity { Info => "info", Warning => "warning", Critical => "critical" });
text_enum!(InvestigationState {
    New => "new",
    Investigating => "investigating",
    Resolved => "resolved",
    Dismissed => "dismissed",
});
text_enum!(CaptureState { Capturing => "capturing", Preserved => "preserved" });

#[derive(Clone, Debug)]
pub struct NewIncident {
    pub kind: IncidentKind,
    pub severity: Severity,
    pub created_utc_ms: i64,
    /// Só o nome do executável, e apenas quando o Guard permitiu o evento de origem.
    pub exe_name: Option<String>,
    pub summary: String,
    pub post_until_utc_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incident {
    pub id: i64,
    pub kind: IncidentKind,
    pub severity: Severity,
    pub created_utc_ms: i64,
    pub exe_name: Option<String>,
    pub summary: String,
    pub state: InvestigationState,
    pub capture: CaptureState,
    pub post_until_utc_ms: i64,
    /// Manifesto: índices dos segmentos de evidência.
    pub segments: Vec<u64>,
}

#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "store error: {}", self.0)
    }
}
impl std::error::Error for StoreError {}
impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// Cifrado quando o `Store` é aberto com chave: tudo o que descreve um incidente (tipo, gravidade, horários,
/// estado, captura, resumo, nome do executável, segmentos), as anotações (texto e horário), o histórico de
/// configuração (horário, chave e tipo de mudança) e os valores das configurações. Cada incidente, anotação e
/// mudança é UMA linha cifrada inteira, ligada ao próprio `id` (veja `rowcodec`). Continuam em claro só os
/// ids, a quantidade de linhas e a que incidente cada anotação pertence.
pub struct Store {
    conn: Connection,
    cipher: Option<FieldCipher>,
}

/// Anotação escrita pelo próprio usuário sobre um incidente. É texto livre do usuário
/// (nunca preenchida automaticamente); cifrada quando o `Store` tem chave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub id: i64,
    pub incident_id: i64,
    pub created_utc_ms: i64,
    pub text: String,
}

/// Registro mínimo de mudança de configuração: só qual chave e o tipo de mudança,
/// nunca o valor (que poderia ser o nome de um app).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigChange {
    pub id: i64,
    pub at_utc_ms: i64,
    pub key: String,
    pub change: String,
}

/// Quantas mudanças de configuração o histórico guarda (as mais recentes).
pub const MAX_CONFIG_HISTORY: usize = 1_000;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS config_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    data TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS notes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    incident_id INTEGER NOT NULL,
    data TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS incidents (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    data TEXT NOT NULL
);";

impl Store {
    /// Sem cifra de campos (dados de teste e sem chave disponível).
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::init(Connection::open(path)?, None)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, None)
    }

    /// Com cifra dos campos sensíveis. Dados antigos em texto claro, ou no formato antigo de colunas, são
    /// migrados na hora (uma vez, com cópia de segurança e verificação). Se a chave estiver errada, os campos
    /// cifrados não abrem (nunca voltam como texto claro).
    pub fn open_encrypted(path: impl AsRef<Path>, master_key: &[u8; 32]) -> Result<Self> {
        Self::init(Connection::open(path)?, Some(FieldCipher::new(master_key)))
    }

    pub fn open_in_memory_encrypted(master_key: &[u8; 32]) -> Result<Self> {
        Self::init(Connection::open_in_memory()?, Some(FieldCipher::new(master_key)))
    }

    fn init(conn: Connection, cipher: Option<FieldCipher>) -> Result<Self> {
        Self::init_with(conn, cipher, &|| Ok(()))
    }

    /// `before_commit` existe para o teste simular uma falha no meio da migração.
    fn init_with(conn: Connection, cipher: Option<FieldCipher>, before_commit: &dyn Fn() -> Result<()>) -> Result<Self> {
        // Conteúdo apagado (incidentes, anotações) é sobrescrito no arquivo, não só desvinculado.
        conn.execute_batch("PRAGMA secure_delete = ON;")?;
        if legacy::is_legacy(&conn)? {
            legacy::migrate(&conn, cipher.as_ref(), before_commit)?;
        }
        conn.execute_batch(SCHEMA)?;
        let s = Self { conn, cipher };
        s.migrate_plaintext()?;
        Ok(s)
    }

    fn seal(&self, ctx: &str, v: &str) -> String {
        rowcodec::seal(self.cipher.as_ref(), ctx, v)
    }

    fn open_field(&self, ctx: &str, stored: &str) -> Result<String> {
        rowcodec::open(self.cipher.as_ref(), ctx, stored)
    }

    /// Cifra o que ainda estiver em texto claro e limpa páginas livres do arquivo (`VACUUM`).
    fn migrate_plaintext(&self) -> Result<()> {
        let Some(c) = &self.cipher else { return Ok(()) };
        let mut changed = false;

        let tables: [(&str, fn(i64) -> String); 3] =
            [("incidents", rowcodec::incident_ctx), ("notes", rowcodec::note_ctx), ("config_history", rowcodec::change_ctx)];
        for (table, ctx) in tables {
            let rows: Vec<(i64, String)> = self
                .conn
                .prepare(&format!("SELECT id, data FROM {table}"))?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (id, v) in rows.into_iter().filter(|(_, v)| !is_encrypted(v)) {
                let e = c.encrypt(&ctx(id), &v);
                self.conn.execute(&format!("UPDATE {table} SET data = ?1 WHERE id = ?2"), params![e, id])?;
                changed = true;
            }
        }

        let rows: Vec<(String, String)> = self
            .conn
            .prepare("SELECT key, value FROM settings")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (k, v) in rows.into_iter().filter(|(_, v)| !is_encrypted(v)) {
            let e = c.encrypt(&format!("settings.{k}"), &v);
            self.conn.execute("UPDATE settings SET value = ?1 WHERE key = ?2", params![e, k])?;
            changed = true;
        }

        if changed {
            self.conn.execute_batch("VACUUM;")?;
        }
        Ok(())
    }

    fn incident_from_row(&self, id: i64, data: &str) -> Result<Incident> {
        rowcodec::decode_incident(id, &self.open_field(&rowcodec::incident_ctx(id), data)?)
    }

    fn write_incident(&self, i: &Incident) -> Result<()> {
        let data = self.seal(&rowcodec::incident_ctx(i.id), &rowcodec::encode_incident(i));
        self.conn.execute("UPDATE incidents SET data = ?1 WHERE id = ?2", params![data, i.id])?;
        Ok(())
    }

    /// Lê, muda e regrava um incidente (os campos estão dentro do bloco cifrado, não há UPDATE por coluna).
    fn modify_incident(&self, id: i64, f: impl FnOnce(&mut Incident)) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        if let Some(mut i) = self.get_incident(id)? {
            f(&mut i);
            self.write_incident(&i)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn create_incident(&self, n: &NewIncident) -> Result<i64> {
        let tx = self.conn.unchecked_transaction()?;
        // O contexto cifrado inclui o id, então o id é reservado primeiro e o bloco gravado em seguida.
        self.conn.execute("INSERT INTO incidents (data) VALUES ('')", [])?;
        let id = self.conn.last_insert_rowid();
        self.write_incident(&Incident {
            id,
            kind: n.kind,
            severity: n.severity,
            created_utc_ms: n.created_utc_ms,
            exe_name: n.exe_name.clone(),
            summary: n.summary.clone(),
            state: InvestigationState::New,
            capture: CaptureState::Capturing,
            post_until_utc_ms: n.post_until_utc_ms,
            segments: Vec::new(),
        })?;
        tx.commit()?;
        Ok(id)
    }

    pub fn get_incident(&self, id: i64) -> Result<Option<Incident>> {
        let raw: Option<String> = self.conn.query_row("SELECT data FROM incidents WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        raw.map(|d| self.incident_from_row(id, &d)).transpose()
    }

    fn all_incidents(&self) -> Result<Vec<Incident>> {
        let mut st = self.conn.prepare("SELECT id, data FROM incidents ORDER BY id")?;
        let raw = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        raw.into_iter().map(|(id, d)| self.incident_from_row(id, &d)).collect()
    }

    /// Mais recentes primeiro. Sem horário em claro no banco, ordena aqui (o volume de incidentes é pequeno).
    pub fn list_incidents(&self) -> Result<Vec<Incident>> {
        let mut all = self.all_incidents()?;
        all.sort_by(|a, b| b.created_utc_ms.cmp(&a.created_utc_ms).then(b.id.cmp(&a.id)));
        Ok(all)
    }

    pub fn pending_captures(&self) -> Result<Vec<Incident>> {
        Ok(self.all_incidents()?.into_iter().filter(|i| i.capture == CaptureState::Capturing).collect())
    }

    pub fn set_segments(&self, id: i64, segments: &[u64]) -> Result<()> {
        self.modify_incident(id, |i| i.segments = segments.to_vec())
    }

    pub fn set_capture_state(&self, id: i64, c: CaptureState) -> Result<()> {
        self.modify_incident(id, |i| i.capture = c)
    }

    pub fn set_investigation_state(&self, id: i64, s: InvestigationState) -> Result<()> {
        self.modify_incident(id, |i| i.state = s)
    }

    /// Remove o incidente e suas anotações.
    pub fn delete_incident(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM notes WHERE incident_id = ?1", [id])?;
        self.conn.execute("DELETE FROM incidents WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn add_note(&self, incident_id: i64, created_utc_ms: i64, text: &str) -> Result<i64> {
        let tx = self.conn.unchecked_transaction()?;
        self.conn.execute("INSERT INTO notes (incident_id, data) VALUES (?1, '')", [incident_id])?;
        let id = self.conn.last_insert_rowid();
        let data = self.seal(&rowcodec::note_ctx(id), &rowcodec::encode_note(created_utc_ms, text));
        self.conn.execute("UPDATE notes SET data = ?1 WHERE id = ?2", params![data, id])?;
        tx.commit()?;
        Ok(id)
    }

    pub fn list_notes(&self, incident_id: i64) -> Result<Vec<Note>> {
        let mut st = self.conn.prepare("SELECT id, data FROM notes WHERE incident_id = ?1 ORDER BY id")?;
        let raw =
            st.query_map([incident_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        raw.into_iter().map(|(id, d)| rowcodec::decode_note(id, incident_id, &self.open_field(&rowcodec::note_ctx(id), &d)?)).collect()
    }

    pub fn delete_note(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM notes WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let raw: Option<String> = self.conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?;
        raw.map(|v| self.open_field(&format!("settings.{key}"), &v)).transpose()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let stored = self.seal(&format!("settings.{key}"), value);
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, stored],
        )?;
        Ok(())
    }

    pub fn log_config_change(&self, at_utc_ms: i64, key: &str, change: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        self.conn.execute("INSERT INTO config_history (data) VALUES ('')", [])?;
        let id = self.conn.last_insert_rowid();
        let data = self.seal(&rowcodec::change_ctx(id), &rowcodec::encode_change(at_utc_ms, key, change));
        self.conn.execute("UPDATE config_history SET data = ?1 WHERE id = ?2", params![data, id])?;
        // Teto: só as `MAX_CONFIG_HISTORY` mudanças mais recentes ficam (cada linha é só chave + tipo de mudança).
        self.conn.execute(
            "DELETE FROM config_history WHERE id <= (SELECT MAX(id) FROM config_history) - ?1",
            params![MAX_CONFIG_HISTORY as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Mais recentes primeiro.
    pub fn config_history(&self, limit: usize) -> Result<Vec<ConfigChange>> {
        let mut st = self.conn.prepare("SELECT id, data FROM config_history ORDER BY id DESC LIMIT ?1")?;
        let raw =
            st.query_map([limit as i64], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        raw.into_iter().map(|(id, d)| rowcodec::decode_change(id, &self.open_field(&rowcodec::change_ctx(id), &d)?)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_inc(t: i64) -> NewIncident {
        NewIncident {
            kind: IncidentKind::Manual,
            severity: Severity::Info,
            created_utc_ms: t,
            exe_name: None,
            summary: "manual capture".into(),
            post_until_utc_ms: t + 100,
        }
    }

    #[test]
    fn create_get_update_delete() {
        let s = Store::open_in_memory().unwrap();
        let id = s.create_incident(&new_inc(10)).unwrap();
        let i = s.get_incident(id).unwrap().unwrap();
        assert_eq!((i.state, i.capture), (InvestigationState::New, CaptureState::Capturing));
        s.set_segments(id, &[3, 4]).unwrap();
        s.set_capture_state(id, CaptureState::Preserved).unwrap();
        s.set_investigation_state(id, InvestigationState::Investigating).unwrap();
        let i = s.get_incident(id).unwrap().unwrap();
        assert_eq!(i.segments, vec![3, 4]);
        assert_eq!(i.capture, CaptureState::Preserved);
        assert_eq!(i.state, InvestigationState::Investigating);
        s.delete_incident(id).unwrap();
        assert!(s.get_incident(id).unwrap().is_none());
    }

    #[test]
    fn list_is_newest_first_and_pending_only_lists_capturing() {
        let s = Store::open_in_memory().unwrap();
        let a = s.create_incident(&new_inc(10)).unwrap();
        let b = s.create_incident(&new_inc(20)).unwrap();
        s.set_capture_state(a, CaptureState::Preserved).unwrap();
        let ids: Vec<i64> = s.list_incidents().unwrap().iter().map(|i| i.id).collect();
        assert_eq!(ids, vec![b, a]);
        let pending: Vec<i64> = s.pending_captures().unwrap().iter().map(|i| i.id).collect();
        assert_eq!(pending, vec![b]);
    }

    #[test]
    fn notes_belong_to_an_incident_and_go_away_with_it() {
        let s = Store::open_in_memory().unwrap();
        let a = s.create_incident(&new_inc(1)).unwrap();
        let b = s.create_incident(&new_inc(2)).unwrap();
        s.add_note(a, 10, "first").unwrap();
        s.add_note(a, 11, "second").unwrap();
        s.add_note(b, 12, "other").unwrap();
        let texts: Vec<String> = s.list_notes(a).unwrap().into_iter().map(|n| n.text).collect();
        assert_eq!(texts, vec!["first", "second"]);
        s.delete_incident(a).unwrap();
        assert!(s.list_notes(a).unwrap().is_empty());
        assert_eq!(s.list_notes(b).unwrap().len(), 1);
    }

    #[test]
    fn settings_upsert_and_default_to_none() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.get_setting("k").unwrap(), None);
        s.set_setting("k", "1").unwrap();
        s.set_setting("k", "2").unwrap();
        assert_eq!(s.get_setting("k").unwrap().as_deref(), Some("2"));
    }

    #[test]
    fn config_history_never_grows_past_its_cap_and_keeps_the_newest() {
        let s = Store::open_in_memory().unwrap();
        let total = MAX_CONFIG_HISTORY + 25;
        for i in 0..total {
            s.log_config_change(i as i64, "synth_key", "changed").unwrap();
        }
        let h = s.config_history(usize::MAX >> 1).unwrap();
        assert_eq!(h.len(), MAX_CONFIG_HISTORY);
        assert_eq!(h[0].at_utc_ms, (total - 1) as i64, "newest first");
        assert_eq!(h.last().unwrap().at_utc_ms, 25, "the 25 oldest were dropped");
    }

    #[test]
    fn config_history_is_newest_first_and_limited() {
        let s = Store::open_in_memory().unwrap();
        for i in 0..5 {
            s.log_config_change(i, "excluded_apps", "changed").unwrap();
        }
        let h = s.config_history(3).unwrap();
        assert_eq!(h.len(), 3);
        assert_eq!(h[0].at_utc_ms, 4);
    }

    #[test]
    fn persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("meta.db");
        let id = Store::open(&p).unwrap().create_incident(&new_inc(5)).unwrap();
        assert!(Store::open(&p).unwrap().get_incident(id).unwrap().is_some());
    }
}
