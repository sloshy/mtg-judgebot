// `.oxlintrc.json` is eslint-plugin-solid's Solid 2 preset (`configs/v2`)
// with every rule the preset turns on raised to an error, written out because
// oxlint reads rules from its own file. This fails `npm run lint` when the
// two differ, as after a bump of the plugin that adds or retires a rule, when
// the file says anything else (an ignored path), and when a source file turns
// a rule off with a comment.

import fs from "node:fs";
import preset from "eslint-plugin-solid/configs/v2";

const wanted = Object.fromEntries(
  Object.entries((preset.default ?? preset).rules).map(([rule, setting]) => {
    const level = Array.isArray(setting) ? setting[0] : setting;
    return [rule, level === 0 || level === "off" ? "off" : "error"];
  }),
);
const config = JSON.parse(fs.readFileSync(new URL(".oxlintrc.json", import.meta.url), "utf8"));
const written = config.rules;

const problems = [];
for (const key of Object.keys(config)) {
  if (!["plugins", "categories", "jsPlugins", "rules"].includes(key)) {
    problems.push(`${key}: not a setting this file has`);
  }
}
const src = new URL("src/", import.meta.url);
for (const name of fs.readdirSync(src, { recursive: true })) {
  if (!/\.tsx?$/.test(name)) continue;
  if (/(?:oxlint|eslint)-disable/.test(fs.readFileSync(new URL(name, src), "utf8"))) {
    problems.push(`src/${name}: turns a rule off with a comment; fix the finding instead`);
  }
}
for (const [rule, level] of Object.entries(wanted)) {
  if (written[rule] !== level)
    problems.push(`${rule}: the preset gives ${level}, the file has ${written[rule] ?? "nothing"}`);
}
for (const rule of Object.keys(written)) {
  if (!(rule in wanted)) problems.push(`${rule}: not in the preset`);
}
if (problems.length > 0) {
  console.error(".oxlintrc.json differs from eslint-plugin-solid's v2 preset:");
  for (const problem of problems) console.error(`  ${problem}`);
  process.exit(1);
}
