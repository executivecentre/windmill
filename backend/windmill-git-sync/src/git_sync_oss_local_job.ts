// Local patch (local/PATCHES.md): the job git_sync_oss_local.rs runs, in one of two directions.
//
// `pull` applies the repository to the workspace with `wmill sync push --keep-deleted`: items
// are added and updated, never deleted. Do not drop the flag: without it a pull removes
// everything the repository lacks. After the first pull it applies only the files that commits
// from elsewhere changed since the last one. Comparing the whole repository each time would
// write the repository's copy back over every item deployed in the workspace and not committed
// yet.
//
// `push` commits the items just deployed in the workspace to the repository, exported by the
// CLI's own step for this (`wmill sync git-deploy`). Its commits carry ORIGIN_TRAILER, which is
// how a pull tells them from commits made elsewhere.
import * as wmill from "windmill-client";
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";

type GitRepository = { url: string; branch?: string; folder?: string };
type DeployItem = { path_type: string; path?: string; parent_path?: string; commit_msg?: string };
type Pull = { since_sha?: string; message: string };
type Push = {
  items: DeployItem[];
  author_name: string;
  author_email: string;
  use_individual_branch: boolean;
  group_by_folder: boolean;
  skip_secrets: boolean;
};
type Result = { sha: string; branch: string; pushed?: boolean; base_sha?: string };
type Ran = { ok: boolean; out: string; err: string };
type Git = (label: string, args: string[], allowFail?: boolean) => Ran;
type Cli = (label: string, args: string[]) => void;

const MAX_OUTPUT_BYTES = 64 * 1024 * 1024;
const ERROR_TAIL_CHARS = 400;
const ORIGIN_TRAILER = "Windmill-Workspace";
const PUSH_ATTEMPTS = 3;
// The directories one item is spread over, as the CLI lays them out.
const ITEM_DIR = /^(.+?)(\.(flow|app|raw_app)|__(flow|app|raw_app|mod))$/;
const ITEM_DIR_SUFFIXES = [".flow", ".app", ".raw_app", "__flow", "__app", "__raw_app", "__mod"];

function redact(text: string, secrets: string[]): string {
  return secrets.reduce((out, secret) => out.split(secret).join("***"), text);
}

// Runs a command without a shell and logs its output with `secrets` masked. The command line
// itself is never logged: it carries the repository URL and the job's token.
function run(
  label: string,
  cmd: string,
  args: string[],
  cwd: string,
  secrets: string[],
  allowFail = false,
): Ran {
  const out = spawnSync(cmd, args, {
    cwd,
    encoding: "utf8",
    maxBuffer: MAX_OUTPUT_BYTES,
    env: { ...process.env, GIT_TERMINAL_PROMPT: "0" },
  });
  const stdout = redact(out.stdout ?? "", secrets);
  const stderr = redact(out.stderr ?? "", secrets);
  if (stdout) console.log(stdout);
  if (stderr) console.log(stderr);
  if (out.error) {
    throw new Error(`${label} could not run: ${redact(out.error.message, secrets)}`);
  }
  if (out.status !== 0 && !allowFail) {
    const tail = (stderr.trim() || stdout.trim()).slice(-ERROR_TAIL_CHARS);
    throw new Error(`${label} failed (exit ${out.status}): ${tail}`);
  }
  return { ok: out.status === 0, out: stdout.trim(), err: stderr.trim() };
}

// The patterns selecting every file of the item `file` belongs to. A pull given only the
// changed file would deploy the item without its other files, metadata included.
function itemPatterns(file: string): string[] {
  const segments = file.split("/");
  const dirAt = segments.findIndex((s, i) => i < segments.length - 1 && ITEM_DIR.test(s));
  const base =
    dirAt >= 0
      ? [...segments.slice(0, dirAt), segments[dirAt].replace(ITEM_DIR, "$1")].join("/")
      : [...segments.slice(0, -1), segments[segments.length - 1].split(".")[0]].join("/");
  return [`${base}.*`, ...ITEM_DIR_SUFFIXES.map((suffix) => `${base}${suffix}/**`)];
}

// The files changed since `since` by commits that are not this workspace's own, or undefined
// when `since` is not in the branch's history (a rewritten branch): everything is compared then.
function changedElsewhere(git: Git, since: string, origin: string): string[] | undefined {
  if (!git("git merge-base", ["merge-base", "--is-ancestor", since, "HEAD"], true).ok) {
    return undefined;
  }
  const log = git("git log", [
    "log",
    "--first-parent",
    "--format=%H%x1f%P%x1f%B%x1e",
    `${since}..HEAD`,
  ]).out;
  const own = `${ORIGIN_TRAILER}: ${origin}`;
  const files = new Set<string>();
  for (const entry of log.split("\x1e")) {
    const [sha, parents, body] = entry.trim().split("\x1f");
    if (!sha) continue;
    const isMerge = parents.trim().includes(" ");
    if (!isMerge && (body ?? "").split("\n").some((line) => line.trim() === own)) continue;
    // Against the first parent, so a merge counts for everything it brought in.
    // Relative to the directory the resource points at, as the CLI's patterns are.
    const diff = git("git diff", [
      "diff",
      "--name-only",
      "--no-renames",
      "--relative",
      `${sha}^1`,
      sha,
    ]).out;
    for (const file of diff.split("\n")) {
      if (file) files.add(file);
    }
  }
  return [...files];
}

function pull(git: Git, cli: Cli, pull: Pull, origin: string) {
  const changed = pull.since_sha ? changedElsewhere(git, pull.since_sha, origin) : undefined;
  if (changed && changed.length === 0) {
    console.log("No commit from elsewhere since the last pull: nothing to apply.");
    return;
  }
  const scope = changed
    ? // A script's lock can live in the shared directory, outside its own files.
      ["--extra-includes", [...new Set([...changed.flatMap(itemPatterns), "locks/**"])].join(",")]
    : [];
  cli("wmill sync push", [
    "sync",
    "push",
    "--yes",
    "--keep-deleted",
    "--skip-branch-validation",
    "--message",
    pull.message,
    ...scope,
  ]);
}

function commitMessage(items: DeployItem[]): string[] {
  const describe = (i: DeployItem) => `${i.path_type} ${i.path || i.parent_path}`;
  if (items.length === 1) {
    return [items[0].commit_msg || `Deploy ${describe(items[0])}`];
  }
  return [
    `Deploy ${items.length} items`,
    items.map((i) => `- ${describe(i)}${i.commit_msg ? `: ${i.commit_msg}` : ""}`).join("\n"),
  ];
}

// Commits the deployed items on the clone's branch and pushes. "moved" when the push is refused
// because the branch moved meanwhile: the caller starts over from a new clone. Exporting again
// always applies, where rebasing this commit conflicts as soon as the commit that moved the
// branch is an earlier deploy of the same item.
function push(git: Git, cli: Cli, push: Push, origin: string): boolean | "moved" {
  cli("wmill sync git-deploy", [
    "sync",
    "git-deploy",
    "--git-deploy-items",
    JSON.stringify(push.items),
    ...(push.use_individual_branch ? ["--use-individual-branch"] : []),
    ...(push.group_by_folder ? ["--group-by-folder"] : []),
    ...(push.skip_secrets ? ["--skip-secrets"] : []),
  ]);
  git("git add", ["add", "--all"]);
  if (git("git diff", ["diff", "--cached", "--quiet"], true).ok) {
    console.log("The repository already holds what was deployed: nothing to commit.");
    return false;
  }
  git("git status", ["status", "--short"]);
  const message = [...commitMessage(push.items), `${ORIGIN_TRAILER}: ${origin}`];
  git("git commit", [
    "-c",
    `user.name=${push.author_name}`,
    "-c",
    `user.email=${push.author_email}`,
    "commit",
    "--quiet",
    ...message.flatMap((m) => ["-m", m]),
  ]);
  const branch = git("git rev-parse", ["rev-parse", "--abbrev-ref", "HEAD"]).out;
  const pushed = git("git push", ["push", "--quiet", "origin", `HEAD:refs/heads/${branch}`], true);
  if (pushed.ok) return true;
  if (/fetch first|non-fast-forward/.test(pushed.err)) return "moved";
  throw new Error(`git push failed: ${pushed.err.slice(-ERROR_TAIL_CHARS)}`);
}

export async function main(
  workspace_id: string,
  repo_url_resource_path: string,
  cli_command: string[],
  origin: string,
  // Spelled out: a parameter typed by a bare name is read as a resource of that type.
  pull_args?: { since_sha?: string; message: string },
  push_args?: {
    items: { path_type: string; path?: string; parent_path?: string; commit_msg?: string }[];
    author_name: string;
    author_email: string;
    use_individual_branch: boolean;
    group_by_folder: boolean;
    skip_secrets: boolean;
  },
): Promise<Result> {
  const repo: GitRepository = await wmill.getResource(repo_url_resource_path);
  const token = process.env.WM_TOKEN ?? "";
  const baseUrl = process.env.BASE_INTERNAL_URL ?? process.env.BASE_URL;
  if (!token || !baseUrl) {
    throw new Error("the job has no WM_TOKEN or base URL to reach Windmill with");
  }
  let url: URL;
  try {
    url = new URL(repo.url);
  } catch {
    throw new Error("the git repository resource has no valid URL");
  }
  if (url.protocol !== "https:" && url.protocol !== "http:") {
    throw new Error("git sync needs an HTTP(S) repository URL");
  }
  const secrets = [url.password || url.username, token]
    .map((s) => decodeURIComponent(s))
    .filter((s) => s.length > 0);

  const [cliBin, ...cliArgs] = cli_command;
  // A push commits on the tip alone. A pull reads the commits since the last one, so it takes
  // the history, without file contents where the server can leave them out. A deploy to its
  // own branch needs the other branches, to continue the one that exists.
  const depth = pull_args?.since_sha ? ["--filter=blob:none"] : ["--depth", "1"];
  const branches = push_args?.use_individual_branch ? "--no-single-branch" : "--single-branch";
  const cloneArgs = ["clone", "--quiet", branches, ...depth];
  if (repo.branch) cloneArgs.push("--branch", repo.branch);

  const checkout = (name: string): { git: Git; cli: Cli; base_sha: string } => {
    const cwd = process.cwd();
    run("git clone", "git", [...cloneArgs, "--", repo.url, name], cwd, secrets);
    const dir = join(cwd, name, repo.folder ?? "");
    const git: Git = (label, args, allowFail) => run(label, "git", args, dir, secrets, allowFail);
    const base_sha = git("git rev-parse", ["rev-parse", "HEAD"]).out;
    if (!existsSync(join(dir, "wmill.yaml"))) {
      throw new Error(
        "the repository has no wmill.yaml where the resource points: nothing was synced. " +
          "Initialize the repository from the workspace first.",
      );
    }
    const cli: Cli = (label, args) => {
      const connection = [
        "--workspace",
        workspace_id,
        "--token",
        token,
        "--base-url",
        baseUrl.endsWith("/") ? baseUrl : `${baseUrl}/`,
      ];
      run(label, cliBin, [...cliArgs, ...args, ...connection], dir, secrets);
    };
    return { git, cli, base_sha };
  };
  const head = (git: Git) => ({
    sha: git("git rev-parse", ["rev-parse", "HEAD"]).out,
    branch: git("git rev-parse", ["rev-parse", "--abbrev-ref", "HEAD"]).out,
  });

  if (push_args) {
    for (let attempt = 1; attempt <= PUSH_ATTEMPTS; attempt++) {
      const { git, cli, base_sha } = checkout(`repo${attempt}`);
      const pushed = push(git, cli, push_args, origin);
      if (pushed !== "moved") return { ...head(git), pushed, base_sha };
      console.log("The branch moved during the push: starting over from its new head.");
    }
    throw new Error(`the branch moved during each of ${PUSH_ATTEMPTS} pushes: nothing was pushed`);
  }
  const { git, cli } = checkout("repo");
  if (pull_args) pull(git, cli, pull_args, origin);
  return head(git);
}
