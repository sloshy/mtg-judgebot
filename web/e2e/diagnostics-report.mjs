// Sum up a report run of the browser suite:
//
//   E2E_DIAGNOSTICS=report npm run e2e    fails no test for a diagnostic, and
//                                          writes what each test saw
//   node e2e/diagnostics-report.mjs        counts per code
//   node e2e/diagnostics-report.mjs --top 10   with the ten busiest places of each
//   node e2e/diagnostics-report.mjs --check    exit 1 if a code that fails a test was seen
//
// (`npm run e2e:report` does the first two.) A code a test allowed itself
// with `allowDiagnostics` is left out for that test.

import fs from "node:fs";
import path from "node:path";
import { parseArgs } from "node:util";

const file = path.resolve(import.meta.dirname, "../test-results/solid-diagnostics.ndjson");
const { values } = parseArgs({
  options: { top: { type: "string", default: "0" }, check: { type: "boolean", default: false } },
});
const top = Number.parseInt(values.top, 10) || 0;

if (!fs.existsSync(file)) {
  console.error(`No report at ${file}. Run the suite with E2E_DIAGNOSTICS=report first.`);
  process.exit(1);
}
const records = fs
  .readFileSync(file, "utf8")
  .split("\n")
  .filter((line) => line !== "")
  .map((line) => JSON.parse(line));

/** code → { count, tests, locations: key → { count, example } } */
function table(advisory) {
  const out = new Map();
  for (const record of records) {
    for (const finding of record.codes) {
      if (finding.advisory !== advisory || record.allowed.includes(finding.code)) continue;
      let row = out.get(finding.code);
      if (row === undefined) {
        row = { count: 0, tests: 0, locations: new Map() };
        out.set(finding.code, row);
      }
      row.count += finding.count;
      row.tests += 1;
      for (const location of finding.locations) {
        const had = row.locations.get(location.key);
        if (had === undefined) row.locations.set(location.key, { ...location });
        else had.count += location.count;
      }
    }
  }
  return out;
}

function print(heading, rows) {
  console.log(heading);
  if (rows.size === 0) console.log("  (none)");
  for (const [code, row] of [...rows].sort(([, a], [, b]) => b.count - a.count)) {
    console.log(`  ${code}: ${row.count} in ${row.tests} tests, ${row.locations.size} places`);
    const places = [...row.locations.values()].sort((a, b) => b.count - a.count).slice(0, top);
    for (const place of places) {
      console.log(`    ${String(place.count).padStart(5)}  ${place.key}`);
      const headline = (place.example.split("\n")[0] ?? "").slice(0, 160);
      if (headline !== place.key) console.log(`           ${headline}`);
    }
  }
}

const failing = table(false);
console.log(`${records.length} tests in the report.`);
print("Codes that fail a test:", failing);
print("Advisory codes (a worklist, never a failure):", table(true));
if (values.check && failing.size > 0) process.exit(1);
