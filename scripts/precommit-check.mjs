// Verificação ANTES de cada commit: o que está na área de preparo não pode ter arquivo sensível, segredo
// nem dado pessoal. É o mesmo conjunto que o CI roda, só que antes de o conteúdo entrar no histórico.
//
// Uso: node scripts/precommit-check.mjs        (roda sozinho pelo hook; instale com `npm run hooks:install`)
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

import { violations } from "./check-tracked.mjs";
import { addedLines, localTerms, scanPersonal } from "./scan-personal.mjs";
import { scanText } from "./scan-secrets.mjs";

const git = (args) => execFileSync("git", args, { encoding: "utf8", maxBuffer: 256 * 1024 * 1024 });

/** Os problemas do que está preparado: [{ rule, where, line?, excerpt? }]. */
export function checkStaged({ names, diff, terms }) {
  const out = violations(names).map((v) => ({ rule: v.rule, where: v.path }));
  for (const l of addedLines(diff)) {
    for (const f of scanText(l.text)) out.push({ rule: f.rule, where: l.file, excerpt: f.excerpt });
    for (const f of scanPersonal(l.text, terms)) out.push({ rule: f.rule, where: l.file, excerpt: f.excerpt });
  }
  return out;
}

const isMain = process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1];
if (isMain) {
  const names = git(["diff", "--cached", "--name-only", "--diff-filter=ACMR", "-z"]).split("\0").filter(Boolean);
  const diff = git(["diff", "--cached", "-U0", "--no-color", "--no-ext-diff"]);
  const bad = checkStaged({ names, diff, terms: localTerms() });
  if (bad.length) {
    console.error("Commit blocked: the staged changes hold sensitive or personal data.");
    for (const b of bad) console.error(`  [${b.rule}] ${b.where}${b.excerpt ? `  ${b.excerpt}` : ""}`);
    console.error("Remove it from the commit (and add the file pattern to .gitignore, or to .git/info/exclude if it is only yours).");
    process.exit(1);
  }
  console.log(`OK: ${names.length} staged file(s) checked, nothing sensitive.`);
}
