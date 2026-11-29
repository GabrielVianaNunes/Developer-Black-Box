//! Leitura de uma exportação vinda de FORA (de outra máquina), só para mostrar na tela. É entrada não confiável.
//!
//! Nada do arquivo passa adiante como veio: o resultado é reconstruído campo a campo, só com números e com textos que
//! pertencem a listas fechadas (a única exceção é o nome de executável, que passa pelas regras de `ExeName`, as mesmas da
//! gravação). Campo desconhecido é ignorado; linha com valor fora do esquema é descartada e apenas contada. Anotações
//! nunca são lidas. Este módulo não grava nada e não recebe o gravador nem o banco.

use bb_core::ExeName;
use bb_store::{CaptureState, IncidentKind, InvestigationState, Severity};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::protect::{self, OpenError};
use crate::{ActivityRow, Detail, TimelineRow, AC_VALUES, HEALTH_CATEGORIES, INVENTORY_ITEMS, MAX_SAFE_NUMBER};

/// Maior JSON de exportação aceito (já decifrado, se for protegido).
pub const MAX_PLAIN_BYTES: usize = 64 * 1024 * 1024;
/// Maior arquivo aceito: o protegido leva o conteúdo em hexadecimal (o dobro), mais o cabeçalho.
pub const MAX_FILE_BYTES: usize = 2 * MAX_PLAIN_BYTES + 4096;
/// Profundidade máxima do JSON. Uma exportação de verdade usa 5 níveis.
pub const MAX_DEPTH: usize = 16;
/// Teto de linhas mostradas por seção; o excedente é cortado e avisado.
pub const MAX_ROWS: usize = 100_000;
/// Maior horário que a interface (JavaScript) sabe mostrar.
const MAX_TIME_MS: i64 = 8_640_000_000_000_000;

const FORMAT_1: &str = "developer-blackbox-export/1";
const FORMAT_2: &str = "developer-blackbox-export/2";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportError {
    /// Maior que o limite.
    TooLarge,
    /// Não é uma exportação do app.
    NotExport,
    /// É uma exportação, mas de uma versão (ou com custos de proteção) que este app não abre.
    UnsupportedVersion,
    /// JSON quebrado, fundo demais ou sem os campos obrigatórios do incidente.
    Damaged,
    /// Senha errada OU arquivo alterado.
    WrongPasswordOrCorrupt,
}

impl ImportError {
    /// Código estável para a interface traduzir.
    pub fn code(self) -> &'static str {
        match self {
            ImportError::TooLarge => "import.too_large",
            ImportError::NotExport => "import.not_export",
            ImportError::UnsupportedVersion => "import.version",
            ImportError::Damaged => "import.damaged",
            ImportError::WrongPasswordOrCorrupt => "import.password",
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportedIncident {
    pub kind: &'static str,
    pub severity: &'static str,
    pub state: &'static str,
    pub capture: &'static str,
    pub created_utc_ms: i64,
    pub exe_name: Option<String>,
    /// Código com números (ex. `cpu_sustained|900|3`), ou vazio se o do arquivo não seguir essa forma.
    pub summary: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportedHealth {
    pub events: Vec<TimelineRow>,
    /// Quantas o app que exportou deixou de fora (o que o arquivo informa).
    pub dropped_by_exporter: u64,
    /// O arquivo foi cortado, por quem exportou ou por esta leitura.
    pub truncated: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportedExport {
    /// 1 ou 2.
    pub version: u8,
    pub exported_at_utc_ms: i64,
    pub incident: ImportedIncident,
    pub events: Vec<TimelineRow>,
    pub dropped_by_exporter: u64,
    pub truncated: bool,
    /// `None` quando o arquivo não tem a seção (formato 1).
    pub health: Option<ImportedHealth>,
    /// Linhas deste arquivo recusadas por não seguirem o esquema (sem citar conteúdo).
    pub ignored_rows: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    Opened(Box<ImportedExport>),
    NeedsPassword,
}

#[derive(Deserialize)]
struct Head {
    format: String,
}

/// O JSON passa de `MAX_DEPTH` níveis? Conferido antes de montar qualquer coisa em memória.
fn too_deep(bytes: &[u8]) -> bool {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for &b in bytes {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return true;
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

fn format_of(bytes: &[u8]) -> Result<String, ImportError> {
    if too_deep(bytes) {
        return Err(ImportError::Damaged);
    }
    serde_json::from_slice::<Head>(bytes).map(|h| h.format).map_err(
        |e| {
            if e.is_data() {
                ImportError::NotExport
            } else {
                ImportError::Damaged
            }
        },
    )
}

/// Primeiro passo: um arquivo aberto vira a exportação conferida, ou pede a senha.
pub fn load(file: &[u8]) -> Result<Loaded, ImportError> {
    if file.len() > MAX_FILE_BYTES {
        return Err(ImportError::TooLarge);
    }
    if format_of(file)? == protect::FORMAT {
        return Ok(Loaded::NeedsPassword);
    }
    parse(file).map(|d| Loaded::Opened(Box::new(d)))
}

/// Segundo passo de um arquivo protegido. O conteúdo decifrado é tão pouco confiável quanto um arquivo comum.
pub fn unlock(file: &[u8], password: &str) -> Result<ImportedExport, ImportError> {
    if file.len() > MAX_FILE_BYTES {
        return Err(ImportError::TooLarge);
    }
    if too_deep(file) {
        return Err(ImportError::Damaged);
    }
    let plain = protect::open(file, password).map_err(|e| match e {
        OpenError::NotProtected => ImportError::Damaged,
        OpenError::Unsupported => ImportError::UnsupportedVersion,
        OpenError::WrongPasswordOrCorrupt => ImportError::WrongPasswordOrCorrupt,
    })?;
    parse(&plain)
}

fn parse(bytes: &[u8]) -> Result<ImportedExport, ImportError> {
    if bytes.len() > MAX_PLAIN_BYTES {
        return Err(ImportError::TooLarge);
    }
    let format = format_of(bytes)?;
    let version = match format.as_str() {
        FORMAT_1 => 1,
        FORMAT_2 => 2,
        f if f.starts_with("developer-blackbox-export") => return Err(ImportError::UnsupportedVersion),
        _ => return Err(ImportError::NotExport),
    };
    let doc: Value = serde_json::from_slice(bytes).map_err(|_| ImportError::Damaged)?;
    let incident = incident_of(&doc["incident"]).ok_or(ImportError::Damaged)?;
    let exported_at_utc_ms = time(&doc["exportedAtUtcMs"]).ok_or(ImportError::Damaged)?;

    let mut ignored = 0;
    let raw = doc["events"].as_array().ok_or(ImportError::Damaged)?;
    let (events, truncated) = rows(raw, Section::Activity, &mut ignored);
    // O formato 1 não tem a seção de saúde: o que vier com esse nome nele é um campo extra, ignorado.
    let health = if version == 2 {
        let h = &doc["health"];
        let raw = h["events"].as_array().ok_or(ImportError::Damaged)?;
        let (events, cut) = rows(raw, Section::Health, &mut ignored);
        Some(ImportedHealth {
            events,
            dropped_by_exporter: number(&h["dropped"]).unwrap_or(0),
            truncated: cut || h["truncated"].as_bool() == Some(true),
        })
    } else {
        None
    };

    Ok(ImportedExport {
        version,
        exported_at_utc_ms,
        incident,
        events,
        dropped_by_exporter: number(&doc["droppedEvents"]).unwrap_or(0),
        truncated,
        health,
        ignored_rows: ignored,
    })
}

fn number(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n <= MAX_SAFE_NUMBER)
}

fn time(v: &Value) -> Option<i64> {
    v.as_i64().filter(|t| (0..=MAX_TIME_MS).contains(t))
}

/// Campo numérico opcional: ausente ou `null` é "não lido"; qualquer outra coisa tem de ser um número no limite.
fn optional(v: &Value) -> Option<Option<u64>> {
    if v.is_null() {
        Some(None)
    } else {
        number(v).map(Some)
    }
}

/// Devolve o texto DA LISTA (nunca o do arquivo).
fn closed(v: &Value, allowed: &[&'static str]) -> Option<&'static str> {
    let s = v.as_str()?;
    allowed.iter().copied().find(|a| *a == s)
}

/// Nome de executável do arquivo: as regras da gravação, mais nenhum caractere que inverta a direção do texto.
fn exe(v: &Value) -> Option<Option<String>> {
    if v.is_null() {
        return Some(None);
    }
    let name = ExeName::new(v.as_str()?).ok()?;
    let reorders = |c: char| matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}');
    (!name.as_str().contains(reorders)).then(|| Some(name.as_str().to_owned()))
}

const SUMMARY_CODES: &[&str] = &[
    "manual",
    "cpu_sustained",
    "memory_high",
    "app_crash",
    "app_hang",
    "unexpected_shutdown",
    "blue_screen",
    "hardware_error",
    "throttling",
];

fn summary_of(v: &Value) -> String {
    let Some(s) = v.as_str().filter(|s| s.len() <= 128) else { return String::new() };
    let mut parts = s.split('|');
    let code_ok = parts.next().is_some_and(|c| SUMMARY_CODES.contains(&c));
    let args_ok = parts.all(|a| !a.is_empty() && a.len() <= 19 && a.bytes().all(|b| b.is_ascii_digit()));
    if code_ok && args_ok {
        s.to_owned()
    } else {
        String::new()
    }
}

fn incident_of(v: &Value) -> Option<ImportedIncident> {
    let text = |k: &str| v[k].as_str();
    Some(ImportedIncident {
        kind: IncidentKind::parse(text("kind")?)?.as_str(),
        severity: Severity::parse(text("severity")?)?.as_str(),
        state: InvestigationState::parse(text("state")?)?.as_str(),
        capture: CaptureState::parse(text("capture")?)?.as_str(),
        created_utc_ms: time(&v["createdUtcMs"])?,
        // Um nome recusado some; o incidente continua legível.
        exe_name: exe(&v["exeName"]).flatten(),
        summary: summary_of(&v["summary"]),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Activity,
    Health,
}

fn rows(raw: &[Value], section: Section, ignored: &mut u64) -> (Vec<TimelineRow>, bool) {
    let mut out = Vec::new();
    for v in raw {
        match row_of(v, section) {
            Some(r) if out.len() < MAX_ROWS => out.push(r),
            Some(_) => return (out, true),
            None => *ignored += 1,
        }
    }
    (out, false)
}

fn row_of(v: &Value, section: Section) -> Option<TimelineRow> {
    let (kind, detail) = detail_of(v["kind"].as_str()?, &v["detail"], section)?;
    let pid = match optional(&v["pid"])? {
        Some(n) => Some(u32::try_from(n).ok()?),
        None => None,
    };
    let offset_ms = v["offsetMs"].as_i64().filter(|o| o.unsigned_abs() <= MAX_SAFE_NUMBER)?;
    Some(TimelineRow {
        offset_ms,
        row: ActivityRow {
            seq: number(&v["seq"])?,
            ts_utc_ms: time(&v["tsUtcMs"])?,
            kind: kind.to_owned(),
            pid,
            exe_name: exe(&v["exeName"])?,
            detail,
        },
    })
}

/// O tipo da linha, o código do detalhe e a seção têm de combinar.
fn detail_of(kind: &str, d: &Value, section: Section) -> Option<(&'static str, Detail)> {
    use Section::{Activity, Health};
    let n = |k: &str| number(&d[k]);
    let o = |k: &str| optional(&d[k]);
    let (name, code, owner, detail) = match kind {
        "ProcessStarted" => ("ProcessStarted", "processStarted", Activity, Detail::ProcessStarted { parent_pid: n("parentPid")? }),
        "ProcessExited" => {
            let exit_code = match &d["exitCode"] {
                Value::Null => None,
                v => Some(v.as_i64().filter(|c| c.unsigned_abs() <= MAX_SAFE_NUMBER)?),
            };
            ("ProcessExited", "processExited", Activity, Detail::ProcessExited { exit_code })
        }
        "ProcessMetrics" => (
            "ProcessMetrics",
            "processMetrics",
            Activity,
            Detail::ProcessMetrics { cpu_permille: n("cpuPermille")?, working_set_kb: n("workingSetKb")? },
        ),
        "SystemMetrics" => (
            "SystemMetrics",
            "systemMetrics",
            Activity,
            Detail::SystemMetrics { cpu_permille: n("cpuPermille")?, mem_used_kb: n("memUsedKb")?, mem_total_kb: n("memTotalKb")? },
        ),
        "AppCrash" => ("AppCrash", "appCrash", Activity, Detail::AppCrash { exception_code: n("exceptionCode")? }),
        "AppHang" => ("AppHang", "appHang", Activity, Detail::AppHang),
        "UserMarker" => ("UserMarker", "userMarker", Activity, Detail::UserMarker { marker: n("marker")? }),
        "HealthEvent" => (
            "HealthEvent",
            "healthEvent",
            Health,
            Detail::HealthEvent {
                category: closed(&d["category"], HEALTH_CATEGORIES)?.to_owned(),
                event_id: n("eventId")?,
                value: o("value")?,
            },
        ),
        "InventoryChange" => (
            "InventoryChange",
            "inventoryChange",
            Health,
            Detail::InventoryChange {
                item: closed(&d["item"], INVENTORY_ITEMS)?.to_owned(),
                previous: o("previous")?,
                current: o("current")?,
            },
        ),
        "PowerStatus" => {
            let ac = match &d["ac"] {
                Value::Null => None,
                v => {
                    let s = v.as_str()?;
                    Some(AC_VALUES.iter().map(|a| a.to_lowercase()).find(|a| a == s)?)
                }
            };
            ("PowerStatus", "powerStatus", Health, Detail::PowerStatus { ac, charge_percent: o("chargePercent")? })
        }
        "HealthSample" => (
            "HealthSample",
            "healthSample",
            Health,
            Detail::HealthSample {
                thermal_kelvin: o("thermalKelvin")?,
                passive_limit_pct: o("passiveLimitPct")?,
                cpu_load_pct: o("cpuLoadPct")?,
                cpu_perf_pct: o("cpuPerfPct")?,
                cpu_freq_mhz: o("cpuFreqMhz")?,
                mem_commit_pct: o("memCommitPct")?,
                mem_available_mb: o("memAvailableMb")?,
                page_faults_per_sec: o("pageFaultsPerSec")?,
                disk_latency_us: o("diskLatencyUs")?,
                disk_busy_pct: o("diskBusyPct")?,
                net_errors: o("netErrors")?,
                gpu_pct: o("gpuPct")?,
            },
        ),
        _ => return None,
    };
    (owner == section && d["code"].as_str() == Some(code)).then_some((name, detail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protect::KdfParams;
    use crate::{Ev, ExportDoc, HealthExport, IncidentDto};
    use serde_json::json;
    use std::collections::HashMap;

    const PW: &str = "correct horse battery";

    fn recorded(kind: &str, body: Value) -> TimelineRow {
        let e = Ev { seq: 1, ts: 1_000_500, kind: kind.into(), body };
        TimelineRow { offset_ms: -500, row: crate::row_of(&e, &HashMap::new()) }
    }

    /// Uma linha de cada tipo, montada pela MESMA função que o exportador usa.
    fn activity_rows() -> Vec<TimelineRow> {
        let key = json!({"pid": 10, "start_time_ms": 5});
        vec![
            recorded("ProcessStarted", json!({"key": key, "exe_name": "synth-app.exe", "parent_pid": 4})),
            recorded("ProcessExited", json!({"key": key, "exit_code": -1})),
            recorded("ProcessExited", json!({"key": key, "exit_code": null})),
            recorded("ProcessMetrics", json!({"key": key, "cpu_permille": 120, "working_set_kb": 2048})),
            recorded("SystemMetrics", json!({"cpu_permille": 10, "mem_used_kb": 1, "mem_total_kb": 2})),
            recorded("AppCrash", json!({"exe_name": "synth-app.exe", "exception_code": 3221225477u64})),
            recorded("AppHang", json!({"exe_name": "synth-app.exe"})),
            recorded("UserMarker", json!({"code": 2})),
        ]
    }

    fn health_rows() -> Vec<TimelineRow> {
        vec![
            recorded("HealthEvent", json!({"category": "BugCheck", "event_id": 1001, "code": 209})),
            recorded("InventoryChange", json!({"item": "SecureBoot", "previous": 1, "current": null})),
            recorded("PowerStatus", json!({"ac": "Online", "charge_percent": 80})),
            recorded("PowerStatus", json!({"ac": null, "charge_percent": null})),
            recorded("HealthSample", json!({"cpu_load_pct": 5, "gpu_pct": null})),
        ]
    }

    fn exported() -> ExportDoc {
        ExportDoc {
            format: "developer-blackbox-export/2",
            exported_at_utc_ms: 2_000_000,
            incident: IncidentDto {
                id: 7,
                kind: "cpu_sustained".into(),
                severity: "warning".into(),
                created_utc_ms: 1_001_000,
                exe_name: Some("synth-app.exe".into()),
                summary: "cpu_sustained|900|3".into(),
                state: "new".into(),
                capture: "preserved".into(),
                post_until_utc_ms: 1_100_000,
                segments: vec![1, 2],
            },
            events: activity_rows(),
            dropped_events: 3,
            notes_included: false,
            health: HealthExport { from_utc_ms: 900_000, to_utc_ms: 1_100_000, events: health_rows(), dropped: 2, truncated: false },
        }
    }

    fn value() -> Value {
        serde_json::to_value(exported()).unwrap()
    }

    fn opened(v: &Value) -> ImportedExport {
        match load(v.to_string().as_bytes()) {
            Ok(Loaded::Opened(d)) => *d,
            other => panic!("expected an opened export, got {other:?}"),
        }
    }

    fn error(bytes: &[u8]) -> ImportError {
        load(bytes).expect_err("must be refused")
    }

    #[test]
    fn what_the_exporter_writes_comes_back_row_by_row() {
        let text = serde_json::to_string_pretty(&exported()).unwrap();
        let Ok(Loaded::Opened(d)) = load(text.as_bytes()) else { panic!("not opened") };
        assert_eq!(d.version, 2);
        assert_eq!(d.events, activity_rows());
        let h = d.health.unwrap();
        assert_eq!(h.events, health_rows());
        assert_eq!((d.dropped_by_exporter, h.dropped_by_exporter, d.ignored_rows), (3, 2, 0));
        assert_eq!((d.incident.kind, d.incident.summary.as_str()), ("cpu_sustained", "cpu_sustained|900|3"));
        assert_eq!(d.incident.exe_name.as_deref(), Some("synth-app.exe"));
        assert!(!d.truncated && !h.truncated);
    }

    #[test]
    fn format_1_has_no_health_section_even_if_the_file_brings_one() {
        let mut v = value();
        v["format"] = json!("developer-blackbox-export/1");
        let d = opened(&v);
        assert_eq!((d.version, d.health.is_none(), d.events.len()), (1, true, 8));
        v.as_object_mut().unwrap().remove("health");
        assert_eq!(opened(&v).version, 1);
    }

    #[test]
    fn extra_fields_and_notes_never_reach_the_result() {
        let mut v = value();
        let secret = "synthetic-free-text";
        v["notes"] = json!([secret]);
        v["extra"] = json!(secret);
        v["incident"]["title"] = json!(secret);
        v["events"][0]["commandLine"] = json!(secret);
        v["events"][0]["detail"]["windowTitle"] = json!(secret);
        v["health"]["events"][0]["detail"]["message"] = json!(secret);
        v["health"]["note"] = json!(secret);
        let d = opened(&v);
        assert_eq!((d.events.len(), d.ignored_rows), (8, 0));
        assert!(!serde_json::to_string(&d).unwrap().contains("synthetic-free-text"));
    }

    #[test]
    fn free_text_in_a_known_field_drops_the_row_or_blanks_the_field() {
        let bad = "synthetic free text";
        let row_cases: [(&str, usize, &[&str], Value); 12] = [
            ("events", 0, &["kind"], json!(bad)),
            ("events", 0, &["detail", "code"], json!("appHang")),
            ("events", 0, &["detail", "parentPid"], json!(bad)),
            ("events", 0, &["exeName"], json!("C:\\synthetic\\a.exe")),
            ("events", 0, &["exeName"], json!("a".repeat(65))),
            ("events", 0, &["exeName"], json!("synth\u{202E}exe.txt")),
            ("events", 0, &["pid"], json!(u64::from(u32::MAX) + 1)),
            ("events", 0, &["tsUtcMs"], json!(-1)),
            ("health", 0, &["detail", "category"], json!(bad)),
            ("health", 1, &["detail", "item"], json!(bad)),
            ("health", 2, &["detail", "ac"], json!(bad)),
            ("health", 4, &["detail", "gpuPct"], json!(bad)),
        ];
        for (section, i, path, replacement) in row_cases {
            let mut v = value();
            let list = if section == "events" { &mut v["events"] } else { &mut v["health"]["events"] };
            let mut target = &mut list[i];
            for k in path {
                target = &mut target[*k];
            }
            *target = replacement.clone();
            let d = opened(&v);
            assert_eq!(d.ignored_rows, 1, "{section}[{i}] {path:?} = {replacement}");
            assert_eq!(d.events.len() + d.health.unwrap().events.len(), 12);
        }

        let mut v = value();
        v["incident"]["exeName"] = json!("C:\\synthetic\\a.exe");
        for summary in [bad, "cpu_sustained|synthetic", "manual|", "unknown_code|1"] {
            v["incident"]["summary"] = json!(summary);
            let d = opened(&v);
            assert_eq!((d.incident.summary.as_str(), d.incident.exe_name), ("", None), "{summary}");
        }
    }

    #[test]
    fn rows_cannot_cross_sections() {
        let mut v = value();
        let health_row = v["health"]["events"][0].clone();
        let activity_row = v["events"][0].clone();
        v["events"].as_array_mut().unwrap().push(health_row);
        v["health"]["events"].as_array_mut().unwrap().push(activity_row);
        let d = opened(&v);
        assert_eq!((d.events.len(), d.health.unwrap().events.len(), d.ignored_rows), (8, 5, 2));
    }

    #[test]
    fn an_incident_outside_the_closed_sets_is_refused() {
        for field in ["kind", "severity", "state", "capture", "createdUtcMs"] {
            let mut v = value();
            v["incident"][field] = json!("synthetic");
            assert_eq!(error(v.to_string().as_bytes()), ImportError::Damaged, "{field}");
        }
    }

    #[test]
    fn broken_unknown_and_foreign_files_get_their_own_error() {
        let text = value().to_string();
        assert_eq!(error(&text.as_bytes()[..text.len() / 2]), ImportError::Damaged, "truncated JSON");
        assert_eq!(error(b""), ImportError::Damaged);
        assert_eq!(error(b"synthetic, not json"), ImportError::Damaged);
        assert_eq!(error(br#"{"hello":1}"#), ImportError::NotExport);
        assert_eq!(error(br#"{"format":"something-else/1"}"#), ImportError::NotExport);
        assert_eq!(error(br#"{"format":"developer-blackbox-export/3"}"#), ImportError::UnsupportedVersion);
        assert_eq!(error(br#"{"format":"developer-blackbox-export/2"}"#), ImportError::Damaged);
    }

    #[test]
    fn size_limits_are_enforced_before_parsing() {
        assert_eq!(error(&vec![b' '; MAX_FILE_BYTES + 1]), ImportError::TooLarge);
        // Válido em tudo, menos no tamanho do JSON em claro.
        let mut big = value().to_string().into_bytes();
        big.resize(MAX_PLAIN_BYTES + 1, b' ');
        assert_eq!(error(&big), ImportError::TooLarge);
        assert_eq!(unlock(&vec![b' '; MAX_FILE_BYTES + 1], PW), Err(ImportError::TooLarge));
    }

    #[test]
    fn deep_nesting_is_refused_and_brackets_inside_text_do_not_count() {
        let deep = |n: usize| {
            let mut v = value();
            let mut x = json!(1);
            for _ in 0..n {
                x = json!([x]);
            }
            v["extra"] = x;
            v.to_string()
        };
        assert_eq!(error(deep(MAX_DEPTH).as_bytes()), ImportError::Damaged);
        assert!(load(deep(MAX_DEPTH - 1).as_bytes()).is_ok());
        let mut v = value();
        v["extra"] = json!(format!("\"{}", "[{".repeat(100)));
        assert!(load(v.to_string().as_bytes()).is_ok());
    }

    #[test]
    fn rows_above_the_cap_are_cut_and_said() {
        let mut v = value();
        let row = v["events"][6].clone();
        v["events"] = Value::Array(vec![row; MAX_ROWS + 1]);
        let d = opened(&v);
        assert_eq!((d.events.len(), d.truncated), (MAX_ROWS, true));
    }

    #[test]
    fn a_protected_file_asks_for_the_password_and_opens_only_with_it() {
        let plain = serde_json::to_vec(&exported()).unwrap();
        let file = protect::protect(&plain, PW, KdfParams::FAST_FOR_TESTS).unwrap();
        assert_eq!(load(file.as_bytes()), Ok(Loaded::NeedsPassword));
        assert_eq!(unlock(file.as_bytes(), "wrong horse battery"), Err(ImportError::WrongPasswordOrCorrupt));
        assert_eq!(unlock(file.as_bytes(), PW).unwrap().events, activity_rows());
    }

    #[test]
    fn what_comes_out_of_a_protected_file_is_checked_like_any_other_file() {
        let file = protect::protect(br#"{"format":"developer-blackbox-export-protected/1"}"#, PW, KdfParams::FAST_FOR_TESTS).unwrap();
        assert_eq!(unlock(file.as_bytes(), PW), Err(ImportError::UnsupportedVersion), "no nesting of protected files");
        let file = protect::protect(b"synthetic", PW, KdfParams::FAST_FOR_TESTS).unwrap();
        assert_eq!(unlock(file.as_bytes(), PW), Err(ImportError::Damaged));
    }
}
