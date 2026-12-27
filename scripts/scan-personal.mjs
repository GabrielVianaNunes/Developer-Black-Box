// Dados pessoais, cadastrais e do computador em QUALQUER arquivo versionado (o repositório é público).
// Complementa scan-secrets (segredos) e check-fixtures (fixtures): aqui entram a pasta de usuário do Windows,
// e-mail, CPF, CNPJ, telefone, cartão, SID, IP de rede privada, MAC, nome padrão de computador e, só na máquina
// de quem roda, o nome de usuário e o nome do computador dessa máquina (e termos de um arquivo local, não versionado).
//
// Uso: node scripts/scan-personal.mjs             (arquivos rastreados)
//      node scripts/scan-personal.mjs --history   (linhas ADICIONADAS em todo o histórico)
//      node scripts/scan-personal.mjs --staged    (linhas adicionadas no que está na área de preparo)
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import os from "node:os";
import { fileURLToPath } from "node:url";

/** Nomes de pasta de usuário que são exemplo ou marcador, não uma pessoa. */
const PLACEHOLDER_USER = /^(?:synth|example|you$|você$|user$|username$|name$|someone$|public$|default|all users$|.$|[^\p{L}\d])/iu;
const ALLOW = /SYNTH|synthetic|example|placeholder|\bdummy\b|scan-secrets:allow|personal:allow/i;
// Endereços que não são de uma pessoa: exemplos, remetentes sem resposta e o clone por SSH do GitHub.
const EMAIL_OK = /@(?:example\.(?:com|org|net)|users\.noreply\.github\.com)$|^(?:noreply|no-reply)@|^git@github\.com$/i;

const luhn = (digits) => {
  let sum = 0;
  let dbl = false;
  for (let i = digits.length - 1; i >= 0; i--) {
    let d = Number(digits[i]);
    if (dbl && (d *= 2) > 9) d -= 9;
    sum += d;
    dbl = !dbl;
  }
  return sum % 10 === 0;
};

export const RULES = [
  {
    id: "user-folder",
    find: (t) => [...t.matchAll(/(?:[A-Za-z]:\\+Users\\+|\/home\/|\/Users\/)([^\\/\s<>'"]+)/g)].filter((m) => !PLACEHOLDER_USER.test(m[1])).map((m) => m[0]),
  },
  { id: "email", find: (t) => (t.match(/\b[\w.+-]+@[\w-]+\.[\w.-]+\b/g) ?? []).filter((e) => !EMAIL_OK.test(e)) },
  { id: "cpf", find: (t) => t.match(/\b\d{3}\.\d{3}\.\d{3}-\d{2}\b/g) ?? [] },
  { id: "cnpj", find: (t) => t.match(/\b\d{2}\.\d{3}\.\d{3}\/\d{4}-\d{2}\b/g) ?? [] },
  { id: "phone", find: (t) => t.match(/(?:\+55\s?)?\(\d{2}\)\s?9?\d{4}-\d{4}|\+55\s?\d{2}\s?9?\d{4}-?\d{4}/g) ?? [] },
  {
    id: "card-number",
    find: (t) => (t.match(/\b\d{4}([ -])\d{4}\1\d{4}\1\d{1,7}\b/g) ?? []).filter((c) => luhn(c.replace(/\D/g, ""))),
  },
  { id: "sid", find: (t) => (t.match(/\bS-1-5-21-\d+-\d+-\d+-\d+\b/g) ?? []).filter((s) => !/^S-1-5-21-0-0-0-\d+$/.test(s)) },
  {
    id: "private-ip",
    find: (t) => t.match(/\b(?:10\.\d{1,3}\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3})\b/g) ?? [],
  },
  { id: "mac-address", find: (t) => t.match(/\b(?:[0-9A-Fa-f]{2}[:-]){5}[0-9A-Fa-f]{2}\b/g) ?? [] },
  { id: "default-computer-name", find: (t) => t.match(/\b(?:DESKTOP|LAPTOP)-[A-Z0-9]{7}\b/g) ?? [] },
];

/** Termos que só existem na máquina de quem roda (nunca no repositório): usuário, computador e o arquivo local. */
export function localTerms({ env = process.env, read = (p) => readFileSync(p, "utf8"), exists = existsSync } = {}) {
  if (env.CI) return [];
  const terms = new Set();
  try {
    terms.add(os.userInfo().username);
  } catch {}
  terms.add(os.hostname());
  if (exists("personal-terms.local.txt")) {
    for (const l of read("personal-terms.local.txt").split(/\r?\n/)) if (l.trim() && !l.startsWith("#")) terms.add(l.trim());
  }
  return [...terms].filter((t) => t && t.length >= 4);
}

const escapeRe = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/** Os achados de um texto: [{ rule, line, excerpt }]. `terms` são os termos locais (nome do usuário etc.). */
export function scanPersonal(text, terms = []) {
  const found = [];
  const termRes = terms.map((t) => ({ t, re: new RegExp(`(?<![\\w])${escapeRe(t)}(?![\\w])`, "i") }));
  text.split(/\r?\n/).forEach((line, i) => {
    if (ALLOW.test(line)) return;
    for (const r of RULES) for (const v of r.find(line)) found.push({ rule: r.id, line: i + 1, excerpt: String(v).slice(0, 40) });
    for (const { re } of termRes) if (re.test(line)) found.push({ rule: "local-term", line: i + 1, excerpt: "(a term of this machine)" });
  });
  return found;
}

export const SKIP_FILES = /(^|\/)(package-lock\.json|Cargo\.lock)$|(^|\/)scripts\/(scan-personal|scan-secrets|check-fixtures|precommit-check)(\.test)?\.mjs$|(^|\/)scripts\/(scan-personal|fixture-hygiene|repo-safety|precommit-check)\.test\.mjs$|\.(png|jpe?g|ico|gif|woff2?)$/i;

function git(args) {
  return execFileSync("git", args, { encoding: "utf8", maxBuffer: 512 * 1024 * 1024 });
}

/** Linhas adicionadas de um diff (`git diff -U0` ou `git log -p`): [{ file, text }]. */
export function addedLines(diff) {
  const out = [];
  let file = "";
  for (const line of diff.split("\n")) {
    if (line.startsWith("+++ b/")) file = line.slice(6).replace(/\r$/, "");
    else if (line.startsWith("+") && !line.startsWith("+++")) out.push({ file, text: line.slice(1).replace(/\r$/, "") });
  }
  return out.filter((l) => !SKIP_FILES.test(l.file));
}

const isMain = process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1];
if (isMain) {
  const terms = localTerms();
  const findings = [];
  const args = process.argv.slice(2);
  if (args.includes("--staged") || args.includes("--history")) {
    const diff = args.includes("--staged")
      ? git(["diff", "--cached", "-U0", "--no-color", "--no-ext-diff"])
      : git(["log", "--all", "-p", "-U0", "--no-color", "--pretty=format:"]);
    for (const l of addedLines(diff)) for (const f of scanPersonal(l.text, terms)) findings.push({ where: l.file, ...f });
  } else {
    for (const p of git(["ls-files", "-z"]).split("\0").filter(Boolean)) {
      if (SKIP_FILES.test(p)) continue;
      let text;
      try {
        text = readFileSync(p, "utf8");
      } catch {
        continue;
      }
      if (text.includes("\0")) continue;
      for (const f of scanPersonal(text, terms)) findings.push({ where: p, ...f });
    }
  }
  if (findings.length) {
    console.error("Possible personal or sensitive data:");
    for (const f of findings) console.error(`  [${f.rule}] ${f.where}:${f.line}  ${f.excerpt}`);
    process.exit(1);
  }
  const what = args.includes("--staged") ? "staged changes" : args.includes("--history") ? "working tree and history" : "tracked files";
  console.log(`OK: no personal data found in ${what}.`);
}
