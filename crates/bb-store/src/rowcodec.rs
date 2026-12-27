//! Formato de uma linha do banco (#111): um bloco de texto por incidente, anotação e mudança de configuração.
//!
//! Tudo o que descreve o incidente (tipo, gravidade, horários, estado, captura, resumo, nome do executável,
//! segmentos) fica DENTRO do bloco, que é cifrado inteiro. O contexto autenticado inclui o `id` da linha:
//! um bloco não pode ser copiado para outra linha nem para outra tabela. Sem chave (dados de teste), o
//! mesmo bloco fica em texto claro.
//!
//! Formato do bloco, campos separados por TAB; `\`, TAB, LF e CR dentro de um texto viram `\\`, `\t`, `\n`, `\r`.

use crate::fieldcrypt::{is_encrypted, FieldCipher};
use crate::{CaptureState, ConfigChange, Incident, IncidentKind, InvestigationState, Note, Result, Severity, StoreError};

pub fn incident_ctx(id: i64) -> String {
    format!("incidents.row.{id}")
}
pub fn note_ctx(id: i64) -> String {
    format!("notes.row.{id}")
}
pub fn change_ctx(id: i64) -> String {
    format!("config_history.row.{id}")
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\t' => o.push_str("\\t"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            c => o.push(c),
        }
    }
    o
}

fn unesc(s: &str) -> Option<String> {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        o.push(match it.next()? {
            '\\' => '\\',
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            _ => return None,
        });
    }
    Some(o)
}

fn bad(what: &str) -> StoreError {
    StoreError(format!("stored {what} row is malformed"))
}

pub fn encode_incident(i: &Incident) -> String {
    let exe = match &i.exe_name {
        None => "-".to_owned(),
        Some(e) => format!("+{}", esc(e)),
    };
    let segs: Vec<String> = i.segments.iter().map(u64::to_string).collect();
    format!(
        "1\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        i.kind.as_str(),
        i.severity.as_str(),
        i.created_utc_ms,
        exe,
        esc(&i.summary),
        i.state.as_str(),
        i.capture.as_str(),
        i.post_until_utc_ms,
        segs.join(",")
    )
}

pub fn decode_incident(id: i64, s: &str) -> Result<Incident> {
    let f: Vec<&str> = s.split('\t').collect();
    if f.len() != 10 || f[0] != "1" {
        return Err(bad("incident"));
    }
    let exe_name = match f[4] {
        "-" => None,
        e => Some(unesc(e.strip_prefix('+').ok_or_else(|| bad("incident"))?).ok_or_else(|| bad("incident"))?),
    };
    Ok(Incident {
        id,
        kind: IncidentKind::parse(f[1]).ok_or_else(|| bad("incident"))?,
        severity: Severity::parse(f[2]).ok_or_else(|| bad("incident"))?,
        created_utc_ms: f[3].parse().map_err(|_| bad("incident"))?,
        exe_name,
        summary: unesc(f[5]).ok_or_else(|| bad("incident"))?,
        state: InvestigationState::parse(f[6]).ok_or_else(|| bad("incident"))?,
        capture: CaptureState::parse(f[7]).ok_or_else(|| bad("incident"))?,
        post_until_utc_ms: f[8].parse().map_err(|_| bad("incident"))?,
        segments: f[9].split(',').filter_map(|s| s.parse().ok()).collect(),
    })
}

pub fn encode_note(created_utc_ms: i64, text: &str) -> String {
    format!("{created_utc_ms}\t{}", esc(text))
}

pub fn decode_note(id: i64, incident_id: i64, s: &str) -> Result<Note> {
    let (t, text) = s.split_once('\t').ok_or_else(|| bad("note"))?;
    Ok(Note { id, incident_id, created_utc_ms: t.parse().map_err(|_| bad("note"))?, text: unesc(text).ok_or_else(|| bad("note"))? })
}

pub fn encode_change(at_utc_ms: i64, key: &str, change: &str) -> String {
    format!("{at_utc_ms}\t{}\t{}", esc(key), esc(change))
}

pub fn decode_change(id: i64, s: &str) -> Result<ConfigChange> {
    let f: Vec<&str> = s.split('\t').collect();
    if f.len() != 3 {
        return Err(bad("config history"));
    }
    Ok(ConfigChange {
        id,
        at_utc_ms: f[0].parse().map_err(|_| bad("config history"))?,
        key: unesc(f[1]).ok_or_else(|| bad("config history"))?,
        change: unesc(f[2]).ok_or_else(|| bad("config history"))?,
    })
}

pub fn seal(cipher: Option<&FieldCipher>, ctx: &str, v: &str) -> String {
    match cipher {
        Some(c) => c.encrypt(ctx, v),
        None => v.to_owned(),
    }
}

pub fn open(cipher: Option<&FieldCipher>, ctx: &str, stored: &str) -> Result<String> {
    match cipher {
        Some(c) => c.decrypt(ctx, stored).ok_or_else(|| StoreError("cannot decrypt a stored field (wrong key or tampered data)".into())),
        None if is_encrypted(stored) => Err(StoreError("stored data is encrypted but no key was provided".into())),
        None => Ok(stored.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Incident {
        Incident {
            id: 7,
            kind: IncidentKind::AppHang,
            severity: Severity::Warning,
            created_utc_ms: 1_700_000_000_123,
            exe_name: Some("odd\tname\\x.exe".into()),
            summary: "line\nbreak".into(),
            state: InvestigationState::Investigating,
            capture: CaptureState::Preserved,
            post_until_utc_ms: 1_700_000_100_000,
            segments: vec![3, 4, 9],
        }
    }

    #[test]
    fn an_incident_round_trips_with_awkward_text() {
        let i = sample();
        assert_eq!(decode_incident(7, &encode_incident(&i)).unwrap(), i);
        let none = Incident { exe_name: None, segments: vec![], ..sample() };
        assert_eq!(decode_incident(7, &encode_incident(&none)).unwrap(), none);
        let empty = Incident { exe_name: Some(String::new()), ..sample() };
        assert_eq!(decode_incident(7, &encode_incident(&empty)).unwrap(), empty, "an empty name is not the same as no name");
    }

    #[test]
    fn notes_and_changes_round_trip() {
        let n = decode_note(2, 5, &encode_note(99, "a\tb\nc\\d")).unwrap();
        assert_eq!((n.id, n.incident_id, n.created_utc_ms, n.text.as_str()), (2, 5, 99, "a\tb\nc\\d"));
        let c = decode_change(4, &encode_change(11, "excluded_apps", "added")).unwrap();
        assert_eq!((c.id, c.at_utc_ms, c.key.as_str(), c.change.as_str()), (4, 11, "excluded_apps", "added"));
    }

    #[test]
    fn malformed_blocks_are_errors_never_panics() {
        for s in ["", "1", "2\tmanual", "1\tmanual\tinfo\tx\t-\t\tnew\tcapturing\t1\t", "1\tnope\tinfo\t1\t-\t\tnew\tcapturing\t1\t"] {
            assert!(decode_incident(1, s).is_err(), "{s:?}");
        }
        assert!(decode_incident(1, "1\tmanual\tinfo\t1\t+bad\\q\t\tnew\tcapturing\t1\t").is_err());
        assert!(decode_note(1, 1, "no tab").is_err());
        assert!(decode_change(1, "1\tonly").is_err());
    }

    #[test]
    fn a_sealed_block_is_tied_to_its_row() {
        let c = FieldCipher::new(&[4; 32]);
        let b = seal(Some(&c), &incident_ctx(1), &encode_incident(&sample()));
        assert!(open(Some(&c), &incident_ctx(1), &b).is_ok());
        assert!(open(Some(&c), &incident_ctx(2), &b).is_err(), "another row");
        assert!(open(Some(&c), &note_ctx(1), &b).is_err(), "another table");
    }
}
