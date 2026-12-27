// O scanner de dados pessoais e a verificação antes do commit: pegam o que parece real, aceitam o sintético.
import assert from "node:assert/strict";
import { test } from "node:test";

import { checkStaged } from "./precommit-check.mjs";
import { addedLines, localTerms, scanPersonal } from "./scan-personal.mjs";

const rules = (t, terms) => scanPersonal(t, terms).map((f) => f.rule);

test("synthetic and placeholder values pass", () => {
  const good = [
    "C:\\Users\\<you>\\Apps and C:\\Users\\synth-user\\a.txt and /home/someone/x and %USERPROFILE%",
    "contact: someone@example.com, noreply@anthropic.com, git@github.com:owner/repo.git, 1234567+x@users.noreply.github.com",
    "SID S-1-5-21-0-0-0-1000, version 10.2.3 and 1.2.3.4 are not private addresses, time 1777000000123",
    "// scan-secrets:allow C:\\Users\\maria\\a",
  ].join("\n");
  assert.deepEqual(scanPersonal(good), []);
});

test("every kind of personal or registration data is caught", () => {
  const bad = {
    "user-folder": "C:\\Users\\maria\\Documents\\a.txt",
    email: "write to maria.silva@company.com.br",
    cpf: "CPF 123.456.789-09",
    cnpj: "CNPJ 12.345.678/0001-95",
    phone: "ligue (11) 91234-5678",
    "card-number": "cartao 4111 1111 1111 1111",
    sid: "S-1-5-21-1234567890-1234567890-1234567890-1001",
    "private-ip": "gateway 192.168.1.1",
    "mac-address": "adapter 00:1A:2B:3C:4D:5E",
    "default-computer-name": "host DESKTOP-AB12CD3",
  };
  for (const [rule, text] of Object.entries(bad)) assert.ok(rules(text).includes(rule), `${rule} must be caught in: ${text}`);
  assert.ok(rules("/home/john/file").includes("user-folder"));
  assert.deepEqual(rules("card 4111 1111 1111 1112"), [], "a number that fails the Luhn check is not a card");
});

test("a term of this machine is caught as a whole word only", () => {
  assert.ok(rules("path of mymachine here", ["mymachine"]).includes("local-term"));
  assert.deepEqual(rules("mymachines and amymachine", ["mymachine"]), []);
  assert.deepEqual(rules("anything", []), []);
});

test("the machine terms are skipped in CI and come from the user, the computer and the local file", () => {
  assert.deepEqual(localTerms({ env: { CI: "true" } }), []);
  const t = localTerms({ env: {}, exists: () => true, read: () => "# comment\nfamily-name\nabc\n" });
  assert.ok(t.includes("family-name") && !t.includes("abc"), "short terms are ignored (too many false hits)");
});

test("added lines are read from a diff and files that talk about the rules are skipped", () => {
  const diff = ["+++ b/src/a.rs", "@@ -0,0 +1 @@", "+C:\\Users\\maria\\x", "+++ b/scripts/scan-personal.mjs", "+C:\\Users\\maria\\y", "-removed"].join("\n");
  assert.deepEqual(addedLines(diff).map((l) => l.file), ["src/a.rs"]);
});

test("the pre-commit check blocks a staged database, a secret and personal data, and lets clean changes through", () => {
  const diff = ["+++ b/src/a.rs", "+let p = \"C:\\\\Users\\\\maria\\\\a\";", '+const password = "hunter2hunter2";'].join("\n"); // synthetic test values
  const bad = checkStaged({ names: ["meta.db", "src/a.rs"], diff, terms: [] });
  assert.deepEqual([...new Set(bad.map((b) => b.rule))].sort(), ["database", "secret-assignment", "user-folder"]);
  assert.deepEqual(checkStaged({ names: ["src/a.rs"], diff: "+++ b/src/a.rs\n+let x = 1;", terms: [] }), []);
});
