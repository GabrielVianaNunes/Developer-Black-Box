//! "Abrir exportação": lê um arquivo vindo de fora só para mostrar na tela. Este módulo não toca no motor, no banco, no
//! journal nem nas configurações, e não grava nada. O caminho escolhido no seletor do Windows nunca vai à interface nem
//! vem dela. De um arquivo protegido, só os bytes ainda CIFRADOS ficam na memória, até a senha certa ou o fechamento.

use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};

use bb_query::import::{self, ImportError, ImportedExport, Loaded, MAX_FILE_BYTES};
use serde::Serialize;
use tauri::{AppHandle, Manager, State};

#[derive(Default, Clone)]
pub struct Pending(Arc<Mutex<Option<Vec<u8>>>>);

impl Pending {
    fn set(&self, bytes: Option<Vec<u8>>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
    }

    fn get(&self) -> Option<Vec<u8>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Qualquer arquivo anterior é esquecido antes de olhar o novo.
    fn accept(&self, file: Vec<u8>) -> Result<OpenedDto, String> {
        self.set(None);
        match import::load(&file).map_err(code)? {
            Loaded::Opened(doc) => Ok(OpenedDto::Opened { doc }),
            Loaded::NeedsPassword => {
                self.set(Some(file));
                Ok(OpenedDto::Password)
            }
        }
    }

    /// Senha errada mantém o arquivo para outra tentativa; a certa o apaga da memória.
    fn unlock(&self, password: &str) -> Result<ImportedExport, String> {
        let file = self.get().ok_or_else(|| "import.closed".to_string())?;
        let doc = import::unlock(&file, password).map_err(code)?;
        self.set(None);
        Ok(doc)
    }
}

#[derive(Serialize, Debug)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum OpenedDto {
    Opened { doc: Box<ImportedExport> },
    Password,
}

fn code(e: ImportError) -> String {
    e.code().to_string()
}

/// Lê no máximo o limite: o tamanho informado pelo disco não é usado como garantia.
fn read_limited(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let failed = |_| "import.read".to_string();
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(failed)?.take(max as u64 + 1).read_to_end(&mut bytes).map_err(failed)?;
    if bytes.len() > max {
        return Err(code(ImportError::TooLarge));
    }
    Ok(bytes)
}

fn pick(owner: Option<isize>, title: String, filter_label: String) -> Result<Option<String>, String> {
    // Mesmo cuidado do seletor de programas: um thread próprio, com COM (apartamento STA).
    std::thread::Builder::new()
        .name("export-picker".into())
        .spawn(move || {
            use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
            // SAFETY: inicializa e desfaz o COM neste mesmo thread, em volta do diálogo.
            let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            let result = crate::apps::open_dialog(owner, &title, &filter_label, "*.json");
            if com_ok {
                unsafe { CoUninitialize() };
            }
            result
        })
        .map_err(|_| "import.read".to_string())?
        .join()
        .map_err(|_| "import.read".to_string())?
        .map_err(|_| "import.read".to_string())
}

/// Abre o seletor do Windows e confere o arquivo escolhido. `None` = a pessoa cancelou.
#[tauri::command]
pub async fn open_export_file(
    app: AppHandle,
    pending: State<'_, Pending>,
    title: String,
    filter_label: String,
) -> Result<Option<OpenedDto>, String> {
    let owner = app.get_webview_window("main").and_then(|w| w.hwnd().ok()).map(|h| h.0 as isize);
    let pending = pending.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = pick(owner, title, filter_label)? else { return Ok(None) };
        pending.set(None);
        pending.accept(read_limited(Path::new(&path), MAX_FILE_BYTES)?).map(Some)
    })
    .await
    .map_err(|_| "import.read".to_string())?
}

/// A senha é usada uma vez e não é registrada nem guardada. A derivação demora: roda fora da thread da interface.
#[tauri::command]
pub async fn unlock_export_file(pending: State<'_, Pending>, password: String) -> Result<ImportedExport, String> {
    let pending = pending.inner().clone();
    tauri::async_runtime::spawn_blocking(move || pending.unlock(&password)).await.map_err(|_| "import.read".to_string())?
}

#[tauri::command]
pub fn close_export_file(pending: State<'_, Pending>) {
    pending.set(None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use bb_query::protect::{protect, KdfParams};

    const PW: &str = "correct horse battery";
    const PLAIN: &str = r#"{"format":"developer-blackbox-export/1","exportedAtUtcMs":5,"events":[],"incident":{"kind":"manual","severity":"info","state":"new","capture":"preserved","createdUtcMs":1,"exeName":null,"summary":"manual"}}"#;

    fn locked() -> Vec<u8> {
        protect(PLAIN.as_bytes(), PW, KdfParams::FAST_FOR_TESTS).unwrap().into_bytes()
    }

    #[test]
    fn a_plain_export_opens_and_nothing_stays_in_memory() {
        let p = Pending::default();
        assert!(matches!(p.accept(PLAIN.into()), Ok(OpenedDto::Opened { .. })));
        assert_eq!(p.get(), None);
    }

    #[test]
    fn a_wrong_password_can_be_retried_and_the_right_one_forgets_the_file() {
        let p = Pending::default();
        let file = locked();
        assert!(matches!(p.accept(file.clone()), Ok(OpenedDto::Password)));
        assert_eq!(p.get(), Some(file), "only the still-encrypted bytes are kept");
        assert_eq!(p.unlock("wrong horse battery").unwrap_err(), "import.password");
        assert!(p.get().is_some());
        assert!(p.unlock(PW).is_ok());
        assert_eq!(p.get(), None);
        assert_eq!(p.unlock(PW).unwrap_err(), "import.closed");
    }

    #[test]
    fn closing_or_opening_another_file_forgets_the_previous_one() {
        let p = Pending::default();
        p.accept(locked()).unwrap();
        assert_eq!(p.accept(b"synthetic".to_vec()).unwrap_err(), "import.damaged");
        assert_eq!(p.get(), None);
        p.accept(locked()).unwrap();
        p.set(None);
        assert_eq!(p.unlock(PW).unwrap_err(), "import.closed");
    }

    #[test]
    fn reading_stops_at_the_limit() {
        let dir = std::env::temp_dir().join(format!("bb-synthetic-viewer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("synthetic.json");
        std::fs::write(&f, [b'x'; 11]).unwrap();
        assert_eq!(read_limited(&f, 11).unwrap().len(), 11);
        assert_eq!(read_limited(&f, 10).unwrap_err(), "import.too_large");
        assert_eq!(read_limited(&dir.join("missing.json"), 10).unwrap_err(), "import.read");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_answer_to_the_interface_carries_no_path_or_file_bytes() {
        assert_eq!(serde_json::to_string(&OpenedDto::Password).unwrap(), r#"{"status":"password"}"#);
    }
}
