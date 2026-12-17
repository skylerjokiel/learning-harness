#!/usr/bin/env node
// Run the app in dev mode and keep it on the latest pushed commit.
//
//   npm run dev:live                          follow the current branch
//   npm run dev:live -- --branch claude/foo   switch to a branch and follow it
//   npm run dev:live -- --interval 5          poll every 5 seconds (default 10)
//   npm run dev:live -- --cmd "npm run dev"   run another dev command (e.g. the
//                                             browser-only UI with the mock core)
//
// Every few seconds it fetches the branch from origin. When new commits are
// there and the working tree has no uncommitted changes to tracked files, it
// fast-forwards. The running dev servers then do the rest:
//   - src/ (React UI)              Vite hot-reloads it in place
//   - src-tauri/, crates/ (Rust)   `tauri dev` rebuilds and restarts the app
//   - package.json / lockfile      this script runs `npm install` and restarts
//                                  the dev command itself
// It never resets, rebases or discards anything: a dirty tree or a branch
// that was force-pushed or has local commits is reported and left alone.

import { spawn, spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import process from "node:process";

const args = parseArgs(process.argv.slice(2));
const remote = args.remote ?? "origin";
const intervalMs = Math.max(2, Number(args.interval ?? 10)) * 1000;
const devCmd = args.cmd ?? "npm run tauri dev";

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "-h" || a === "--help") {
      console.log(
        "usage: npm run dev:live -- [--branch NAME] [--interval SECONDS] [--remote NAME] [--cmd COMMAND]",
      );
      process.exit(0);
    }
    const m = a.match(/^--([^=]+)(?:=(.*))?$/);
    if (!m) die(`unknown argument: ${a}`);
    out[m[1]] = m[2] ?? argv[++i];
    if (out[m[1]] === undefined) die(`--${m[1]} needs a value`);
  }
  return out;
}

function log(msg) {
  const t = new Date().toLocaleTimeString();
  console.log(`\x1b[36m[dev-live ${t}]\x1b[0m ${msg}`);
}

function warn(msg) {
  const t = new Date().toLocaleTimeString();
  console.log(`\x1b[33m[dev-live ${t}]\x1b[0m ${msg}`);
}

function die(msg) {
  console.error(`[dev-live] ${msg}`);
  process.exit(1);
}

function git(...a) {
  const r = spawnSync("git", a, { encoding: "utf8" });
  return { ok: r.status === 0, out: (r.stdout ?? "").trim(), err: (r.stderr ?? "").trim() };
}

function gitOrDie(...a) {
  const r = git(...a);
  if (!r.ok) die(`git ${a.join(" ")} failed: ${r.err}`);
  return r.out;
}

function isDirty() {
  // Untracked files don't block a fast-forward unless the incoming commits add
  // the same path, in which case git refuses and we report it.
  return git("status", "--porcelain", "--untracked-files=no").out !== "";
}

function notify(title, body) {
  if (process.platform !== "darwin") return;
  const esc = (s) => s.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
  spawnSync("osascript", ["-e", `display notification "${esc(body)}" with title "${esc(title)}"`]);
}

// --- pick the branch --------------------------------------------------------

process.chdir(gitOrDie("rev-parse", "--show-toplevel"));
const current = gitOrDie("rev-parse", "--abbrev-ref", "HEAD");
const branch = args.branch ?? current;
if (branch === "HEAD") die("HEAD is detached; check out a branch or pass --branch NAME");

if (!git("fetch", "--quiet", remote, branch).ok) {
  die(`couldn't fetch ${remote}/${branch}; does the branch exist on ${remote}?`);
}
const remoteRef = `refs/remotes/${remote}/${branch}`;
// A fetch of a single branch updates the remote-tracking ref only when the
// remote's fetch refspec covers it, which the default one does. Make sure.
git("update-ref", remoteRef, "FETCH_HEAD");

if (branch !== current) {
  if (isDirty()) die(`you have uncommitted changes; commit or stash them before switching to ${branch}`);
  const hasLocal = git("rev-parse", "--verify", "--quiet", `refs/heads/${branch}`).ok;
  const r = hasLocal
    ? git("checkout", branch)
    : git("checkout", "-b", branch, "--track", `${remote}/${branch}`);
  if (!r.ok) die(`couldn't check out ${branch}: ${r.err}`);
  log(`switched to ${branch}`);
}

// --- the dev command --------------------------------------------------------

let child = null;
let stopping = false;

function startDev() {
  log(`starting: ${devCmd}`);
  // Own process group, so a restart stops vite, cargo and the app together.
  child = spawn(devCmd, { shell: true, stdio: "inherit", detached: process.platform !== "win32" });
  const me = child;
  me.on("exit", (code, signal) => {
    if (child !== me) return; // replaced by a restart
    child = null;
    if (stopping) return;
    warn(`dev command exited (${signal ?? code}); still following ${branch}, it restarts on the next update`);
  });
}

function stopDev() {
  return new Promise((resolve) => {
    const c = child;
    child = null;
    if (!c || c.exitCode !== null || c.signalCode !== null) return resolve();
    c.once("exit", () => resolve());
    const kill = (sig) => {
      try {
        if (process.platform === "win32") spawnSync("taskkill", ["/pid", String(c.pid), "/T", "/F"]);
        else process.kill(-c.pid, sig);
      } catch {}
    };
    kill("SIGTERM");
    setTimeout(() => kill("SIGKILL"), 5000).unref();
  });
}

async function restartDev(reason) {
  log(`restarting the dev command: ${reason}`);
  await stopDev();
  startDev();
}

for (const sig of ["SIGINT", "SIGTERM", "SIGHUP"]) {
  process.on(sig, async () => {
    if (stopping) return;
    stopping = true;
    await stopDev();
    process.exit(0);
  });
}

function npmInstall(reason) {
  log(`${reason}: npm install`);
  const r = spawnSync("npm", ["install"], { stdio: "inherit", shell: process.platform === "win32" });
  if (r.status !== 0) warn("npm install failed; starting the dev command anyway");
}

// --- follow the branch ------------------------------------------------------

let lastWarnedFor = null; // remote sha we already warned about
let busy = false;

function short(sha) {
  return sha.slice(0, 7);
}

function warnOnce(remoteSha, msg) {
  if (lastWarnedFor === remoteSha) return;
  lastWarnedFor = remoteSha;
  warn(msg);
  notify("dev-live: update not applied", msg);
}

async function poll() {
  if (busy || stopping) return;
  busy = true;
  try {
    if (git("rev-parse", "--abbrev-ref", "HEAD").out !== branch) {
      warnOnce("branch", `the checkout is no longer on ${branch}; not updating until it is`);
      return;
    }
    if (!git("fetch", "--quiet", remote, branch).ok) return; // offline: try again later
    git("update-ref", remoteRef, "FETCH_HEAD");

    const head = git("rev-parse", "HEAD").out;
    const theirs = git("rev-parse", remoteRef).out;
    if (head === theirs) return;
    if (git("merge-base", "--is-ancestor", theirs, "HEAD").ok) return; // we're ahead: nothing new

    if (!git("merge-base", "--is-ancestor", "HEAD", theirs).ok) {
      warnOnce(
        theirs,
        `${remote}/${branch} (${short(theirs)}) can't be fast-forwarded to: it was force-pushed or you have local commits. ` +
          `Run \`git reset --hard ${remote}/${branch}\` if you want to drop the local ones.`,
      );
      return;
    }
    if (isDirty()) {
      warnOnce(theirs, `new commits on ${remote}/${branch} (${short(theirs)}), but you have uncommitted changes; commit or stash them to update`);
      return;
    }

    const changed = git("diff", "--name-only", head, theirs).out.split("\n").filter(Boolean);
    const subjects = git("log", "--format=%h %s", `${head}..${theirs}`)
      .out.split("\n")
      .map((l) => `  ${l}`)
      .join("\n");
    const m = git("merge", "--ff-only", "--quiet", theirs);
    if (!m.ok) {
      warnOnce(theirs, `fast-forward to ${short(theirs)} failed: ${m.err}`);
      return;
    }
    lastWarnedFor = null;
    log(`updated ${branch} ${short(head)} -> ${short(theirs)} (${changed.length} files)\n${subjects}`);
    notify("dev-live", `Updated ${branch} to ${short(theirs)}`);

    if (changed.includes("scripts/dev-live.mjs")) {
      warn("dev-live itself changed; restart `npm run dev:live` to use the new version");
    }
    if (changed.some((f) => f === "package.json" || f === "package-lock.json")) {
      await stopDev();
      npmInstall("dependencies changed");
      startDev();
    } else if (changed.some((f) => f === "Cargo.toml" || f === "Cargo.lock")) {
      // `tauri dev` watches src-tauri/ and the crates it depends on, but not the
      // workspace root, so a root manifest change needs a restart to rebuild.
      if (child) await restartDev("workspace Cargo.toml/Cargo.lock changed");
      else startDev();
    } else if (!child) {
      startDev();
    }
    // Otherwise the running dev command picks the files up: Vite hot-reloads
    // the UI and `tauri dev` rebuilds and relaunches for Rust changes.
  } finally {
    busy = false;
  }
}

log(`following ${remote}/${branch} every ${intervalMs / 1000}s (Ctrl-C to stop)`);
await poll(); // catch up before the first start, so the app opens on the latest commit
if (!child) {
  if (!existsSync("node_modules")) npmInstall("node_modules is missing");
  startDev();
}
setInterval(poll, intervalMs);
