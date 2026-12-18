#!/usr/bin/env bun
/**
 * Keeps `.github/actions-manifest.json` and every `uses:` in `.github/workflows` in sync.
 *
 * The manifest is the source of truth. Workflows pin actions by commit SHA (immutable),
 * with the semver kept as a trailing comment for humans:
 *
 *   uses: actions/checkout@<sha> # v7.0.1
 *
 * Commands:
 *   check                    Exit 1 if any workflow `uses:` differs from the manifest.
 *   sync                     Rewrite workflow `uses:` lines from the manifest.
 *   update [action...]       Bump manifest entries (all if none given) to latest release, then sync.
 *   add <owner/repo[@tag]>   Add an action to the manifest (latest release if no tag), then sync.
 *   verify                   Check each manifest SHA is the commit its semver tag points to.
 *
 * Flags:
 *   --dry-run                Print changes without writing files.
 *   --min-age-days=N         Ignore releases newer than N days (default 7, mirrors bunfig.toml).
 *
 * Requires an authenticated `gh` CLI for update/add/verify.
 */
import { $ } from "bun";
import { Glob } from "bun";
import { join, relative } from "node:path";

type Entry = { semver: string; sha: string };
type Manifest = { actions: Record<string, Entry> };

const ROOT = join(import.meta.dir, "..");
const MANIFEST_PATH = join(ROOT, ".github/actions-manifest.json");
const WORKFLOWS_DIR = join(ROOT, ".github/workflows");

// Captures: indent/prefix, action ref (owner/repo[/path]), version ref, trailing comment
const USES_RE =
  /^(\s*(?:-\s+)?uses:\s*)(["']?)([A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+(?:\/[^@\s"']+)?)@([^\s"'#]+)\2(\s*#.*)?$/;
const SHA_RE = /^[0-9a-f]{40}$/;

const args = process.argv.slice(2);
const flags = new Set(args.filter((a) => a.startsWith("--")));
const positional = args.filter((a) => !a.startsWith("--"));
const DRY_RUN = flags.has("--dry-run");
const MIN_AGE_DAYS = Number(
  args.find((a) => a.startsWith("--min-age-days="))?.split("=")[1] ?? 7,
);

/** `github/codeql-action/init` -> `github/codeql-action` */
function repoOf(action: string): string {
  return action.split("/").slice(0, 2).join("/");
}

function stripV(tag: string): string {
  return tag.replace(/^v/, "");
}

async function readManifest(): Promise<Manifest> {
  return Bun.file(MANIFEST_PATH).json();
}

async function writeManifest(m: Manifest): Promise<void> {
  const sorted: Manifest = {
    actions: Object.fromEntries(
      Object.entries(m.actions).sort(([a], [b]) => a.localeCompare(b)),
    ),
  };
  if (DRY_RUN) return;
  await Bun.write(MANIFEST_PATH, JSON.stringify(sorted, null, 2) + "\n");
}

async function workflowFiles(): Promise<string[]> {
  const files: string[] = [];
  for await (const f of new Glob("*.{yml,yaml}").scan(WORKFLOWS_DIR)) {
    files.push(join(WORKFLOWS_DIR, f));
  }
  return files.sort();
}

type Use = {
  file: string;
  line: number;
  action: string;
  repo: string;
  ref: string;
  comment: string;
};

async function collectUses(): Promise<Use[]> {
  const uses: Use[] = [];
  for (const file of await workflowFiles()) {
    const lines = (await Bun.file(file).text()).split("\n");
    lines.forEach((text, i) => {
      const m = USES_RE.exec(text);
      if (!m) return;
      const [, , , action, ref, comment = ""] = m;
      uses.push({
        file,
        line: i + 1,
        action,
        repo: repoOf(action),
        ref,
        comment: comment.trim(),
      });
    });
  }
  return uses;
}

function expectedComment(e: Entry): string {
  return `# v${e.semver}`;
}

async function check(): Promise<boolean> {
  const manifest = await readManifest();
  const uses = await collectUses();
  const problems: string[] = [];
  const used = new Set<string>();

  for (const u of uses) {
    const loc = `${relative(ROOT, u.file)}:${u.line}`;
    const entry = manifest.actions[u.repo];
    used.add(u.repo);
    if (!entry) {
      problems.push(
        `${loc}: ${u.repo} not in manifest (run: bun run actions add ${u.repo})`,
      );
      continue;
    }
    if (u.ref !== entry.sha) {
      problems.push(`${loc}: ${u.action}@${u.ref} != manifest ${entry.sha}`);
    }
    if (u.comment !== expectedComment(entry)) {
      problems.push(
        `${loc}: comment "${u.comment}" != "${expectedComment(entry)}"`,
      );
    }
  }
  for (const [repo, entry] of Object.entries(manifest.actions)) {
    if (!used.has(repo)) problems.push(`manifest: ${repo} unused`);
    if (!SHA_RE.test(entry.sha))
      problems.push(`manifest: ${repo} sha "${entry.sha}" not a full SHA`);
    if (!Bun.semver.satisfies(entry.semver, "*"))
      problems.push(`manifest: ${repo} semver "${entry.semver}" invalid`);
  }

  if (problems.length) {
    console.error(problems.join("\n"));
    console.error(`\n${problems.length} problem(s). Run: bun run actions sync`);
    return false;
  }
  console.log(`OK: ${uses.length} uses across workflows match manifest`);
  return true;
}

async function sync(): Promise<void> {
  const manifest = await readManifest();
  const missing = new Set<string>();
  for (const file of await workflowFiles()) {
    const original = await Bun.file(file).text();
    const updated = original
      .split("\n")
      .map((text) => {
        const m = USES_RE.exec(text);
        if (!m) return text;
        const [, prefix, , action] = m;
        const entry = manifest.actions[repoOf(action)];
        if (!entry) {
          missing.add(repoOf(action));
          return text;
        }
        return `${prefix}${action}@${entry.sha} ${expectedComment(entry)}`;
      })
      .join("\n");
    if (updated !== original) {
      console.log(`${DRY_RUN ? "would update" : "updated"} ${relative(ROOT, file)}`);
      if (!DRY_RUN) await Bun.write(file, updated);
    }
  }
  if (missing.size) {
    console.warn(
      `not in manifest (left as-is): ${[...missing].join(", ")}. Use: bun run actions add <owner/repo>`,
    );
  }
}

type Release = {
  tag_name: string;
  draft: boolean;
  prerelease: boolean;
  published_at: string | null;
};

async function gh<T>(path: string): Promise<T> {
  return JSON.parse(await $`gh api ${path}`.quiet().text());
}

/** Highest stable semver release older than MIN_AGE_DAYS. */
async function latestRelease(repo: string): Promise<string> {
  const cutoff = Date.now() - MIN_AGE_DAYS * 86_400_000;
  const releases = await gh<Release[]>(`repos/${repo}/releases?per_page=100`);
  const candidates = releases
    .filter(
      (r) =>
        !r.draft &&
        !r.prerelease &&
        r.published_at &&
        Date.parse(r.published_at) <= cutoff &&
        /^v?\d+\.\d+\.\d+$/.test(r.tag_name),
    )
    .map((r) => r.tag_name)
    .sort((a, b) => Bun.semver.order(stripV(b), stripV(a)));
  if (!candidates.length) {
    throw new Error(
      `${repo}: no stable x.y.z release older than ${MIN_AGE_DAYS} days`,
    );
  }
  return candidates[0];
}

/** Commit SHA a tag points to (annotated tags dereferenced). */
async function tagSha(repo: string, tag: string): Promise<string> {
  const { sha } = await gh<{ sha: string }>(`repos/${repo}/commits/${tag}`);
  return sha;
}

async function resolve(repo: string, tag?: string): Promise<Entry> {
  const t = tag ?? (await latestRelease(repo));
  return { semver: stripV(t), sha: await tagSha(repo, t) };
}

async function update(targets: string[]): Promise<void> {
  const manifest = await readManifest();
  const repos = targets.length ? targets.map(repoOf) : Object.keys(manifest.actions);
  for (const repo of repos) {
    const current = manifest.actions[repo];
    if (!current) throw new Error(`${repo} not in manifest`);
    const next = await resolve(repo);
    // Min-age filter can surface an older release than the current pin; never downgrade.
    if (next.sha === current.sha || Bun.semver.order(next.semver, current.semver) <= 0) {
      console.log(`${repo}: v${current.semver} up to date`);
      continue;
    }
    console.log(`${repo}: v${current.semver} -> v${next.semver} (${next.sha})`);
    manifest.actions[repo] = next;
  }
  await writeManifest(manifest);
  await sync();
}

async function add(spec: string | undefined): Promise<void> {
  if (!spec) throw new Error("usage: add <owner/repo[@tag]>");
  const [action, tag] = spec.split("@");
  const repo = repoOf(action);
  const manifest = await readManifest();
  manifest.actions[repo] = await resolve(repo, tag);
  console.log(`${repo}: v${manifest.actions[repo].semver} (${manifest.actions[repo].sha})`);
  await writeManifest(manifest);
  await sync();
}

async function verify(): Promise<boolean> {
  const manifest = await readManifest();
  let ok = true;
  for (const [repo, { semver, sha }] of Object.entries(manifest.actions)) {
    const actual = await tagSha(repo, `v${semver}`).catch(() => tagSha(repo, semver));
    if (actual !== sha) {
      console.error(`${repo}: v${semver} is ${actual}, manifest has ${sha}`);
      ok = false;
    }
  }
  if (ok) console.log("OK: all manifest SHAs match their tags");
  return ok;
}

const [cmd, ...rest] = positional;
switch (cmd) {
  case "check":
    process.exit((await check()) ? 0 : 1);
  case "sync":
    await sync();
    break;
  case "update":
    await update(rest);
    break;
  case "add":
    await add(rest[0]);
    break;
  case "verify":
    process.exit((await verify()) ? 0 : 1);
  default:
    console.error(
      "usage: bun scripts/actions-manifest.ts <check|sync|update [action...]|add owner/repo[@tag]|verify> [--dry-run] [--min-age-days=N]",
    );
    process.exit(2);
}
