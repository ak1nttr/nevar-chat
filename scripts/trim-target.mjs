// Keeps target/debug from eating the disk. Cargo never deletes old build artifacts, so the
// folder keeps growing with every change. Runs before every `pnpm tauri ...` (see app/package.json):
// at most once a day it measures target/debug and deletes it if it's over the limit.
// The next dev build then compiles from scratch once (a few minutes longer than usual).
//
// Run by hand any time:  node scripts/trim-target.mjs --now

import { existsSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync, mkdirSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const LIMIT_GB = 15;
const CHECK_EVERY_MS = 24 * 60 * 60 * 1000;

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const target = join(root, "target");
const debug = join(target, "debug");
const stamp = join(target, ".trim-checked");
const force = process.argv.includes("--now");

if (!existsSync(debug)) process.exit(0);

if (!force && existsSync(stamp)) {
  const last = Number(readFileSync(stamp, "utf8")) || 0;
  if (Date.now() - last < CHECK_EVERY_MS) process.exit(0);
}

function sizeOf(dir) {
  let total = 0;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    try {
      if (entry.isDirectory()) total += sizeOf(path);
      else if (entry.isFile()) total += statSync(path).size;
    } catch {
      // File vanished or is locked mid-build; skip it.
    }
  }
  return total;
}

const gb = sizeOf(debug) / 1024 ** 3;

if (gb > LIMIT_GB) {
  console.log(`[trim-target] target/debug is ${gb.toFixed(1)} GB (limit ${LIMIT_GB} GB), deleting it...`);
  try {
    rmSync(debug, { recursive: true, force: true });
    console.log("[trim-target] done; this build will compile from scratch.");
  } catch (err) {
    // Usually a running nevar.exe holding a file open. Don't block the build over it.
    console.warn(`[trim-target] couldn't delete everything (${err.code ?? err.message}); will try again next run.`);
    process.exit(0);
  }
} else if (force) {
  console.log(`[trim-target] target/debug is ${gb.toFixed(1)} GB, under the ${LIMIT_GB} GB limit.`);
}

mkdirSync(target, { recursive: true });
writeFileSync(stamp, String(Date.now()));
