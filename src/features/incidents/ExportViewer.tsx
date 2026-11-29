import { useState } from "react";
import { useI18n, type Key } from "../../i18n";
import { unlockExportFile } from "../../services/backend";
import type { ImportedExport, OpenedExport, TimelineRow } from "../../types/dashboard";

/** Quantas linhas entram na tela por vez: uma exportação grande não trava a interface. */
const CHUNK = 500;

/**
 * Uma exportação de OUTRA máquina, somente leitura: nada daqui é gravado, anotado, copiado em resumo nem exportado.
 * Tudo o que aparece já foi reconferido pelo backend. Fechar descarta o conteúdo da memória.
 */
export function ExportViewer({ opened, onClose }: { opened: OpenedExport; onClose: () => void }) {
  const { t, errorText } = useI18n();
  const [doc, setDoc] = useState<ImportedExport | null>(opened.status === "opened" ? opened.doc : null);
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<string | null>(null);

  async function unlock() {
    const pw = password;
    setPassword("");
    setMsg(null);
    setBusy(true);
    try {
      setDoc(await unlockExportFile(pw));
    } catch (e) {
      setMsg(errorText(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section aria-label={t("viewer.title")}>
      <div className="row-between">
        <h2>{t("viewer.title")}</h2>
        <button className="primary" onClick={onClose}>{t("viewer.close")}</button>
      </div>
      <p className="notice" role="note">{t("viewer.foreign")}</p>
      {doc ? (
        <ExportContents doc={doc} />
      ) : (
        <form
          className="card"
          onSubmit={(e) => {
            e.preventDefault();
            if (password && !busy) void unlock();
          }}
        >
          <p>{t("viewer.locked")}</p>
          <div className="filters">
            <label>
              {t("incidents.password")}
              <input type="password" autoComplete="off" autoFocus value={password} onChange={(e) => setPassword(e.target.value)} />
            </label>
            <button type="submit" disabled={!password || busy}>{t("viewer.unlock")}</button>
          </div>
          {busy && <p className="muted small">{t("app.loading")}</p>}
          {msg && <p className="notice" role="status">{msg}</p>}
        </form>
      )}
    </section>
  );
}

function ExportContents({ doc }: { doc: ImportedExport }) {
  const { t, f, incidentKindLabel, severityLabel, investigationLabel, summaryText } = useI18n();
  const inc = doc.incident;
  return (
    <div className="card">
      <h3>{incidentKindLabel(inc.kind)}</h3>
      <ul className="plain">
        <li>{t("viewer.exportedAt", { time: f.time(doc.exportedAtUtcMs), version: doc.version })}</li>
        <li>{t("incidents.severity", { value: severityLabel(inc.severity) })}</li>
        <li>{t("incidents.time", { value: f.time(inc.createdUtcMs) })}</li>
        <li>{t("incidents.process", { value: inc.exeName ?? "-" })}</li>
        <li>{t("incidents.summary", { value: inc.summary ? summaryText(inc.summary) : "-" })}</li>
        <li>{t("viewer.investigation", { value: investigationLabel(inc.state) })}</li>
      </ul>
      {doc.ignoredRows > 0 && <p className="notice">{t("viewer.ignored", { n: doc.ignoredRows })}</p>}

      <h3>{t("incidents.timeline")}</h3>
      <Rows rows={doc.events} dropped={doc.droppedByExporter} truncated={doc.truncated} empty="viewer.timelineEmpty" />

      <h3>{t("viewer.health")}</h3>
      {doc.health ? (
        <Rows rows={doc.health.events} dropped={doc.health.droppedByExporter} truncated={doc.health.truncated} empty="viewer.healthEmpty" />
      ) : (
        <p className="muted">{t("viewer.healthMissing")}</p>
      )}
    </div>
  );
}

function Rows({ rows, dropped, truncated, empty }: { rows: TimelineRow[]; dropped: number; truncated: boolean; empty: Key }) {
  const { t, f, kindLabel, detailText } = useI18n();
  const [shown, setShown] = useState(CHUNK);
  return (
    <>
      {dropped > 0 && <p className="muted small">{t("viewer.dropped", { n: dropped })}</p>}
      {truncated && <p className="muted small">{t("viewer.truncated")}</p>}
      {rows.length === 0 ? (
        <p className="muted">{t(empty)}</p>
      ) : (
        <div className="table-wrap tall">
          <table>
            <thead>
              <tr>
                <th>{t("incidents.colDelta")}</th>
                <th>{t("activity.colType")}</th>
                <th>{t("activity.colApp")}</th>
                <th>{t("activity.colDetail")}</th>
              </tr>
            </thead>
            <tbody>
              {rows.slice(0, shown).map((r, i) => (
                // O `seq` de um arquivo de fora pode se repetir: a posição é a única chave confiável (a lista não muda).
                <tr key={i} className={r.offsetMs >= 0 ? "" : "before"}>
                  <td>{f.offset(r.offsetMs)}</td>
                  <td>{kindLabel(r.kind)}</td>
                  <td>{r.exeName ?? "-"}</td>
                  <td>{detailText(r.detail)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {rows.length > shown && (
        <button onClick={() => setShown(shown + CHUNK)}>{t("viewer.more", { shown, total: rows.length })}</button>
      )}
    </>
  );
}
