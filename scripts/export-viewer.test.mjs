// O visualizador de exportação é somente leitura e o arquivo é entrada hostil: garantias conferidas no código-fonte.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const read = (p) => readFileSync(root + p, "utf8");
const production = (p) => read(p).split("#[cfg(test)]")[0];

test("the reading code cannot write anything: no engine, recorder, database or file writing", () => {
  const banned = /Recorder|Store\b|with_engine|Runtime|bb_engine|fs::write|File::create|OpenOptions|create_dir|remove_file/;
  for (const p of ["src-tauri/src/viewer.rs", "crates/bb-query/src/import.rs"]) {
    assert.ok(!banned.test(production(p)), p);
  }
});

test("the interface never sends nor receives a file path", () => {
  const be = read("src/services/backend.ts");
  assert.ok(/invoke<OpenedExport \| null>\("open_export_file", \{ title, filterLabel \}\)/.test(be));
  assert.ok(/pub async fn open_export_file\(\s*app: AppHandle,\s*pending: State<'_, Pending>,\s*title: String,\s*filter_label: String,\s*\)/.test(read("src-tauri/src/viewer.rs")));
});

test("the viewer screen only reads: one backend call (unlock), no links, no raw HTML, no clipboard", () => {
  const view = read("src/features/incidents/ExportViewer.tsx");
  assert.deepEqual(view.match(/import \{[^}]*\} from "\.\.\/\.\.\/services\/backend"/g), ['import { unlockExportFile } from "../../services/backend"']);
  assert.ok(!/dangerouslySetInnerHTML|href=|clipboard|localStorage|window\.open|<a[\s>]/.test(view));
});
