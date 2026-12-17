// Fails if any installed npm package (including transitive) has a license we have
// not approved as compatible with Apache-2.0. Run from app/ after `npm ci`.
import { readFileSync } from "node:fs";

const ALLOWED = new Set([
  "MIT", "Apache-2.0", "ISC", "BSD-2-Clause", "BSD-3-Clause", "0BSD",
  "BlueOak-1.0.0", "CC0-1.0", "Python-2.0", "MPL-2.0", "Unlicense",
  "Apache-2.0 OR MIT", "MIT OR Apache-2.0",
]);

const lock = JSON.parse(readFileSync("package-lock.json", "utf8"));
const bad = [];
for (const [path, meta] of Object.entries(lock.packages)) {
  if (!path) continue; // the app itself
  let license = meta.license;
  if (!license) {
    try {
      license = JSON.parse(readFileSync(`${path}/package.json`, "utf8")).license;
    } catch {
      // Optional platform-specific packages are not installed on every OS.
      if (meta.optional) continue;
    }
  }
  const ok = license && (ALLOWED.has(license) ||
    license.replace(/[()]/g, "").split(/\s+OR\s+/).some((l) => ALLOWED.has(l)));
  if (!ok) bad.push(`${path.replace(/^node_modules\//, "")}: ${license ?? "UNKNOWN"}`);
}
if (bad.length) {
  console.error("Unapproved npm licenses:\n  " + bad.join("\n  "));
  process.exit(1);
}
console.log(`npm licenses ok (${Object.keys(lock.packages).length - 1} packages)`);
